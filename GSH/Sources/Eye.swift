import AppKit
import Metal
import QuartzCore

struct Uncertain: LocalizedError {
  var errorDescription: String? { "observation_unknown · 观察不完整或已过期" }
}

func textMatches(_ response: Object, _ text: String) throws -> Bool {
  guard response["stale"] as? Bool == false, let rows = response["items"] as? [Object] else {
    throw Uncertain()
  }
  if rows.contains(where: { ($0["text"] as? String ?? "").localizedCaseInsensitiveContains(text) })
  {
    return true
  }
  guard rows.allSatisfy({ $0["text"] is String }), response["complete"] as? Bool == true else {
    throw Uncertain()
  }
  return false
}

// Immutable identity of the last completed content change, never the next submitted command.
struct FrameMark {
  let id = UUID().uuidString
  let session: String, epoch: Int, number: Int, frame: Int, revision: Int
  let arrival: Double?, geometry: Int, skipped: Int, width: Int, height: Int
  let completed = CACurrentMediaTime()
  var info: Object {
    var o: Object = [
      "version": id, "session": session, "captureEpoch": epoch, "content": number,
      "frame": frame, "revision": revision, "geometry": geometry, "coveredInputs": skipped,
      "size": [width, height], "completedAt": completed,
    ]
    if let arrival { o["receivedAt"] = arrival }
    return o
  }
}

// Main queue owns the subscription table. The Metal callback only publishes a completed buffer.
final class Sight {
  let id = UUID().uuidString
  let minDelta: Int
  let box: Box, retain: Bool, deadline: Double, hz: Double, baseline: FrameMark
  var pending: FrameMark?, saved: Staging?, error: String?
  var events = [Object](), cursor = 0, merged = 0
  var lastSent = -Double.infinity
  var trailing: FrameMark?
  var scheduled = false
  // Only the main queue touches the continuation. A timed-out waiter cannot wake its successor.
  var waiter: (UUID, CheckedContinuation<Void,Never>)?
  func wake() {
    let pending = waiter
    waiter = nil
    pending?.1.resume()
  }
  func offer(_ mark: FrameMark) {
    if hz == 0 {
      append(mark)
      return
    }
    let now = CACurrentMediaTime()
    if now - lastSent >= 1 / hz && !scheduled {
      append(mark)
      lastSent = now
      return
    }
    if trailing != nil { merged += 1 }
    trailing = mark
    if scheduled { return }
    scheduled = true
    DispatchQueue.main.asyncAfter(deadline: .now() + max(0, 1 / hz - (now - lastSent))) {
      [weak self] in
      guard let self, let value = self.trailing else { return }
      self.scheduled = false
      self.trailing = nil
      self.append(value)
      self.lastSent = CACurrentMediaTime()
    }
  }
  init(
    _ box: Box, _ first: Bool, _ ttl: Double, _ hz: Double, _ baseline: FrameMark, _ minDelta: Int
  ) {
    self.minDelta = minDelta
    self.box = box
    retain = first
    deadline = CACurrentMediaTime() + ttl
    self.hz = hz
    self.baseline = baseline
  }
  var cost: Int { retain ? box.storage : 0 }
  var info: Object {
    [
      "subscription": id, "baseline": baseline.id, "minDelta": minDelta, "pixels": box.vector,
      "reservedBytes": cost,
      "budgetBytes": Eye.budget,
      "remainingMs": max(0, Int((deadline - CACurrentMediaTime()) * 1000)), "hz": hz,
      "policy": retain ? "first" : "events", "cursor": cursor, "merged": merged,
      "state": error != nil
        ? "failed" : saved != nil ? "ready" : pending != nil ? "copying" : "listening",
    ]
  }
  func append(_ mark: FrameMark) {
    cursor += 1
    var item = mark.info
    item["cursor"] = cursor
    events.append(item)
    wake()
    if events.count > 128 { events.removeFirst() }
  }
}

final class Eye {
  static let budget = 128 * 1024 * 1024
  var current: FrameMark?
  private var maps = [String: ImagePointMap]()
  func mapping(_ id: String) throws -> ImagePointMap {
    guard let m = maps[id] else { throw Problem("expired_image") }
    return m
  }
  private var table = [String: Sight]()
  private var files = [URL: (Double, Int)]()
  private var timer: Timer?
  private var encodes = 0, transient = 0
  var active: [Sight] {
    if table.isEmpty { return [] }
    sweep()
    return table.values.filter { $0.pending == nil && $0.error == nil }
  }
  var reserved: Int { table.values.reduce(0) { $0 + $1.cost } }
  var status: Object {
    [
      "version": current?.id ?? "", "subscriptions": table.count, "reservedBytes": reserved,
      "budgetBytes": Self.budget, "reading": encodes, "attachments": files.count,
    ]
  }
  private func armTimer() {
    if timer == nil {
      timer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] t in
        guard let self else {
          t.invalidate()
          return
        }
        self.sweep()
      }
    }
  }
  func sweep(all: Bool = false) {
    let time = CACurrentMediaTime()
    for (id, t) in table where all || t.deadline <= time { table.removeValue(forKey: id)?.wake() }
    for (path, entry) in files where all || entry.0 <= time {
      try? FileManager.default.removeItem(at: path)
      files.removeValue(forKey: path)
    }
    if table.isEmpty && files.isEmpty {
      timer?.invalidate()
      timer = nil
    }
  }
  func reset() {
    maps.removeAll()
    current = nil
    sweep(all: true)
  }

  func subscribe(_ b: Box, _ q: Object) throws -> Object {
    sweep()
    guard let base = current else { throw Problem("no_frame") }
    let policy = q["policy"] as? String ?? "first"
    let ttl = q["ttl"] as? Double ?? 30
    let hz = q["hz"] as? Double ?? 0
    try ensure(
      ["first", "events"].contains(policy) && (1...300).contains(ttl)
        && (hz == 0 || (policy == "events" && (1...60).contains(hz))), "invalid_policy")
    let delta = q["minDelta"] as? Int ?? 1
    try ensure(
      (1...255).contains(delta) && (q["minDelta"] == nil || q["minDelta"] is Int), "invalid_delta")
    let t = Sight(b, policy == "first", ttl, hz, base, delta)
    try ensure(table.count < 8 && reserved + t.cost <= Self.budget, "budget_exceeded")
    table[t.id] = t
    armTimer()
    return t.info
  }
  func get(_ id: String) throws -> Sight {
    sweep()
    guard let t = table[id] else { throw Problem("expired") }
    return t
  }
  @MainActor func waitForEvent(_ id: String, since: Int, ms: Int) async throws {
    let sight = try get(id)
    try ensure(sight.waiter == nil, "wait_in_progress")
    try ensure((1...3000).contains(ms) && !sight.retain, "invalid_event_wait")
    guard since == sight.cursor && sight.error == nil else { return }
    let ticket = UUID()
    await withCheckedContinuation { continuation in
      sight.waiter = (ticket, continuation)
      DispatchQueue.main.asyncAfter(deadline:.now() + .milliseconds(ms)) { [weak sight] in
        if sight?.waiter?.0 == ticket { sight?.wake() }
      }
    }
  }
  func poll(_ id: String, since: Int, remove: Bool) throws -> Object {
    let t = try get(id)
    if remove {
      table.removeValue(forKey: id)?.wake()
      return ["released": true, "subscription": id]
    }
    try ensure(since >= 0 && since <= t.cursor, "invalid_cursor")
    if let error = t.error { throw Problem(error) }
    var reply = t.info
    reply["coveredSinceBaseline"] = max(
      0, (current?.skipped ?? t.baseline.skipped) - t.baseline.skipped)
    reply["gap"] = since < t.cursor - t.events.count
    reply["events"] = t.events.filter { ($0["cursor"] as! Int) > since }
    if let mark = t.pending, t.saved != nil { reply["version"] = mark.id }
    return reply
  }

  // Called from the GPU completion handoff, before the next writer is submitted on the same queue.
  func commit(_ s: Surface, _ sample: Sample, _ sensors: [Sight], _ mark: FrameMark) {
    current = mark
    for (i, t) in sensors.enumerated() where (sample.changedRegions & (1 << i)) != 0 {
      guard table[t.id] === t, t.deadline > mark.completed, t.pending == nil else { continue }
      if !t.retain {
        t.offer(mark)
        continue
      }
      t.pending = mark
      download(s.gpu, s.latest, t.box) { [weak self, weak t] result in
        DispatchQueue.main.async {
          guard let self, let t, self.table[t.id] === t, t.deadline > CACurrentMediaTime() else {
            return
          }
          switch result {
          case .success(let staging):
            t.saved = staging
            t.append(mark)
          case .failure: t.error = "capture_failed"
          }
        }
      }
    }
  }

  // An attachment has no caller-supplied name, lives in a private random directory and expires.
  private func attach(_ data: Data) throws -> String {
    sweep()
    try ensure(
      files.count < 24 && files.values.reduce(0, { $0 + $1.1 }) + data.count <= Self.budget,
      "attachment_budget")
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent(
      "gsh-" + UUID().uuidString, isDirectory: true)
    try fm.createDirectory(
      at: dir, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
    let file = dir.appendingPathComponent("view.png")
    do {
      try data.write(to: file, options: .withoutOverwriting)
      try fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
    } catch {
      try? fm.removeItem(at: dir)
      throw error
    }
    files[dir] = (CACurrentMediaTime() + 120, data.count)
    armTimer()
    return file.path
  }

  @MainActor func image(_ s: Surface, _ b: Box, _ ticket: Sight?, _ q: Object) async throws
    -> Object
  {
    guard let now = current else { throw Problem("no_frame") }
    let mark: FrameMark
    var frozen: Staging?
    if let ticket {
      guard ticket.retain else { throw Problem("metadata_only") }
      if let error = ticket.error { throw Problem(error) }
      guard let pending = ticket.pending, let saved = ticket.saved else {
        throw Problem("not_ready")
      }
      try ensure(ticket.box.contains(b), "outside_retained_region")
      mark = pending
      frozen = saved
    } else {
      try ensure(!s.writing, "busy")
      mark = now
    }
    if q["version"] != nil { try ensure(q["version"] as? String == mark.id, "expired") }
    let edge = q["maxEdge"] as? Int ?? 0
    try ensure((0...16384).contains(edge), "invalid_size")
    let mode = q["delivery"] as? String ?? "binary"
    try ensure(["binary", "base64", "attachment"].contains(mode), "invalid_delivery")
    let cost = b.storage
    try ensure(encodes < 2 && transient + cost <= 160 * 1024 * 1024, "busy")
    encodes += 1
    transient += cost
    defer {
      encodes -= 1
      transient -= cost
    }
    let generation = current?.session
    let epoch = current?.epoch
    // The enqueue happens synchronously before suspension. A later version cannot replace these bytes.
    let (data, w, h): (Data, Int, Int) = try await withCheckedThrowingContinuation { reply in
      let encode: (Result<Staging, Error>) -> Void = { result in
        DispatchQueue.global(qos: .userInitiated).async {
          reply.resume(
            with: Result { try autoreleasepool { try renderPNG(result.get(), b, edge) } })
        }
      }
      if let frozen { encode(.success(frozen)) } else { download(s.gpu, s.latest, b, encode) }
    }
    try ensure(current?.session == generation && current?.epoch == epoch, "session_changed")
    if let ticket { try ensure(try get(ticket.id) === ticket, "expired") }
    var result = mark.info
    result["pixels"] = b.vector
    result["imageSize"] = [w, h]
    result["bytes"] = data.count
    result["retained"] = ticket != nil
    switch mode {
    case "base64": result["png"] = data.base64EncodedString()
    case "attachment":
      result["path"] = try attach(data)
      result["expiresIn"] = 120
    default: result["_binary"] = data
    }
    if mode != "base64" {
      let id = String(UUID().uuidString.prefix(13))
      if maps.count >= 64, let oldest = maps.min(by: { $0.value.created < $1.value.created })?.key {
        maps.removeValue(forKey: oldest)
      }
      maps[id] = ImagePointMap(mark: mark, crop: b, width: w, height: h)
      result["imageID"] = id
    }
    return result
  }
}

private func renderPNG(_ staging: Staging, _ b: Box, _ edge: Int) throws -> (Data, Int, Int) {
  var image = try staging.image(b)
  if edge > 0 && max(b.w, b.h) > edge {
    let scale = Double(edge) / Double(max(b.w, b.h))
    let w = max(1, Int((Double(b.w) * scale).rounded()))
    let h = max(1, Int((Double(b.h) * scale).rounded()))
    guard
      let ctx = CGContext(
        data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
    else { throw Problem("resize_failed") }
    ctx.interpolationQuality = .high
    ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
    guard let scaled = ctx.makeImage() else { throw Problem("resize_failed") }
    image = scaled
  }
  guard let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]),
    png.count <= 32_000_000
  else { throw Problem("image_too_large") }
  return (png, image.width, image.height)
}
