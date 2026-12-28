use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::env;
use std::path::PathBuf;

use crate::parser::{default_extension_for_lang, normalize_language};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LanguageServerSpec {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub language_id: Option<String>,
    #[serde(default)]
    pub extension: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ProxyConfig {
    pub languages: HashMap<String, LanguageServerSpec>,
}

impl ProxyConfig {
    /// Build default config with Python (`basedpyright-langserver` or `pyright-langserver`)
    /// and R (`R --slave -e languageserver::run()`).
    pub fn with_defaults() -> Self {
        let mut languages = HashMap::new();

        let py_cmd = if find_on_path("basedpyright-langserver").is_some() {
            "basedpyright-langserver"
        } else {
            "pyright-langserver"
        };

        languages.insert(
            "python".to_string(),
            LanguageServerSpec {
                command: py_cmd.to_string(),
                args: vec!["--stdio".to_string()],
                language_id: Some("python".to_string()),
                extension: Some("py".to_string()),
            },
        );

        languages.insert(
            "r".to_string(),
            LanguageServerSpec {
                command: "R".to_string(),
                args: vec![
                    "--slave".to_string(),
                    "-e".to_string(),
                    "languageserver::run()".to_string(),
                ],
                language_id: Some("r".to_string()),
                extension: Some("R".to_string()),
            },
        );

        Self { languages }
    }

    /// Merge overrides from LSP `initializationOptions` or `workspace/didChangeConfiguration`.
    /// Accepts either `{ "languages": { ... } }` or `{ "settings": { "languages": { ... } } }`.
    pub fn apply_json(&mut self, value: &Value) {
        let langs_val = value
            .get("languages")
            .or_else(|| value.pointer("/settings/languages"));

        if let Some(Value::Object(map)) = langs_val {
            for (raw_lang, spec_val) in map {
                if let Ok(spec) = serde_json::from_value::<LanguageServerSpec>(spec_val.clone()) {
                    self.languages.insert(normalize_language(raw_lang), spec);
                }
            }
        }
    }

    pub fn get(&self, lang: &str) -> Option<&LanguageServerSpec> {
        self.languages.get(&normalize_language(lang))
    }

    pub fn language_id_for(&self, lang: &str) -> String {
        self.get(lang)
            .and_then(|s| s.language_id.clone())
            .unwrap_or_else(|| lang.to_string())
    }

    pub fn extension_for(&self, lang: &str) -> String {
        self.get(lang)
            .and_then(|s| s.extension.clone())
            .unwrap_or_else(|| default_extension_for_lang(lang).to_string())
    }
}

/// Simple `PATH` lookup (also accepts absolute/relative paths directly).
pub fn find_on_path(cmd: &str) -> Option<PathBuf> {
    let candidate = PathBuf::from(cmd);
    if candidate.components().count() > 1 {
        return candidate.is_file().then_some(candidate);
    }

    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let full = dir.join(cmd);
        if full.is_file() {
            return Some(full);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merges_custom_language_overrides() {
        let mut cfg = ProxyConfig::with_defaults();
        cfg.apply_json(&json!({
            "languages": {
                "python": { "command": "pylsp", "args": [] },
                "julia": { "command": "julia", "args": ["--startup-file=no"] }
            }
        }));
        assert_eq!(cfg.get("python").unwrap().command, "pylsp");
        assert_eq!(cfg.get("julia").unwrap().command, "julia");
        assert_eq!(cfg.get("r").unwrap().command, "R");
    }
}
