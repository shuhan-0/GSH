import ScreenCaptureKit
import SwiftUI
import Vision

protocol ExerciseWindow: AnyObject {
  var state: String { get }
  func items() -> [Object]
  func action(_ op: String, _ args: Object) throws
  func click(_ input: Object) throws
}

private final class Work {
  let id = String(UUID().uuidString.prefix(10)), token: UUID, deadline: Double, startSeq: Int
  var state = "running", message = "", steps = 0
  var client = ""
  var task: Task<Void, Never>?
  var result: Object { ["id": id, "state": state, "steps": steps, "message": message] }
  init(_ token: UUID, _ seconds: Double, _ seq: Int) {
    self.token = token
    deadline = CACurrentMediaTime() + seconds
    startSeq = seq
  }
}
final class Session: ObservableObject {
  unowned let m: Inspector
  @Published var online = false
  @Published private(set) var visualRequest=""
  @Published private(set) var visualGranted=false
  var helperToken:String?
  private var helperClient = ""
  private func paired(_ client: String) -> Bool {
    visualGranted && !client.isEmpty && client == helperClient
  }
  private var visualToken=""
  private func resetPair() {
    visualRequest = ""
    visualToken = ""
    helperClient = ""
    visualGranted = false
  }
  @Published var armed = false
  @Published var info = "接口关闭"
  @Published var lastJob = "无作业"
  private var rpc: RPC?
  private var token = UUID(), seq = 0, lastChange = 0.0, steps = [Work]()
  private var log = [Object](), motion = [Int: Double]()
  let eye = Eye()
  private var ocrBusy = false
  private var cache = [(box: Box, fast: Bool, time: Double, data: Object)]()
  private var hits = 0, recognitions = 0
  private var references = [String: Node](), order = [String]()
  private var actionSeq = 0
  private var actionTimes = [String:Object]()
  private var awaitingFrame = [String:Double]()
  private var receipts = [String: String](), receiptOrder = [String]()
  private let worker = AXWorker()
  private let motionWorker = AXWorker()
  private var activeMotion: Motion?
  private var windowInput: WindowInput?
  private var revoke = 0, performing = false
  private var wakeups = [UUID: CheckedContinuation<Void, Never>]()
  private func wake() {
    let pending = wakeups
    wakeups.removeAll()
    for c in pending.values { c.resume() }
  }
  @MainActor private func pause(until deadline: Double, fallback: Double) async {
    let delay = min(fallback, deadline - CACurrentMediaTime())
    if delay <= 0 || Task.isCancelled { return }
    let id = UUID()
    await withCheckedContinuation { continuation in
      wakeups[id] = continuation
      DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
        self?.wakeups.removeValue(forKey: id)?.resume()
      }
    }
  }
  private var requested = "", writer = ""
  @Published private(set) var pairing = ""
  @Published private(set) var scope: HandScope = .legacy
  private var pinned: Destination?
  private var lastHit: Destination?
  private var inputTarget: Destination? { Destination(m.selected) ?? pinned ?? lastHit }
  private var desktopEnabled: Bool { m.sharedDisplay != nil && helperToken != nil }
  private var canControl: Bool { desktopEnabled || m.selected != nil }
  private func desktop() throws -> Desktop {
    guard desktopEnabled, let display = m.sharedDisplay else { throw Problem("display_required") }
    return try Desktop(display: display)
  }
  private func retarget(_ destination: Destination?) {
    pinned = destination
    lastHit = nil
    references.removeAll()
    order.removeAll()
  }
  private var front: Bool? {
    guard let target = inputTarget?.pid,
      let active = NSWorkspace.shared.frontmostApplication
    else { return nil }
    return target == active.processIdentifier
  }
  // Only an explicit foreground request can reacquire focus. Never follow a user switching away.
  @MainActor private func focusRequestedWindow(_ client: String) async -> Bool {
    guard let target = inputTarget else { return false }
    let epoch = revoke
    func current() -> Bool {
      armed && writer == client && scope == .foreground && inputTarget == target && epoch == revoke
    }
    guard current() else { return false }
    if front != true {
      _ = NSRunningApplication(processIdentifier: target.pid)?.activate(options: [])
    }
    let until = CACurrentMediaTime() + 0.85
    var raised = false
    repeat {
      if !current() || Task.isCancelled { return false }
      if front == true {
        let raise = !raised
        let focused = try? await worker.call {
          let a = try target.access()
          if (try? a.guardWindow(true)) != nil { return true }
          if raise {
            _ = AXUIElementPerformAction(a.window, kAXRaiseAction as CFString)
          }
          return false
        }
        if focused == true { return current() && front == true }
        raised = true
      }
      try? await Task.sleep(nanoseconds: 35_000_000)
    } while CACurrentMediaTime() < until
    return false
  }
  private func request(_ client: String, scope wanted: HandScope = .legacy) throws {
    if paired(client) && requested == client && scope != wanted {
      disarm()
    }
    try ensure(requested.isEmpty || scope == wanted, "scope_mismatch")
    try ensure(online && m.live && m.lab == nil && canControl, "需要窗口或显示器共享")
    try ensure(UUID(uuidString: client) != nil, "需要客户端 UUID")
    if helperToken != nil {try ensure(visualGranted && client==helperClient,"use_vision_control")}
    if armed {
      try ensure(writer == client, "其他客户端持有授权")
      return
    }
    try ensure(requested.isEmpty || requested == client, "已有待授权客户端")
    if wanted != scope { scope = wanted }
    requested = client
    pairing = String(client.prefix(8))
    if paired(client) {
      guard AXIsProcessTrusted() else {disarm();return}
      arm()
      if !armed {
        let reason = suspended ? "target_suspended" :
          wanted.directScope == .background ? "control_unavailable" : "target_activation_failed"
        disarm()
        throw Problem(reason)
      }
    }
  }
  private func remember(_ id: String, _ state: String) {
    if receipts[id] == nil {
      receiptOrder.append(id)
      if receiptOrder.count > 256 { let old = receiptOrder.removeFirst(); receipts[old]=nil; actionTimes[old]=nil; awaitingFrame[old]=nil }
    }
    receipts[id] = state
    event("action." + state, ["action_id": id])
  }
  var path: String { rpc?.path ?? "" }
  var version: String { token.uuidString }
  private let observeText: (@MainActor (Object) async throws -> Object)?
  init(_ m: Inspector, observeText: (@MainActor (Object) async throws -> Object)? = nil) {
    self.m = m
    self.observeText = observeText
  }
  private(set) var suspended = false
  private var captureEpoch = 0
  private var content = 0
  // A temporary pause on this exact stream invalidates pixels and in-flight work.
  // A blank frame or a new stream still invalidates the entire session.
  func suspendCapture() {
    guard !suspended else { return }
    guard online && (m.lab != nil || canControl) else {
      invalidate()
      return
    }
    suspended = true
    windowInput?.releaseAll()
    captureEpoch += 1
    eye.reset()
    cancel()
    if !paired(writer) || scope.directScope != .background { disarm() }
    references.removeAll()
    order.removeAll()
    motion.removeAll()
    cache.removeAll()
    info = "采集暂停 · 等待同一窗口的新帧"
    event("capture.suspended")
  }
  func invalidate() {
    suspended = false
    captureEpoch += 1
    resetPair()
    eye.reset()
    content = 0
    cancel()
    disarm()
    rpc?.shutdown()
    rpc = nil
    online = false
    info = "接口关闭"
    token = UUID()
    seq = 0
    log = []
    motion = [:]
    references = [:]
    order = []
    actionSeq = 0; actionTimes.removeAll(); awaitingFrame.removeAll()
    receipts = [:]
    receiptOrder = []
    cache = []
    hits = 0
    recognitions = 0
    steps = []
    lastChange = CACurrentMediaTime()
    lastJob = "无作业"
  }
  func toggle() {
    if online {
      invalidate()
      return
    }
    guard m.running, m.processed > 0 else {
      info = "请等待首帧"
      return
    }
    let key = token
    do {
      rpc = try RPC { [weak self] input, reply in
        Task { @MainActor in
          guard let self, self.online, self.token == key else {
            reply(["error": "会话已失效"])
            return
          }
          let generation = self.captureEpoch
          do {
            let result = try await self.handle(input)
            try ensure(generation == self.captureEpoch, "capture_changed")
            try ensure(self.token == key && self.online, "会话已更换")
            reply(["ok": true, "result": result])
          } catch { reply(["ok": false, "error": error.localizedDescription]) }
        }
      }
      online = true
      if let s = m.canvas, eye.current == nil {
        eye.current = FrameMark(
          session: version, epoch: captureEpoch, number: content, frame: m.processed,
          revision: m.revision,
          arrival: nil, geometry: m.geometryID, skipped: m.coveredInputs, width: s.w, height: s.h)
      }
      info = "同一用户的本机进程可读取当前画布"
      event("connected")
    } catch { info = error.localizedDescription }
  }
  func disarm() {
    windowInput?.releaseAll()
    windowInput = nil
    retarget(nil)
    scope = .legacy
    revoke += 1
    requested = ""
    writer = ""
    pairing = ""
    wake()
    if armed {
      armed = false
      cancel()
      event("disarmed")
    }
  }
  func arm() {
    if armed {
      disarm()
      return
    }
    guard online, m.live, m.lab == nil, canControl else {
      info = "需要 macOS 15.2+ 的窗口或显示器共享"
      return
    }
    guard !suspended || (scope.directScope == .background && paired(requested)) else { return }
    guard !requested.isEmpty else {
      info = "请先由客户端发起授权请求"
      return
    }
    guard AXIsProcessTrusted() else {
      info = "请先在系统设置的辅助功能中授权"
      return
    }
    writer = requested
    armed = true
    event("armed")
  }
  func event(_ kind: String, _ detail: Object = [:]) {
    if ["armed", "change", "audio.start", "audio.quiet"].contains(kind) { wake() }
    seq += 1
    var e = detail
    e["seq"] = seq
    e["kind"] = kind
    e["t"] = m.clock
    log.append(e)
    if log.count > 256 { log.removeFirst() }
  }
  func observe(
    _ sample: Sample, _ surface: Surface, sensors: [Sight], arrival: Double, geometry: Int,
    skipped: Int
  ) {
    if suspended && m.processed > 0 {
      suspended = false
      info = "采集已恢复"
      event("capture.resumed")
    }
    if sample.mutations.isEmpty && (eye.current == nil || eye.current?.geometry != geometry) {
      eye.current = FrameMark(
        session: version, epoch: captureEpoch, number: content,
        frame: m.processed, revision: m.revision, arrival: arrival, geometry: geometry,
        skipped: skipped, width: surface.w, height: surface.h)
    }
    if !sample.mutations.isEmpty {
      content += 1
      for (id,t) in awaitingFrame where arrival >= t {
        actionTimes[id]?["firstChangeMs"] = (arrival-t)*1000
        actionTimes[id]?["changedContent"] = content
        awaitingFrame[id] = nil
      }
      eye.commit(
        surface, sample, sensors,
        FrameMark(
          session: version, epoch: captureEpoch, number: content,
          frame: m.processed, revision: m.revision, arrival: arrival, geometry: geometry,
          skipped: skipped, width: surface.w, height: surface.h))
      lastChange = CACurrentMediaTime()
      for id in sample.mutations { motion[id] = lastChange }
      cache.removeAll { entry in
        let b = entry.box
        return sample.mutations.contains { tile in
          let x = (tile % surface.cols) * surface.n
          let y = (tile / surface.cols) * surface.n
          return x < b.x + b.w && y < b.y + b.h && x + surface.n > b.x && y + surface.n > b.y
        }
      }
      if online {
        var x0 = surface.w
        var y0 = surface.h
        var x1 = 0
        var y1 = 0
        for id in sample.mutations {
          let x = (id % surface.cols) * surface.n
          let y = (id / surface.cols) * surface.n
          x0 = min(x0, x)
          y0 = min(y0, y)
          x1 = max(x1, x + surface.n)
          y1 = max(y1, y + surface.n)
        }
        event(
          "change",
          [
            "count": sample.changed, "frame": m.processed, "content": content,
            "version": eye.current?.id ?? "",
            "pixels": [x0, y0, min(surface.w, x1) - x0, min(surface.h, y1) - y0],
          ])
      } else {
        event("change", ["count": sample.changed, "frame": m.processed])
      }
    }
    if sample.copied > 0 { event("publish", ["count": sample.copied]) }
  }
  func cancel() {
    wake()
    revoke += 1
    if !armed {
      requested = ""
      pairing = ""
    }
    for w in steps where w.state == "running" {
      w.task?.cancel()
      w.state = "cancelled"
      lastJob = w.id + " · 已取消"
      event("cancelled")
    }
  }
  private func region(_ input: Object, _ s: Surface) throws -> Box {
    if input["rect"] == nil { return Box(x: 0, y: 0, w: s.w, h: s.h) }
    guard let a = input["rect"] as? [Double], a.count == 4,
      a.allSatisfy({ $0.isFinite && $0 >= 0 && $0 <= 1 }),
      a[2] > 0, a[3] > 0, a[0] + a[2] <= 1.0000001, a[1] + a[3] <= 1.0000001
    else { throw Problem("区域须为归一化 x y width height") }
    let x = Int(a[0] * Double(s.w))
    let y = Int(a[1] * Double(s.h))
    let b = Box(
      x: x, y: y, w: min(s.w, Int(ceil((a[0] + a[2]) * Double(s.w)))) - x,
      h: min(s.h, Int(ceil((a[1] + a[3]) * Double(s.h)))) - y)
    try ensure(b.inside(s.w, s.h), "区域为空")
    return b
  }
  private func lastMotion(_ b: Box, _ s: Surface) -> Double {
    var t = 0.0
    for y in b.y / s.n...(b.y + b.h - 1) / s.n {
      for x in b.x / s.n...(b.x + b.w - 1) / s.n {
        t = max(t, motion[y * s.cols + x] ?? 0)
      }
    }
    return t
  }
  @MainActor func read(_ q: Object) async throws -> Object {
    try ensure(!suspended, "采集已暂停")
    guard !ocrBusy, let s = m.canvas, m.processed > 0 else { throw Problem("图像读取忙或无帧") }
    let b = try region(q, s)
    let key = token
    let frame = m.processed
    let revision = m.revision
    let fast = q["fast"] as? Bool ?? false
    let started = CACurrentMediaTime()
    if !s.writing && q["fresh"] as? Bool != true,
      let entry = cache.last(where: { $0.box == b && $0.fast == fast && started - $0.time < 2 })
    {
      hits += 1
      var copy = entry.data
      copy["cached"] = true
      copy["content"] = content
      copy["ageMs"] = (started - entry.time) * 1000
      return copy
    }
    recognitions += 1
    ocrBusy = true
    defer { ocrBusy = false }
    let result: Object = try await withCheckedThrowingContinuation { cont in
      download(m.gpu, s.latest, b) { result in
        DispatchQueue.global(qos: .userInitiated).async {
          do {
            let image = try result.get().image(b)
            var r: Object = ["frame": frame, "revision": revision, "pixels": [b.x, b.y, b.w, b.h]]
            let scan = try recognition(image, fast: fast)
            r["items"] = scan.items
            r["complete"] = scan.complete
            r["mode"] = fast ? "fast" : "accurate"
            cont.resume(returning: r)
          } catch { cont.resume(throwing: error) }
        }
      }
    }
    try ensure(token == key && m.canvas === s, "来源已失效")
    var response = result
    response["cached"] = false
    response["content"] = content
    // Motion outside the query should not starve OCR for a static field.
    let stale = s.writing || lastMotion(b, s) > started
    response["stale"] = stale
    if !stale {
      cache.removeAll { $0.box == b && $0.fast == fast }
      cache.append((b, fast, CACurrentMediaTime(), response))
      cache = Array(cache.suffix(4))
    }
    return response
  }
  @MainActor private func inspectAX() async throws -> Scan {
    try ensure(!suspended, "采集已暂停")
    let generation = captureEpoch
    if let lab = m.lab { return Scan(nodes: lab.items().map { Node($0) }) }
    guard let source = inputTarget else { throw Problem("window_required") }
    if desktopEnabled { try ensure(try desktop().resolve(source.id).target == source,"window_changed") }
    let key = token
    let scan = try await worker.call { try source.access().elements() }
    try ensure(token == key && generation == captureEpoch && inputTarget == source, "来源已失效")
    return scan
  }
  @MainActor private func see(_ q: Object, fallback: Bool) async throws -> Object {
    let scan: Scan
    do { scan = try await inspectAX() } catch {
      guard fallback, q["role"] == nil, q["identifier"] == nil, q["name"] == nil,
        q["session"] as? String == version
      else { throw error }
      var result = try await read(q)
      result["source"] = "ocr"
      result["controlsComplete"] = false
      result["reason"] = error.localizedDescription
      return result
    }
    let items = try scan.matching(q).map { node -> Object in
      var item = node.item
      if q["readOnly"] as? Bool != true && item["enabled"] as? Bool != false {
        let ref = "@" + UUID().uuidString.prefix(12)
        references[ref] = node
        order.append(ref)
        while order.count > max(512,scan.nodes.count) { references.removeValue(forKey: order.removeFirst()) }
        item["ref"] = ref
      }
      return item
    }
    return [
      "source": m.lab == nil ? "ax" : "lab", "complete": scan.complete, "reason": scan.reason,
      "items": items, "revision": m.revision, "content": content, "seq": seq,
    ]
  }
  func status() -> Object {
    let r = m.stats
    return [
      "api": "0.7", "release": "1.1.2", "build": Bundle.main.object(forInfoDictionaryKey:"CFBundleVersion") as? String ?? "",
      "backgroundPointer": PointerRoute.backgroundDefault.rawValue, "features": ["vision.v1", "event-wait.v1", "stream.v1", "hand.v1","pair.v1","desktop.v1","motion.v1","pointer-route.v1","background-window.v1","system-input.v1"],
      "actionSeq":actionSeq, "desktop": desktopEnabled, "windowControl": canControl, "exercise": m.exercise, "vision": eye.status, "coveredInputs": m.coveredInputs,
      "suspended": suspended,
      "captureEpoch": captureEpoch, "content": content,
      "axTrusted": AXIsProcessTrusted(), "ocrRuns": recognitions, "ocrHits": hits,
      "session": version, "revision": m.revision, "frame": m.processed,
      "size": [Int(m.size.width), Int(m.size.height)], "seq": seq,
      "mode": m.lab != nil ? "lab" : m.live ? "window" : "demo",
      "status": suspended ? "" : (m.lab?.state ?? ""),
      "controls": !suspended && (armed || m.lab != nil), "audio": m.soundOn,
      "inputRoutes": ["window"],
      "active": m.running && !suspended,
      "sourceFPS": r.fps, "pending": r.pending,
      "gpuP95": r.p95, "roiHz": r.hot, "backgroundHz": r.cold, "scannedPercent": r.scan,
      "missed": r.misses,
    ]
  }
  private func guardWork(_ w: Work) throws {
    try Task.checkCancellation()
    try ensure(w.token == token && m.running && m.processed > 0, "来源已变更")
    try ensure(CACurrentMediaTime() < w.deadline, "作业超时")
    if m.lab?.state == "BLOCKED" { throw Problem("中断条件 BLOCKED") }
  }
  @MainActor private func condition(_ q: Object, _ since: Double) async throws -> Bool {
    if let level = q["loud"] as? Double {
      try ensure(m.soundOn && (-95...0).contains(level), "音频未开启或 dB 范围无效")
      return m.sound.current >= level
    }
    if let state = q["state"] as? String {
      try ensure(m.lab != nil, "state 仅用于练习窗口")
      return m.lab?.state == state
    }
    if let name = q["element"] as? String {
      let scan = try await inspectAX()
      guard scan.complete else { throw Uncertain() }
      let matches = scan.nodes.map { $0.item }.filter { $0["name"] as? String == name }
      if matches.contains(where: { $0["enabled"] as? Bool == true }) { return true }
      if matches.contains(where: { $0["enabled"] as? Bool == nil }) { throw Uncertain() }
      return false
    }
    if let text = q["text"] as? String, !text.isEmpty {
      var request = q
      if request["fast"] == nil { request["fast"] = text.utf8.allSatisfy { $0 < 128 } }
      let response: Object
      if let observeText {
        response = try await observeText(request)
      } else {
        response = try await read(request)
      }
      return try textMatches(response, text)
    }
    if q["changed"] as? Bool == true || q["stable"] != nil {
      var t = lastChange
      if q["rect"] != nil, let s = m.canvas {
        let b = try region(q, s)
        t = lastMotion(b, s)
      }
      if let ms = q["stable"] as? Double, ms >= 0 { return (CACurrentMediaTime() - t) * 1000 >= ms }
      return t > since
    }
    throw Problem("无效观察条件")
  }
  @MainActor private func perform(_ q: Object, client: String, deadline: Double) async throws
    -> Object
  {
    let startedAt = CACurrentMediaTime()
    var dispatchAt: Double?
    var clickVia = q["via"] as? String ?? "mouse"
    let op = q["op"] as? String ?? ""
    guard HandScope.controls.contains(op) || HandScope.direct.contains(op) else {
      throw Problem("未知动作")
    }
    try ensure(!performing, "动作执行中")
    try ensure(q["action_id"] == nil || q["action_id"] is String, "无效动作 ID")
    try ensure(q["revision"] == nil || q["revision"] is Int, "无效观察版本")
    let id = q["action_id"] as? String ?? UUID().uuidString
    try ensure((1...96).contains(id.utf8.count) && receipts[id] == nil, "动作 ID 已使用或无效，请查询 receipt")
    var input = q
    var previous: Node?
    if q["ref"] != nil {
      guard let ref = q["ref"] as? String, let node = references[ref],
        HandScope.controls.contains(op)
      else {
        throw Problem("引用失效，请重新观察")
      }
      previous = node
    }
    let expected = q["expect"] as? String
    if q["expect"] != nil {
      try ensure(["press", "set"].contains(op) && expected?.isEmpty == false, "expect 需要精确的非空控件名称")
    }
    let key = token
    let epoch = revoke
    if op == "click", let via = q["via"] as? String { try ensure(["mouse","ax"].contains(via),"invalid_click_backend") }
    if op == "scroll", let via = q["via"] as? String {
      try ensure(["ax","wheel","line"].contains(via),"invalid_scroll_backend")
    }
    let screen = desktopEnabled ? try desktop() : nil
    let preferred = pinned
    var destination = inputTarget
    if let id = q["window"] as? UInt32 {
      if let screen { destination = try screen.resolve(id).target }
      else { try ensure(destination?.id == id, "window_not_shared") }
    } else if q["window"] != nil { throw Problem("invalid_window") }
    var routedFrame: CGRect?
    let lab = m.lab
    let originalScope = scope
    let bound = originalScope.directScope
    let backgroundPointer = bound == .background && lab == nil
      && ["click","move","scroll","flow"].contains(op) && q["via"] as? String != "ax"
    let pointerRoute: PointerRoute
    if let raw = q["pointerRoute"] {
      guard let value = raw as? String, let route = PointerRoute(rawValue: value),
            backgroundPointer else { throw Problem("background_pointer_required") }
      try ensure(route.available, "pointer_route_unavailable")
      pointerRoute = route
    } else { pointerRoute = backgroundPointer ? .backgroundDefault : .pid }
    var stale = false
    let strict = q["strict"] as? Bool ?? false
    try ensure(!strict || q["imageID"] != nil, "strict_requires_image")
    let geometry = m.previousGeometry
    let map: ImagePointMap?
    if q["imageID"] != nil || q["display"] != nil {
      guard let image = q["imageID"] as? String, ["click", "move", "scroll"].contains(op),
        let x = q["x"] as? Double, let y = q["y"] as? Double,
        q["display"] == nil || q["display"] is [Int],
        destination != nil || screen != nil || m.exercise
      else { throw Problem("invalid_image_point") }
      let mapping = try eye.mapping(image)
      let p = try mapping.point(
        x: x, y: y, display: q["display"] as? [Int], current: eye.current, geometry: m.geometryID,
        content: m.previousGeometry)
      input["x"] = p.0
      input["y"] = p.1
      map = mapping
    } else {
      map = nil
    }
    if let screen {
      let pointer = ["click","move","scroll"].contains(op)
      let explicit = q["window"] != nil ? destination : preferred
      if pointer && (map != nil || explicit == nil || q["desktop"] as? Bool == true) {
        guard let x = input["x"] as? Double, let y = input["y"] as? Double else { throw Problem("point_required") }
        let (w, local) = try screen.route(explicit, x:x, y:y)
        destination = w.target
        routedFrame = w.frame
        input["x"] = Double(local.x)
        input["y"] = Double(local.y)
      }
      guard let d = destination else { throw Problem("window_required") }
      let row = try screen.resolve(d.id)
      try ensure(row.target == d, "window_changed")
      if pointer, let u = input["x"] as? Double, let v = input["y"] as? Double {
        let point = CGPoint(x:row.frame.minX + row.frame.width*u, y:row.frame.minY + row.frame.height*v)
        try ensure(screen.frame.contains(point), "outside_display")
        routedFrame = row.frame
      }
    }
    try bound.checkBackgroundTarget(q, destination)
    let source = destination
    let expectedFrame = routedFrame
    func validate() throws {
      if let expected = q["expectedVersion"] as? String, dispatchAt == nil {
        try ensure(expected == self.eye.current?.id, "stale_image")
      }
      try ensure(
        self.token == key && self.revoke == epoch && self.m.running
          && CACurrentMediaTime() < deadline, "已撤销、超时或来源失效")
      if let map {
        stale = try map.validate(self.eye.current, geometry: self.m.geometryID, strict: strict)
      }
      if lab == nil {
        try bound.check(op, front: source.map { NSWorkspace.shared.frontmostApplication?.processIdentifier == $0.pid })
        try ensure(self.scope == originalScope, "scope_mismatch")
        try ensure(
          self.armed && self.online && self.writer == client
            && (screen != nil || self.m.selected?.windowID == source?.id), "请先为当前客户端授权")
      }
      if let version = q["revision"] as? Int { try ensure(self.m.revision == version, "视觉版本已过期") }
    }
    try validate()
    let flow = op == "flow" ? try Motion(id, q["steps"] as? [Object] ?? []) : nil
    if flow != nil {try ensure(lab == nil && source != nil,"window_required")}
    activeMotion = flow
    performing = true
    defer { performing = false; activeMotion = nil }
    remember(id, "pending")
    if lab != nil { dispatchAt = CACurrentMediaTime() }
    do {
      if let lab, m.exercise && op == "click" {
        try validate()
        try lab.click(input)
        remember(id, "dispatched")
      } else if let lab {
        let scan = try await inspectAX()
        let target = try scan.resolve(input, previous)
        if let expected {
          let exists = try scan.contains(expected)
          try ensure(!exists, "回执在操作前已存在")
        }
        input["name"] = target.item["name"]
        try validate()
        try lab.action(op, input)
        remember(id, "dispatched")
      } else {
        try await (flow == nil ? worker : motionWorker).call {
          guard let source else { throw Problem("window_required") }
          if let flow {
            let frame = try source.motionBounds()
            var route: WindowRoute?
            defer { try? route?.finish() }
            try flow.play(rect: frame, validate: {
              try DispatchQueue.main.sync { try validate() }
            }, beforeDown: { stroke in
              guard bound == .background else { return }
              if route == nil {
                let access = try? source.access()
                if let access { try ensure(access.rect == frame, "geometry_changed") }
                else if stroke == nil { return }
                route = WindowRoute(source, access)
              }
              try route?.prepare(stroke)
            }, post: { event in
              if dispatchAt == nil {
                dispatchAt = CACurrentMediaTime()
                DispatchQueue.main.sync { self.remember(id,"unknown") }
              }
              if bound == .foreground {
                event.post(tap: .cghidEventTap)
              } else {
                pointerRoute.post(event, pid: source.pid, window: source.id, rect: frame)
              }
            })
            try route?.finish()
            return
          }
          func beforePost() throws {
            try DispatchQueue.main.sync {
              try validate()
              if dispatchAt == nil { dispatchAt = CACurrentMediaTime() }
              self.remember(id, "unknown")
            }
          }
          if bound == .background && (op == "key" || op == "type") {
            let access = try? Access(source.pid, source.id, keyboardOnly:true)
            if let expectedFrame { try ensure(try source.motionBounds() == expectedFrame,"geometry_changed") }
            try source.keyboard(op, input, access: access, background: true, validate: beforePost)
            return
          }
          let access: Access?
          if backgroundPointer {
            access = op == "click" ? try? source.access() : nil
          } else {
            access = try source.access()
          }
          let frame = try access?.rect ?? source.motionBounds()
          if let expectedFrame { try ensure(expectedFrame == frame,"geometry_changed") }
          if map != nil && screen == nil {
            guard let c = geometry, c.count == 6,
              abs(frame.width * c[3] - frame.height * c[2]) <= 2 * max(frame.width, frame.height)
            else { throw Problem("ambiguous_geometry") }
          }
          if let access {
            if backgroundPointer, op == "click", input["via"] == nil, q["pointerRoute"] == nil,
              (input["button"] as? String ?? "left") == "left", (input["count"] as? Int ?? 1) == 1 {
              let point = try PointerInput(pid: source.pid, id: source.id, rect: frame).point(input)
              if try access.pressHit(point, validate: beforePost) {
                clickVia = "ax"
                return
              }
            }
            try access.action(op, input, previous: previous, background: bound == .background, scrollRoute: bound.scrollRoute(input["via"] as? String), pointerRoute: pointerRoute, validate: beforePost)
          } else {
            let pointer = PointerInput(pid:source.pid,id:source.id,rect:frame)
            try pointer.send(op,input,route:pointerRoute,scrollRoute:"pid") {
              try ensure(try source.motionBounds() == frame,"geometry_changed")
              try beforePost()
            }
          }
        }
        try ensure(token == key, "会话已变更")
        remember(id, "dispatched")
      }
      if screen != nil && epoch == revoke && pinned == nil && q["backgroundPID"] == nil { lastHit = source }
      let posted = CACurrentMediaTime()
      let dispatch = dispatchAt ?? posted
      actionSeq += 1
      actionTimes[id] = ["prepareMs":(dispatch-startedAt)*1000,"dispatchMs":(posted-dispatch)*1000,
                         "actionSeq":actionSeq,"contentAtReturn":content]
      awaitingFrame[id] = posted
      event("dispatch." + op, ["action_id":id])
    } catch {
      if let flow, token == key, (try? flow.update("flow-status",[:])["stopped"] as? Bool) == true {
        remember(id,"stopped")
        event("flow.stopped",["action_id":id])
        return ["action_id":id,"result":"stopped"]
      }
      if token == key && receipts[id] == "pending" { remember(id, "refused") }
      if token == key && receipts[id] == "unknown" {
        throw Problem("动作 " + id + " 结果未知，请核对后续状态 · " + error.localizedDescription)
      }
      throw error
    }
    if let expected {
      remember(id, "unknown")
      let until = min(
        deadline, CACurrentMediaTime() + min(10, max(0.05, q["timeout"] as? Double ?? 3)))
      while epoch == revoke && token == key && CACurrentMediaTime() < until && !Task.isCancelled {
        guard let scan = try? await inspectAX() else { break }
        if (try? scan.contains(expected)) == true && token == key && epoch == revoke
          && CACurrentMediaTime() < until
        {
          remember(id, "verified")
          break
        }
        await pause(until: until, fallback: 0.12)
      }
    }
    try ensure(token == key, "会话已变更")
    var response: Object = ["result": receipts[id] ?? "unknown", "action_id": id]
    response["timing"] = actionTimes[id]
    if let source { response["window"] = source.id }
    if let flow {
      response["flow"] = try flow.update("flow-status",[:])
      response["via"] = bound == .foreground ? "system" : pointerRoute.rawValue
    }
    if op == "click" { response["via"] = clickVia }
    if op == "scroll" {
      response["via"] = q["via"] as? String ?? "wheel"
      response["route"] = bound.scrollRoute(q["via"] as? String)
    }
    if backgroundPointer && clickVia != "ax" {
      response[op == "flow" ? "pointerRoute" : "route"] = pointerRoute.rawValue
    }
    if map != nil { response["stale"] = stale }
    return response
  }
  @MainActor private func execute(_ list: [Object], _ w: Work, _ depth: Int) async throws {
    try ensure(depth <= 6 && list.count <= 64, "行为树过大")
    for step in list {
      try guardWork(w)
      w.steps += 1
      try ensure(w.steps <= 256, "作业步数超限")
      let op = step["op"] as? String ?? ""
      switch op {
      case "await_arm":
        try ensure(m.live && m.lab == nil, "请选择实际目标窗口")
        try request(w.client)
        while !armed {
          try guardWork(w)
          await pause(until: w.deadline, fallback: 0.5)
        }
        try await Task.sleep(nanoseconds: 250_000_000)
      case "wait", "verify", "race":
        let t = CACurrentMediaTime()
        let limit = t + min(120, max(0.01, step["timeout"] as? Double ?? 10))
        let alternatives = op == "race" ? (step["cases"] as? [Object] ?? []) : [step]
        try ensure((1...8).contains(alternatives.count), "条件数量超限")
        loop: while true {
          try guardWork(w)
          try ensure(CACurrentMediaTime() < limit, "等待超时")
          for a in alternatives {
            let ok: Bool
            do { ok = try await condition(a, t) } catch is Uncertain where op == "wait" { break }
            try guardWork(w)
            try ensure(CACurrentMediaTime() < limit, "观察结果过期")
            if ok {
              if let child = a["then"] as? [Object] { try await execute(child, w, depth + 1) }
              break loop
            }
          }
          if op == "verify" { throw Problem("验证失败") }
          let pixelOnly = alternatives.allSatisfy { $0["changed"] != nil || $0["text"] != nil }
          await pause(until: min(limit, w.deadline), fallback: pixelOnly ? 0.5 : 0.03)
        }
      case "if":
        let ok = try await condition(step, CACurrentMediaTime())
        try await execute(step[ok ? "then" : "else"] as? [Object] ?? [], w, depth + 1)
      case "repeat":
        let times = step["times"] as? Int ?? 0
        try ensure((1...20).contains(times), "循环上限 20")
        for _ in 0..<times { try await execute(step["steps"] as? [Object] ?? [], w, depth + 1) }
      case "halt": throw Problem("条件中断")
      case "sleep":
        let delay = step["ms"] as? Int ?? -1
        try ensure((0...5000).contains(delay), "休眠超限")
        try await Task.sleep(nanoseconds: UInt64(delay) * 1_000_000)
      default:
        if let expected = step["require"] as? Object {
          let yes = try await condition(expected, CACurrentMediaTime())
          try guardWork(w)
          try ensure(yes, "前置条件变化")
        }
        let response = try await perform(step, client: w.client, deadline: w.deadline)
        if step["expect"] != nil && response["result"] as? String != "verified" {
          throw Problem("结果未知，禁止自动重放")
        }
        try await Task.sleep(nanoseconds: 20_000_000)
      }
    }
  }
  @MainActor func run(_ list: [Object], _ timeout: Double = 30, client: String = "") throws
    -> String
  {
    try ensure(
      !performing && !list.isEmpty && !steps.contains { $0.state == "running" }, "已有作业或行为树为空")
    let w = Work(token, min(300, max(0.05, timeout)), seq)
    w.client = client
    steps = Array((steps + [w]).suffix(24))
    lastJob = w.id + " · 执行中"
    event("job.start")
    DispatchQueue.main.asyncAfter(deadline: .now() + max(0, w.deadline - CACurrentMediaTime())) {
      [weak self, weak w] in
      guard let self, let w, w.state == "running", w.token == self.token else { return }
      self.revoke += 1
      self.wake()
      if !self.armed && self.requested == w.client { self.disarm() }
      w.state = "failed"
      w.message = "作业超时"
      w.task?.cancel()
      self.lastJob = w.id + " · 作业超时"
      self.event("job.timeout")
    }
    w.task = Task { @MainActor [weak self, weak w] in
      guard let self, let w else { return }
      defer {
        w.task = nil
        if w.token == self.token && !self.armed && self.requested == w.client && !w.client.isEmpty {
          self.disarm()
        }
      }
      do {
        try await self.execute(list, w, 0)
        try self.guardWork(w)
        w.state = "done"
      } catch {
        if w.state != "running" || w.token != self.token { return }
        w.state = "failed"
        w.message = error.localizedDescription
      }
      self.event("job." + w.state)
      self.lastJob = w.id + " · " + w.state + " " + w.message
    }
    return w.id
  }
  @MainActor private func vision(_ q: Object, _ op: String) async throws -> Object {
    let key = token
    let generation = captureEpoch
    let id = q["subscription"] as? String
    if op == "next" || op == "unsubscribe" {
      guard let id else { throw Problem("missing_subscription") }
      if op == "next", let ms = q["waitMs"] as? Int {
        try await eye.waitForEvent(id, since: q["since"] as? Int ?? 0, ms: ms)
        try ensure(token == key && generation == captureEpoch && !suspended,"session_changed")
      }
      return try eye.poll(id, since: q["since"] as? Int ?? 0, remove: op == "unsubscribe")
    }
    if q["subscription"] != nil && id == nil { throw Problem("invalid_subscription") }
    guard let s = m.canvas, m.processed > 0 else { throw Problem("no_frame") }
    if id == nil {
      let end = CACurrentMediaTime() + 0.15
      while s.writing && CACurrentMediaTime() < end { try await Task.sleep(nanoseconds: 1_000_000) }
      try ensure(!s.writing, "busy")
    }
    try ensure(
      token == key && generation == captureEpoch && m.canvas === s && !suspended, "session_changed")
    if op == "subscribe" {
      try ensure(id == nil, "invalid_subscription")
      return try eye.subscribe(region(q, s), q)
    }
    let ticket = try id.map { try eye.get($0) }
    let area: Box
    if let ticket, q["rect"] == nil { area = ticket.box } else { area = try region(q, s) }
    return try await eye.image(s, area, ticket, q)
  }

  @MainActor func handle(_ q: Object) async throws -> Object {
    let op = q["op"] as? String ?? ""
    if op == "status" { return status() }
    try ensure(q["session"] as? String == version, "请绑定当前会话")
    if suspended {
      let backgroundRequest = op == "request" && ["background","automatic"].contains(q["scope"] as? String ?? "")
        && paired(q["client"] as? String ?? "")
      if !backgroundRequest && !["visual-pair", "visual-check", "visual-close", "visual-forget",
        "cancel", "receipt", "jobs", "release", "hand-status"].contains(op) {
        throw Problem("suspended")
      }
    }
    if let observed = q["captureEpoch"] as? Int {
      try ensure(observed == captureEpoch, "capture_changed")
    }
    switch op {
    case "visual-pair","visual-check","visual-close","visual-forget":
      guard let id=q["token"] as? String,UUID(uuidString:id) != nil,online,m.live || m.exercise else {throw Problem("window_required")}
      if op=="visual-pair" && visualToken.isEmpty {
        guard let label=q["label"] as? String,!label.isEmpty,label.count<=220,
          !label.unicodeScalars.contains(where:{CharacterSet.controlCharacters.contains($0)}) else {throw Problem("invalid_label")}
        if let helperToken {try ensure(helperToken==id,"pair_mismatch")}
        helperClient=UUID().uuidString
        visualToken=id
        visualRequest=label
        visualGranted=true
      }
      try ensure(visualToken==id,"pair_expired_or_busy")
      if op=="visual-forget" {disarm()}
      if op=="visual-close"{disarm();resetPair()}
      let exact = op == "visual-check" && scope == .automatic && front == true
        && inputTarget.map { WindowInput.isForeground($0) } == true
      return ["granted":visualGranted,"exactForeground":exact,"captureEpoch":captureEpoch,"suspended":suspended,"controlScope":armed && writer==helperClient ? scope.rawValue : "none","client":visualGranted ? helperClient:"","axTrusted":AXIsProcessTrusted(),"windowControl":canControl,"desktop":desktopEnabled,"window":inputTarget?.id as Any? ?? NSNull()]
    case "windows":
      try ensure(visualGranted, "pair_required")
      if q["catalog"] as? Bool == true, let display = m.sharedDisplay {
        var result = try windowCatalog(display: display)
        result["window"] = inputTarget?.id as Any? ?? NSNull()
        let r = CGDisplayBounds(display)
        result["display"] = [r.minX,r.minY,r.width,r.height]
        return result
      }
      let d = try desktop()
      return ["display":[d.frame.minX,d.frame.minY,d.frame.width,d.frame.height],
        "windows":d.windows.map { $0.info }, "window":inputTarget?.id as Any? ?? NSNull()]
#if GSH_TESTS
    case "finish-exercise":
      try ensure(m.exercise, "not_exercise")
      m.exerciseDone = true
      return ["finished": true]
#endif
    case "audio":
      try ensure(m.soundOn, "请在 Studio 中明确开启应用音频")
      return m.sound.pull(q["since"] as? Int ?? 0)
    case "events":
      let cursor = q["since"] as? Int ?? 0
      return [
        "seq": seq, "gap": cursor < seq - log.count,
        "events": log.filter { ($0["seq"] as? Int ?? 0) > cursor },
      ]
    case "subscribe", "next", "unsubscribe", "image":
      return try await vision(q, op)
    case "snapshot":
      var request = q
      request["delivery"] = "base64"
      return try await vision(request, "image")
    case "ocr": return try await read(q)
    case "ax", "see": return try await see(q, fallback: op == "see")
    case "request", "hand-status", "release":
      let client = q["client"] as? String ?? ""
      var windowReady: Bool?
      if op == "request" {
        guard let wanted = HandScope(rawValue: q["scope"] as? String ?? "legacy") else {
          throw Problem("invalid_scope")
        }
        if desktopEnabled {
          try ensure(visualGranted && client == helperClient, "use_vision_control")
          let d = try desktop()
          var next: Destination?
          if let id = q["window"] as? UInt32 { next = try d.resolve(id).target }
          else if q["window"] != nil { throw Problem("invalid_window") }
          if wanted == .foreground && next == nil { throw Problem("foreground_window_required") }
          if scope != wanted || next != pinned {
            disarm()
            retarget(next)
          }
        } else if q["window"] != nil {
          try ensure(q["window"] as? UInt32 == m.selected?.windowID, "window_not_shared")
        }
        if wanted == .automatic {
          try ensure(!desktopEnabled && paired(client) && inputTarget != nil, "window_required")
        }
        try request(client, scope: wanted)
        if wanted == .foreground && armed && paired(client) {
          windowReady = await focusRequestedWindow(client)
        }
      }
      let own = !client.isEmpty && client == requested
      if op == "release" {
        try ensure(own, "not_paired")
        disarm()
        return ["released": true]
      }
      return [
        "pairing": own ? pairing : "", "untilDisconnect":own && armed,"permissionProcess":Bundle.main.bundleIdentifier ?? "",
        "granted": own && armed,
        "scope": own ? scope.rawValue : "none",
        "remainingMs": own && armed ? -1 : 0,
        "desktop":desktopEnabled, "window":inputTarget?.id as Any? ?? NSNull(), "autoTarget":desktopEnabled && pinned == nil,
        "windowReady": windowReady as Any? ?? NSNull(), "targetFront": front as Any? ?? NSNull(), "axTrusted": AXIsProcessTrusted(),
      ]
    case "input":
      guard let via = q["via"] as? String, scope.permitsInput(via) else { throw Problem("invalid_via") }
      let system = via == "system"
      guard !desktopEnabled, armed, writer == q["client"] as? String,
            paired(writer), let target = inputTarget else { throw Problem("control_required") }
      guard let body = q["event"] as? Object, let id = q["action_id"] as? String,
            (1...96).contains(id.utf8.count), receipts[id] == nil else { throw Problem("invalid_action_id") }
      if let expected = q["expectedVersion"] as? String {
        try ensure(expected == eye.current?.id, "stale_image")
      }
      let release = body["op"] as? String == "releaseAll"
      try ensure(!performing || release, "input_busy")
      if windowInput?.target != target {
        windowInput?.releaseAll()
        windowInput = WindowInput(target, system: system)
      }
      if let old = windowInput, old.system != system {
        try ensure(!old.held && !performing, "input_route_held")
        windowInput = WindowInput(target, system: system)
      }
      guard let input = windowInput else { throw Problem("window_required") }
      if !release { performing = true }
      defer { if !release { performing = false } }
      let generation = revoke
      remember(id,"pending")
      do {
        var reply = try await input.send(body)
        try ensure(generation == revoke && inputTarget == target, "window_changed")
        remember(id,"dispatched")
        reply["action_id"] = id
        if body["op"] as? String != "state" {
          actionSeq += 1
          event("dispatch.input",["action_id":id])
        }
        return reply
      } catch {
        input.releaseAll()
        if generation == revoke { remember(id,"unknown") }
        throw error
      }
    case "flow-stop","flow-status","flow-patch","flow-aim":
      guard let flow=activeMotion, q["action_id"] as? String == flow.id,
        armed, writer == q["client"] as? String else {throw Problem("no_active_flow")}
      let result = try flow.update(op,q)
      if op != "flow-status" {event(op,result)}
      return result
    case "receipt":
      guard let id = q["action_id"] as? String, let state = receipts[id] else {
        throw Problem("无记录或已过期")
      }
      return ["action_id": id, "result": state, "timing": actionTimes[id] ?? [:]]
    case "focus":
      guard let s = m.canvas else { throw Problem("无画布") }
      let b = try region(q, s)
      m.policy.region = CGRect(
        x: Double(b.x) / Double(s.w), y: Double(b.y) / Double(s.h),
        width: Double(b.w) / Double(s.w), height: Double(b.h) / Double(s.h))
    case "run":
      return [
        "id": try run(
          q["steps"] as? [Object] ?? [], q["timeout"] as? Double ?? 30,
          client: q["client"] as? String ?? "")
      ]
    case "jobs": return ["jobs": steps.map { $0.result }]
    case "cancel":
      if let id = q["id"] as? String { try ensure(steps.last?.id == id, "作业已经更换") }
      if armed { disarm() } else { cancel() }
    default:
      try ensure(!steps.contains { $0.state == "running" }, "作业持有写权限")
      return try await perform(
        q, client: q["client"] as? String ?? "", deadline: CACurrentMediaTime() + 15)
    }
    return status()
  }
}
