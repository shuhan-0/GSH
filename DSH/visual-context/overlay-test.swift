import AppKit
let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
app.finishLaunching()
let p = NSPanel(contentRect:CGRect(x:80,y:80,width:320,height:200),styleMask:[.borderless,.nonactivatingPanel],backing:.buffered,defer:false)
p.isOpaque = false; p.backgroundColor = .clear; p.hasShadow = false
p.ignoresMouseEvents = true
p.orderFrontRegardless()
RunLoop.main.run(until:Date(timeIntervalSinceNow:0.2))
let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
defer { try? FileManager.default.removeItem(at:dir) }
let job:[String:Any] = ["view":[0,0,1,1],"crop":[0,0,1,1],"marks":[],"window":p.windowNumber]
try JSONSerialization.data(withJSONObject:job).write(to:dir)
let child = Process(), input = Pipe(), output = Pipe()
child.executableURL = URL(fileURLWithPath:CommandLine.arguments[1])
child.arguments = [dir.path]
child.standardInput = input
child.standardOutput = output
let before = NSWorkspace.shared.frontmostApplication?.processIdentifier
try child.run()
let ready = output.fileHandleForReading.availableData
RunLoop.main.run(until:Date(timeIntervalSinceNow:0.6))
let rows = CGWindowListCopyWindowInfo(.optionAll,0) as! [[String:Any]]
for row in rows where [getpid(),child.processIdentifier].contains(row[kCGWindowOwnerPID as String] as? Int32 ?? 0) { print(row[kCGWindowNumber as String] ?? 0, row[kCGWindowIsOnscreen as String] ?? "hidden",row[kCGWindowBounds as String] ?? "") }
let found = rows.contains { ($0[kCGWindowOwnerPID as String] as? Int32) == child.processIdentifier && ($0[kCGWindowIsOnscreen as String] as? Bool) == true }
input.fileHandleForWriting.closeFile()
child.waitUntilExit()
print("status",child.terminationStatus, "bytes",ready.count, "id",p.windowNumber); guard ready == Data("ready\n".utf8), child.terminationStatus==0, found else {exit(1)}
precondition(NSWorkspace.shared.frontmostApplication?.processIdentifier==before)
print("PASS nonactivating overlay startup, foreground unchanged at end, EOF cleanup. Ordered:",found)
