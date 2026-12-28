use zed::LanguageServerId;
use zed_extension_api::{self as zed, settings::LspSettings, Result};

const QUARTO_LSP_PROXY_ID: &str = "quarto-lsp-proxy";
const QUARTO_LSP_PROXY_BIN: &str = "quarto-lsp-proxy";

struct QuartoExtension;

impl QuartoExtension {
    fn resolve_proxy_command(
        &self,
        language_server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        let (platform, _arch) = zed::current_platform();
        if platform != zed::Os::Linux {
            return Err(format!(
                "{QUARTO_LSP_PROXY_BIN} officially supports Linux only (detected {platform:?})."
            ));
        }

        let lsp_settings = LspSettings::for_worktree(language_server_id.as_ref(), worktree).ok();
        let binary = lsp_settings.as_ref().and_then(|s| s.binary.as_ref());

        let args = binary
            .and_then(|b| b.arguments.clone())
            .unwrap_or_default();

        let env = binary
            .and_then(|b| b.env.clone())
            .map(|map| map.into_iter().collect())
            .unwrap_or_default();

        if let Some(path) = binary.and_then(|b| b.path.clone()) {
            return Ok(zed::Command {
                command: path,
                args,
                env,
            });
        }

        if let Some(path) = worktree.which(QUARTO_LSP_PROXY_BIN) {
            return Ok(zed::Command {
                command: path,
                args,
                env,
            });
        }

        Err(format!(
            "Could not find `{QUARTO_LSP_PROXY_BIN}` on PATH. Install it via the Nix package (`nix build .#quarto-lsp-proxy`), `cargo install --path quarto-lsp-proxy`, or set `lsp.{QUARTO_LSP_PROXY_ID}.binary.path` in Zed settings."
        ))
    }
}

impl zed::Extension for QuartoExtension {
    fn new() -> Self {
        Self
    }

    fn language_server_command(
        &mut self,
        language_server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        match language_server_id.as_ref() {
            QUARTO_LSP_PROXY_ID => self.resolve_proxy_command(language_server_id, worktree),
            other => Err(format!("Unknown language server: {other}")),
        }
    }

    fn language_server_initialization_options(
        &mut self,
        server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<Option<zed::serde_json::Value>> {
        let lsp_settings = LspSettings::for_worktree(server_id.as_ref(), worktree).ok();
        let init_options = lsp_settings
            .as_ref()
            .and_then(|s| s.initialization_options.clone())
            .or_else(|| lsp_settings.and_then(|s| s.settings));
        Ok(init_options)
    }

    fn language_server_workspace_configuration(
        &mut self,
        server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<Option<zed::serde_json::Value>> {
        let settings = LspSettings::for_worktree(server_id.as_ref(), worktree)
            .ok()
            .and_then(|s| s.settings);
        Ok(settings)
    }
}

zed::register_extension!(QuartoExtension);
