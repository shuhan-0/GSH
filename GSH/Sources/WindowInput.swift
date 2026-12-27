import AppKit

// One virtual cursor and held set per selected window. Never post to a global tap.
final class WindowInput {
  let target: Destination
  private var position = CGPoint(x: 0.5, y: 0.5)
  private var located = false
  private var buttons = [Int]()
  private var keys = [String]()
  private var generation = 0
  init(_ target: Destination) { self.target = target }

  // macOS virtual key codes are physical locations, independent of keyboard layout.
  static let codes: [String: CGKeyCode] = {
    var map: [String: CGKeyCode] = [
      "Backspace":51,"Tab":48,"Enter":36,"Escape":53,"Space":49,"Delete":117,
      "ShiftLeft":56,"ShiftRight":60,"ControlLeft":59,"ControlRight":62,
      "AltLeft":58,"AltRight":61,"MetaLeft":55,"MetaRight":54,
      "ArrowLeft":123,"ArrowRight":124,"ArrowUp":126,"ArrowDown":125,
      "Home":115,"End":119,"PageUp":116,"PageDown":121,
      "Semicolon":41,"Equal":24,"Comma":43,"Minus":27,"Period":47,"Slash":44,
      "Backquote":50,"BracketLeft":33,"Backslash":42,"BracketRight":30,"Quote":39,
      "NumpadMultiply":67,"NumpadAdd":69,"NumpadSubtract":78,"NumpadDecimal":65,
      "NumpadDivide":75,"NumpadEnter":76
    ]
    for c in "ABCDEFGHIJKLMNOPQRSTUVWXYZ" { map["Key"+String(c)] = try? Stroke.parse(String(c)).code }
    for i in 0...9 { map["Digit"+String(i)] = try? Stroke.parse(String(i)).code }
    for (i,c) in [82,83,84,85,86,87,88,89,91,92].enumerated() { map["Numpad"+String(i)] = CGKeyCode(c) }
    for (i,c) in [122,120,99,118,96,97,98,100,101,109,103,111,105,107,113,106,64,79,80,90].enumerated() {
      map["F"+String(i+1)] = CGKeyCode(c)
    }
    return map
  }()
  private var flags: CGEventFlags {
    var f: CGEventFlags = []
    for k in keys {
      if k.hasPrefix("Shift") { f.insert(.maskShift) }
      if k.hasPrefix("Control") { f.insert(.maskControl) }
      if k.hasPrefix("Meta") { f.insert(.maskCommand) }
      if k.hasPrefix("Alt") { f.insert(.maskAlternate) }
    }
    return f
  }
  private func key(_ k: String, _ down: Bool) throws {
    guard let code = Self.codes[k] else { throw Problem("unsupported_key") }
    try ensure(keys.contains(k) != down, down ? "key_held" : "key_not_held")
    guard let e = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down) else { throw Problem("key_event_failed") }
    if down { keys.append(k) } else { keys.removeAll { $0 == k } }
    e.flags = flags
    if (54...62).contains(code) { e.type = .flagsChanged }
    e.postToPid(target.pid)
  }
  private func location(_ r: CGRect) -> CGPoint {
    CGPoint(x:r.minX + position.x*r.width, y:r.minY + position.y*r.height)
  }
  private func pointer(_ op: String, _ b: Int, _ frame: CGRect, count: Int = 1, delta: CGPoint = .zero) throws {
    try ensure((1...5).contains(b), "unsupported_button")
    let types: [CGEventType] = b == 1 ? [.leftMouseDown,.leftMouseUp,.leftMouseDragged] :
      b == 3 ? [.rightMouseDown,.rightMouseUp,.rightMouseDragged] : [.otherMouseDown,.otherMouseUp,.otherMouseDragged]
    let type = op == "down" ? types[0] : op == "up" ? types[1] : buttons.isEmpty ? .mouseMoved : types[2]
    let index = [0,0,2,1,3,4][b]
    guard let e = CGEvent(mouseEventSource:nil,mouseType:type,mouseCursorPosition:location(frame),
                          mouseButton:b == 1 ? .left : b == 3 ? .right : .center) else { throw Problem("mouse_event_failed") }
    e.flags = flags
    e.setIntegerValueField(.mouseEventButtonNumber,value:Int64(index))
    e.setIntegerValueField(.mouseEventClickState,value:Int64(count))
    e.setIntegerValueField(.mouseEventDeltaX,value:Int64(delta.x.rounded()))
    e.setIntegerValueField(.mouseEventDeltaY,value:Int64(delta.y.rounded()))
    PointerRoute.backgroundDefault.post(e,pid:target.pid,window:target.id,rect:frame)
    if op == "down" { buttons.append(b) }
    if op == "up" { buttons.removeAll { $0 == b } }
  }
  func releaseAll() {
    generation += 1
    guard !keys.isEmpty || !buttons.isEmpty else { return }
    guard let r = try? target.motionBounds() else { buttons.removeAll(); keys.removeAll(); return }
    for b in buttons.reversed() { try? pointer("up",b,r) }
    for k in keys.reversed() { try? key(k,false) }
  }
  @MainActor func send(_ event: Object) async throws -> Object {
    let op = event["op"] as? String ?? ""
    let r = try target.motionBounds()
    let dx = event["dx"] as? Int ?? 0, dy = event["dy"] as? Int ?? 0
    let epoch = generation
    if ["down","up","click","scroll"].contains(op) {
      try ensure(located,"position_required")
    }
    switch op {
    case "state": break
    case "releaseAll": releaseAll()
    case "move", "moveBy":
      let start = position
      let x = op == "move" ? (event["x"] as? Double ?? -1) : start.x + CGFloat(dx)/r.width
      let y = op == "move" ? (event["y"] as? Double ?? -1) : start.y + CGFloat(dy)/r.height
      try ensure((0..<1).contains(x) && (0..<1).contains(y),"point_outside_window")
      let ms = event["durationMs"] as? Int ?? 0
      try ensure((0...15000).contains(ms),"invalid_duration")
      let begin = CACurrentMediaTime()
      while true {
        let t = ms == 0 ? 1.0 : min(1, (CACurrentMediaTime()-begin)*1000/Double(ms))
        try ensure(epoch == generation && (try target.motionBounds()) == r,"input_interrupted")
        let prior = position
        position = CGPoint(x:start.x+(x-start.x)*t,y:start.y+(y-start.y)*t)
        let delta = CGPoint(x:(position.x-prior.x)*r.width,y:(position.y-prior.y)*r.height)
        try pointer("move",buttons.last ?? 1,r,delta:delta)
        located = true
        if t >= 1 { break }
        try await Task.sleep(nanoseconds:8_000_000)
      }
    case "down","up","click":
      let b = event["button"] as? Int ?? 1
      let count = event["count"] as? Int ?? 1
      try ensure((1...2).contains(count),"invalid_click_count")
      try ensure(buttons.contains(b) == (op == "up"),op == "up" ? "button_not_held" : "button_held")
      if op == "click" {
        for n in 1...count { try pointer("down",b,r,count:n); try pointer("up",b,r,count:n) }
      } else { try pointer(op,b,r) }
    case "scroll":
      guard let a = Int32(exactly:dy), let b = Int32(exactly:dx), a != Int32.min, b != Int32.min,
        let e = CGEvent(scrollWheelEvent2Source:nil,units:.pixel,wheelCount:2,wheel1: -a,wheel2: -b,wheel3:0)
      else { throw Problem("invalid_scroll") }
      e.location = location(r)
      e.flags = flags
      PointerRoute.backgroundDefault.post(e,pid:target.pid,window:target.id,rect:r)
    case "key","keyDown","keyUp":
      guard let k = event["key"] as? String, let code = Self.codes[k] else { throw Problem("unsupported_key") }
      let route = WindowRoute(target,try? target.access())
      defer { try? route.finish() }
      try route.prepare(Stroke(code:code,flags:flags))
      if op != "keyUp" { try key(k,true) }
      if op != "keyDown" { try key(k,false) }
      try route.finish()
    case "text":
      try ensure(keys.isEmpty,"key_held")
      try target.keyboard("type",event,access:try? target.access(),background:true,validate:{})
    default: throw Problem("invalid_input_op")
    }
    var out: Object = ["via":"window","result":"dispatched","position":NSNull(),
                       "buttons":buttons,"heldKeys":keys]
    if located { out["position"] = [position.x,position.y] }
    if op == "state" {
      out["supportedKeys"] = Self.codes.keys.sorted()
      out["supportedButtons"] = [1,2,3,4,5]
      out["physicalCodes"] = true
      out["scanCodes"] = false
      out["virtualKeys"] = false
      out["relativeMotion"] = "windowPoints"
      out["modifierState"] = "window"
    }
    return out
  }
}
