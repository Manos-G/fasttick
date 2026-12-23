//! Standalone `fasttick-mcp` binary for local (stdio) or over-the-network
//! (Streamable HTTP) MCP editing of BehaviorTree.CPP projects.

use std::path::PathBuf;
use std::sync::Arc;

use fasttick_mcp::StandaloneBackend;
use fasttick_mcp::http::{HttpServer, generate_token};
use fasttick_mcp::stdio::run_stdio;

fn usage() -> ! {
    eprintln!(
        "Usage: fasttick-mcp <file.xml|project.ftproj> [--stdio | --http <addr:port>] [--token <secret>]\n\
         \n\
         Examples:\n\
           fasttick-mcp trees.ftproj --stdio\n\
           fasttick-mcp trees.ftproj --http 127.0.0.1:8765\n\
           fasttick-mcp trees.ftproj --http 0.0.0.0:8765 --token my-secret"
    );
    std::process::exit(2);
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut path: Option<PathBuf> = None;
    let mut http_addr: Option<String> = None;
    let mut stdio = false;
    let mut token: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => usage(),
            "--version" => {
                println!("fasttick-mcp {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--stdio" => stdio = true,
            "--http" => {
                http_addr = Some(args.next().unwrap_or_else(|| usage()));
            }
            "--token" => {
                token = Some(args.next().unwrap_or_else(|| usage()));
            }
            other if other.starts_with('-') => {
                eprintln!("Unknown option: {other}");
                usage();
            }
            other => {
                if path.is_some() {
                    usage();
                }
                path = Some(PathBuf::from(other));
            }
        }
    }

    let Some(path) = path else {
        usage();
    };
    let backend = match StandaloneBackend::open(&path) {
        Ok(b) => Arc::new(b),
        Err(err) => {
            eprintln!("fasttick-mcp: cannot open {}: {err}", path.display());
            std::process::exit(1);
        }
    };

    if let Some(addr) = http_addr {
        let non_loopback = !addr.starts_with("127.0.0.1:") && !addr.starts_with("[::1]:");
        let auth = token.or_else(|| non_loopback.then(generate_token));
        let server = match HttpServer::start(&addr, auth.clone(), backend) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("fasttick-mcp: cannot bind {addr}: {err}");
                std::process::exit(1);
            }
        };
        eprintln!("fasttick-mcp listening at {}", server.url());
        if let Some(t) = server.token() {
            eprintln!("Authorization: Bearer {t}");
        }
        // Keep running until terminated (SIGINT/SIGTERM).
        loop {
            std::thread::park();
        }
    } else {
        let _ = stdio;
        if let Err(err) = run_stdio(&*backend) {
            eprintln!("fasttick-mcp stdio error: {err}");
            std::process::exit(1);
        }
    }
}
