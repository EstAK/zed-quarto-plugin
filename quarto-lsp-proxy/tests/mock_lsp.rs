use quarto_lsp_proxy::rpc::{read_message, write_message};
use serde_json::{json, Value};
use tokio::io::BufReader;

/// Minimal mock LSP server used by `tests/multiplexer_e2e.rs`.
/// Exits immediately unless invoked with `--serve`, so `cargo test` passes without waiting on stdin.
#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("--serve") {
        return;
    }
    let tag = args.next().unwrap_or_else(|| "mock".to_string());
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut writer = tokio::io::stdout();

    while let Ok(Some(msg)) = read_message(&mut reader).await {
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        match method {
            "initialize" => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": { "capabilities": {} }
                });
                let _ = write_message(&mut writer, &resp).await;
            }
            "textDocument/didOpen" | "textDocument/didChange" => {
                if let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str) {
                    let text = params
                        .pointer("/textDocument/text")
                        .or_else(|| params.pointer("/contentChanges/0/text"))
                        .and_then(Value::as_str)
                        .unwrap_or("");

                    // Emit a diagnostic on any line containing "ERROR"
                    let mut diags = Vec::new();
                    for (idx, line) in text.split('\n').enumerate() {
                        if let Some(col) = line.find("ERROR") {
                            diags.push(json!({
                                "range": {
                                    "start": { "line": idx, "character": col },
                                    "end": { "line": idx, "character": col + 5 }
                                },
                                "severity": 1,
                                "message": format!("{tag}: error found")
                            }));
                        }
                    }

                    let notif = json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": {
                            "uri": uri,
                            "diagnostics": diags
                        }
                    });
                    let _ = write_message(&mut writer, &notif).await;
                }
            }
            "textDocument/hover" => {
                let line = params.pointer("/position/line").and_then(Value::as_u64).unwrap_or(0);
                let ch = params.pointer("/position/character").and_then(Value::as_u64).unwrap_or(0);
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "contents": { "kind": "markdown", "value": format!("{tag} hover at {line}:{ch}") },
                        "range": {
                            "start": { "line": line, "character": ch },
                            "end": { "line": line, "character": ch + 1 }
                        }
                    }
                });
                let _ = write_message(&mut writer, &resp).await;
            }
            "textDocument/completion" => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "isIncomplete": false,
                        "items": [{ "label": format!("{tag}_completion") }]
                    }
                });
                let _ = write_message(&mut writer, &resp).await;
            }
            "textDocument/definition" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let line = params.pointer("/position/line").and_then(Value::as_u64).unwrap_or(0);
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "uri": uri,
                        "range": {
                            "start": { "line": line, "character": 0 },
                            "end": { "line": line, "character": 4 }
                        }
                    }
                });
                let _ = write_message(&mut writer, &resp).await;
            }
            "textDocument/signatureHelp" => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "signatures": [{ "label": format!("{tag}_fn(x)") }]
                    }
                });
                let _ = write_message(&mut writer, &resp).await;
            }
            "textDocument/prepareRename" => {
                let line = params.pointer("/position/line").and_then(Value::as_u64).unwrap_or(0);
                let ch = params.pointer("/position/character").and_then(Value::as_u64).unwrap_or(0);
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "range": {
                            "start": { "line": line, "character": ch },
                            "end": { "line": line, "character": ch + 1 }
                        },
                        "placeholder": "x"
                    }
                });
                let _ = write_message(&mut writer, &resp).await;
            }
            "textDocument/rename" => {
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let line = params.pointer("/position/line").and_then(Value::as_u64).unwrap_or(0);
                let ch = params.pointer("/position/character").and_then(Value::as_u64).unwrap_or(0);
                let new_name = params
                    .get("newName")
                    .and_then(Value::as_str)
                    .unwrap_or("renamed");
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "changes": {
                            uri: [
                                {
                                    "range": {
                                        "start": { "line": line, "character": ch },
                                        "end": { "line": line, "character": ch + 1 }
                                    },
                                    "newText": new_name
                                }
                            ]
                        }
                    }
                });
                let _ = write_message(&mut writer, &resp).await;
            }
            "shutdown" => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": Value::Null
                });
                let _ = write_message(&mut writer, &resp).await;
            }
            "exit" => break,
            _ => {}
        }
    }
}
