import AppKit
import Foundation

@MainActor func eventually(_ seconds: Double, _ message: String, _ test: () -> Bool) async throws {
  let end = CACurrentMediaTime() + seconds
  while !test() {
    try ensure(CACurrentMediaTime() < end, message)
    try await Task.sleep(nanoseconds: 15_000_000)
  }
}
@MainActor func acceptance(_ model: Inspector) async throws {
  try await model.practice()
  try await Task.sleep(nanoseconds: 700_000_000)
  try await eventually(6, "无练习帧") { model.processed > 0 }
  guard let lab = model.lab else { throw Problem("无练习窗口") }
  let original = lab.field.stringValue
  for data: Object in [
    ["stale": true, "complete": true, "items": [["text": "hit"]]],
    ["stale": false, "complete": false, "items": [Object]()],
    ["stale": false, "complete": true],
  ] {
    let probe = Session(model, observeText: { _ in data })
    let id = try probe.run([
      [
        "op": "if", "text": "hit",
        "then": [["op": "set", "name": "Filename", "text": "then"]],
        "else": [["op": "set", "name": "Filename", "text": "else"]],
      ]
    ])
    try await eventually(2, "unknown branch hung") { probe.lastJob != id + " · 执行中" }
    let report = try await probe.handle(["op": "jobs", "session": probe.version])
    let job = (report["jobs"] as? [Object])?.first
    try ensure(
      probe.lastJob.contains("observation_unknown") && job?["steps"] as? Int == 1
        && lab.field.stringValue == original,
      "branch executed with unknown observation: " + probe.lastJob)
  }
  print("PASS stale, partial, missing OCR · then 0 / else 0")
  lab.speed = 0.003
  for step in 0..<100 {
    let id = try model.shell.run(example, 3)
    try await eventually(4, "循环超时") { model.shell.lastJob != id + " · 执行中" }
    try ensure(
      model.shell.lastJob.contains("done") && lab.state == "DONE",
      "第 \(step) 轮失败 " + model.shell.lastJob + " " + model.note
        + " frame=\(model.processed) size=\(model.shape)")
  }
  print("PASS 100/100 AppKit jobs with short progress timer")
  _ = try model.shell.run([["op": "sleep", "ms": 200], ["op": "press", "name": "Reset"]])
  lab.pressed(lab.block)
  try await Task.sleep(nanoseconds: 350_000_000)
  try ensure(lab.state == "BLOCKED" && model.shell.lastJob.contains("failed"), "取消后发生点击")
  print("PASS interrupt guard")
  let old = model.shell.version
  let events = try await model.shell.handle(["op": "events", "session": old, "since": 0])
  try ensure(
    events["gap"] as? Bool == true && (events["events"] as? [Object])?.count == 256, "事件窗口没有限界")
  if CommandLine.arguments.contains("--isolated") {
    model.shell.toggle()
    try ensure(model.shell.online, "isolated RPC")
    lab.pressed(lab.reset)
    let session = model.shell.version
    let view = try await model.shell.handle(["op": "see", "session": session])
    let previous =
      (view["items"] as! [Object]).first { $0["name"] as? String == "Start" }!["ref"] as! String
    _ = try model.shell.run([["op": "sleep", "ms": 100], ["op": "press", "name": "Start"]])
    model.pauseStream(temporary: true)
    try ensure(model.shell.suspended && model.shell.online && !model.shell.armed, "pause exposure")
    var blocked = false
    do { _ = try await model.shell.handle(["op": "see", "session": session]) } catch {
      blocked = true
    }
    try ensure(blocked && model.canvas == nil, "stale frame during pause")
    lab.field.stringValue = "Resume test"
    try await eventually(4, "resume") { model.processed > 0 && !model.shell.suspended }
    try await Task.sleep(nanoseconds: 200_000_000)
    try ensure(
      model.shell.online && model.shell.version == session && lab.state == "READY",
      "unexpected write or rebind")
    var stale = false
    do {
      _ = try await model.shell.handle(["op": "press", "ref": previous, "session": session])
    } catch { stale = true }
    try ensure(stale, "old ref survived")
    let resumed = try await model.shell.handle(["op": "see", "session": session])
    try ensure(
      (resumed["items"] as? [Object])?.first?["value"] as? String == "Resume test", "stale read")
    model.pauseStream(temporary: false)
    try ensure(!model.shell.online && model.shell.version != session, "blank still active")
    print(
      "PASS injected pause, blocked reads, same-stream resume, cancelled write, stale reference and blank invalidation"
    )
  }
  model.stop()
  var refused = false
  do { _ = try await model.shell.handle(["op": "jobs", "session": old]) } catch { refused = true }
  try ensure(refused, "旧会话可被复用")
  print("PASS bounded log, sequence loss flag and old-session refusal")
  try ensure(!model.shell.online && model.canvas == nil, "残留授权")
}
let example: [Object] = [
  ["op": "press", "name": "Reset"],
  ["op": "set", "name": "Filename", "text": "GSH Report"],
  ["op": "press", "name": "Start", "require": ["state": "READY"]],
  ["op": "wait", "state": "DONE", "timeout": 8],
  ["op": "verify", "state": "DONE"],
]
