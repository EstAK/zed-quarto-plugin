use quarto_lsp_proxy::server::MultiplexerServer;
use std::path::PathBuf;
use tokio::io::BufReader;

fn parse_config_arg() -> Option<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config" {
            return args.next().map(PathBuf::from);
        }
        if let Some(rest) = arg.strip_prefix("--config=") {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

#[tokio::main]
async fn main() {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();

    let server = MultiplexerServer::with_config_path(parse_config_arg());
    if let Err(err) = server.run(stdin, stdout).await {
        eprintln!("quarto-lsp-proxy: fatal I/O error: {err}");
        std::process::exit(1);
    }
}
