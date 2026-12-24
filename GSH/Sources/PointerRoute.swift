import AppKit

// Resolve once per action. Never activate or repeat an event on another route.
enum PointerRoute: String {
  case pid, localPID = "local-pid", sky = "skylight"
  typealias Stamp = @convention(c) (CGEvent, CGPoint) -> Void
  typealias Submit = @convention(c) (pid_t, CGEvent) -> Void
  private static let library = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_LAZY | RTLD_LOCAL)
  private static let stamp = library.flatMap { dlsym($0,"CGEventSetWindowLocation") }
    .map { unsafeBitCast($0, to: Stamp.self) }
  private static let submit = library.flatMap { dlsym($0,"SLEventPostToPid") }
    .map { unsafeBitCast($0, to: Submit.self) }

  static var backgroundDefault: Self { localPID.available ? .localPID : .pid }

  var available: Bool {
    if self == .pid { return true }
    guard ProcessInfo.processInfo.operatingSystemVersion.majorVersion >= 27,
          Self.stamp != nil else { return false }
    return self != .sky || Self.submit != nil
  }

  func prepare(_ event: CGEvent, window: CGWindowID, rect: CGRect) {
    event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(window))
    event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(window))
    if self != .pid {
      // AppKit reads the event window separately from the two tracking IDs.
      event.setIntegerValueField(CGEventField(rawValue: 51)!, value: Int64(window))
      let p = event.location
      Self.stamp?(event, CGPoint(x: p.x - rect.minX, y: p.y - rect.minY))
    }
  }

  func post(_ event: CGEvent, pid: pid_t, window: CGWindowID, rect: CGRect) {
    if event.type == .keyDown || event.type == .keyUp {
      event.postToPid(pid)
      return
    }
    prepare(event, window: window, rect: rect)
    if self == .sky { Self.submit?(pid,event) }
    else { event.postToPid(pid) }
  }
}
