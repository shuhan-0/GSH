import AppKit

// Scope is pinned while pairing and cannot be changed by an action.
enum HandScope: String {
  case background, foreground, legacy, automatic

  // Only event batches opt into foreground routing. Legacy commands stay directed.
  var directScope: HandScope { self == .automatic ? .background : self }
  func permitsInput(_ via: String) -> Bool {
    (via == "window" && directScope == .background) || (via == "system" && self == .automatic)
  }
  // A cooperative action is always addressed in the target window's own coordinates.
  func checkBackgroundTarget(_ request: Object, _ destination: Destination?) throws {
    guard request["backgroundPID"] != nil else { return }
    try ensure(self == .background, "scope_mismatch")
    guard let pid = request["backgroundPID"] as? Int32, pid > 0,
          let id = request["window"] as? UInt32, id > 0,
          destination == Destination(pid, id) else { throw Problem("window_changed") }
  }

  func scrollRoute(_ via: String?) -> String {
    if via == "ax" { return "ax" }
    return self == .foreground ? "system" : "pid"
  }
  static let controls = ["press", "set", "scroll-to"]
  static let direct = ["click", "move", "scroll", "type", "key", "flow"]
  func check(_ op: String, front: Bool?) throws {
    try ensure(Self.controls.contains(op) || Self.direct.contains(op), "unsupported_action")
    if self != .background && Self.direct.contains(op) {
      try ensure(front == true, "needs_foreground")
    }
  }
}

struct ImagePointMap {
  let mark: FrameMark, crop: Box, width: Int, height: Int
  let created = CACurrentMediaTime()
  func validate(_ current: FrameMark?, geometry: Int, strict: Bool = false) throws -> Bool {
    guard let now = current, now.session == mark.session, now.epoch == mark.epoch,
      now.width == mark.width, now.height == mark.height,
      now.geometry == mark.geometry, geometry == mark.geometry
    else { throw Problem("geometry_changed") }
    let stale = now.id != mark.id
    try ensure(!strict || !stale, "expired_image")
    return stale
  }

  func point(
    x: Double, y: Double, display: [Int]?, current: FrameMark?, geometry: Int, content: [Double]?
  ) throws -> (Double, Double) {
    _ = try validate(current, geometry: geometry)
    let d = display ?? [width, height]
    guard d.count == 2, d.allSatisfy({ (1...65536).contains($0) }),
      abs(Double(d[0] * height - d[1] * width)) <= Double(max(width, height)),
      x.isFinite, y.isFinite, x.rounded() == x, y.rounded() == y,
      x >= 0, y >= 0, x < Double(d[0]), y < Double(d[1])
    else { throw Problem("invalid_image_point") }
    let px = Double(crop.x) + (x + 0.5) * Double(crop.w) / Double(d[0])
    let py = Double(crop.y) + (y + 0.5) * Double(crop.h) / Double(d[1])
    guard let c = content, c.count == 6, c[0] >= 0, c[1] >= 0, c[2] > 0, c[3] > 0 else {
      throw Problem("ambiguous_geometry")
    }
    // Match the captured content including symmetric padding in canvas pixels.
    let w = Double(mark.width), h = Double(mark.height)
    let scales = [1.0, c[5], c[4], c[4] * c[5]]
    guard let scale = scales.first(where: {
      $0 > 0 && abs((2*c[0]+c[2]) * $0 - w) <= 1 && abs((2*c[1]+c[3]) * $0 - h) <= 1
    }) else { throw Problem("ambiguous_geometry") }
    let u = (px / scale - c[0]) / c[2]
    let v = (py / scale - c[1]) / c[3]
    try ensure(u >= 0 && u < 1 && v >= 0 && v < 1, "outside_content")
    return (u, v)
  }
}

struct Stroke {
  let code: CGKeyCode
  let flags: CGEventFlags
  static func parse(_ name: String) throws -> Stroke {
    var parts = name.lowercased().split(separator: "+", omittingEmptySubsequences: false).map(
      String.init)
    let codes: [String: CGKeyCode] = [
      "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11,
      "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19, "3": 20, "4": 21,
      "6": 22, "5": 23, "=": 24, "9": 25, "7": 26, "-": 27, "8": 28, "0": 29, "]": 30, "o": 31,
      "u": 32, "[": 33, "i": 34, "p": 35, "return": 36, "enter": 36, "l": 37, "j": 38, "'": 39,
      "k": 40, ";": 41, "\\": 42, ",": 43, "/": 44, "n": 45, "m": 46, ".": 47, "tab": 48,
      "space": 49, "`": 50, "delete": 51, "backspace": 51, "escape": 53, "esc": 53, "home": 115,
      "pageup": 116,
      "forwarddelete": 117, "end": 119, "pagedown": 121, "left": 123, "right": 124, "down": 125,
      "up": 126,
    ]
    guard let key = parts.popLast(), let code = codes[key] else { throw Problem("invalid_key") }
    let mods: [String: CGEventFlags] = [
      "cmd": .maskCommand, "shift": .maskShift, "opt": .maskAlternate, "ctrl": .maskControl,
    ]
    var flags: CGEventFlags = []
    for part in parts {
      guard let m = mods[part], !flags.contains(m) else { throw Problem("invalid_modifier") }
      flags.insert(m)
    }
    return Stroke(code: code, flags: flags)
  }
}
