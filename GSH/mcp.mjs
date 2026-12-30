#!/usr/bin/env node
// Development launcher. Discovery and execution use the same Rust server as Local.
import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { fileURLToPath } from 'node:url'

const windows = process.platform === 'win32'
const exe = windows ? 'gsh-mcp.exe' : 'gsh-mcp'
const binary = process.env.GSH_MCP_BIN ?? [
  './core-rs/target/debug/', windows ? '../build/windows/' : '../build/release/',
].map(dir => fileURLToPath(new URL(dir + exe, import.meta.url))).find(existsSync)
if (!binary) {
  console.error('Build GSH/core-rs with cargo build --bin gsh-mcp or set GSH_MCP_BIN.')
  process.exit(1)
}
const child = spawn(binary, process.argv.slice(2), { stdio: 'inherit', windowsHide: true })
child.once('error', error => { console.error(error.message); process.exitCode = 1 })
child.once('exit', code => { process.exitCode = code ?? 1 })
