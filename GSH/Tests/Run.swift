import AppKit

@MainActor func runChecks(_ model: Inspector) {
  Task { @MainActor in
    do {
      if CommandLine.arguments.contains("--window-test") {
        guard #available(macOS 14.4, *) else { throw Problem("Requires macOS 14.4") }
        try await runWindowProbe(model)
      } else if CommandLine.arguments.contains("--acceptance") {
        try await acceptance(model)
      } else if CommandLine.arguments.contains("--lab") {
        try await model.practice()
        for _ in 0..<100 {
          if model.processed > 0 {
            try await Task.sleep(nanoseconds: 350_000_000)
            if model.processed > 0 { break }
          }
          try await Task.sleep(nanoseconds: 50_000_000)
        }
        guard model.lab != nil else { throw Problem("练习窗口已失效") }
        model.shell.toggle()
        if !model.shell.online {
          print("FAIL", model.note, model.shell.info)
          exit(1)
        }
        print("SOCKET", model.shell.path)
        fflush(stdout)
        if CommandLine.arguments.contains("--isolated") {
          DispatchQueue.main.asyncAfter(deadline: .now() + 150) { NSApp.terminate(nil) }
        }
        return
      } else { return }
      NSApp.terminate(nil)
    } catch {
      print("FAIL", error.localizedDescription)
      exit(1)
    }
  }
}
