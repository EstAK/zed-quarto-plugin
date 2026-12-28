use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use url::Url;

use crate::parser::{default_extension_for_lang, normalize_language};

const PROJECT_CONFIG_CANDIDATES: &[&str] = &[
    ".quarto-lsp-proxy.toml",
    "quarto-lsp-proxy.toml",
    ".config/quarto-lsp-proxy.toml",
];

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

/// Shape of a `quarto-lsp-proxy.toml` configuration file.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct TomlConfigFile {
    #[serde(default)]
    pub languages: HashMap<String, LanguageServerSpec>,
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

    /// Merge overrides from a parsed TOML configuration string.
    pub fn apply_toml_str(&mut self, content: &str) -> Result<(), toml::de::Error> {
        let parsed: TomlConfigFile = toml::from_str(content)?;
        for (raw_lang, spec) in parsed.languages {
            self.languages.insert(normalize_language(&raw_lang), spec);
        }
        Ok(())
    }

    /// Load and merge overrides from a TOML file path, logging errors to stderr without panicking.
    pub fn apply_toml_file(&mut self, path: &Path) -> bool {
        let Ok(content) = fs::read_to_string(path) else {
            return false;
        };
        match self.apply_toml_str(&content) {
            Ok(()) => {
                eprintln!("quarto-lsp-proxy: loaded config from {}", path.display());
                true
            }
            Err(err) => {
                eprintln!(
                    "quarto-lsp-proxy: failed to parse config {}: {err}",
                    path.display()
                );
                false
            }
        }
    }

    /// Load user-global config (`$XDG_CONFIG_HOME/quarto-lsp-proxy/config.toml` or `~/.config/quarto-lsp-proxy/config.toml`).
    pub fn load_user_config(&mut self) {
        if let Some(path) = user_config_path() {
            if path.is_file() {
                self.apply_toml_file(&path);
            }
        }
    }

    /// Search `root_dir` (and its parents) for a project config file and merge the first match.
    pub fn load_project_config(&mut self, root_dir: &Path) {
        if let Some(path) = find_project_config(root_dir) {
            self.apply_toml_file(&path);
        }
    }

    /// Load config from an LSP `rootUri` (`file://...`).
    pub fn load_project_config_from_uri(&mut self, root_uri: &Value) {
        if let Some(uri_str) = root_uri.as_str() {
            if let Ok(url) = Url::parse(uri_str) {
                if let Ok(path) = url.to_file_path() {
                    self.load_project_config(&path);
                }
            }
        }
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

/// Return the user-global TOML config path if `XDG_CONFIG_HOME` or `HOME` is set.
pub fn user_config_path() -> Option<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("quarto-lsp-proxy/config.toml"));
    }
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".config/quarto-lsp-proxy/config.toml"))
}

/// Find the nearest project TOML config walking upward from `start_dir`.
pub fn find_project_config(start_dir: &Path) -> Option<PathBuf> {
    for dir in start_dir.ancestors() {
        for rel in PROJECT_CONFIG_CANDIDATES {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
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

    #[test]
    fn parses_toml_config_and_normalizes_language_names() {
        let mut cfg = ProxyConfig::with_defaults();
        cfg.apply_toml_str(
            r#"
[languages.py]
command = "ty"
args = ["server"]

[languages.julia]
command = "julia"
args = ["--startup-file=no", "-e", "using LanguageServer; runserver()"]
extension = "jl"
"#,
        )
        .unwrap();

        let py = cfg.get("python").unwrap();
        assert_eq!(py.command, "ty");
        assert_eq!(py.args, vec!["server"]);

        let jl = cfg.get("julia").unwrap();
        assert_eq!(jl.command, "julia");
        assert_eq!(jl.extension.as_deref(), Some("jl"));

        // Unspecified defaults remain intact
        assert_eq!(cfg.get("r").unwrap().command, "R");
    }

    #[test]
    fn json_overrides_take_precedence_over_toml() {
        let mut cfg = ProxyConfig::with_defaults();
        cfg.apply_toml_str(
            r#"
[languages.python]
command = "ty"
args = ["server"]
"#,
        )
        .unwrap();
        cfg.apply_json(&json!({
            "languages": {
                "python": { "command": "pyright-langserver", "args": ["--stdio"] }
            }
        }));
        assert_eq!(cfg.get("python").unwrap().command, "pyright-langserver");
    }

    #[test]
    fn finds_project_config_in_parent_directory() {
        let base = env::temp_dir().join(format!("quarto_lsp_proxy_cfg_test_{}", std::process::id()));
        let nested = base.join("a/b/c");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&nested).unwrap();

        let cfg_path = base.join(".quarto-lsp-proxy.toml");
        fs::write(&cfg_path, "[languages.python]\ncommand = \"ty\"\nargs = [\"server\"]\n").unwrap();

        let found = find_project_config(&nested);
        assert_eq!(found.as_deref(), Some(cfg_path.as_path()));

        let mut cfg = ProxyConfig::with_defaults();
        cfg.load_project_config(&nested);
        assert_eq!(cfg.get("python").unwrap().command, "ty");

        let _ = fs::remove_dir_all(&base);
    }
}
