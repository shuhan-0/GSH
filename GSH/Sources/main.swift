import AppKit
import SwiftUI

// AppKit integration checks must leave the user's current application active.
#if GSH_TESTS
let backgroundCheck = CommandLine.arguments.contains {
  ["--window-test", "--acceptance", "--fixture", "--lab", "--background-check"].contains($0)
}
#else
let backgroundCheck = false
if CommandLine.arguments.dropFirst().contains(where: { $0.hasPrefix("--") && $0 != "--catalog" && $0 != "--dsh-share" && $0 != "--isolated" && !$0.hasPrefix("--source=") }) {
  fputs("Unsupported option. Use GSH/verify.sh for developer checks.\n", stderr)
  exit(2)
}
#endif
let dshHelper=CommandLine.arguments.contains("--dsh-share")
final class App: NSObject, NSApplicationDelegate {
  var window: NSWindow?
  var inspector: Inspector?
  var terminateSignal: DispatchSourceSignal?
  func applicationDidFinishLaunching(_ notification: Notification) {
    do {
      let model = Inspector(try GPU())
      inspector = model
      signal(SIGTERM, SIG_IGN)
      let source = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
      source.setEventHandler { NSApp.terminate(nil) }
      source.resume()
      terminateSignal = source
      if dshHelper {
        guard let token=readLine(),UUID(uuidString:token) != nil else {exit(2)}
        model.shell.helperToken=token
        Task { @MainActor in
          if let arg=CommandLine.arguments.first(where:{$0.hasPrefix("--source=")}) {
            do {try await startSelected(model,String(arg.dropFirst(9)))}
            catch {
              print("ERROR "+((error as? Problem)?.errorDescription ?? "capture_failed"))
              fflush(stdout)
              exit(3)
            }
          } else {model.pick(dsh:true)}
          let start=CACurrentMediaTime()
          while !model.shell.online {
            if CACurrentMediaTime()-start>60 || (!model.picking && !model.live) {exit(3)}
            try? await Task.sleep(nanoseconds:100_000_000)
          }
          print("READY "+model.shell.version);fflush(stdout)
          while model.shell.online {
            if !model.shell.visualGranted && CACurrentMediaTime()-start>75 {break}
            try? await Task.sleep(nanoseconds:250_000_000)
          }
          NSApp.terminate(nil)
        }
        DispatchQueue.global().async {
          _=readLine()
          DispatchQueue.main.async {NSApp.terminate(nil)}
        }
        return
      }
      let w = NSWindow(
        contentRect: NSRect(x: 0, y: 0, width: 480, height: 258),
        styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
        backing: .buffered, defer: false)
      w.title = "GSH Studio"
      w.styleMask.remove(.fullSizeContentView)
      w.contentView = NSHostingView(rootView: Studio(model: model, session: model.shell))
      w.contentMinSize = NSSize(width: 430, height: 240)
      let visible = NSScreen.main?.visibleFrame.size ?? NSSize(width: 1250, height: 900)
      w.setContentSize(
        NSSize(width: min(480, visible.width - 20), height: min(258, visible.height - 46)))
      w.center()
      w.isReleasedWhenClosed = false
      window = w
      let bar = NSMenu()
      let main = NSMenuItem()
      let menu = NSMenu()
      bar.addItem(main)
      main.submenu = menu
      menu.addItem(
        withTitle: "退出 GSH Studio", action: #selector(NSApplication.terminate(_:)),
        keyEquivalent: "q")
      let wi = NSMenuItem()
      let wm = NSMenu(title: "窗口")
      bar.addItem(wi)
      wi.submenu = wm
      wm.addItem(
        withTitle: "关闭窗口", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
      wm.addItem(
        withTitle: "最小化", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
      NSApp.mainMenu = bar
      if backgroundCheck {
        w.ignoresMouseEvents = true
        w.orderBack(nil)
      } else {
        w.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
      }
#if GSH_TESTS
      runChecks(model)
#endif
    } catch {
      if dshHelper {exit(4)}
      let alert = NSAlert(error: error)
      alert.runModal()
      NSApp.terminate(nil)
    }
  }
  func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
  func applicationWillTerminate(_ notification: Notification) { inspector?.stop() }
}
if CommandLine.arguments.contains("--catalog") {
  do {
    let window = CommandLine.arguments.dropFirst(2).first.flatMap(UInt32.init)
    let data = try JSONSerialization.data(withJSONObject:windowCatalog(window: window))
    FileHandle.standardOutput.write(data)
    exit(0)
  } catch {exit(2)}
}
#if GSH_TESTS
if CommandLine.arguments.contains("--test") || CommandLine.arguments.contains("--vision-test") {
  Task { @MainActor in
    do {
      let g = try GPU()
      if CommandLine.arguments.contains("--test") {
        try tests(g)
        try targetChecks()
        try handChecks()
        try motionChecks()
      }
      try await visionChecks(g)
      exit(0)
    } catch {
      print(error.localizedDescription)
      exit(1)
    }
  }
  RunLoop.main.run()
  exit(1)
}
if CommandLine.arguments.contains("--offscreen") {
  let app = NSApplication.shared
  app.setActivationPolicy(.prohibited)
  Task { @MainActor in
    do {
      try await isolatedExercise()
      exit(0)
    } catch {
      print("FAIL", error.localizedDescription)
      fflush(stdout)
      exit(1)
    }
  }
  RunLoop.main.run()
  exit(1)
}
#endif
let app = NSApplication.shared
#if GSH_TESTS
if CommandLine.arguments.contains("--fixture") {
  guard app.setActivationPolicy(backgroundCheck ? .prohibited : .accessory) else {exit(2)}
  Fixture().run()
  exit(0)
}
#endif
let delegate = App()
let direct = dshHelper && CommandLine.arguments.contains { $0.hasPrefix("--source=") }
let policy: NSApplication.ActivationPolicy = backgroundCheck || direct ? .prohibited : dshHelper ? .accessory : .regular
guard app.setActivationPolicy(policy) || app.activationPolicy() == policy else { exit(2) }
app.delegate = delegate
app.run()
