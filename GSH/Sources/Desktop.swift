import ScreenCaptureKit
import AppKit

struct Destination: Equatable {
  let pid: pid_t
  let id: CGWindowID
  init(_ pid: pid_t, _ id: CGWindowID) { self.pid = pid; self.id = id }
  init?(_ window: SCWindow?) {
    guard let w = window, let owner = w.owningApplication else { return nil }
    self.init(owner.processID, w.windowID)
  }
  func access() throws -> Access { try Access(pid, id) }
}

struct DesktopWindow {
  let target: Destination
  let frame: CGRect
  let name: String
  let onScreen: Bool
  init?(_ row: Object) {
    guard (row[kCGWindowLayer as String] as? NSNumber)?.intValue == 0,
      let pid = (row[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value,
      let id = (row[kCGWindowNumber as String] as? NSNumber)?.uint32Value,
      let bounds = row[kCGWindowBounds as String] as? NSDictionary,
      let rect = CGRect(dictionaryRepresentation: bounds), !rect.isEmpty,
      (row[kCGWindowAlpha as String] as? NSNumber)?.doubleValue != 0
    else { return nil }
    target = Destination(pid,id)
    frame = rect
    name = row[kCGWindowOwnerName as String] as? String ?? ""
    onScreen = row[kCGWindowIsOnscreen as String] as? Bool ?? false
  }
  var info: Object {
    ["window":target.id, "pid":target.pid, "app":name,
     "bounds":[frame.minX,frame.minY,frame.width,frame.height]]
  }
}

struct Desktop {
  let frame: CGRect
  let windows: [DesktopWindow] // front to back, Quartz points, top-left origin
  init(_ frame: CGRect, rows: [Object]) {
    self.frame = frame
    windows = rows.compactMap(DesktopWindow.init).filter { $0.onScreen && $0.frame.intersects(frame) }
  }
  init(display: CGDirectDisplayID) throws {
    guard CGDisplayIsActive(display) != 0,
      let rows = CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements], kCGNullWindowID) as? [Object]
    else { throw Problem("display_unavailable") }
    self.init(CGDisplayBounds(display), rows: rows)
  }
  func resolve(_ id: CGWindowID) throws -> DesktopWindow {
    guard let w = windows.first(where: { $0.target.id == id }) else { throw Problem("window_unavailable") }
    return w
  }
  func route(_ target: Destination?, x: Double, y: Double) throws -> (DesktopWindow, CGPoint) {
    try ensure((0..<1).contains(x) && (0..<1).contains(y), "outside_display")
    let point = CGPoint(x: frame.minX + x * frame.width, y: frame.minY + y * frame.height)
    guard let w = windows.first(where: { (target == nil || $0.target == target) && $0.frame.contains(point) })
    else { throw Problem(target == nil ? "no_window_at_point" : "outside_target") }
    return (w, CGPoint(x:(point.x-w.frame.minX)/w.frame.width, y:(point.y-w.frame.minY)/w.frame.height))
  }
}
