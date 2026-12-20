import AppKit

// AX windows can have identical frames. Resolve the WindowServer identity when available.
private typealias WindowNumber = @convention(c) (AXUIElement, UnsafeMutablePointer<UInt32>) -> Int32
private let getWindowNumber = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "_AXUIElementGetWindow")
  .map { unsafeBitCast($0, to: WindowNumber.self) }

func axWindowID(_ window: AXUIElement) -> CGWindowID? {
  var id: UInt32 = 0
  guard getWindowNumber?(window, &id) == 0, id != 0 else { return nil }
  return id
}

// Target-process records only. Never change the system front application.
private struct WindowRecords {
  typealias Lookup = @convention(c) (pid_t, UnsafeMutableRawPointer) -> Int32
  typealias Post = @convention(c) (UnsafeRawPointer, UnsafePointer<UInt8>) -> Int32
  static let post = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_LAZY)
    .flatMap { dlsym($0, "SLPSPostEventRecordTo") }.map { unsafeBitCast($0, to: Post.self) }
  let serial: UInt64
  let post: Post
  init?(_ pid: pid_t) {
    var psn: UInt64 = 0
    guard ProcessInfo.processInfo.operatingSystemVersion.majorVersion >= 27,
      let post = Self.post,
      let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "GetProcessForPID"),
      unsafeBitCast(symbol, to: Lookup.self)(pid, &psn) == 0, psn != 0 else { return nil }
    serial = psn
    self.post = post
  }

  func send(_ id: CGWindowID, _ kind: UInt8, _ direction: UInt8 = 0) -> Bool {
    var bytes = [UInt8](repeating: 0, count: 248)
    bytes[4] = 248
    bytes[8] = kind
    withUnsafeBytes(of: id.littleEndian) { bytes.replaceSubrange(60..<64, with: $0) }
    if kind == 13 {
      bytes[138] = direction
    } else {
      bytes[58] = 16
      for i in 32..<48 { bytes[i] = 255 }
    }
    var psn = serial
    return post(&psn, bytes) == 0
  }

  func select(_ id: CGWindowID, activate: Bool) -> Bool {
    (!activate || send(id, 13, 1)) && send(id, 1) && send(id, 2)
  }
}

// One route per action or flow. Only the first input may change the logical key window.
// A later focus change belongs to the application or the user.
final class WindowRoute {
  private let target: Destination
  private let access: Access?
  private let app: AXUIElement
  private var binding: (records: WindowRecords, previous: CGWindowID?, wasFront: Bool)?
  private var started = false

  init(_ target: Destination, _ access: Access?) {
    self.target = target
    self.access = access
    app = access?.app ?? AXUIElementCreateApplication(target.pid)
    AXUIElementSetMessagingTimeout(app, 0.15)
  }

  private var active: Bool {
    NSWorkspace.shared.frontmostApplication?.processIdentifier == target.pid
  }
  private func number(_ window: AXUIElement?) -> CGWindowID? {
    guard let window else { return nil }
    if let access, CFEqual(window, access.window) { return target.id }
    return axWindowID(window)
  }
  private var owner: CGWindowID? {
    number(axElement(app, kAXFocusedWindowAttribute)
      ?? axElement(app, kAXFocusedUIElementAttribute).flatMap { axElement($0, kAXWindowAttribute) })
  }
  private func settled(_ id: CGWindowID) -> Bool {
    owner == id && number(axElement(app, kAXMainWindowAttribute)) == id
  }
  private func waitFor(_ id: CGWindowID, front: Bool) -> Bool {
    let until = CACurrentMediaTime() + 0.1
    repeat {
      if settled(id) { return true }
      usleep(2000)
    } while CACurrentMediaTime() < until && active == front
    return false
  }

  func prepare(_ stroke: Stroke?) throws {
    if let access { try access.guardWindow(false) }
    else {
      try ensure(AXIsProcessTrusted(), "control_unavailable")
      _ = try target.motionBounds()
    }
    if let binding {
      try ensure(active == binding.wasFront && settled(target.id), "key_window_changed")
      return
    }
    let first = !started
    started = true
    let front = active
    let current = owner
    let same = current == target.id
    if same && (front || stroke?.flags.contains(.maskCommand) == false) { return }
    if current == nil {
      if stroke == nil { return }
      let windows = axRead(app, kAXWindowsAttribute) as? [AXUIElement] ?? []
      if windows.count == 1 && number(windows[0]) == target.id { return }
    }
    // AXWindows omits off-Space windows. Address the captured ID directly,
    // then require the target app to report that ID before sending keys.
    guard first || same else { throw Problem("key_window_changed") }
    guard let records = WindowRecords(target.pid) else {
      try ensure(same || stroke == nil, "key_window_route_unavailable")
      return
    }
    let previous = current ?? number(axElement(app, kAXMainWindowAttribute))
    try ensure(!front || previous != nil, "key_window_unknown")
    try ensure(active == front, "key_window_changed")
    binding = (records, previous, front)
    try ensure(records.select(target.id, activate: !front)
      && waitFor(target.id, front: front) && active == front, "key_window_unavailable")
    try access?.guardWindow(false)
  }

  func finish() throws {
    guard let (records, previous, front) = binding else { return }
    binding = nil
    guard active == front else { return }
    // CGEvent and AppKit records use separate queues.
    usleep(24000)
    let current = owner
    guard active == front else { return }
    if !front { try ensure(records.send(target.id, 13, 2), "key_window_release_failed") }
    guard let previous, previous != target.id else { return }
    guard let current else { throw Problem("key_window_restore_failed") }
    guard current == target.id, (try? Destination(target.pid,previous).motionBounds()) != nil else { return }
    // Retry only the hand-back. Never resend a click or keystroke.
    for _ in 0...1 {
      guard active == front else { return }
      let selected = records.select(previous, activate: !front)
      guard active == front else { return }
      let ended = front || records.send(previous, 13, 2)
      if selected && ended && waitFor(previous, front: front) { return }
      guard active == front && settled(target.id) else { break }
    }
    throw Problem("key_window_restore_failed")
  }
}
