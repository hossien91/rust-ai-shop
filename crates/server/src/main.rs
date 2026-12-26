use std::path::PathBuf;
use std::sync::Arc;

use server::{Server, ToolBackend, WasmBridge};

const USAGE: &str = "\
rust-ai-shop-server - HTTP bridge for rust-ai-shop plugin tools

usage:
  rust-ai-shop-server [options]

options:
  --plugins DIR   plugin directory (default ./plugins)
  --data DIR      data directory for the built-ins (default ./data)
  --plugin ID     which plugin to expose (default store-woo)
  --port PORT     port to listen on (default 8080)
  --host HOST     bind address (default 127.0.0.1)
  --token TOKEN   bearer token for /tools and /call (or env RUST_AI_SHOP_SERVER_TOKEN);
                  /health stays open. Without one the server warns and runs open.

routes:
  GET  /health                 the plugin's health or a liveness probe
  GET  /tools                  the plugin's tool list
  POST /call                   {\"tool\":\"...\",\"input\":{...}} -> {\"result\":...} | {\"error\":\"...\"}
  GET  /v1/models              OpenAI-compatible free-model list
  POST /v1/chat/completions    OpenAI-compatible chat completion
";

fn main() {
    let mut plugins = PathBuf::from("plugins");
    let mut data = PathBuf::from("data");
    let mut plugin_id = String::from("store-woo");
    let mut port = 8080u16;
    let mut host = String::from("127.0.0.1");
    let mut token: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plugins" => plugins = args.next().unwrap_or_else(|| "plugins".into()).into(),
            "--data" => data = args.next().unwrap_or_else(|| "data".into()).into(),
            "--plugin" => plugin_id = args.next().unwrap_or_else(|| "store-woo".into()),
            "--port" => port = args.next().and_then(|p| p.parse().ok()).unwrap_or(8080),
            "--host" => host = args.next().unwrap_or_else(|| "127.0.0.1".into()),
            "--token" => token = args.next(),
            "-h" | "--help" | "help" => {
                print!("{USAGE}");
                return;
            }
            other => {
                eprintln!("unknown argument `{other}`\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    // Token: argument wins, then the environment variable.
    let token = token.or_else(|| std::env::var("RUST_AI_SHOP_SERVER_TOKEN").ok());
    if token.is_none() {
        eprintln!("warning: no --token / RUST_AI_SHOP_SERVER_TOKEN set; /tools and /call are open");
    }

    let plugin_dir = plugins.join(&plugin_id);
    let backend: Arc<dyn ToolBackend> = match WasmBridge::load(&plugin_dir, &data) {
        Ok(bridge) => Arc::new(bridge),
        Err(error) => {
            eprintln!(
                "error: loading plugin `{plugin_id}` from {}: {error}",
                plugin_dir.display()
            );
            std::process::exit(1);
        }
    };

    let addr = format!("{host}:{port}");
    eprintln!(
        "rust-ai-shop-server: exposing `{plugin_id}` on http://{addr} (routes /health /tools /call)"
    );
    let server = Server::new(backend, token);
    if let Err(error) = server.run(&addr) {
        eprintln!("error: server on {addr}: {error}");
        std::process::exit(1);
    }
}
