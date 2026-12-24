import AppKit

// A single writer claims steps in order. A producer can replace the unclaimed tail.
final class Motion {
  struct Step {
    let op: String, point: CGPoint?, ms: Double, button: CGMouseButton, key: Stroke?, dx: Int32,
      dy: Int32
    init(_ q: Object) throws {
      op = q["op"] as? String ?? ""
      try ensure(
        ["move", "down", "up", "click", "wait", "scroll", "key", "keyDown", "keyUp"].contains(op),
        "invalid_motion_op")
      if q["x"] != nil || q["y"] != nil {
        guard let x = q["x"] as? Double, let y = q["y"] as? Double, (0..<1).contains(x),
          (0..<1).contains(y)
        else { throw Problem("invalid_point") }
        point = CGPoint(x: x, y: y)
      } else {
        point = nil
      }
      if op == "move" { try ensure(point != nil, "point_required") }
      ms = q["ms"] as? Double ?? 0
      try ensure(
        ms.isFinite && ms >= 0
          && (q["ms"] == nil || (["move", "wait"].contains(op) && q["ms"] is Double)),
        "invalid_duration")
      switch q["button"] as? String ?? "left" {
      case "left": button = .left
      case "right": button = .right
      case "middle": button = .center
      default: throw Problem("invalid_button")
      }
      key = op.hasPrefix("key") ? try Stroke.parse(q["key"] as? String ?? "") : nil
      guard let a = Int32(exactly: q["dx"] as? Int ?? 0),
        let b = Int32(exactly: q["dy"] as? Int ?? 0)
      else { throw Problem("invalid_scroll") }
      dx = a
      dy = b
      if op == "scroll" { try ensure(a != 0 || b != 0, "missing_scroll") }
    }
  }
  let id: String
  private var moving: Int?
  private var aim: CGPoint?
  private let lock = NSLock()
  private var list: [Step], next = 0, version = 0, stopped = false, ended = false
  init(_ id: String, _ steps: [Object]) throws {
    self.id = id
    list = try steps.map(Step.init)
    try Self.check(list)
  }
  static func check(_ steps: [Step]) throws {
    var button: CGMouseButton?
    var located = false
    var keys = Set<CGKeyCode>()
    try ensure(!steps.isEmpty, "empty_flow")
    for s in steps {
      if s.op == "move" && s.ms > 0 { try ensure(located, "initial_position_required") }
      if s.point != nil {
        try ensure(!s.op.hasPrefix("key") && s.op != "wait", "unexpected_point")
        located = true
      }
      if !s.op.hasPrefix("key") && s.op != "wait" { try ensure(located, "point_required") }
      switch s.op {
      case "down", "click":
        try ensure(button == nil, "button_held")
        if s.op == "down" { button = s.button }
      case "up":
        try ensure(button == s.button, "unmatched_up")
        button = nil
      case "keyDown": try ensure(keys.insert(s.key!.code).inserted, "key_held")
      case "key": try ensure(!keys.contains(s.key!.code), "key_held")
      case "keyUp": try ensure(keys.remove(s.key!.code) != nil, "unmatched_key_up")
      default: break
      }
    }
    try ensure(button == nil && keys.isEmpty, "missing_release")
  }
  func update(_ op: String, _ q: Object) throws -> Object {
    let patch = op == "flow-patch" ? try (q["steps"] as? [Object])?.map(Step.init) : nil
    return try lock.withLock {
      if op == "flow-aim" {
        guard !stopped, !ended, let active = moving, q["step"] as? Int == active,
          q["version"] as? Int == version
        else { throw Problem("stale_aim") }
        var target = q
        target["op"] = "move"
        aim = try Step(target).point
        version += 1
      }
      if op == "flow-patch" {
        guard !ended, !stopped, let from = q["from"] as? Int, from >= next, from <= list.count,
          q["version"] as? Int == version, let patch
        else { throw Problem("stale_patch") }
        let revised = Array(list.prefix(from)) + patch
        try Self.check(revised)
        list = revised
        version += 1
      }
      if op == "flow-stop" && !ended { stopped = true }
      return [
        "action_id": id, "version": version, "next": next, "count": list.count, "stopped": stopped,
        "ended": ended, "moving": moving ?? -1,
      ]
    }
  }
  func play(rect: CGRect, validate: () throws -> Void, beforeDown: (Stroke?) throws -> Void = { _ in }, post: (CGEvent) -> Void) throws {
    var p = CGPoint.zero
    var button: CGMouseButton?
    var keys = [Stroke]()
    func check() throws {
      try ensure(!lock.withLock { stopped }, "flow_stopped")
      try validate()
    }
    func mouse(_ type: CGEventType, _ b: CGMouseButton) throws -> CGEvent {
      guard
        let e = CGEvent(
          mouseEventSource: nil, mouseType: type, mouseCursorPosition: p, mouseButton: b)
      else { throw Problem("mouse_event_failed") }
      e.flags = []
      e.setIntegerValueField(.mouseEventClickState, value: 1)
      return e
    }
    func release(_ b: CGMouseButton) throws {
      post(try mouse(b == .left ? .leftMouseUp : b == .right ? .rightMouseUp : .otherMouseUp, b))
      button = nil
    }
    func keyboard(_ k: Stroke, _ down: Bool) throws {
      guard let e = CGEvent(keyboardEventSource: nil, virtualKey: k.code, keyDown: down) else {
        throw Problem("key_event_failed")
      }
      e.flags = k.flags
      post(e)
    }
    defer {
      if let b = button { try? release(b) }
      for k in keys.reversed() { try? keyboard(k, false) }
      lock.withLock { ended = true }
    }
    while true {
      try check()
      guard
        let s = lock.withLock({ () -> Step? in
          guard next < list.count && !stopped else {
            ended = true
            return nil
          }
          if list[next].op == "move" && list[next].ms > 0 { moving = next }
          defer { next += 1 }
          return list[next]
        })
      else {
        try ensure(!lock.withLock { stopped }, "flow_stopped")
        return
      }
      var origin = p
      var target =
        s.point.map { CGPoint(x: rect.minX + rect.width * $0.x, y: rect.minY + rect.height * $0.y) }
        ?? p
      if s.op == "move" || s.op == "wait" {
        let t = CACurrentMediaTime()
        let duration = s.ms / 1000
        var start = t
        while true {
          let remain = duration - (CACurrentMediaTime() - t)
          if remain > 0 { Thread.sleep(forTimeInterval: min(1 / 60, remain)) }
          try check()
          let now = CACurrentMediaTime()
          let done = now >= t + duration
          if let adjusted = lock.withLock({ () -> CGPoint? in
            if done { moving = nil }
            defer { aim = nil }
            return aim
          }) {
            origin = p
            start = now
            target = CGPoint(
              x: rect.minX + rect.width * adjusted.x, y: rect.minY + rect.height * adjusted.y)
          }
          let u = done ? 1 : min(1, (now - start) / (t + duration - start))
          if s.op == "move" {
            let k = u * u * (3 - 2 * u)
            p = CGPoint(
              x: origin.x + (target.x - origin.x) * k, y: origin.y + (target.y - origin.y) * k)
            let type: CGEventType =
              button == nil
              ? .mouseMoved
              : button == .left
                ? .leftMouseDragged : button == .right ? .rightMouseDragged : .otherMouseDragged
            post(try mouse(type, button ?? .left))
          }
          if u >= 1 { break }
        }
        continue
      }
      p = target
      if let k = s.key {
        if s.op != "keyUp" {
          try beforeDown(k)
          try check()
          try keyboard(k, true)
          keys.append(k)
        }
        if s.op != "keyDown" {
          try keyboard(k, false)
          keys.removeAll { $0.code == k.code }
        }
      } else if s.op == "scroll" {
        guard
          let e = CGEvent(
            scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2, wheel1: s.dy, wheel2: s.dx,
            wheel3: 0)
        else { throw Problem("wheel_failed") }
        e.location = p
        e.flags = []
        post(e)
      } else {
        let b = s.button
        if s.op != "up" {
          try beforeDown(nil)
          try check()
          post(
            try mouse(
              b == .left ? .leftMouseDown : b == .right ? .rightMouseDown : .otherMouseDown, b))
          button = b
        }
        if s.op != "down" { try release(b) }
      }
    }
  }
}

extension Destination {
  // A raw trajectory only needs WindowServer geometry, including for custom-drawn windows.
  func motionBounds() throws -> CGRect {
    guard let rows = CGWindowListCopyWindowInfo(.optionIncludingWindow, id) as? [Object],
      let row = rows.first, (row[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value == pid,
      let bounds = row[kCGWindowBounds as String] as? NSDictionary,
      let rect = CGRect(dictionaryRepresentation: bounds), !rect.isEmpty
    else { throw Problem("window_gone") }
    return rect
  }
}
