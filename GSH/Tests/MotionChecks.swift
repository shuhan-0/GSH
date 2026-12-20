import AppKit

func motionChecks() throws {
  let rect = CGRect(x: -1200, y: 90, width: 1000, height: 500)
  let pointer = PointerInput(pid: getpid(), id: 1, rect: rect)
  let center = try pointer.point(["x":0.5,"y":0.5])
  try ensure(center == CGPoint(x:-700,y:340), "window-relative point")
  try ensure(PointerRoute.backgroundDefault == (PointerRoute.localPID.available ? .localPID : .pid),
             "default local pointer route")
  for bad in [-1.0,1.0,Double.nan,Double.infinity] {
    try ensure((try? pointer.point(["x":bad,"y":0.5])) == nil, "invalid coordinate accepted")
  }
  print("PASS background pointer default and unit coordinates")
  let begin: Object = ["op": "down", "x": 0.25, "y": 0.2]
  let end: Object = ["op": "up"]
  let move: Object = ["op": "move", "x": 0.75, "y": 0.5, "ms": 35.0]
  let flow = try Motion("test", [begin, move, end])
  var events = [CGEvent]()
  var patch = false
  try flow.play(
    rect: rect, validate: {},
    post: { e in
      events.append(e)
      if events.count == 1 {
        let q: Object = [
          "from": 1, "version": 0, "steps": [["op": "move", "x": 0.9, "y": 0.5, "ms": 40.0], end],
        ]
        patch =
          (try? flow.update("flow-patch", q)) != nil && (try? flow.update("flow-patch", q)) == nil
      }
    })
  try ensure(
    patch && events.first?.type == .leftMouseDown && events.last?.type == .leftMouseUp
      && events.contains { $0.type == .leftMouseDragged }, "patch/drag")
  try ensure(events.last?.location == CGPoint(x: -300, y: 340), "normalized point")
  let tracking = try Motion(
    "track", [begin, ["op": "move", "x": 0.75, "y": 0.5, "ms": 150.0], end])
  var corrected = false
  try tracking.play(
    rect: rect, validate: {},
    post: { e in
      if e.type == .leftMouseDragged && !corrected {
        let q: Object = ["step": 1, "version": 0, "x": 0.8, "y": 0.1]
        corrected =
          (try? tracking.update("flow-aim", q)) != nil
          && (try? tracking.update("flow-aim", q)) == nil
      }
      events.append(e)
    })
  try ensure(corrected && events.last?.location == CGPoint(x: -400, y: 140), "in-flight correction")
  let key: Object = ["op": "keyDown", "key": "a"]
  let up: Object = ["op": "keyUp", "key": "a"]
  for n in 0...3 {
    let f = try Motion("test", [key, begin, move, end, up])
    var log = [CGEventType]()
    if n == 0 { _ = try f.update("flow-stop", [:]) }
    do {
      try f.play(
        rect: rect, validate: {},
        post: { e in
          log.append(e.type)
          if log.count == n { _ = try? f.update("flow-stop", [:]) }
        })
      throw Problem("missing stop")
    } catch { try ensure(error.localizedDescription == "flow_stopped", "stop reason") }
    try ensure(
      log.filter { $0 == .leftMouseDown }.count == log.filter { $0 == .leftMouseUp }.count
        && log.filter { $0 == .keyDown }.count == log.filter { $0 == .keyUp }.count, "release")
    if n == 0 { try ensure(log.isEmpty, "early stop") }
  }
  try ensure(
    (try? Motion("bad", [begin])) == nil && (try? Motion("bad", [move, end])) == nil,
    "invalid sequence")
  let raw = Data(
    #"[{"op":"move","x":0,"y":0},{"op":"click","button":"middle"},{"op":"key","key":"cmd+a"},{"op":"scroll","dy":-25}]"#
      .utf8)
  let parsed = try JSONSerialization.jsonObject(with: raw) as! [Object]
  let seq = try Motion("test", parsed)
  var log = [CGEventType]()
  var prepared = 0
  try seq.play(rect: rect, validate: {}, beforeDown: { k in
    if k == nil {
      try ensure(log.last == .mouseMoved, "prepare before first mouseDown")
      return
    }
    try ensure(log.last == .otherMouseUp && k?.flags == .maskCommand, "prepare at keyDown")
    prepared += 1
  }, post: { log.append($0.type) })
  try ensure(prepared == 1, "one keyboard preparation")
  let cancel = try Motion("cancel", [key, up])
  do {
    try cancel.play(rect: rect, validate: {}, beforeDown: { _ in
      _ = try cancel.update("flow-stop", [:])
    }, post: { _ in log.append(.keyDown) })
    throw Problem("missed stop during preparation")
  } catch { try ensure(error.localizedDescription == "flow_stopped", "stop during preparation") }
  try ensure(
    log == [.mouseMoved, .otherMouseDown, .otherMouseUp, .keyDown, .keyUp, .scrollWheel], "sequence"
  )
  print("PASS native motion: dry events, correction, stale patch, cancellation and release")
}
