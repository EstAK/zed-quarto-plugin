# Roadmap

## Fixes

- [x] Register snippets in `extension.toml` by adding `snippets = ["./snippets/quarto.json"]` so Zed loads the snippets in `snippets/quarto.json` for `.qmd` files.

## Features

- [x] Implement a standalone LSP multiplexer/proxy binary (similar to `otter-ls`) and wire it up via the Zed extension so code blocks inside `.qmd` files get language-specific LSP features (completions, hover, diagnostics, etc.) by extracting chunks into per-language virtual documents and remapping coordinates back to the `.qmd` file.
- [x] Add a bundled task in `languages/quarto/tasks.json` to run `quarto preview "$ZED_FILE"` (available via `task: spawn` when a `.qmd` file is active).
