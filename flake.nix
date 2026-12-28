{
  description = "Quarto extension and code-block LSP multiplexer for Zed";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      ...
    }:
    let
      eachSystem = nixpkgs.lib.genAttrs [
        "x86_64-linux"
        "aarch64-linux"
      ];
    in
    {
      packages = eachSystem (
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };

          quarto-lsp-proxy = pkgs.callPackage ./quarto-lsp-proxy/package.nix { };

          rustWasmToolchain = pkgs.rust-bin.stable.latest.default.override {
            targets = [ "wasm32-wasip1" ];
          };

          rustWasmPlatform = pkgs.makeRustPlatform {
            cargo = rustWasmToolchain;
            rustc = rustWasmToolchain;
          };

          wasiReactorAdapter = pkgs.fetchurl {
            url = "https://github.com/bytecodealliance/wasmtime/releases/download/v29.0.1/wasi_snapshot_preview1.reactor.wasm";
            sha256 = "1k1w6zjivvhq110ai11cb9wy915cy6nzvrzg9fisq3d2d4bdc7g5";
          };

          treeSitterMarkdownSrc = pkgs.fetchFromGitHub {
            owner = "tree-sitter-grammars";
            repo = "tree-sitter-markdown";
            rev = "afaa4138517363362f54c89330c9d79391e81168";
            sha256 = "0aprf5kvqcpjx58xwdxh4lsgz6mzcsdipjv3405fywcrbh9q7li3";
          };

          buildTreeSitterGrammar =
            {
              name,
              subdir,
              symbol,
            }:
            pkgs.stdenvNoCC.mkDerivation {
              pname = "tree-sitter-${name}-wasm";
              version = "afaa413";
              src = treeSitterMarkdownSrc;
              nativeBuildInputs = [
                pkgs.llvmPackages.clang-unwrapped
                pkgs.lld
              ];
              buildPhase = ''
                runHook preBuild
                clang --target=wasm32-wasi -O2 -fPIC -shared -nostdlib \
                  -isystem ${pkgs.pkgsCross.wasi32.wasilibc.dev}/include/wasm32-wasip1 \
                  -isystem ${pkgs.pkgsCross.wasi32.wasilibc.dev}/include/wasm32-wasi \
                  -isystem ${pkgs.pkgsCross.wasi32.wasilibc.dev}/include \
                  -I${subdir}/src \
                  -Wl,--no-entry \
                  -Wl,--export=${symbol} \
                  -Wl,--allow-undefined \
                  ${subdir}/src/parser.c ${subdir}/src/scanner.c -o ${name}.wasm
                runHook postBuild
              '';
              installPhase = ''
                runHook preInstall
                install -Dm644 ${name}.wasm "$out/${name}.wasm"
                runHook postInstall
              '';
            };

          treeSitterMarkdownWasm = buildTreeSitterGrammar {
            name = "markdown";
            subdir = "tree-sitter-markdown";
            symbol = "tree_sitter_markdown";
          };

          treeSitterMarkdownInlineWasm = buildTreeSitterGrammar {
            name = "markdown_inline";
            subdir = "tree-sitter-markdown-inline";
            symbol = "tree_sitter_markdown_inline";
          };

          zed-quarto = rustWasmPlatform.buildRustPackage {
            pname = "zed-quarto";
            version = "0.1.0";
            src = pkgs.lib.fileset.toSource {
              root = ./.;
              fileset = pkgs.lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./src
                ./extension.toml
                ./languages
                ./snippets
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;

            nativeBuildInputs = [ pkgs.wasm-tools ];

            buildPhase = ''
              runHook preBuild
              cargo build --target wasm32-wasip1 --release --offline
              runHook postBuild
            '';

            doCheck = false;

            installPhase = ''
              runHook preInstall
              mkdir -p "$out/grammars"
              wasm-tools component new \
                target/wasm32-wasip1/release/zed_quarto.wasm \
                --adapt "wasi_snapshot_preview1=${wasiReactorAdapter}" \
                -o "$out/extension.wasm"
              cp "${treeSitterMarkdownWasm}/markdown.wasm" "$out/grammars/markdown.wasm"
              cp "${treeSitterMarkdownInlineWasm}/markdown_inline.wasm" "$out/grammars/markdown_inline.wasm"
              cp extension.toml "$out/extension.toml"
              cp -r languages "$out/languages"
              cp -r snippets "$out/snippets"
              runHook postInstall
            '';
          };
        in
        {
          inherit quarto-lsp-proxy zed-quarto;
          default = zed-quarto;
        }
      );

      apps = eachSystem (
        system:
        let
          pkgs = import nixpkgs { inherit system; };
          zed-quarto = self.packages.${system}.zed-quarto;
          installScript = pkgs.writeShellScriptBin "install-zed-quarto" ''
            set -euo pipefail
            if ${pkgs.procps}/bin/pgrep -x zed-editor >/dev/null 2>&1 || ${pkgs.procps}/bin/pgrep -x zeditor >/dev/null 2>&1; then
              echo "Error: Zed is currently running."
              echo "Quit Zed completely before installing, otherwise Zed will overwrite extensions/index.json on exit."
              exit 1
            fi

            extensions_dir="''${XDG_DATA_HOME:-$HOME/.local/share}/zed/extensions"
            ext_dir="$extensions_dir/installed/quarto"
            index_file="$extensions_dir/index.json"

            mkdir -p "$(dirname "$ext_dir")"
            rm -rf "$ext_dir"
            cp -rL "${zed-quarto}" "$ext_dir"
            chmod -R u+w "$ext_dir"

            if [ ! -f "$index_file" ]; then
              echo '{"extensions":{},"languages":{}}' > "$index_file"
            fi

            tmp_index="$(mktemp)"
            ${pkgs.jq}/bin/jq '.extensions["quarto"] = {
              manifest: {
                id: "quarto",
                name: "Quarto",
                version: "0.1.0",
                schema_version: 1,
                description: "Quarto support for Zed",
                repository: "https://github.com/prefrontal-systems/zed-quarto-plugin",
                authors: ["Prefrontal Systems"],
                lib: {
                  kind: "Rust",
                  version: "0.7.0"
                },
                themes: [],
                icon_themes: [],
                languages: ["languages/quarto", "languages/markdown-inline"],
                grammars: {
                  markdown: {
                    repository: "https://github.com/tree-sitter-grammars/tree-sitter-markdown",
                    rev: "afaa4138517363362f54c89330c9d79391e81168",
                    path: "tree-sitter-markdown"
                  },
                  markdown_inline: {
                    repository: "https://github.com/tree-sitter-grammars/tree-sitter-markdown",
                    rev: "afaa4138517363362f54c89330c9d79391e81168",
                    path: "tree-sitter-markdown-inline"
                  }
                },
                language_servers: {
                  "quarto-lsp-proxy": {
                    language: null,
                    languages: ["Quarto"],
                    language_ids: {
                      Quarto: "quarto"
                    },
                    code_action_kinds: null
                  }
                },
                context_servers: {},
                slash_commands: {},
                snippets: ["./snippets/quarto.json"],
                capabilities: []
              },
              dev: false
            } | .languages["Quarto"] = {
              extension: "quarto",
              path: "languages/quarto",
              matcher: {
                path_suffixes: ["qmd"],
                first_line_pattern: null,
                modeline_aliases: []
              },
              hidden: false,
              grammar: "markdown",
              query_files: 21
            } | .languages["Markdown Inline"] = {
              extension: "quarto",
              path: "languages/markdown-inline",
              matcher: {
                path_suffixes: [],
                first_line_pattern: null,
                modeline_aliases: []
              },
              hidden: true,
              grammar: "markdown_inline",
              query_files: 1
            }' "$index_file" > "$tmp_index"
            mv "$tmp_index" "$index_file"

            echo "Installed Zed Quarto extension to: $ext_dir"
            echo "Registered 'quarto' in: $index_file"
            echo "Make sure 'quarto-lsp-proxy' is on PATH (e.g. nix profile install .#quarto-lsp-proxy)."
          '';
        in
        {
          install = {
            type = "app";
            program = "${installScript}/bin/install-zed-quarto";
          };
          default = self.apps.${system}.install;
        }
      );

      devShells = eachSystem (
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
          rustToolchain = pkgs.rust-bin.stable.latest.default.override {
            extensions = [
              "rust-src"
              "clippy"
              "rustfmt"
            ];
            targets = [ "wasm32-wasip2" ];
          };
        in
        {
          default = pkgs.mkShell {
            packages = [
              rustToolchain
              pkgs.panache
            ];
          };
        }
      );
    };
}
