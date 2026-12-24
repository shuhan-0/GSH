import AppKit
import Metal

@MainActor func visionChecks(_ gpu: GPU) async throws {
  let eye = Eye()
  let width = 65
  let height = 33
  let policy = Policy()
  let s = try Surface(gpu, width, height, policy.side)
  let desc = MTLTextureDescriptor.texture2DDescriptor(
    pixelFormat: .bgra8Unorm, width: width, height: height, mipmapped: false)
  desc.storageMode = .shared
  desc.usage = .shaderRead
  let texture = gpu.device.makeTexture(descriptor: desc)!
  var pixels = Pixels(repeating: 0xff00_0000, count: width * height)
  var step = 0
  let full = Box(x: 0, y: 0, w: width, h: height)
  func render() throws -> FrameMark {
    let watchers = eye.active
    let cmd = gpu.queue.makeCommandBuffer()!
    pixels.withUnsafeBytes { bytes in
      texture.replace(
        region: MTLRegionMake2D(0, 0, width, height), mipmapLevel: 0, withBytes: bytes.baseAddress!,
        bytesPerRow: width * 4)
    }
    step += 1
    try s.encode(
      cmd, texture, policy, Float(step) / 60, regions: watchers.map { ($0.box, $0.minDelta) })
    cmd.commit()
    cmd.waitUntilCompleted()
    try ensure(cmd.status == .completed, "GPU submit")
    let sample = s.sample(policy)
    let mark = FrameMark(
      session: "unit", epoch: 1, number: step, frame: step, revision: step, arrival: nil,
      geometry: 1,
      skipped: 0, width: width, height: height)
    eye.commit(s, sample, watchers, mark)
    return mark
  }
  _ = try render()
  let box = Box(x: 7, y: 2, w: 8, h: 4)
  let id = try eye.subscribe(box, ["ttl": 15])["subscription"] as! String
  pixels[0] = 0xffff_ffff
  _ = try render()
  try ensure(try eye.get(id).pending == nil, "outside-ROI change triggered first")
  pixels[width * 2 + 7] = 0xff00_ff00
  let mark = try render()
  pixels[width * 2 + 7] = 0xff00_0000
  _ = try render()
  try await eventually(2, "retained change") { (try? eye.get(id).saved) != nil }
  let ticket = try eye.get(id)
  try ensure(
    ticket.pending?.id == mark.id && ticket.saved?.buffer.contents().load(as: UInt32.self) == 0xff00_ff00,
    "lost one-pixel flash")
  _ = try eye.poll(id, since: 0, remove: true)
  let exact = try eye.subscribe(full, ["policy": "events"])["subscription"] as! String
  let select =
    try eye.subscribe(full, ["policy": "events", "minDelta": 8])["subscription"] as! String
  pixels[2] = 0xff00_0001
  _ = try render()
  try ensure(try eye.get(exact).cursor == 1 && eye.get(select).cursor == 0, "one level")
  pixels[2] = 0xff00_0009
  _ = try render()
  try ensure(try eye.get(exact).cursor == 2 && eye.get(select).cursor == 1, "inclusive threshold")
  _ = try eye.poll(exact, since: 0, remove: true)
  _ = try eye.poll(select, since: 0, remove: true)
  let ring = try eye.subscribe(full, ["policy": "events", "ttl": 200])["subscription"] as! String
  var reads = 0
  var prior: FrameMark?
  var tasks = [Task<Void, Error>]()
  var expired = 0
  var busy = 0
  for i in 0..<1000 {
    let red = i % 2 == 0
    pixels[0] = red ? 0xffff_0000 : 0xff00_00ff
    let m = try render()
    if let prior {
      do {
        _ = try await eye.image(s, full, nil, ["version": prior.id])
        throw Problem("unexpected version fallback")
      } catch let error as Problem where error.localizedDescription == "expired" { expired += 1 }
    }
    prior = m
    // Issue readback and overwrite latest before waiting for PNG encoding.
    let task = Task { @MainActor in
      let packet = try await eye.image(s, full, nil, ["version": m.id])
      guard packet["version"] as? String == m.id, let data = packet["_binary"] as? Data,
        let color = NSBitmapImageRep(data: data)?.colorAt(x: 0, y: 0)?.usingColorSpace(.sRGB)
      else { throw Problem("invalid image") }
      try ensure(
        (red ? color.redComponent : color.blueComponent) > 0.93
          && (red ? color.blueComponent : color.redComponent) < 0.07, "version pixel mismatch")
    }
    tasks.append(task)
    // An actor barrier makes the read submission ordered with respect to the next render.
    await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
      DispatchQueue.main.async { c.resume() }
    }
    if tasks.count == 2 {
      for t in tasks {
        try await t.value
        reads += 1
      }
      tasks.removeAll()
    }
  }
  let tail = try eye.poll(ring, since: 0, remove: false)
  try ensure(
    tail["gap"] as? Bool == true && (tail["events"] as? [Object])?.count == 128, "cursor overflow")
  s.writing = true
  do {
    _ = try await eye.image(s, full, nil, [:])
    throw Problem("accepted active writer")
  } catch let error as Problem where error.localizedDescription == "busy" { busy += 1 }
  s.writing = false
  eye.reset()
  try ensure(eye.reserved == 0 && eye.current == nil, "retained memory after reset")
  try ensure(reads == 1000 && expired == 999 && busy == 1, "counts")
  print(
    "PASS exact ROI + one-pixel flash; PNG", reads, "expired", expired, "busy", busy,
    "mismatches 0, bounded 128-event ring")
}
