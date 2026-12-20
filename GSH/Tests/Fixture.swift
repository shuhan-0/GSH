import AppKit

// A separate process with its own window and event loop. The harness can advance
// the display stimulus. There is no backdoor for filling the field or pressing Export.
final class Fixture: NSObject {
  let window = NSWindow(
    contentRect: NSRect(x: 90, y: 110, width: 540, height: 270),
    styleMask: [.titled], backing: .buffered, defer: false)
  let label = NSTextField(labelWithString: "READY")
  let field = NSTextField(string: "")
  let button = NSButton()
  var truth = [String]()
  override init() {
    super.init()
    window.title = "GSH Test"
    window.appearance = NSAppearance(named: .aqua)
    let view = window.contentView!
    label.font = .monospacedSystemFont(ofSize: 48, weight: .bold)
    label.frame = CGRect(x: 30, y: 160, width: 480, height: 76)
    field.frame = CGRect(x: 30, y: 97, width: 480, height: 32)
    field.setAccessibilityLabel("Ticket")
    field.setAccessibilityIdentifier("Ticket")
    button.title = "Export"
    button.frame = CGRect(x: 30, y: 25, width: 150, height: 42)
    button.bezelStyle = .rounded
    button.target = self
    button.action = #selector(send)
    for control in [label, field, button] { view.addSubview(control) }
    if backgroundCheck {
      precondition(NSApp.activationPolicy() == .prohibited)
      window.ignoresMouseEvents = true
      window.orderBack(nil)
    } else {
      window.orderFront(nil)
    }
    window.display()
  }
  @objc func send() {
    label.stringValue = "DONE " + field.stringValue
    truth.append(field.stringValue)
    button.frame.origin.x = CGFloat.random(in: 30...330)
  }
  func respond(_ line: String) {
    print(line)
    fflush(stdout)
  }
  func run() {
    respond(String(window.windowNumber))
    DispatchQueue.global().async {
      while let line = readLine() {
        DispatchQueue.main.sync {
          if line == "advance" {
            self.label.stringValue = "TEST " + String(Int.random(in: 2000...9999))
            self.label.frame.origin.x = CGFloat.random(in: 25...70)
            self.window.display()
            self.respond("next")
          } else if line == "prompt" {
            self.button.title = "Confirm test"
            self.window.display()
            self.respond("shown")
          } else if line == "truth" {
            self.respond(self.label.stringValue)
          } else if line == "log" {
            self.respond(self.truth.joined(separator: ","))
          }
        }
      }
      DispatchQueue.main.async { NSApp.terminate(nil) }
    }
    NSApp.run()
  }
}

