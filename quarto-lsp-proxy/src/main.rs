use quarto_lsp_proxy::server::MultiplexerServer;
use tokio::io::BufReader;

#[tokio::main]
async fn main() {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();

    let server = MultiplexerServer::new();
    if let Err(err) = server.run(stdin, stdout).await {
        eprintln!("quarto-lsp-proxy: fatal I/O error: {err}");
        std::process::exit(1);
    }
}
