# Quarto for Zed

Quarto support for the [Zed editor](https://zed.dev) (officially supported on **Linux**).

## Features

- Full syntax highlighting for `.qmd` files
  - Headers, lists, block quotes, thematic breaks
  - Bold, italic, strikethrough, inline code
  - Links and images
  - Tables
  - YAML front matter (with YAML syntax highlighting)
- Code block injections for `{r}`, `{python}`, `{julia}`, `{ojs}`, `{mermaid}`, `{dot}`, `{latex}`/`{tex}` (including chunks with labels and options like ```` ```{r my-plot, echo=false} ````) as well as standard Markdown code blocks
- Outline view for document navigation (headings)
- Code snippets for common Quarto patterns (`r`, `py`, `note`, `yaml`)
- Bundled `Quarto: Preview document` task (`quarto preview "$ZED_FILE"`)
- Embedded code-block LSP intelligence via `quarto-lsp-proxy` (completion, hover, go-to-definition, signature help, symbol rename, and diagnostics inside code chunks)
- Quarto prose cross-references (`@fig-*`, `@tbl-*`, `@sec-*`, etc.) & file inclusions (`{{< include foo.qmd >}}`):
  - Autocomplete on `@` across labels in the current file and recursively included files (`#| label:` and `{#...}`)
  - Go-to-definition for `@` references and go-to-file (+ clickable links) for `{{< include ... >}}`
  - C-`#include`-style highlighting for `{{< include ... >}}` and `@` references via LSP semantic tokens
- Designed to run side-by-side with the official [Panache](https://github.com/jolars/panache) Zed extension for Quarto prose formatting, linting, and citation features

## Installation

### Manual Installation (Development)

1. Build or install `quarto-lsp-proxy`:
   - **Nix:** `nix build .#quarto-lsp-proxy` (or consume `quarto-lsp-proxy/package.nix` via `pkgs.callPackage`)
   - **Cargo:** `cargo install --path quarto-lsp-proxy`
2. Open Zed, open the Command Palette, run `zed: install dev extension`, and select this directory.
3. *(Recommended)* Install the official **Panache** extension in Zed (`zed: extensions` → search "Panache") for Quarto prose LSP, formatting, and linting.
   - **NixOS note:** Both `quarto-lsp-proxy` and the official Panache extension check `PATH` first and will not download prebuilt binaries when `quarto-lsp-proxy` and `panache` are provided in your environment.

## Code-Block LSP Multiplexer (`quarto-lsp-proxy`)

`quarto-lsp-proxy` parses `.qmd` chunks into line-aligned per-language virtual documents and proxies LSP requests to real language servers.

Built-in defaults:
- `python` → `basedpyright-langserver --stdio` (falls back to `pyright-langserver --stdio`)
- `r` → `R --slave -e languageserver::run()`

You can configure language servers in a TOML file (see `quarto-lsp-proxy/quarto-lsp-proxy.example.toml`):

```toml
[languages.python]
command = "ty"
args = ["server"]

[languages.r]
command = "R"
args = ["--slave", "-e", "languageserver::run()"]
```

`quarto-lsp-proxy` loads configuration in order (later overrides earlier):
1. Built-in defaults
2. User config (`$XDG_CONFIG_HOME/quarto-lsp-proxy/config.toml` or `~/.config/quarto-lsp-proxy/config.toml`)
3. Project config (`.quarto-lsp-proxy.toml`, `quarto-lsp-proxy.toml`, or `.config/quarto-lsp-proxy.toml` in the workspace root or a parent directory)
4. Explicit `--config <path>` CLI argument
5. Zed LSP settings (`lsp.quarto-lsp-proxy.settings.languages` in `settings.json`)

You can also override or add language servers in Zed's `settings.json`:

```json
{
  "lsp": {
    "quarto-lsp-proxy": {
      "settings": {
        "languages": {
          "python": { "command": "pyright-langserver", "args": ["--stdio"] },
          "julia": {
            "command": "julia",
            "args": ["--startup-file=no", "-e", "using LanguageServer; runserver()"]
          }
        }
      }
    }
  }
}
```

If `quarto-lsp-proxy` is not on `PATH`, you can point to it explicitly via `lsp.quarto-lsp-proxy.binary.path`.

### Enabling Semantic Highlighting & LSP Priority

Zed disables LSP semantic tokens by default, and when running side-by-side with the official **Panache** extension, `quarto-lsp-proxy` must be listed first so Zed routes `rename` and `semanticTokens` (for code blocks, `{{< include ... >}}`, and cross-file `@ref` labels) to it:

```json
{
  "languages": {
    "Quarto": {
      "semantic_tokens": "combined",
      "language_servers": [
        "quarto-lsp-proxy",
        "panache-language-server"
      ]
    }
  }
}
```

## Snippets

- `r` - R code chunk
- `py` - Python code chunk
- `note` - Callout note block
- `yaml` - YAML front matter template

## Render and Preview

With a `.qmd` file open, run `task: spawn` from the Command Palette and select **Quarto: Preview document** (runs `quarto preview "$ZED_FILE"`).

## Project Structure

```
zed-quarto-plugin/
├── Cargo.toml                  # Zed Wasm extension crate (wasm32-wasip2)
├── src/lib.rs                  # Extension entry point (launches quarto-lsp-proxy)
├── extension.toml              # Extension metadata, snippets, grammars, LSP registration
├── languages/
│   ├── quarto/                 # Main Quarto language
│   │   ├── config.toml         # Language configuration
│   │   ├── highlights.scm      # Syntax highlighting queries
│   │   ├── injections.scm      # Language injection queries
│   │   ├── outline.scm         # Outline/symbol queries
│   │   └── tasks.json          # Bundled Quarto preview task
│   └── markdown-inline/        # Inline markdown (bold, italic, etc.)
│       ├── config.toml
│       └── highlights.scm
├── snippets/
│   └── quarto.json             # Code snippets
└── quarto-lsp-proxy/           # Standalone Rust LSP multiplexer + Nix package.nix
    ├── Cargo.toml
    ├── package.nix
    ├── src/
    └── tests/
```

## License

MIT
