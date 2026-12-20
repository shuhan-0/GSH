import AppKit
import ScreenCaptureKit

// Opt-in integration check. Only enumerate this process and match our own fixture ID.
@available(macOS 14.4, *)
@MainActor func runWindowProbe(_ model: Inspector) async throws {
  let window = NSWindow(
    contentRect: NSRect(x: 48, y: 130, width: 480, height: 275),
    styleMask: [.titled], backing: .buffered, defer: false)
  window.title = "GSH · Capture fixture"
  window.isReleasedWhenClosed = false
  let label = NSTextField(labelWithString: "Capture check")
  label.font = .monospacedSystemFont(ofSize: 30, weight: .semibold)
  label.frame = NSRect(x: 32, y: 110, width: 412, height: 62)
  window.contentView?.addSubview(label)
  if backgroundCheck {
    window.ignoresMouseEvents = true
    window.orderBack(nil)
  } else {
    window.orderFront(nil)
  }
  defer {
    model.stop()
    window.close()
  }
  try await Task.sleep(nanoseconds: 400_000_000)
  let owned = try await SCShareableContent.currentProcess
  guard let target = owned.windows.first(where: { Int($0.windowID) == window.windowNumber })
  else { throw Problem("No current-process fixture") }
  model.start(SCContentFilter(desktopIndependentWindow: target))
  for i in 0..<50 {
    label.stringValue = "GSH  /  \(i)"
    try await Task.sleep(nanoseconds: 50_000_000)
  }
  guard model.processed >= 5, model.stats.changeRate > 0 else {
    throw Problem("window frames=\(model.processed) \(model.note)")
  }
  print(
    "PASS own window", model.shape, "frames", model.processed, "change %", model.stats.changeRate)
  model.policy.side = 32
  label.stringValue = "Rebuild"
  try await Task.sleep(nanoseconds: 800_000_000)
  guard model.processed > 0, model.canvas?.n == 32 else { throw Problem("rebuild failed") }
  model.stop()
  try await Task.sleep(nanoseconds: 150_000_000)
  guard model.canvas == nil, !model.live else { throw Problem("stop failed") }
  print("PASS reblock, stop and surface release")
}
