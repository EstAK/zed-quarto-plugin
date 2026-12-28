{
  lib,
  rustPlatform,
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "quarto-lsp-proxy";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
      ./tests
    ];
  };

  cargoLock.lockFile = ./Cargo.lock;

  meta = {
    description = "LSP multiplexer/proxy for embedded code blocks in Quarto (.qmd) documents";
    homepage = "https://github.com/prefrontal-systems/zed-quarto-plugin";
    license = lib.licenses.mit;
    mainProgram = "quarto-lsp-proxy";
    platforms = lib.platforms.linux;
  };
})
