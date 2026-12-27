// Exercise the distributable MCP server with a separate receiver. No real user
// windows, remote debugging, desktop selection, or foreground input.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { setTimeout as sleep } from 'node:timers/promises'
import { resolve } from 'node:path'
import { rpc } from './rpc.mjs'

const web = process.argv.includes('--webview')
const animationCheck = process.argv.includes('--animation-check')
const inputOnly = process.argv.includes('--input-only')
const start = (exe, args = []) => spawn(exe, args, { windowsHide: true, stdio: ['pipe', 'pipe', 'inherit'] })
const fixture = start(resolve('build', web ? 'webview-receiver.exe' : 'windows-receiver.exe'))
const lines = child => createInterface({ input: child.stdout })[Symbol.asyncIterator]()
const read = lines(fixture)
const binary = resolve(process.env.GSH_MCP_BIN ?? 'build/windows/gsh-mcp.exe')
const server = start(binary, inputOnly ? ['--no-animations'] : animationCheck ? ['--allow-audio'] : [])
const responses = lines(server)
const timeout = setTimeout(() => {
  console.error('test timed out')
  server.stdin.end()
  fixture.stdin.end()
  process.exit(1)
}, 35000)

let serial = 0
async function tell(command) {
  fixture.stdin.write(command + '\n')
  return (await read.next()).value
}
async function request(method, params) {
  const id = ++serial
  server.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
  const { value } = await responses.next()
  assert.ok(value, 'server closed')
  const reply = JSON.parse(value)
  assert.equal(reply.id, id)
  assert.ok(reply.result, JSON.stringify(reply.error))
  return reply.result
}
async function tool(name, args, error) {
  const r = await request('tools/call', { name, arguments: args })
  const data = JSON.parse(r.content[0].text)
  if (error) assert.equal(data.error, error, JSON.stringify(data))
  else assert.ok(!r.isError, JSON.stringify(data))
  const images = r.content.slice(1).map(image => {
    assert.equal(image.type, 'image')
    assert.equal(image.mimeType, 'image/png')
    const png = Buffer.from(image.data, 'base64')
    assert.equal(png.toString('ascii', 1, 4), 'PNG')
    return png
  })
  return { ...data, images }
}
const vision = (action, args = {}, error) => tool('vision', { action, ...args }, error)
const screen = (args = {}, error) => tool('screen', args, error)
async function checkBackground() {
  const stats = JSON.parse(await tell('stats'))
  assert.equal(stats.foreground, false, 'receiver became system foreground')
  return stats
}

try {
  const window = Number((await read.next()).value)
  assert.ok(window && fixture.pid)
  await request('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'local', version: '1' } })
  server.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
  const tools = (await request('tools/list')).tools
  assert.equal(tools.find(t => t.name === 'vision').inputSchema.properties.action.enum.includes('audio'), animationCheck)
  assert.deepEqual(tools.map(t => t.name).sort(), ['annotate', 'gsh', 'screen', 'vision'])
  await vision('connect', { display: 'main' }, 'invalid_arguments')
  const { windows } = await vision('windows', { pid: fixture.pid })
  assert.ok(windows.some(w => w.window === window))
  const first = await vision('connect', { window, pid: fixture.pid })
  assert.equal(first.control, 'background')
  assert.equal(first.backgroundOnly, false)
  assert.equal(first.images.length, 1)
  assert.deepEqual(first.imageSize, [800, 500])
  await checkBackground()

  if (animationCheck) {
    assert.equal((await vision('audio')).enabled, false)
    assert.equal((await vision('audio', { enable: false })).enabled, false)
    const filter = { role: 'AXButton', contains: 'Confirm test' }
    for (const feedback of ['controls', 'context']) {
      const view = await vision('view', { feedback, filter })
      assert.equal(view.images.length, 0)
      assert.ok(feedback === 'controls' ? view.items[0].ref : view.context.snapshot)
    }
    const both = await vision('view', { feedback: 'both', filter })
    assert.equal(both.images.length, 1)
    assert.equal(both.items[0].imageBounds.length, 4)

    // Reveal a real button at a formerly blank point during cursor travel.
    await tell('hide')
    await sleep(120)
    const hidden = await screen()
    const pending = screen({ x: 158, y: 422, imageID: hidden.imageID }, 'stale_image')
    await sleep(30)
    await tell('prompt')
    const refused = await pending
    assert.equal(refused.sent, false)
    assert.equal((await checkBackground()).presses, 0)
    await vision('view')
    const accepted = await screen({ x: 158, y: 422 })
    assert.equal(accepted.result, 'dispatched')
    assert.equal((await vision('receipt', { actionID: accepted.actionID })).result, 'dispatched')
    assert.equal((await checkBackground()).presses, 1)
    console.log('PASS default animation, stale target, receipt, view feedback and audio off.')
  } else if (web) {
    const { items } = await vision('elements', { document: true })
    const sizes = await vision('elements', { document: true, filter: { role: 'AXCell', contains: 'MB' } })
    assert.deepEqual(sizes.items.map(i => i.name), ['31MB', '42MB'])
    assert.ok(sizes.items.every(i => !i.ref))
    const field = items.find(e => e.name === 'Note' && e.role === 'AXTextField')
    assert.ok(field?.ref)
    const value = await tool('gsh', { op: 'set', ref: field.ref, text: '后台输入 4621' })
    assert.equal(value.observation, 'pixels_changed')
    assert.notDeepEqual(value.images[0], first.images[0])
    assert.equal((await vision('receipt', { actionID: value.actionID })).result, 'dispatched')
    const button = await screen({ x: 400, y: 175, via: 'ax', waitMs: 100 })
    assert.equal(button.clickVia, 'ax')
    let now = await vision('elements')
    assert.ok(now.items.some(e => /n=1/.test(e.name)))
    await checkBackground()
    await screen({ x: 488, y: 207, dy: 240, waitMs: 320 })
    now = await vision('elements')
    assert.ok(now.items.some(e => /y=[1-9]\d*/.test(e.name)))
    await checkBackground()
    console.log('PASS WebView2 button n=1, page scrolled, no foreground event.')
  } else {
    await vision('audio', {}, 'audio_disabled')
    const crop = await vision('view', { rect: [0, 0, 0.5, 1], overview: true })
    assert.equal(crop.images.length, 2)
    assert.deepEqual(crop.pixels, [0, 0, 400, 500])
    const base = await vision('status')
    assert.equal(await tell('advance'), 'next')
    for (let i = 0; i < 40 && (await vision('status')).vision.version === base.vision.version; i++) await sleep(20)
    assert.ok((await vision('status')).vision.version > base.vision.version)
    assert.equal((await vision('view', { changedOnly: true })).images.length, 0)
    const after = await vision('status')
    assert.equal(after.stats.outside, 1)
    assert.equal(after.vision.readbacks, base.vision.readbacks)

    const stale = await screen({ x: 158, y: 422, imageID: first.imageID }, 'stale_image')
    assert.equal(stale.sent, false)
    assert.equal((await checkBackground()).presses, 0)
    await screen({ x: 304, y: 270, text: '后台-6482', waitMs: 70, imageID: stale.imageID })
    const press = await screen({ x: 158, y: 422, waitMs: 80 })
    assert.equal(press.clickVia, 'ax')
    await vision('view', { full: true })
    await sleep(100)
    assert.equal(await tell('truth'), 'DONE 后台-6482')
    assert.equal((await checkBackground()).presses, 1)

    // The navy indicator has no UIA action. A default native pixel click must
    // still reach its self-drawn surface through the background mouse path.
    const canvasClick = await screen({ x: 560, y: 85, waitMs: 80 })
    assert.equal(canvasClick.clickVia, 'mouse')
    assert.equal(await tell('canvas'), '1')
    const doubled = await screen({ x: 560, y: 85, clickCount: 2, waitMs: 80 })
    assert.equal(doubled.clickVia, 'mouse')
    assert.equal(await tell('double'), '1')
    await screen({ x: 185, y: 270, text: 'abc xyz', replace: true, waitMs: 80 })
    await screen({ key: 'ctrl+home' })
    await screen({ key: 'ctrl+shift+end' })
    assert.equal(await tell('selection'), 'abc xyz')
    await screen({ key: 'right', waitMs: 80 })
    assert.equal(await tell('keys'), 'Right')
    await screen({ key: 'tab', waitMs: 80 })
    assert.equal(await tell('tab'), '1')
    await screen({ text: 'must not reach the old field' }, 'keyboard_target_required')
    assert.equal(await tell('field'), 'abc xyz')
    await checkBackground()

    assert.equal(await tell('resize'), 'resized')
    for (let i = 0; i < 60 && (await vision('status')).size?.[0] !== 640; i++) await sleep(20)
    const resized = await vision('status')
    assert.deepEqual(resized.size, [640, 400])
    assert.ok(resized.captureEpoch > base.captureEpoch)
    await screen({ x: 158, y: 300 }, 'refresh_view_first')
    assert.deepEqual((await vision('view')).imageSize, [640, 400])

    assert.equal(await tell('grow'), 'resized')
    for (let i = 0; i < 80 && (await vision('status')).size?.[0] !== 920; i++) await sleep(20)
    assert.deepEqual((await vision('view')).imageSize, [920, 560])
    assert.equal((await checkBackground()).presses, 1)

    const elements = await vision('elements', { filter: { role: 'AXCheckBox' } })
    assert.equal(typeof elements.keyboardReady, 'boolean')
    assert.equal(elements.items.length, 1)
    assert.equal(elements.items[0].checked, false)
    const check = { op: 'check', role: 'AXCheckBox', name: 'Include option', checked: true }
    const pressButton = { op: 'press', role: 'AXButton', name: 'Confirm test' }
    await tool('gsh', { op: 'run', steps: [pressButton, { ...check, checkd: true }] }, 'invalid_steps')
    const beforeBatch = await vision('status')
    const run = await tool('gsh', {
      op: 'run',
      steps: [
        { op: 'set', role: 'AXTextField', name: 'Input', text: '批处理-8295' },
        check,
        check,
        pressButton,
        { op: 'wait', role: 'AXStaticText', contains: '批处理-8295', as: 'receipt' },
      ],
      feedback: 'controls',
      filter: { role: 'AXCheckBox' },
    })
    assert.equal(run.done, 4)
    assert.deepEqual(run.observations, [{ as: 'receipt', role: 'AXStaticText', name: 'DONE 批处理-8295' }])
    assert.equal(run.skipped, 1)
    assert.equal(run.items[0].checked, true)
    assert.equal(run.images.length, 0)
    const end = await vision('status')
    assert.equal(end.vision.readbacks, beforeBatch.vision.readbacks)
    assert.equal(await tell('truth'), 'DONE 批处理-8295')
    assert.equal(await tell('changes'), '1')

    // After feedback:'controls', needsView is true -> screen refuses & returns a fresh screenshot
    const blocked = await screen({ x: 150, y: 420 }, 'refresh_view_first')
    assert.equal(blocked.sent, false)
    assert.equal(blocked.images.length, 1)
    await tool('gsh', { op: 'press', ref: elements.items[0].ref }, 'stale_ref')
    assert.equal(await tell('changes'), '1')
    assert.equal((await checkBackground()).presses, 2)

    // Test pixel selection before the name-based action scrolls Item 97 into view.
    // A change in the indicator away from the row should not block it.
    const changeAfter = async command => {
      const version = (await vision('status')).vision.version
      await tell(command)
      for (let i = 0; i < 60; i++) {
        if ((await vision('status')).vision.version > version) return
        await sleep(20)
      }
      assert.fail('No captured change after ' + command)
    }
    const list = await screen()
    await changeAfter('advance')
    await screen({ imageID: list.imageID, x: 595, y: 204 })
    assert.equal(await tell('row'), '3')

    const row = { role: 'AXRow', name: 'Item 97' }
    const visible = await vision('elements', { filter: { role: 'AXRow' } })
    assert.ok(visible.items.some(e => e.name === 'Item 0'))
    assert.equal(visible.items.some(e => e.name === row.name), false)
    const selection = await tool('gsh', {
      op: 'run',
      steps: [{ op: 'reveal', ...row }, { op: 'press', ...row }, { op: 'wait', ...row, selected: true }],
      feedback: 'controls',
      filter: { role: 'AXRow', contains: row.name },
    })
    assert.equal(selection.done, 3)
    assert.equal(selection.items[0].selected, true)
    assert.equal(await tell('row'), '97')
    await checkBackground()

    await vision('disconnect')
    const tree = await vision('connect', { window, pid: fixture.pid, feedback: 'controls', filter: { role: 'AXCheckBox' } })
    assert.equal(tree.images.length, 0)
    assert.equal(tree.items[0].checked, true)
    const noFrame = await tool('gsh', { op: 'run', steps: [{ ...check, checked: false }], feedback: 'controls', filter: { role: 'AXCheckBox' } })
    assert.equal(noFrame.items[0].checked, false)
    assert.equal((await vision('status')).vision.readbacks, 0)
    assert.deepEqual((await vision('view', { changedOnly: true })).imageSize, [920, 560])

    const filter = { role: 'AXCheckBox' }
    const initial = (await vision('context', { filter })).context
    assert.equal(initial.items[0][2].checked, false)
    const since = initial.snapshot
    const toggle = { op: 'run', steps: [check], feedback: 'context', filter, since }
    await tool('gsh', { ...toggle, until: [{ role: 'AXCheckBox' }] }, 'invalid_until')
    assert.equal((await vision('context', { filter, since })).context.sameRows, true)
    const until = [{ role: 'AXButton', name: 'Missing' }, { role: check.role, name: check.name, checked: true }]
    const changed = await tool('gsh', { ...toggle, until, timeoutMs: 2000 })
    assert.equal(changed.context.until.index, 1)
    assert.equal(changed.context.added[0][2].checked, true)
    assert.equal(changed.context.removed[0][2].checked, false)
    assert.equal(changed.images.length, 0)
    assert.equal((await vision('recall', { snapshot: since, filter })).items[0][2].checked, false)
    const quiet = await vision('context', { until: until.slice(0, 1), timeoutMs: 160 })
    assert.equal(quiet.context.until.timeout, true)
    assert.equal((await checkBackground()).presses, 2)

    if (!inputOnly) {
      // Skydive-style click-through visual annotation overlay: spatial marks + unanchored question card,
      // verify zero foreground steal, zero WGC capture pollution, and clean clear.
      await vision('view')
      const beforeOverlay = await vision('status')
      const drawn = await tool('annotate', {
        marks: [
          { type: 'spotlight', x: 100, y: 380, width: 140, height: 70, label: '确认按钮', color: 'blue' },
          { type: 'arrow', x: 400, y: 250, toX: 180, toY: 410, color: 'red', label: '点击这里' },
          { type: 'pin', x: 300, y: 260, badge: '1', label: '输入区', color: 'green' },
        ],
        ttlMs: 5000,
      })
      assert.equal(drawn.annotated, true)
      assert.equal(drawn.count, 3)
      assert.ok(drawn.overlayHwnd > 0)
      await sleep(120)
      await checkBackground()
      const cardDrawn = await tool('annotate', {
        marks: [
          {
            type: 'question',
            title: '语音确认',
            text: '是否继续执行批量提交？',
            options: ['继续提交', '先取消'],
            position: 'bottom',
            voiceHint: true,
          },
        ],
        ttlMs: 5000,
      })
      assert.equal(cardDrawn.annotated, true)
      assert.equal(cardDrawn.count, 1)
      assert.ok(cardDrawn.overlayHwnd > 0)
      await sleep(160)
      await checkBackground()
      // Overlay (including pulsing Skydive question card) must remain excluded from WGC capture.
      assert.equal((await vision('view', { changedOnly: true })).images.length, 0)
      assert.equal((await vision('status')).vision.readbacks, beforeOverlay.vision.readbacks)
      const cleared = await tool('annotate', { clear: true })
      assert.equal(cleared.cleared, true)
      assert.equal(cleared.count, 0)

    }

    await vision('disconnect')
    await vision('connect', { window, pid: fixture.pid, feedback: 'context' })
    await tool('gsh', { op: 'run', steps: [pressButton], feedback: 'context', since }, 'snapshot_expired')
    assert.equal((await checkBackground()).presses, 2)

    // The receiver counts every click, but drawing the same DONE text twice
    // produces no new pixels. Verify dispatch and the rendered result separately.
    await vision('view', { full: true })
    await screen({ x: 230, y: 274, text: '回执-42', replace: true })
    const confirm = { x: 158, y: 422 }
    const changedReceipt = await screen(confirm)
    assert.equal(await tell('truth'), 'DONE 回执-42')
    assert.equal((await checkBackground()).presses, 3)
    assert.equal(changedReceipt.observation, 'pixels_changed')
    for (const [i, args] of [confirm, { ...confirm, waitMs: 120 }].entries()) {
      const repeat = await screen(args)
      assert.equal((await checkBackground()).presses, 4 + i)
      assert.equal(repeat.result, 'dispatched')
      assert.deepEqual(repeat.images[0], changedReceipt.images[0])
      assert.equal(repeat.observation, 'pixels_unchanged')
    }
    assert.equal((await vision('wait', { ms: 100 })).event, 'timeout')

    // A new button under an old coordinate, in contrast, must not be pressed.
    await changeAfter('hide')
    const hidden = await screen()
    await changeAfter('prompt')
    const replaced = await screen({ imageID: hidden.imageID, ...confirm }, 'stale_image')
    assert.equal(replaced.sent, false)
    assert.equal(replaced.images.length, 1)
    assert.equal((await checkBackground()).presses, 5)
  }

  assert.equal((await vision('disconnect')).connected, false)
  await vision('view', {}, 'connect_first')

  if (!web && !animationCheck) {
    // Move only the indicator, away from the click. This isolates which image ID
    // the input path accepts from its independent check for changed targets.
    let frame
    const live = rpc(binary, ['--no-animations', '--live-stream'], (method, params) => {
      if (method === 'notifications/gsh/frame') frame = params
    })
    const call = async (name, args) => JSON.parse((await live.request('tools/call',
      { name, arguments: args }, 5000)).content[0].text)
    try {
      await live.request('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'stream', version: '1' } })
      live.notify('notifications/initialized', {})
      const initialFrame = await call('vision', { action: 'connect', window, pid: fixture.pid })
      for (let i = 0; i < 50 && !(await call('vision', { action: 'status' })).vision.subscriptions; i++) await sleep(20)
      let previous = initialFrame.imageID
      for (const current of [true, false]) {
        frame = undefined
        await tell('advance')
        for (let i = 0; i < 100 && !frame; i++) await sleep(25)
        assert.ok(frame?.pngBase64 && frame.imageID && frame.imageID !== previous)
        const r = await call('screen', { x: 158, y: 422, imageID: current ? frame.imageID : previous })
        if (current) assert.equal(r.result, 'dispatched')
        else assert.deepEqual([r.error, r.sent], ['stale_image', false])
        assert.equal((await checkBackground()).presses, 6)
        previous = r.imageID
      }
      assert.equal((await call('vision', { action: 'disconnect' })).connected, false)
    } finally {
      await live.close()
    }
    console.log('PASS Windows MCP: background input, repeated clicks, selection, crop, control batches, live image IDs' +
      (inputOnly ? '' : ', annotations'))
  }
} finally {
  server.stdin.end()
  fixture.stdin.end()
  clearTimeout(timeout)
}
