import AppKit
import ScreenCaptureKit

// WindowServer lists private backing windows too. Query the ordered windows
// of all Spaces in one call, without moving a window or changing Spaces.
// On systems without these symbols the public window list remains usable.
private func orderedWindows() -> Set<CGWindowID>? {
  typealias Connection = @convention(c) () -> Int32
  typealias Displays = @convention(c) (Int32) -> Unmanaged<CFArray>?
  typealias Query = @convention(c) (Int32, UInt32, CFArray, UInt32,
    UnsafePointer<UInt64>, UnsafePointer<UInt64>) -> Unmanaged<CFArray>?
  guard let lib = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_LAZY) else { return nil }
  defer { dlclose(lib) }
  guard let main = dlsym(lib,"SLSMainConnectionID"),
    let list = dlsym(lib,"SLSCopyManagedDisplaySpaces"),
    let query = dlsym(lib,"SLSCopyWindowsWithOptionsAndTags") else { return nil }
  let cid = unsafeBitCast(main, to: Connection.self)()
  guard let displays = unsafeBitCast(list, to: Displays.self)(cid)?.takeRetainedValue() as? [Object] else { return nil }
  let ids = displays.flatMap { $0["Spaces"] as? [Object] ?? [] }.compactMap { $0["ManagedSpaceID"] as? UInt64 }
  guard !ids.isEmpty else { return nil }
  var required: UInt64 = 0, excluded: UInt64 = 0
  let result = unsafeBitCast(query, to: Query.self)(cid, 0, ids as CFArray, 2, &required, &excluded)
  guard let windows = result?.takeRetainedValue() as? [CGWindowID], !windows.isEmpty else { return nil }
  return Set(windows)
}

// Metadata only. No capture, activation, or window titles.
func windowCatalog(window: CGWindowID? = nil, display: CGDirectDisplayID? = nil) throws -> Object {
  var count: UInt32 = 0
  try ensure(CGGetActiveDisplayList(0,nil,&count) == .success && count > 0,"display_unavailable")
  var ids = [CGDirectDisplayID](repeating:0,count:Int(count))
  try ensure(CGGetActiveDisplayList(count,&ids,&count) == .success,"display_unavailable")
  let displays: [Object] = ids.prefix(Int(count)).map { id in
    let r = CGDisplayBounds(id)
    return ["display":id,"main":id == CGMainDisplayID(),"bounds":[r.minX,r.minY,r.width,r.height]]
  }
  let options: CGWindowListOption = window == nil ? .optionAll : .optionIncludingWindow
  guard let rows = CGWindowListCopyWindowInfo(options.union(.excludeDesktopElements),window ?? kCGNullWindowID)
    as? [Object] else { throw Problem("catalog_unavailable") }
  let ordered = window == nil ? orderedWindows() : nil
  let windows = rows.compactMap { raw -> Object? in
    guard let w = DesktopWindow(raw), w.onScreen || ordered?.contains(w.target.id) != false else { return nil }
    var row = w.info
    row["onScreen"] = w.onScreen
    if let display { row["onDisplay"] = w.onScreen && CGDisplayBounds(display).intersects(w.frame) }
    row["displays"] = w.onScreen ? ids.prefix(Int(count)).filter { CGDisplayBounds($0).intersects(w.frame) } : []
    if let app = NSRunningApplication(processIdentifier:w.target.pid) {
      row["bundleID"] = app.bundleIdentifier
      if let name = app.bundleURL?.deletingPathExtension().lastPathComponent, name != w.name {
        row["appName"] = name
      }
    }
    return row
  }
  return ["windows":windows,"displays":displays,"screenAccess":CGPreflightScreenCaptureAccess()]
}

@MainActor func startSelected(_ model: Inspector, _ spec: String) async throws {
  guard #available(macOS 15.2, *) else {throw Problem("requires_macos_15_2")}
  try ensure(CGPreflightScreenCaptureAccess(),"screen_access_required")
  let parts = spec.split(separator:":")
  guard parts.count >= 2, let id = UInt32(parts[1]) else {throw Problem("invalid_source")}
  let content = try await SCShareableContent.excludingDesktopWindows(true,onScreenWindowsOnly:parts[0] != "window")
  if parts[0] == "window", parts.count == 3, let pid = Int32(parts[2]) {
    guard let w = content.windows.first(where:{$0.windowID == id && $0.owningApplication?.processID == pid && $0.windowLayer == 0}) else {throw Problem("window_unavailable")}
    model.start(SCContentFilter(desktopIndependentWindow:w))
    try ensure(model.selected?.windowID == id,"window_unavailable")
  } else if parts[0] == "display", parts.count == 2 {
    guard let d = content.displays.first(where:{$0.displayID == id}) else {throw Problem("display_unavailable")}
    model.start(SCContentFilter(display:d,excludingWindows:[]))
    try ensure(model.sharedDisplay == id,"display_unavailable")
  } else {throw Problem("invalid_source")}
  // ScreenCaptureKit can deliver a first frame and immediately suspend it.
  // Check the surface identity, not the number of frames (a static window may
  // produce just one). Never wait for motion or reset the timer for updates.
  let deadline = CACurrentMediaTime() + 7.5
  var candidate: Surface?
  var since = 0.0
  while CACurrentMediaTime() < deadline {
    try ensure(model.running,"capture_failed")
    if let surface = model.canvas, model.processed > 0 {
      if candidate !== surface {
        candidate = surface
        since = CACurrentMediaTime()
      } else if CACurrentMediaTime() - since >= 0.12 {
        model.shell.toggle()
        try ensure(model.shell.online,"socket_unavailable")
        return
      }
    } else { candidate = nil }
    try await Task.sleep(nanoseconds:20_000_000)
  }
  throw Problem("first_frame_timeout")
}
