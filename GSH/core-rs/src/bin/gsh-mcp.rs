//! `gsh-mcp` — Pure-Rust local MCP stdio server replacing `node GSH/mcp.mjs`.
use gsh_core::mcp::{run_stdio, McpServerOptions};
use std::env;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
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
