use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, Mutex};

use crate::config::LanguageServerSpec;
use crate::rpc::{read_message, write_message};

/// Notification emitted by a child LSP when it publishes diagnostics for a virtual document.
#[derive(Debug, Clone)]
pub struct ChildDiagnostics {
    pub lang: String,
    pub virtual_uri: String,
    pub diagnostics: Vec<Value>,
}

pub struct ChildLsp {
    lang: String,
    language_id: String,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>>,
    next_id: AtomicI64,
    opened_versions: HashMap<String, i32>,
    child: Child,
}

impl ChildLsp {
    /// Spawn a child LSP process and complete the LSP `initialize` / `initialized` handshake.
    pub async fn spawn(
        lang: String,
        language_id: String,
        spec: &LanguageServerSpec,
        root_uri: Option<Value>,
        workspace_folders: Option<Value>,
        diag_tx: mpsc::UnboundedSender<ChildDiagnostics>,
    ) -> std::io::Result<Self> {
        let mut cmd = Command::new(&spec.command);
        cmd.args(&spec.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);

        let mut child = cmd.spawn()?;
        let stdin = Arc::new(Mutex::new(
            child
                .stdin
                .take()
                .ok_or_else(|| std::io::Error::other("child stdin missing"))?,
        ));
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("child stdout missing"))?;

        let pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        // Spawn reader loop for child stdout
        let reader_pending = Arc::clone(&pending);
        let reader_stdin = Arc::clone(&stdin);
        let reader_lang = lang.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(msg)) = read_message(&mut reader).await {
                let has_id = msg.get("id").is_some();
                let has_method = msg.get("method").is_some();

                if has_id && !has_method {
                    // Response to one of our requests
                    if let Some(id) = msg.get("id").and_then(Value::as_i64) {
                        if let Some(tx) = reader_pending.lock().await.remove(&id) {
                            let _ = tx.send(msg);
                        }
                    }
                } else if has_id && has_method {
                    // Server-to-client request (e.g. workspace/configuration, client/registerCapability)
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                    let result = match method {
                        "workspace/configuration" => {
                            let count = msg
                                .pointer("/params/items")
                                .and_then(Value::as_array)
                                .map(|a| a.len())
                                .unwrap_or(0);
                            Value::Array(vec![Value::Object(Default::default()); count])
                        }
                        _ => Value::Null,
                    };
                    let reply = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": result
                    });
                    let mut w = reader_stdin.lock().await;
                    let _ = write_message(&mut *w, &reply).await;
                } else if has_method {
                    // Notification from child server
                    if msg.get("method").and_then(Value::as_str)
                        == Some("textDocument/publishDiagnostics")
                    {
                        if let Some(params) = msg.get("params") {
                            if let (Some(uri), Some(diags)) = (
                                params.get("uri").and_then(Value::as_str),
                                params.get("diagnostics").and_then(Value::as_array),
                            ) {
                                let _ = diag_tx.send(ChildDiagnostics {
                                    lang: reader_lang.clone(),
                                    virtual_uri: uri.to_string(),
                                    diagnostics: diags.clone(),
                                });
                            }
                        }
                    }
                }
            }
        });

        let instance = Self {
            lang,
            language_id,
            stdin,
            pending,
            next_id: AtomicI64::new(1),
            opened_versions: HashMap::new(),
            child,
        };

        let init_params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri.unwrap_or(Value::Null),
            "workspaceFolders": workspace_folders.unwrap_or(Value::Null),
            "capabilities": {
                "textDocument": {
                    "synchronization": {
                        "dynamicRegistration": false,
                        "didSave": false
                    },
                    "hover": {
                        "contentFormat": ["markdown", "plaintext"]
                    },
                    "completion": {
                        "completionItem": {
                            "snippetSupport": true,
                            "documentationFormat": ["markdown", "plaintext"]
                        }
                    },
                    "definition": {
                        "linkSupport": true
                    },
                    "signatureHelp": {
                        "signatureInformation": {
                            "documentationFormat": ["markdown", "plaintext"]
                        }
                    },
                    "rename": {
                        "prepareSupport": true
                    },
                    "publishDiagnostics": {}
                }
            }
        });

        let _ = instance.request("initialize", init_params).await?;
        instance.notify("initialized", json!({})).await?;

        Ok(instance)
    }

    pub async fn request(&self, method: &str, params: Value) -> std::io::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });

        {
            let mut w = self.stdin.lock().await;
            write_message(&mut *w, &req).await?;
        }

        let resp = rx
            .await
            .map_err(|_| std::io::Error::other(format!("child LSP `{}` closed", self.lang)))?;

        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn notify(&self, method: &str, params: Value) -> std::io::Result<()> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let mut w = self.stdin.lock().await;
        write_message(&mut *w, &msg).await
    }

    /// Open or update a virtual document in this child LSP.
    pub async fn sync_document(&mut self, virtual_uri: &str, text: &str) -> std::io::Result<()> {
        if let Some(version) = self.opened_versions.get_mut(virtual_uri) {
            *version += 1;
            let ver = *version;
            self.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": {
                        "uri": virtual_uri,
                        "version": ver
                    },
                    "contentChanges": [{ "text": text }]
                }),
            )
            .await
        } else {
            self.opened_versions.insert(virtual_uri.to_string(), 1);
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": virtual_uri,
                        "languageId": self.language_id,
                        "version": 1,
                        "text": text
                    }
                }),
            )
            .await
        }
    }

    /// Close a virtual document if it was opened in this child LSP.
    pub async fn close_document(&mut self, virtual_uri: &str) -> std::io::Result<()> {
        if self.opened_versions.remove(virtual_uri).is_some() {
            self.notify(
                "textDocument/didClose",
                json!({
                    "textDocument": { "uri": virtual_uri }
                }),
            )
            .await?;
        }
        Ok(())
    }

    /// Gracefully shut down the child LSP.
    pub async fn shutdown(mut self) {
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.request("shutdown", Value::Null),
        )
        .await;
        let _ = self.notify("exit", Value::Null).await;
        let _ = self.child.kill().await;
    }
}
