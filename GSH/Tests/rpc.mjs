// Minimal line-delimited JSON-RPC 2.0 stdio client for JS MCP test suites.
import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'

export function rpc(command, args, handle = () => {}, { env, cwd } = {}) {
  const child = spawn(command, args, { env, cwd, windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] })
  let serial = 0
  let diagnostic = ''
  const pending = new Map()
  const closed = Promise.withResolvers()
  child.stderr.on('data', b => {
    diagnostic = (diagnostic + String(b)).slice(-500)
  })
  function stop(reason) {
    closed.resolve(reason)
    for (const q of pending.values()) q.reject(reason)
    pending.clear()
  }
  child.once('error', stop)
  child.once('exit', code => {
    stop(Error('server closed ' + code + ' ' + diagnostic))
    for (const pipe of child.stdio) pipe?.destroy()
  })
  child.stdin.on('error', stop)
  const send = message => {
    if (!child.stdin.writable || child.stdin.destroyed) return
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n')
  }
  const lines = createInterface({ input: child.stdout })
  lines.on('line', async line => {
    let m
    try {
      m = JSON.parse(line)
    } catch {
      return
    }
    if (!m.method) {
      const q = pending.get(m.id)
      if (!q) return
      pending.delete(m.id)
      if (m.error) q.reject(Error(m.error.message))
      else q.resolve(m.result)
      return
    }
    try {
      const result = await handle(m.method, m.params, m.id)
      if (m.id !== undefined && result !== undefined) send({ id: m.id, result })
    } catch (e) {
      if (m.id !== undefined) send({ id: m.id, error: { code: -32603, message: e.message } })
      else stop(e)
    }
  })
  return {
    closed: closed.promise,
    notify: (method, params) => send({ method, params }),
    request(method, params = {}, ms = method === 'tools/call' ? Infinity : 90000) {
      if (child.exitCode !== null || child.stdin.destroyed) return Promise.reject(Error('server unavailable'))
      const id = ++serial
      let timer
      return new Promise((resolve, reject) => {
        if (Number.isFinite(ms)) timer = setTimeout(() => reject(Error('timeout ' + method)), ms)
        pending.set(id, { resolve, reject, method })
        send({ id, method, params })
      }).finally(() => {
        clearTimeout(timer)
        pending.delete(id)
      })
    },
    async close() {
      if (child.exitCode !== null || child.signalCode !== null) return
      child.stdin.end()
      const timer = setTimeout(() => {
        if (child.exitCode === null && child.signalCode === null) child.kill()
      }, 3500)
      try {
        await closed.promise
      } finally {
        clearTimeout(timer)
      }
    },
  }
}
