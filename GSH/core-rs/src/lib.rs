//! Pure-Rust GSH Layer 2 core: unified vision/screen/gsh/annotate client,
//! native gsh-windows.exe binary stdio channel, private-pipe Chromium CDP driver,
//! context journal, AX program runner, and stdio MCP server.
pub mod chromium;
pub mod client;
pub mod context;
pub mod job;
pub mod mcp;
pub mod motion;
pub mod native;
pub mod program;
pub mod screen;
