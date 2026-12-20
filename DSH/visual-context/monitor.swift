import AppKit
import ApplicationServices
import Vision

// Only inspect the direct Chrome child of our local harness.
func attr(_ e: AXUIElement, _ name: String) -> CFTypeRef? {
  var x: CFTypeRef?
  AXUIElementCopyAttributeValue(e, name as CFString, &x)
  return x
}
if CommandLine.arguments[1] == "ocr" {
  for file in CommandLine.arguments.dropFirst(2) {
    let r = VNRecognizeTextRequest()
    r.recognitionLevel = .accurate
    r.usesLanguageCorrection = false
    try VNImageRequestHandler(url: URL(fileURLWithPath: file)).perform([r])
    let lines = r.results?.compactMap { $0.topCandidates(1).first?.string } ?? []
    print(String(data: try JSONSerialization.data(withJSONObject: lines), encoding: .utf8)!)
  }
  exit(0)
}
let pid = pid_t(CommandLine.arguments[1])!
let running = NSRunningApplication(processIdentifier: pid)
let app = AXUIElementCreateApplication(pid)
AXUIElementSetMessagingTimeout(app, 0.5)
let first = NSWorkspace.shared.frontmostApplication?.processIdentifier
var changes = 0
var active = 0
var count = 0
var live = true
let timer = Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { _ in
  let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
  if front != first { changes += 1 }
  if front == pid { active += 1 }
  count += 1
}
DispatchQueue.global().async {
  while let command = readLine() {
    if command == "probe" {
      var raw: CFTypeRef?
      let status = AXUIElementCopyAttributeValue(app, kAXWindowsAttribute as CFString, &raw)
      let wins = raw as? [AXUIElement] ?? []
      var roles = [String: Int]()
      var q = wins
      var i = 0
      while i < q.count && i < 2000 {
        let e = q[i]
        i += 1
        let role = attr(e, kAXRoleAttribute) as? String ?? "unknown"
        roles[role, default: 0] += 1
        q += attr(e, kAXChildrenAttribute) as? [AXUIElement] ?? []
      }
      let result: [String: Any] = [
        "windowQuery": status.rawValue, "axTrusted": AXIsProcessTrusted(),
        "appRole": attr(app, kAXRoleAttribute) as? String ?? "none", "windows": wins.count,
        "roles": roles, "visited": i, "truncated": i < q.count,
      ]
      print(String(data: try! JSONSerialization.data(withJSONObject: result), encoding: .utf8)!)
      fflush(stdout)
    }
  }
  DispatchQueue.main.async { live = false }
}
while live { RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.05)) }
print(
  "{\"frontDifferent\":\(changes),\"sampled\":\(count),\"targetFront\":\(active),\"observable\":\(first != nil)}"
)
