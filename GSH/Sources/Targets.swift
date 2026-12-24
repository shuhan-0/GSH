import AppKit

// Window-local identity. Never use a stale reference as a name or a coordinate.
struct Node {
  let element: AXUIElement?
  let item: Object
  let window: AXUIElement?
  let frame: CGRect?
  init(
    _ item: Object, element: AXUIElement? = nil, window: AXUIElement? = nil, frame: CGRect? = nil
  ) {
    self.item = item
    self.element = element
    self.window = window
    self.frame = frame
  }
  func same(_ other: Node) -> Bool {
    for k in ["role", "name", "identifier"] {
      if item[k] as? String != other.item[k] as? String { return false }
    }
    guard frame == other.frame, item["bounds"] as? [CGFloat] == other.item["bounds"] as? [CGFloat]
    else { return false }
    if let element, let window, let w = other.window, let e = other.element {
      return CFEqual(w, window) && CFEqual(e, element)
    }
    return element == nil && other.element == nil
  }
}
struct Scan {
  var nodes = [Node]()
  var reason = ""
  var complete: Bool { reason.isEmpty }
  func matching(_ input: Object) throws -> [Node] {
    var result = nodes
    for k in ["role", "name", "identifier"] where input[k] != nil {
      guard let value = input[k] as? String, !value.isEmpty else { throw Problem("无效查询 " + k) }
      result = result.filter { $0.item[k] as? String == value }
    }
    return result
  }
  func resolve(_ input: Object, _ previous: Node?) throws -> Node {
    try ensure(previous != nil || input["name"] != nil || input["identifier"] != nil, "缺少名称、标识或引用")
    let candidates = try matching(input).filter { candidate in previous?.same(candidate) ?? true }
    if candidates.isEmpty && !complete { throw Problem("incomplete: " + reason) }
    try ensure(candidates.count == 1, candidates.isEmpty ? "目标失效或未找到" : "目标不唯一")
    let hit = candidates[0]
    try ensure(hit.item["enabled"] as? Bool ?? true, "目标不可操作")
    return hit
  }
  func contains(_ value: String) throws -> Bool {
    try ensure(complete && !value.isEmpty, "结果证据不足 " + reason)
    return nodes.contains { $0.item["name"] as? String == value }
  }
}

// All AX IPC runs here, never on the renderer or the socket accept queue.
final class AXWorker {
  private let queue = DispatchQueue(label: "gsh.accessibility", qos: .userInitiated)
  private let slots = DispatchSemaphore(value: 3)
  func call<T>(_ operation: @escaping () throws -> T) async throws -> T {
    return try await withCheckedThrowingContinuation { reply in
      guard slots.wait(timeout: .now()) == .success else {
        reply.resume(throwing: Problem("AX 忙，请稍后重新观察"))
        return
      }
      queue.async { [slots] in
        defer { slots.signal() }
        reply.resume(with: Result { try operation() })
      }
    }
  }
}
