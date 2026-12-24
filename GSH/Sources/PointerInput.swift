import AppKit

// AX is optional for coordinate input. Frame and cursor use Quartz points.
struct PointerInput {
  let pid: pid_t
  let id: CGWindowID
  let rect: CGRect

  func point(_ input: Object) throws -> CGPoint {
    guard let x = input["x"] as? Double, let y = input["y"] as? Double, x >= 0, y >= 0, x < 1,
      y < 1
    else { throw Problem("坐标须在 [0,1)") }
    return CGPoint(x: rect.minX + rect.width * x, y: rect.minY + rect.height * y)
  }

  func send(
    _ op: String, _ input: Object, route pointerRoute: PointerRoute,
    scrollRoute: String, validate: () throws -> Void
  ) throws {
    try ensure(
      ["click", "scroll", "move"].contains(op) && input["via"] as? String != "ax", "invalid_pointer"
    )
    let p = try point(input)
    func direct(_ event: CGEvent) {
      event.flags = []
      event.location = p
      pointerRoute.post(event, pid: pid, window: id, rect: rect)
    }
    if op == "scroll" {
      let dx = input["dx"] as? Int ?? 0
      guard let horizontal = Int32(exactly: dx), let delta = input["delta"] as? Int,
        let amount = Int32(exactly: delta),
        let e = CGEvent(
          scrollWheelEvent2Source: nil, units: input["via"] as? String == "line" ? .line : .pixel,
          wheelCount: 2, wheel1: amount,
          wheel2: horizontal, wheel3: 0)
      else { throw Problem("invalid_scroll_int32") }
      try validate()
      if scrollRoute == "system" {
        e.flags = []
        e.location = p
        e.post(tap: .cghidEventTap)
      } else {
        direct(e)
      }
    } else {
      let button = input["button"] as? String ?? "left"
      let count = op == "click" ? (input["count"] as? Int ?? 1) : 1
      try ensure(["left", "right"].contains(button) && count > 0, "invalid_click")
      let right = button == "right"
      let pair: [CGEventType] =
        right ? [.rightMouseDown, .rightMouseUp] : [.leftMouseDown, .leftMouseUp]
      let types: [CGEventType] = op == "move" ? [.mouseMoved] : pair
      for index in 0..<count {
        let events = types.compactMap {
          CGEvent(
            mouseEventSource: nil, mouseType: $0, mouseCursorPosition: p,
            mouseButton: right ? .right : .left)
        }
        try ensure(events.count == types.count, "事件创建失败")
        try validate()
        for event in events {
          if op == "click" {
            event.setIntegerValueField(.mouseEventClickState, value: Int64(index + 1))
          }
          direct(event)
        }
      }
    }
  }
}
