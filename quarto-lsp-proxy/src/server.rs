use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use tokio::io::{AsyncBufRead, AsyncWrite};
use tokio::sync::mpsc;

use crate::child::{ChildDiagnostics, ChildLsp};
use crate::config::{find_on_path, ProxyConfig};
use crate::parser::{
    make_virtual_uri, remap_diagnostics_to_qmd, remap_response_to_qmd, ParsedDocument,
};
use crate::rpc::{read_message, write_message};

struct OpenDoc {
    parsed: ParsedDocument,
    /// Map from language -> virtual URI currently active for this `.qmd` document.
    virtual_uris: HashMap<String, String>,
    /// Per-language diagnostics (already remapped to `.qmd` coordinates).
    diagnostics_by_lang: HashMap<String, Vec<Value>>,
}

pub struct MultiplexerServer {
    config: ProxyConfig,
    explicit_config_path: Option<std::path::PathBuf>,
    root_uri: Option<Value>,
    workspace_folders: Option<Value>,
    docs: HashMap<String, OpenDoc>,
    /// Reverse lookup: virtual_uri -> (qmd_uri, lang)
    virtual_to_qmd: HashMap<String, (String, String)>,
    children: HashMap<String, ChildLsp>,
    /// Languages whose binary failed to spawn / wasn't found (avoid spamming errors on every keystroke).
    failed_langs: HashSet<String>,
    diag_tx: mpsc::UnboundedSender<ChildDiagnostics>,
    diag_rx: mpsc::UnboundedReceiver<ChildDiagnostics>,
    shutdown_requested: bool,
}

impl Default for MultiplexerServer {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiplexerServer {
    pub fn new() -> Self {
        Self::with_config_path(None)
    }

    pub fn with_config_path(explicit_config_path: Option<std::path::PathBuf>) -> Self {
        let (diag_tx, diag_rx) = mpsc::unbounded_channel();
        let mut config = ProxyConfig::with_defaults();
        config.load_user_config();
        Self {
            config,
            explicit_config_path,
            root_uri: None,
            workspace_folders: None,
            docs: HashMap::new(),
            virtual_to_qmd: HashMap::new(),
            children: HashMap::new(),
            failed_langs: HashSet::new(),
            diag_tx,
            diag_rx,
            shutdown_requested: false,
        }
    }

    pub async fn run<R, W>(mut self, mut reader: R, mut writer: W) -> std::io::Result<()>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        loop {
            tokio::select! {
                biased;

                Some(child_diag) = self.diag_rx.recv() => {
                    self.handle_child_diagnostics(child_diag, &mut writer).await?;
                }

                msg_res = read_message(&mut reader) => {
                    match msg_res? {
                        None => break,
                        Some(msg) => {
                            let should_exit = self.handle_client_message(msg, &mut writer).await?;
                            if should_exit {
                                break;
                            }
                        }
                    }
                }
            }
        }

        // Cleanly shut down all child LSPs
        for (_, child) in self.children.drain() {
            child.shutdown().await;
        }

        Ok(())
    }

    async fn handle_client_message<W: AsyncWrite + Unpin>(
        &mut self,
        msg: Value,
        writer: &mut W,
    ) -> std::io::Result<bool> {
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        match method {
            "initialize" => {
                self.root_uri = params.get("rootUri").cloned();
                self.workspace_folders = params.get("workspaceFolders").cloned();
                if let Some(root_uri) = self.root_uri.as_ref() {
                    self.config.load_project_config_from_uri(root_uri);
                }
                if let Some(path) = self.explicit_config_path.clone() {
                    self.config.apply_toml_file(&path);
                }
                if let Some(init_opts) = params.get("initializationOptions") {
                    self.config.apply_json(init_opts);
                }

                let response = json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "serverInfo": {
                            "name": "quarto-lsp-proxy",
                            "version": env!("CARGO_PKG_VERSION")
                        },
                        "capabilities": {
                            "textDocumentSync": 1,
                            "hoverProvider": true,
                            "completionProvider": {
                                "triggerCharacters": [".", "(", ":", "@", "$"]
                            },
                            "definitionProvider": true,
                            "signatureHelpProvider": {
                                "triggerCharacters": ["(", ","]
                            }
                        }
                    }
                });
                write_message(writer, &response).await?;
            }
            "initialized" => {}
            "workspace/didChangeConfiguration" => {
                if let Some(settings) = params.get("settings") {
                    self.config.apply_json(settings);
                    self.failed_langs.clear();
                }
            }
            "textDocument/didOpen" => {
                if let (Some(uri), Some(text)) = (
                    params.pointer("/textDocument/uri").and_then(Value::as_str),
                    params.pointer("/textDocument/text").and_then(Value::as_str),
                ) {
                    self.update_document(uri, text, writer).await?;
                }
            }
            "textDocument/didChange" => {
                if let (Some(uri), Some(text)) = (
                    params.pointer("/textDocument/uri").and_then(Value::as_str),
                    params
                        .pointer("/contentChanges/0/text")
                        .and_then(Value::as_str),
                ) {
                    self.update_document(uri, text, writer).await?;
                }
            }
            "textDocument/didClose" => {
                if let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str) {
                    self.close_document(uri, writer).await?;
                }
            }
            "textDocument/hover"
            | "textDocument/completion"
            | "textDocument/definition"
            | "textDocument/signatureHelp" => {
                let result = self.forward_position_request(method, &params).await;
                if let Some(req_id) = id {
                    let response = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": result
                    });
                    write_message(writer, &response).await?;
                }
            }
            "shutdown" => {
                self.shutdown_requested = true;
                if let Some(req_id) = id {
                    let response = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": Value::Null
                    });
                    write_message(writer, &response).await?;
                }
            }
            "exit" => {
                return Ok(true);
            }
            _ => {
                // Unknown request with an ID: return null so client never hangs.
                if let Some(req_id) = id {
                    let response = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": Value::Null
                    });
                    write_message(writer, &response).await?;
                }
            }
        }

        Ok(false)
    }

    async fn ensure_child(&mut self, lang: &str) -> Option<&mut ChildLsp> {
        if self.children.contains_key(lang) {
            return self.children.get_mut(lang);
        }
        if self.failed_langs.contains(lang) {
            return None;
        }

        let spec = match self.config.get(lang) {
            Some(s) => s.clone(),
            None => return None,
        };

        if find_on_path(&spec.command).is_none() {
            eprintln!(
                "quarto-lsp-proxy: child LSP `{}` for language `{lang}` not found on PATH; skipping",
                spec.command
            );
            self.failed_langs.insert(lang.to_string());
            return None;
        }

        let lang_id = self.config.language_id_for(lang);
        match ChildLsp::spawn(
            lang.to_string(),
            lang_id,
            &spec,
            self.root_uri.clone(),
            self.workspace_folders.clone(),
            self.diag_tx.clone(),
        )
        .await
        {
            Ok(child) => {
                self.children.insert(lang.to_string(), child);
                self.children.get_mut(lang)
            }
            Err(err) => {
                eprintln!(
                    "quarto-lsp-proxy: failed to spawn child LSP `{}` for `{lang}`: {err}",
                    spec.command
                );
                self.failed_langs.insert(lang.to_string());
                None
            }
        }
    }

    async fn update_document<W: AsyncWrite + Unpin>(
        &mut self,
        qmd_uri: &str,
        text: &str,
        writer: &mut W,
    ) -> std::io::Result<()> {
        let parsed = ParsedDocument::parse(text);
        let new_langs: HashSet<String> = parsed.virtual_texts.keys().cloned().collect();

        // Close virtual docs for languages that were removed from this `.qmd`
        let mut removed_langs = Vec::new();
        if let Some(existing) = self.docs.get_mut(qmd_uri) {
            for (lang, virt_uri) in &existing.virtual_uris {
                if !new_langs.contains(lang) {
                    removed_langs.push((lang.clone(), virt_uri.clone()));
                }
            }
            for (lang, virt_uri) in &removed_langs {
                existing.virtual_uris.remove(lang);
                existing.diagnostics_by_lang.remove(lang);
                self.virtual_to_qmd.remove(virt_uri);
            }
        }

        for (lang, virt_uri) in &removed_langs {
            if let Some(child) = self.children.get_mut(lang) {
                let _ = child.close_document(virt_uri).await;
            }
        }

        // Build virtual URIs for current languages
        let mut virtual_uris = HashMap::new();
        for lang in &new_langs {
            let ext = self.config.extension_for(lang);
            let virt_uri = make_virtual_uri(qmd_uri, &ext);
            self.virtual_to_qmd
                .insert(virt_uri.clone(), (qmd_uri.to_string(), lang.clone()));
            virtual_uris.insert(lang.clone(), virt_uri);
        }

        let prev_diags = self
            .docs
            .remove(qmd_uri)
            .map(|d| d.diagnostics_by_lang)
            .unwrap_or_default();

        let to_sync: Vec<(String, String, String)> = parsed
            .virtual_texts
            .iter()
            .filter_map(|(lang, vtext)| {
                let vuri = virtual_uris.get(lang)?;
                Some((lang.clone(), vuri.clone(), vtext.clone()))
            })
            .collect();

        self.docs.insert(
            qmd_uri.to_string(),
            OpenDoc {
                parsed,
                virtual_uris,
                diagnostics_by_lang: prev_diags,
            },
        );

        for (lang, virt_uri, vtext) in to_sync {
            if let Some(child) = self.ensure_child(&lang).await {
                let _ = child.sync_document(&virt_uri, &vtext).await;
            }
        }

        if !removed_langs.is_empty() {
            self.publish_merged_diagnostics(qmd_uri, writer).await?;
        }

        Ok(())
    }

    async fn close_document<W: AsyncWrite + Unpin>(
        &mut self,
        qmd_uri: &str,
        writer: &mut W,
    ) -> std::io::Result<()> {
        if let Some(doc) = self.docs.remove(qmd_uri) {
            for (lang, virt_uri) in doc.virtual_uris {
                self.virtual_to_qmd.remove(&virt_uri);
                if let Some(child) = self.children.get_mut(&lang) {
                    let _ = child.close_document(&virt_uri).await;
                }
            }
            // Clear diagnostics in Zed
            let notif = json!({
                "jsonrpc": "2.0",
                "method": "textDocument/publishDiagnostics",
                "params": {
                    "uri": qmd_uri,
                    "diagnostics": []
                }
            });
            write_message(writer, &notif).await?;
        }
        Ok(())
    }

    async fn forward_position_request(&mut self, method: &str, params: &Value) -> Value {
        let Some(qmd_uri) = params.pointer("/textDocument/uri").and_then(Value::as_str) else {
            return Value::Null;
        };
        let Some(line) = params.pointer("/position/line").and_then(Value::as_u64) else {
            return Value::Null;
        };
        let Some(character) = params
            .pointer("/position/character")
            .and_then(Value::as_u64)
        else {
            return Value::Null;
        };

        let (lang, virtual_uri, indent) = {
            let Some(doc) = self.docs.get(qmd_uri) else {
                return Value::Null;
            };
            let Some(chunk) = doc.parsed.chunk_at_line(line as u32) else {
                return Value::Null;
            };
            let Some(vuri) = doc.virtual_uris.get(&chunk.lang) else {
                return Value::Null;
            };
            let indent = doc
                .parsed
                .indent_for(&chunk.lang, line as u32)
                .unwrap_or(0) as u64;
            (chunk.lang.clone(), vuri.clone(), indent)
        };

        let Some(child) = self.ensure_child(&lang).await else {
            return Value::Null;
        };

        let mut forwarded_params = params.clone();
        if let Some(td) = forwarded_params
            .get_mut("textDocument")
            .and_then(Value::as_object_mut)
        {
            td.insert("uri".to_string(), Value::String(virtual_uri.clone()));
        }
        if let Some(pos) = forwarded_params
            .get_mut("position")
            .and_then(Value::as_object_mut)
        {
            pos.insert(
                "character".to_string(),
                Value::from(character.saturating_sub(indent)),
            );
        }

        let Ok(mut result) = child.request(method, forwarded_params).await else {
            return Value::Null;
        };

        if let Some(doc) = self.docs.get(qmd_uri) {
            remap_response_to_qmd(&mut result, &virtual_uri, qmd_uri, &doc.parsed, &lang);
        }

        result
    }

    async fn handle_child_diagnostics<W: AsyncWrite + Unpin>(
        &mut self,
        child_diag: ChildDiagnostics,
        writer: &mut W,
    ) -> std::io::Result<()> {
        let Some((qmd_uri, lang)) = self.virtual_to_qmd.get(&child_diag.virtual_uri).cloned()
        else {
            return Ok(());
        };

        if let Some(doc) = self.docs.get_mut(&qmd_uri) {
            let remapped = remap_diagnostics_to_qmd(
                child_diag.diagnostics,
                &child_diag.virtual_uri,
                &qmd_uri,
                &doc.parsed,
                &lang,
            );
            doc.diagnostics_by_lang.insert(lang, remapped);
        }

        self.publish_merged_diagnostics(&qmd_uri, writer).await
    }

    async fn publish_merged_diagnostics<W: AsyncWrite + Unpin>(
        &self,
        qmd_uri: &str,
        writer: &mut W,
    ) -> std::io::Result<()> {
        let merged: Vec<Value> = self
            .docs
            .get(qmd_uri)
            .map(|doc| {
                doc.diagnostics_by_lang
                    .values()
                    .flat_map(|v| v.iter().cloned())
                    .collect()
            })
            .unwrap_or_default();

        let notif = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": qmd_uri,
                "diagnostics": merged
            }
        });
        write_message(writer, &notif).await
    }
}
