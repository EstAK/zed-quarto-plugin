use quarto_lsp_proxy::rpc::{read_message, write_message};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::BufReader;
use tokio::process::Command;

fn find_in_dir(dir: &std::path::Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_in_dir(&path) {
                return Some(found);
            }
        } else if path.is_file() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with("mock_lsp-") && !name_str.ends_with(".d") {
                return Some(path);
            }
        }
    }
    None
}

fn find_mock_lsp_binary() -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    // Search sibling dir first (older Cargo `deps/` layout), then walk up to profile dir
    // (`target/debug` or `target/<triple>/release`) to handle Cargo's per-unit `build/` layout.
    let mut cur = exe.parent();
    for _ in 0..5 {
        if let Some(dir) = cur {
            if let Some(found) = find_in_dir(dir) {
                return found;
            }
            cur = dir.parent();
        }
    }
    panic!("Could not find compiled mock_lsp test binary near {exe:?}");
}

async fn read_until_id<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    target_id: i64,
    collected_notifs: &mut Vec<Value>,
) -> Value {
    loop {
        let msg = read_message(reader)
            .await
            .expect("read message")
            .expect("unexpected EOF");
        if msg.get("id").and_then(Value::as_i64) == Some(target_id) {
            return msg;
        }
        collected_notifs.push(msg);
    }
}

#[tokio::test]
async fn routes_requests_and_merges_diagnostics_across_languages() {
    let proxy_bin = env!("CARGO_BIN_EXE_quarto-lsp-proxy");
    let mock_bin = find_mock_lsp_binary();
    let mock_str = mock_bin.to_string_lossy().to_string();

    let mut child = Command::new(proxy_bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn quarto-lsp-proxy");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut notifs = Vec::new();

    // 1. Initialize with mock child LSPs for python and r
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "rootUri": "file:///tmp",
                "initializationOptions": {
                    "languages": {
                        "python": { "command": mock_str, "args": ["--serve", "py-mock"] },
                        "r": { "command": mock_str, "args": ["--serve", "r-mock"] }
                    }
                }
            }
        }),
    )
    .await
    .unwrap();

    let init_resp = read_until_id(&mut stdout, 1, &mut notifs).await;
    assert_eq!(init_resp["result"]["capabilities"]["hoverProvider"], true);

    write_message(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
    )
    .await
    .unwrap();

    // 2. Open a .qmd document with indented Python and R chunks
    let qmd_uri = "file:///tmp/demo.qmd";
    let qmd_text = "\
# Title

  ```{python}
  x = ERROR
  ```

```{r label1, echo=false}
y <- ERROR
```
";
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": qmd_uri,
                    "languageId": "quarto",
                    "version": 1,
                    "text": qmd_text
                }
            }
        }),
    )
    .await
    .unwrap();

    // 3. Hover inside indented Python chunk (line 3, col 4 -> virtual col 2)
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "textDocument/hover",
            "params": {
                "textDocument": { "uri": qmd_uri },
                "position": { "line": 3, "character": 4 }
            }
        }),
    )
    .await
    .unwrap();
    let py_hover = read_until_id(&mut stdout, 2, &mut notifs).await;
    assert_eq!(py_hover["result"]["contents"]["value"], "py-mock hover at 3:2");
    assert_eq!(py_hover["result"]["range"]["start"]["character"], 4);

    // 4. Completion inside R chunk (line 7)
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "textDocument/completion",
            "params": {
                "textDocument": { "uri": qmd_uri },
                "position": { "line": 7, "character": 2 }
            }
        }),
    )
    .await
    .unwrap();
    let r_comp = read_until_id(&mut stdout, 3, &mut notifs).await;
    assert_eq!(r_comp["result"]["items"][0]["label"], "r-mock_completion");

    // 5. Definition inside Python chunk remaps virtual URI back to qmd_uri
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "textDocument/definition",
            "params": {
                "textDocument": { "uri": qmd_uri },
                "position": { "line": 3, "character": 2 }
            }
        }),
    )
    .await
    .unwrap();
    let py_def = read_until_id(&mut stdout, 4, &mut notifs).await;
    assert_eq!(py_def["result"]["uri"], qmd_uri);
    assert_eq!(py_def["result"]["range"]["start"]["character"], 2);

    // 6. SignatureHelp inside R chunk
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "textDocument/signatureHelp",
            "params": {
                "textDocument": { "uri": qmd_uri },
                "position": { "line": 7, "character": 2 }
            }
        }),
    )
    .await
    .unwrap();
    let r_sig = read_until_id(&mut stdout, 5, &mut notifs).await;
    assert_eq!(r_sig["result"]["signatures"][0]["label"], "r-mock_fn(x)");

    // 7. Hover on Markdown prose (line 0) returns null
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "textDocument/hover",
            "params": {
                "textDocument": { "uri": qmd_uri },
                "position": { "line": 0, "character": 2 }
            }
        }),
    )
    .await
    .unwrap();
    let prose_hover = read_until_id(&mut stdout, 6, &mut notifs).await;
    assert!(prose_hover["result"].is_null());

    // 8. Verify merged diagnostics from both python and r arrived on qmd_uri
    let mut saw_both = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if let Some(last_diag) = notifs.iter().rev().find(|n| {
            n.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics")
        }) {
            if last_diag["params"]["uri"] == qmd_uri {
                let diags = last_diag["params"]["diagnostics"].as_array().unwrap();
                let has_py = diags
                    .iter()
                    .any(|d| d["message"] == "py-mock: error found" && d["range"]["start"]["character"] == 6);
                let has_r = diags
                    .iter()
                    .any(|d| d["message"] == "r-mock: error found" && d["range"]["start"]["line"] == 7);
                if has_py && has_r {
                    saw_both = true;
                    break;
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        if let Ok(Ok(Some(msg))) =
            tokio::time::timeout(std::time::Duration::from_millis(200), read_message(&mut stdout))
                .await
        {
            notifs.push(msg);
        }
    }
    assert!(saw_both, "Expected merged diagnostics from both python and r, got: {notifs:?}");

    // 9. Clean shutdown
    write_message(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 7, "method": "shutdown", "params": null }),
    )
    .await
    .unwrap();
    let _ = read_until_id(&mut stdout, 7, &mut notifs).await;
    write_message(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "exit", "params": null }),
    )
    .await
    .unwrap();

    let status = child.wait().await.unwrap();
    assert!(status.success());
}
