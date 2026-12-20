import AppKit
import WebKit

let dshHelper = false

// The child can address only its own parent and the two disposable test windows.
private func sender() throws {
  let parent = getppid()
  guard parent > 1, CGPreflightPostEventAccess(), AXIsProcessTrusted() else { exit(2) }
  while let line = readLine() {
    let parts = line.split(separator: " ")
    guard getppid() == parent, parts.count == 2, let id = UInt32(parts[0]) else { exit(3) }
    let a = try Access(parent, id, keyboardOnly: parts[1] == "text" || parts[1] == "key")
    let original = axElement(a.app, kAXFocusedWindowAttribute).flatMap(axWindowID)
    let check = { try ensure(getppid() == parent, "parent exited") }
    let point: Object = ["x": 0.5, "y": 0.76]
    var route = String(parts[1])
    switch route {
    case "text": try a.action("type", ["text": "中文🎯"], background: true, validate: check)
    case "key": try a.action("key", ["key": "a"], background: true, validate: check)
    case "click", "mouse":
      let position = try PointerInput(pid: parent, id: id, rect: a.rect).point(point)
      if route == "click", try a.pressHit(position, validate: check) {
        route = "ax"
      } else {
        route = "mouse"
        try a.action("click", point, background: true, pointerRoute: .backgroundDefault, validate: check)
      }
    default: exit(4)
    }
    let after = axElement(a.app, kAXFocusedWindowAttribute).flatMap(axWindowID)
    print(route, original == after ? "restored" : "changed")
    fflush(stdout)
  }
}

@MainActor private final class Window: NSWindow {
  var web: WKWebView?
  let editor = NSTextView(frame: CGRect(x: 20, y: 150, width: 300, height: 65))
  var hits = 0
  @objc func pressed() { hits += 1 }

  func setup(webKit: Bool) async throws {
    alphaValue = 0
    ignoresMouseEvents = true
    hasShadow = false
    collectionBehavior = [.transient, .ignoresCycle]
    orderBack(nil)
    if webKit {
      let config = WKWebViewConfiguration()
      config.websiteDataStore = .nonPersistent()
      let view = WKWebView(frame: contentView!.bounds, configuration: config)
      web = view
      contentView = view
      view.loadHTMLString("""
        <input id="field"><button style="position:absolute;inset:50% 0 0;width:100%" onclick="hits++">Test</button>
        <script>let hits=0;function reset(){field.value='';hits=0;field.focus()}</script>
        """, baseURL: nil)
      for _ in 0..<200 where view.isLoading { try await Task.sleep(nanoseconds: 10_000_000) }
      try ensure(!view.isLoading && makeFirstResponder(view), "web fixture")
    } else {
      let button = NSButton(title: "Test", target: self, action: #selector(pressed))
      button.frame = CGRect(x: 30, y: 50, width: 310, height: 36)
      contentView!.addSubview(button)
      contentView!.addSubview(editor)
      editor.isRichText = false
      editor.isAutomaticSpellingCorrectionEnabled = false
      editor.isAutomaticTextReplacementEnabled = false
      try ensure(makeFirstResponder(editor), "text fixture")
    }
  }
  func reset() async throws {
    if let web { _ = try await web.evaluateJavaScript("reset()") }
    else { hits = 0; editor.string = ""; editor.setSelectedRange(NSRange(location: 0, length: 0)) }
  }
  func state() async throws -> String {
    if let web { return try await web.evaluateJavaScript("field.value+'|'+hits") as! String }
    return editor.string + "|" + String(hits)
  }
}

@main enum Probe {
  @MainActor static func main() throws {
    if CommandLine.arguments.dropFirst().first == "send" {
      do { try sender() } catch { print("ERROR", error.localizedDescription); exit(1) }
      return
    }
    let app = NSApplication.shared
    _ = app.setActivationPolicy(.prohibited)
    try ensure(app.activationPolicy() == .prohibited, "activation policy")
    Task { @MainActor in
      do { try await run(app); exit(0) }
      catch { print("FAIL",error.localizedDescription); exit(1) }
    }
    app.run()
  }

  @MainActor static func run(_ app: NSApplication) async throws {
    let webKit = CommandLine.arguments.contains("--web")
    let windows = [120, 560].map { x in
      Window(contentRect: CGRect(x: x, y: 160, width: 380, height: 280),
        styleMask: .titled, backing: .buffered, defer: false)
    }
    for w in windows { try await w.setup(webKit: webKit) }
    try await Task.sleep(nanoseconds: 250_000_000)
    let input = Pipe(), output = Pipe(), child = Process()
    child.executableURL = Bundle.main.executableURL!
    child.arguments = ["send"]
    child.standardInput = input
    child.standardOutput = output
    try child.run()
    defer { try? input.fileHandleForWriting.close(); child.waitUntilExit() }
    let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
    var failures = 0
    let observer = NSWorkspace.shared.notificationCenter.addObserver(
      forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
    ) { note in
      let pid = (note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)?.processIdentifier
      precondition(pid != getpid() && pid != child.processIdentifier)
    }
    defer { NSWorkspace.shared.notificationCenter.removeObserver(observer) }
    func check() {
      let now = NSWorkspace.shared.frontmostApplication?.processIdentifier
      precondition(now != getpid() && now != child.processIdentifier && app.activationPolicy() == .prohibited)
      precondition(windows.allSatisfy { $0.alphaValue == 0 && $0.ignoresMouseEvents })
    }
    for op in ["key", "text", "click", "mouse"] {
      for i in [0,1,1,0] {
        for w in windows { try await w.reset() }
        check()
        let line = "\(windows[i].windowNumber) \(op)\n"
        try input.fileHandleForWriting.write(contentsOf: Data(line.utf8))
        let reply = await Task.detached {
          String(decoding: output.fileHandleForReading.availableData, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        }.value
        try ensure(!reply.isEmpty, "sender stopped")
        try await Task.sleep(nanoseconds: 100_000_000)
        check()
        let actual = try await windows[i].state()
        let other = try await windows[1-i].state()
        let expected = op == "key" ? "a|0" : op == "text" ? "中文🎯|0" : "|1"
        let ok = actual == expected && other == "|0" && reply.hasSuffix("restored")
        if !ok { failures += 1 }
        print(op, i, reply, actual, other, ok ? "PASS" : "FAIL")
        fflush(stdout)
      }
    }
    print("failures", failures, "front unchanged at end", front == NSWorkspace.shared.frontmostApplication?.processIdentifier)
    try ensure(failures == 0, "input regression")
  }
}
