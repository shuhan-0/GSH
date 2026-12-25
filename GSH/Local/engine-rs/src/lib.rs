//! Pure-Rust local orchestration engine for GSH Local (`live-v3`).
//! Embeds `gsh-core` directly in-process: zero Node.js, zero Codex, zero JSON/base64 IPC.
pub mod assistant;
pub use gsh_core::job;
pub mod live;
pub mod parse;
pub mod voice;
pub mod voice_lab;
