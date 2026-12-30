//! `gsh-mcp` — Pure-Rust local MCP stdio server replacing `node GSH/mcp.mjs`.
use gsh_core::mcp::{run_stdio, McpServerOptions};
use std::env;

#[cfg(windows)]
#[path = "mcp/transport.rs"]
mod transport;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    #[cfg(windows)]
    if args.first().map(String::as_str) != Some("--stdio-worker") {
        if let Err(e) = transport::serve(&args) {
            eprintln!("GSH transport: {e}");
            std::process::exit(1);
        }
        return;
    }
    let has = |flag: &str| args.iter().any(|a| a == flag);
    run_stdio(McpServerOptions {
        allow_display: has("--allow-display"),
        allow_audio: has("--allow-audio"),
        live_stream: has("--live-stream"),
        native_input: has("--native-input"),
        isolated_browser: has("--isolated-browser"),
        page_input_flag: has("--page-input"),
        no_animations: has("--no-animations"),
        helper_home: None,
    });
}
