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

    // 7b. prepareRename and rename inside indented Python chunk (line 3, col 2 -> virtual col 0)
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "textDocument/prepareRename",
            "params": {
                "textDocument": { "uri": qmd_uri },
                "position": { "line": 3, "character": 2 }
            }
        }),
    )
    .await
    .unwrap();
    let prep = read_until_id(&mut stdout, 8, &mut notifs).await;
    assert_eq!(prep["result"]["range"]["start"]["character"], 2);
    assert_eq!(prep["result"]["range"]["end"]["character"], 3);

    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "textDocument/rename",
            "params": {
                "textDocument": { "uri": qmd_uri },
                "position": { "line": 3, "character": 2 },
                "newName": "renamed_x"
            }
        }),
    )
    .await
    .unwrap();
    let rename = read_until_id(&mut stdout, 9, &mut notifs).await;
    let edits = rename["result"]["changes"][qmd_uri].as_array().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["newText"], "renamed_x");
    assert_eq!(edits[0]["range"]["start"]["character"], 2);
    assert_eq!(edits[0]["range"]["end"]["character"], 3);

    // 7c. Rename in prose returns null
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "textDocument/rename",
            "params": {
                "textDocument": { "uri": qmd_uri },
                "position": { "line": 0, "character": 2 },
                "newName": "nope"
            }
        }),
    )
    .await
    .unwrap();
    let prose_rename = read_until_id(&mut stdout, 10, &mut notifs).await;
    assert!(prose_rename["result"].is_null());

    // 8. Verify merged diagnostics from both python and r arrived on qmd_uri
    let has_both = |notifs: &[Value]| {
        notifs.iter().rev().any(|n| {
            if n.get("method").and_then(Value::as_str) != Some("textDocument/publishDiagnostics") {
                return false;
            }
            if n["params"]["uri"] != qmd_uri {
                return false;
            }
            let Some(diags) = n["params"]["diagnostics"].as_array() else {
                return false;
            };
            let has_py = diags.iter().any(|d| {
                d["message"] == "py-mock: error found" && d["range"]["start"]["character"] == 6
            });
            let has_r = diags.iter().any(|d| {
                d["message"] == "r-mock: error found" && d["range"]["start"]["line"] == 7
            });
            has_py && has_r
        })
    };

    let saw_both = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !has_both(&notifs) {
            match read_message(&mut stdout).await {
                Ok(Some(msg)) => notifs.push(msg),
                _ => break,
            }
        }
        has_both(&notifs)
    })
    .await
    .unwrap_or(false);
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

#[tokio::test]
async fn handles_quarto_includes_references_completion_definition_links_and_semantic_tokens() {
    let proxy_bin = env!("CARGO_BIN_EXE_quarto-lsp-proxy");

    let base = std::env::temp_dir().join(format!("quarto_e2e_refs_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let child_path = base.join("child.qmd");
    let main_path = base.join("main.qmd");

    std::fs::write(
        &child_path,
        "```{python}\n#| label: fig-from-child\n#| fig-cap: \"Child plot\"\nprint(1)\n```\n",
    )
    .unwrap();

    let main_text = "\
{{< include child.qmd>}}

![Local image](a.png){#fig-local}

See @fig-from-child and @fig-
";
    std::fs::write(&main_path, main_text).unwrap();

    let main_uri = url::Url::from_file_path(&main_path).unwrap().to_string();
    let child_uri = url::Url::from_file_path(&child_path).unwrap().to_string();
    let root_uri = url::Url::from_file_path(&base).unwrap().to_string();

    let mut proc = Command::new(proxy_bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn quarto-lsp-proxy");

    let mut stdin = proc.stdin.take().unwrap();
    let mut stdout = BufReader::new(proc.stdout.take().unwrap());
    let mut notifs = Vec::new();

    // 1. Initialize
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "rootUri": root_uri }
        }),
    )
    .await
    .unwrap();
    let init_resp = read_until_id(&mut stdout, 1, &mut notifs).await;
    assert_eq!(
        init_resp["result"]["capabilities"]["semanticTokensProvider"]["full"],
        true
    );
    assert_eq!(
        init_resp["result"]["capabilities"]["documentLinkProvider"]["resolveProvider"],
        false
    );

    write_message(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
    )
    .await
    .unwrap();

    // 2. Open main.qmd
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": main_uri,
                    "languageId": "quarto",
                    "version": 1,
                    "text": main_text
                }
            }
        }),
    )
    .await
    .unwrap();

    // 3. Autocomplete at `@fig-` (line 4, col 29) -> returns both @fig-local and @fig-from-child
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "textDocument/completion",
            "params": {
                "textDocument": { "uri": main_uri },
                "position": { "line": 4, "character": 29 }
            }
        }),
    )
    .await
    .unwrap();
    let comp = read_until_id(&mut stdout, 2, &mut notifs).await;
    let labels: Vec<&str> = comp["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["label"].as_str())
        .collect();
    assert!(labels.contains(&"@fig-local"), "got {labels:?}");
    assert!(labels.contains(&"@fig-from-child"), "got {labels:?}");

    // 4. Go-to-definition on `@fig-from-child` (line 4, col 8) -> jumps to child.qmd line 1
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "textDocument/definition",
            "params": {
                "textDocument": { "uri": main_uri },
                "position": { "line": 4, "character": 8 }
            }
        }),
    )
    .await
    .unwrap();
    let ref_def = read_until_id(&mut stdout, 3, &mut notifs).await;
    assert_eq!(ref_def["result"]["uri"], child_uri);
    assert_eq!(ref_def["result"]["range"]["start"]["line"], 1);

    // 5. Go-to-file on `{{< include child.qmd>}}` (line 0, col 14) -> jumps to child.qmd line 0
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "textDocument/definition",
            "params": {
                "textDocument": { "uri": main_uri },
                "position": { "line": 0, "character": 14 }
            }
        }),
    )
    .await
    .unwrap();
    let inc_def = read_until_id(&mut stdout, 4, &mut notifs).await;
    assert_eq!(inc_def["result"]["uri"], child_uri);
    assert_eq!(inc_def["result"]["range"]["start"]["line"], 0);

    // 6. Document links
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "textDocument/documentLink",
            "params": { "textDocument": { "uri": main_uri } }
        }),
    )
    .await
    .unwrap();
    let links = read_until_id(&mut stdout, 5, &mut notifs).await;
    assert_eq!(links["result"][0]["target"], child_uri);

    // 7. Semantic tokens
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "textDocument/semanticTokens/full",
            "params": { "textDocument": { "uri": main_uri } }
        }),
    )
    .await
    .unwrap();
    let sem = read_until_id(&mut stdout, 6, &mut notifs).await;
    let data = sem["result"]["data"].as_array().unwrap();
    // 4 tokens for include + 2 tokens for @fig-from-child and @fig- = 6 * 5 = 30
    assert_eq!(data.len(), 30);

    // 7b. Rename `@fig-from-child` -> updates both `@fig-from-child` in main.qmd and `#| label: fig-from-child` in child.qmd
    write_message(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "textDocument/rename",
            "params": {
                "textDocument": { "uri": main_uri },
                "position": { "line": 4, "character": 8 },
                "newName": "@fig-renamed"
            }
        }),
    )
    .await
    .unwrap();
    let lbl_rename = read_until_id(&mut stdout, 8, &mut notifs).await;
    let main_edits = lbl_rename["result"]["changes"][&main_uri].as_array().unwrap();
    let child_edits = lbl_rename["result"]["changes"][&child_uri].as_array().unwrap();
    assert_eq!(main_edits.len(), 1);
    assert_eq!(main_edits[0]["newText"], "@fig-renamed");
    assert_eq!(child_edits.len(), 1);
    assert_eq!(child_edits[0]["newText"], "fig-renamed");
    assert_eq!(child_edits[0]["range"]["start"]["line"], 1);

    // 8. Clean shutdown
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

    let status = proc.wait().await.unwrap();
    assert!(status.success());
    let _ = std::fs::remove_dir_all(&base);
}
