import AppKit
import ScreenCaptureKit

final class Lab: NSObject, NSWindowDelegate, ExerciseWindow {
  let window = NSWindow(
    contentRect: NSRect(x: 70, y: 110, width: 560, height: 310), styleMask: [.titled, .closable],
    backing: .buffered, defer: false)
  let label = NSTextField(labelWithString: "READY")
  let field = NSTextField(string: "Report")
  let bar = NSProgressIndicator()
  let start = NSButton(), reset = NSButton(), block = NSButton()
  var stateChanged: ((String, String) -> Void)?
  var closed: (() -> Void)?
  var speed = 0.08
  var timer: Timer?
  var state: String { label.stringValue }
  override init() {
    super.init()
    window.title = "GSH · 练习窗口"
    window.isReleasedWhenClosed = false
    window.delegate = self
    window.appearance = NSAppearance(named: .darkAqua)
    let view = window.contentView!
    let title = NSTextField(labelWithString: "GSH   /   LOCAL EXPORT TEST")
    title.textColor = .systemTeal
    title.font = .monospacedSystemFont(ofSize: 13, weight: .bold)
    title.frame = NSRect(x: 26, y: 256, width: 490, height: 24)
    view.addSubview(title)
    label.font = .monospacedSystemFont(ofSize: 38, weight: .bold)
    label.frame = NSRect(x: 26, y: 181, width: 500, height: 60)
    view.addSubview(label)
    field.frame = NSRect(x: 26, y: 130, width: 508, height: 30)
    view.addSubview(field)
    bar.frame = NSRect(x: 26, y: 94, width: 508, height: 16)
    bar.isIndeterminate = false
    bar.minValue = 0
    bar.maxValue = 10
    view.addSubview(bar)
    for (i, b) in [start, reset, block].enumerated() {
      b.title = ["Start", "Reset", "Interrupt"][i]
      b.bezelStyle = .rounded
      b.frame = NSRect(x: 20 + i * 175, y: 22, width: 165, height: 40)
      b.target = self
      b.action = #selector(pressed(_:))
      view.addSubview(b)
    }
  }
  @objc func pressed(_ sender: NSButton) {
    let before = state
    defer { if state != before { stateChanged?(before, state) } }
    timer?.invalidate()
    if sender === reset {
      label.stringValue = "READY"
      bar.doubleValue = 0
      start.isEnabled = true
    }
    if sender === block {
      label.stringValue = "BLOCKED"
      start.isEnabled = false
    }
    if sender === start {
      label.stringValue = "RUNNING"
      start.isEnabled = false
      bar.doubleValue = 0
      timer = Timer.scheduledTimer(withTimeInterval: speed, repeats: true) { [weak self] t in
        guard let self else {
          t.invalidate()
          return
        }
        self.bar.increment(by: 1)
        if self.bar.doubleValue >= 10 {
          let before = self.state
          self.label.stringValue = "DONE"
          self.stateChanged?(before, self.state)
          t.invalidate()
        }
      }
    }
  }
  func action(_ op: String, _ args: Object) throws {
    let name = args["name"] as? String
    if op == "press", let b = [start, reset, block].first(where: { $0.title == name }), b.isEnabled
    {
      b.sendAction(b.action!, to: self)
    } else if op == "set", name == "Filename", let text = args["text"] as? String, text.count <= 180
    {
      field.stringValue = text
    } else {
      throw Problem("练习窗口仅支持 Start、Reset、Interrupt 和 Filename")
    }
  }
  func items() -> [Object] {
    var result: [Object] = [
      ["name": "Filename", "value": field.stringValue, "role": "text", "enabled": true],
      ["name": state, "role": "status"],
    ]
    for b in [start, reset, block] {
      result.append(["name": b.title, "enabled": b.isEnabled, "role": "button"])
    }
    return result
  }
  func windowWillClose(_ notification: Notification) {
    timer?.invalidate()
    closed?()
  }
}
extension Inspector {
  @MainActor func practice() async throws {
    guard #available(macOS 14.4, *) else { throw Problem("练习窗口需要 macOS 14.4") }
    stop("正在准备练习窗口")
    let token = UUID()
    labToken = token
    let l = Lab()
    if backgroundCheck {
      l.window.ignoresMouseEvents = true
      l.window.orderBack(nil)
    } else {
      l.window.orderFront(nil)
    }
    do {
      try await Task.sleep(nanoseconds: 300_000_000)
      let owned = try await SCShareableContent.currentProcess
      guard token == labToken,
        let w = owned.windows.first(where: { Int($0.windowID) == l.window.windowNumber })
      else { throw Problem("练习窗口已关闭") }
      start(SCContentFilter(desktopIndependentWindow: w))
      lab = l
      l.stateChanged = { [weak self, weak l] old, new in
        guard let self, self.lab === l, self.shell.online, !self.shell.suspended else { return }
        self.shell.event("lab.state", ["from": old, "to": new])
      }
      l.closed = { [weak self] in
        self?.lab = nil
        self?.stop("练习窗口已关闭")
      }
    } catch {
      l.window.close()
      throw error
    }
  }
}
