import AppKit
import ApplicationServices
import ScreenCaptureKit
import Vision

func detect(_ image: CGImage, fast: Bool) throws -> [Object] {
  try recognition(image, fast: fast).items
}
func recognition(_ image: CGImage, fast: Bool) throws -> (items: [Object], complete: Bool) {
  let request = VNRecognizeTextRequest()
  request.recognitionLevel = fast ? .fast : .accurate
  request.recognitionLanguages = fast ? ["en-US"] : ["zh-Hans", "en-US"]
  request.usesLanguageCorrection = false
  try VNImageRequestHandler(cgImage: image).perform([request])
  let observations = request.results ?? []
  let rows: [Object] = observations.prefix(256).compactMap { observation in
    guard let candidate = observation.topCandidates(1).first else { return nil }
    let b = observation.boundingBox
    return [
      "text": candidate.string, "confidence": candidate.confidence,
      "rect": [b.minX, 1 - b.maxY, b.width, b.height],
    ]
  }
  return (rows, rows.count == observations.count)
}
// A CGEvent carries a short UTF-16 payload. Never split a surrogate pair.
func unicodeParts(_ text: String) -> [[UInt16]] {
  var result = [[UInt16]](), part = [UInt16]()
  for scalar in text.unicodeScalars {
    if part.count + scalar.utf16.count > 20 {
      result.append(part)
      part = []
    }
    part.append(contentsOf: scalar.utf16)
  }
  if !part.isEmpty { result.append(part) }
  return result
}

struct Access {
  let pid: pid_t
  let app, window: AXUIElement
  let rect: CGRect
  let id: CGWindowID
  init(_ source: SCWindow?) throws {
    guard let s = source, let owner = s.owningApplication else {
      throw Problem("需要 macOS 15.2+ 单窗口身份")
    }
    try self.init(owner.processID, s.windowID)
  }
  init(_ process: pid_t, _ number: CGWindowID, keyboardOnly: Bool = false) throws {
    try ensure(AXIsProcessTrusted(), "请在系统设置中授予 GSH Studio 辅助功能权限")
    pid = process
    id = number
    let root = AXUIElementCreateApplication(process)
    AXUIElementSetMessagingTimeout(root, 0.15)
    let descriptions = CGWindowListCopyWindowInfo(.optionIncludingWindow, number) as? [Object]
    let windows = (axRead(root, kAXWindowsAttribute) as? [AXUIElement]) ?? []
    let exact = windows.first { axWindowID($0) == number }
      ?? [kAXFocusedWindowAttribute, kAXMainWindowAttribute].lazy
        .compactMap { axElement(root,$0) }.first { axWindowID($0) == number }
    app = root
    // Hidden windows may have no WindowServer row. Never guess by title or geometry.
    guard let row = descriptions?.first else {
      guard keyboardOnly, let exact, let frame = axRect(exact) else { throw Problem("窗口已失效") }
      window = exact
      rect = frame
      return
    }
    guard (row[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value == process,
      let bounds = row[kCGWindowBounds as String] as? NSDictionary,
      let frame = CGRect(dictionaryRepresentation: bounds)
    else { throw Problem("窗口已失效") }
    rect = frame
    if let exact { window = exact; return }
    try ensure(row[kCGWindowIsOnscreen as String] as? Bool == true, "ax_window_unavailable")
    let matches = windows.filter { e in
      guard axWindowID(e) == nil, let r = axRect(e) else { return false }
      return abs(r.width - frame.width) < 2 && abs(r.height - frame.height) < 2
        && abs(r.minX - frame.minX) < 2 && abs(r.minY - frame.minY) < 2
    }
    guard matches.count == 1 else { throw Problem("窗口身份不唯一，已暂停") }
    window = matches[0]
  }
  func guardWindow(_ foreground: Bool) throws {
    try ensure(axRect(window) == rect, "geometry_changed")
    if foreground {
      try ensure(
        NSWorkspace.shared.frontmostApplication?.processIdentifier == pid
          && axElement(app, kAXFocusedWindowAttribute).map { CFEqual($0, window) } == true,
        "needs_foreground")
    }
  }
  func elements() -> Scan {
    var q = [window]
    var seen = Set<CFHashCode>()
    var result = Scan()
    var i = 0
    let deadline = CACurrentMediaTime() + 0.65
    while i < q.count {
      if CACurrentMediaTime() >= deadline {
        result.reason = "deadline"
        break
      }
      let e = q[i]
      i += 1
      guard seen.insert(CFHash(e)).inserted else { continue }
      AXUIElementSetMessagingTimeout(e, 0.15)
      func read(_ attribute: String) -> CFTypeRef? {
        var value: CFTypeRef?
        let error = AXUIElementCopyAttributeValue(e, attribute as CFString, &value)
        if error != .success && error != .attributeUnsupported && error != .noValue {
          result.reason = "ax_read"
        }
        return value
      }
      func string(_ attribute: String) -> String {
        let value = read(attribute) as? String ?? ""
        if value.count > 512 {
          result.reason = "long_attribute"
          return ""
        }
        return value
      }
      if string(kAXSubroleAttribute) == kAXSecureTextFieldSubrole { continue }
      let role = string(kAXRoleAttribute)
      if role.isEmpty { result.reason = "missing_role" }
      let identifier = string(kAXIdentifierAttribute)
      var name = string(kAXTitleAttribute)
      if name.isEmpty { name = string(kAXDescriptionAttribute) }
      if role == kAXStaticTextRole && name.isEmpty { name = string(kAXValueAttribute) }
      if name.isEmpty { name = identifier }
      if !name.isEmpty
        || [kAXButtonRole, kAXTextFieldRole, kAXTextAreaRole, kAXScrollBarRole].contains(role)
      {
        var item: Object = [
          "role": role, "name": name,
        ]
        if let value = read(kAXEnabledAttribute) as? Bool { item["enabled"] = value }
        if !identifier.isEmpty { item["identifier"] = identifier }
        if let b = axRect(e) {
          item["bounds"] = [b.minX - rect.minX, b.minY - rect.minY, b.width, b.height]
        }
        result.nodes.append(Node(item, element: e, window: window, frame: rect))
      }
      if let children = read(kAXChildrenAttribute) as? [AXUIElement] {
        q.append(contentsOf: children)
      }
    }
    if CACurrentMediaTime() >= deadline { result.reason = "deadline" }
    return result
  }
  func action(_ op: String, _ input: Object, previous: Node? = nil, background: Bool = false, scrollRoute: String = "pid", pointerRoute: PointerRoute = .pid, validate: () throws -> Void)
    throws
  {
    if HandScope.controls.contains(op) {
      // A retained AX reference identifies the element even if it moved or the scan was partial.
      let scan = previous == nil || input["expect"] != nil ? elements() : Scan()
      let node: Node
      if let previous {
        guard let owner = previous.window, CFEqual(owner,window),
          let element = previous.element, axString(element,kAXRoleAttribute) == previous.item["role"] as? String,
          try Scan(nodes:[previous]).matching(input).count == 1
        else { throw Problem("stale_reference") }
        node = previous
      } else {
        node = try scan.resolve(input,nil)
      }
      if let expected = input["expect"] as? String {
        let existed = try scan.contains(expected)
        try ensure(!existed, "回执在操作前已存在")
      }
      guard let el = node.element, axRead(el, kAXEnabledAttribute) as? Bool != false
      else { throw Problem("target_disabled") }
      var value: CFTypeRef?
      if op != "press" {
        var writable = DarwinBoolean(false)
        try ensure(
          AXUIElementIsAttributeSettable(el, kAXValueAttribute as CFString, &writable) == .success
            && writable.boolValue, "not_writable")
        if op == "scroll-to" {
          guard axString(el, kAXRoleAttribute) == kAXScrollBarRole,
            let f = input["fraction"] as? Double, (0...1).contains(f),
            let low = axRead(el, kAXMinValueAttribute) as? NSNumber,
            let high = axRead(el, kAXMaxValueAttribute) as? NSNumber,
            low.doubleValue < high.doubleValue
          else { throw Problem("unsupported_scrollbar") }
          value = NSNumber(value: low.doubleValue + f * (high.doubleValue - low.doubleValue))
        } else {
          guard axString(el, kAXSubroleAttribute) != kAXSecureTextFieldSubrole,
            let text = input["text"] as? String
          else { throw Problem("invalid_text_target") }
          value = text as CFString
        }
      }
      try guardWindow(false)
      try ensure(axElement(el, kAXWindowAttribute).map { CFEqual($0, window) } == true, "目标窗口变化")
      try validate()
      if op == "press" {
        try ensure(
          AXUIElementPerformAction(el, kAXPressAction as CFString) == .success, "AX 点击未确认，请检查结果")
      } else if let value {
        try ensure(
          AXUIElementSetAttributeValue(el, kAXValueAttribute as CFString, value)
            == .success, "AX 无法写入")
      }
      return
    }
    try guardWindow(!background)
    if ["click", "move", "scroll"].contains(op) {
      let pointer = PointerInput(pid:pid,id:id,rect:rect)
      let p = try pointer.point(input)
      if op == "click", input["via"] as? String == "ax" {
        try ensure((input["button"] as? String ?? "left") == "left" &&
                   (input["count"] as? Int ?? 1) == 1,"ax_single_press_only")
        try axPoint(at:p, down:nil, validate:validate)
        return
      }
      if op == "scroll", input["via"] as? String == "ax" {
        guard let delta = input["delta"] as? Int, delta != 0,
          (input["dx"] as? Int ?? 0) == 0 else { throw Problem("ax_vertical_page_required") }
        try axPoint(at:p, down:delta < 0, validate:validate)
        return
      }
      let route = background && op == "click" ? WindowRoute(Destination(pid,id), self) : nil
      defer { try? route?.finish() }
      if let route { try route.prepare(nil) }
      try pointer.send(op,input,route:pointerRoute,scrollRoute:scrollRoute) {
        try guardWindow(!background)
        try validate()
      }
      try route?.finish()
    } else {
      try Destination(pid,id).keyboard(op, input, access: self, background: background, validate: validate)
    }
  }
}

extension Destination {
  func keyboard(_ op: String, _ input: Object, access: Access?, background: Bool,
                validate: () throws -> Void) throws {
    let stroke =
      op == "key" ? try Stroke.parse(input["key"] as? String ?? "") : Stroke(code: 0, flags: [])
    let code = stroke.code
    let text = input["text"] as? String ?? ""
    if op == "type" { try ensure(!text.isEmpty, "empty_text") }
    let parts = op == "type" ? unicodeParts(text) : [[]]
    let route = background ? WindowRoute(self, access) : nil
    defer { try? route?.finish() }
    for part in parts {
      guard let down = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: true),
        let up = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: false)
      else { throw Problem("按键创建失败") }
      if op == "type" {
        down.keyboardSetUnicodeString(stringLength: part.count, unicodeString: part)
      }
      down.flags = stroke.flags
      up.flags = stroke.flags
      if let route { try route.prepare(stroke) }
      else if let access { try access.guardWindow(true) }
      else { throw Problem("window_gone") }
      try validate()
      down.postToPid(pid)
      up.postToPid(pid)
    }
    try route?.finish()
  }
}

extension Access {
  private func hitTest(_ point: CGPoint) -> AXUIElement? {
    var hit: AXUIElement?
    guard AXUIElementCopyElementAtPosition(app, Float(point.x), Float(point.y), &hit) == .success,
      let hit, let owner = axElement(hit,kAXWindowAttribute), CFEqual(owner,window),
      axRect(hit)?.contains(point) == true else { return nil }
    return hit
  }

  private func performIfSupported(_ action: String, on node: AXUIElement, validate: () throws -> Void) throws -> Bool {
    var names: CFArray?
    guard AXUIElementCopyActionNames(node, &names) == .success,
      (names as? [String])?.contains(action) == true else { return false }
    try guardWindow(false)
    try validate()
    try ensure(AXUIElementPerformAction(node, action as CFString) == .success, "ax_action_unconfirmed")
    return true
  }

  // A background link or button can consume the first physical click just to
  // activate. Use the exact hit chain only. Never replay an ambiguous AXPress.
  func pressHit(_ point: CGPoint, validate: () throws -> Void) throws -> Bool {
    var hit = hitTest(point)
    for _ in 0..<8 {
      guard let node = hit, !CFEqual(node,window) else { break }
      let role = axString(node,kAXRoleAttribute)
      if role == kAXButtonRole || role == "AXLink" {
        guard axElement(node,kAXWindowAttribute).map({ CFEqual($0,window) }) == true,
          axRect(node)?.contains(point) == true else { break }
        return try performIfSupported(kAXPressAction, on: node, validate: validate)
      }
      guard ["AXStaticText","AXImage","AXGroup"].contains(role) else { break }
      hit = axElement(node,kAXParentAttribute)
    }
    return false
  }

  func axPoint(at point: CGPoint, down: Bool?, validate: () throws -> Void) throws {
    let action = down.map { $0 ? "AXScrollDownByPage" : "AXScrollUpByPage" } ?? kAXPressAction
    var nodes = [AXUIElement]()
    let root = hitTest(point) ?? window
    // Refine a coarse hit inside the selected window. Keep the actual ancestry.
    var stack = [(root, [AXUIElement]())]
    var best = CGFloat.infinity
    let end = CACurrentMediaTime() + 1.5
    while let (node, parents) = stack.popLast(), CACurrentMediaTime() < end {
      if parents.contains(where: { CFEqual($0,node) }) { continue }
      let r = axRect(node)
      if let r, !r.isEmpty && !r.contains(point) { continue }
      let path = [node] + parents
      if let r, betterHit(r, point, best) {
        best = r.width * r.height
        nodes = path
      }
      if let children = axRead(node,kAXChildrenAttribute) as? [AXUIElement] {
        for child in children.reversed() { stack.append((child,path)) }
      }
    }
    var parent = axElement(root,kAXParentAttribute)
    while !CFEqual(root,window), let el = parent, !CFEqual(el,window),
          !nodes.contains(where:{CFEqual($0,el)}), CACurrentMediaTime() < end {
      nodes.append(el)
      parent = axElement(el,kAXParentAttribute)
    }
    nodes.removeAll { CFEqual($0,window) }
    if down != nil { nodes.append(window) }
    for element in nodes {
      if !CFEqual(element,window) {
        guard let owner = axElement(element,kAXWindowAttribute), CFEqual(owner,window) else {continue}
      }
      if try performIfSupported(action, on: element, validate: validate) { return }
      if let down, let bar = axElement(element,kAXVerticalScrollBarAttribute),
        let owner = axElement(bar,kAXWindowAttribute), CFEqual(owner,window) {
        let step = down ? kAXIncrementAction : kAXDecrementAction
        var actions: CFArray?
        if AXUIElementCopyActionNames(bar,&actions) == .success,
          (actions as? [String])?.contains(step) == true {
          try guardWindow(false)
          try validate()
          try ensure(AXUIElementPerformAction(bar,step as CFString) == .success,"ax_scroll_unconfirmed")
          return
        }
      }
    }
    throw Problem(down == nil ? "ax_press_unsupported" : "ax_scroll_unsupported")
  }
}


func betterHit(_ r: CGRect, _ p: CGPoint, _ area: CGFloat) -> Bool {
  !r.isEmpty && r.contains(p) && r.width * r.height <= area
}
