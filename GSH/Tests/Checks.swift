import CoreVideo
import Foundation
import Metal

func tests(_ gpu: GPU) throws {
  func expect(_ ok: Bool, _ reason: String) throws { if !ok { throw Problem("FAIL " + reason) } }
  for n in [32, 64, 128] {
    let w = 257
    let h = 131
    var pol = Policy()
    pol.side = n
    pol.region = CGRect(x: 0, y: 0, width: 0.05, height: 0.05)
    let s = try Surface(gpu, w, h, n)
    var pixels = [UInt32](repeating: 0xff01_0203, count: w * h)
    func submit(_ time: Float, _ drain: Bool = false) throws -> Sample {
      let cmd = gpu.queue.makeCommandBuffer()!
      var image: CVPixelBuffer?
      var ref: CVMetalTexture?
      if !drain {
        let opts: [String: Any] = [
          kCVPixelBufferMetalCompatibilityKey as String: true,
          kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
        ]
        let rc = CVPixelBufferCreate(
          nil, w, h, kCVPixelFormatType_32BGRA, opts as CFDictionary, &image)
        try expect(rc == 0, "pixel buffer")
        let b = image!
        CVPixelBufferLockBaseAddress(b, [])
        pixels.withUnsafeBytes { data in
          for row in 0..<h {
            memcpy(
              CVPixelBufferGetBaseAddress(b)! + row * CVPixelBufferGetBytesPerRow(b),
              data.baseAddress! + row * w * 4, w * 4)
          }
        }
        CVPixelBufferUnlockBaseAddress(b, [])
        ref = try gpu.map(b)
      }
      try s.encode(cmd, ref.flatMap { CVMetalTextureGetTexture($0) }, pol, time)
      cmd.commit()
      withExtendedLifetime((image, ref)) { cmd.waitUntilCompleted() }
      try expect(cmd.status == .completed, "compute \(String(describing:cmd.error))")
      return s.sample(pol)
    }
    func verify(_ t: MTLTexture) throws {
      let stride = (w * 4 + 255) / 256 * 256
      let buf = gpu.device.makeBuffer(length: stride * h, options: .storageModeShared)!
      let cmd = gpu.queue.makeCommandBuffer()!
      let b = cmd.makeBlitCommandEncoder()!
      b.copy(
        from: t, sourceSlice: 0, sourceLevel: 0, sourceOrigin: .init(x: 0, y: 0, z: 0),
        sourceSize: .init(width: w, height: h, depth: 1), to: buf, destinationOffset: 0,
        destinationBytesPerRow: stride, destinationBytesPerImage: stride * h)
      b.endEncoding()
      cmd.commit()
      cmd.waitUntilCompleted()
      try expect(cmd.status == .completed, "readback")
      for y in 0..<h {
        let row = (buf.contents() + y * stride).bindMemory(to: UInt32.self, capacity: w)
        for x in 0..<w where row[x] != pixels[y * w + x] {
          throw Problem("Pixel mismatch \(x),\(y)")
        }
      }
    }
    var a = try submit(0)
    try expect(a.bytes == w * h * 4 && a.copied == s.count, "full sync")
    try verify(s.output)
    a = try submit(0.01)
    try expect(a.copied == 0 && a.changed == 0, "static")
    pixels[0] += 1
    pixels[w * h - 1] += 1
    a = try submit(0.02)
    try expect(a.changed == 2 && a.focus == 1 && a.pending == 1, "single LSB + throttling")
    try verify(s.latest)
    pixels[w * h - 1] -= 1
    a = try submit(0.03)
    try expect(a.copied == 0 && a.pending == 0, "revert")
    pixels[w * h - 1] += 2
    a = try submit(0.04)
    try expect(a.pending == 1, "queue")
    a = try submit(0.49, true)
    try expect(a.pending == 1 && a.copied == 0, "early drain")
    a = try submit(0.5, true)
    try expect(a.outer == 1 && a.pending == 0 && a.bytes == 12, "partial edge drain")
    try verify(s.output)
    for i in 1...70 {
      for j in 1...11 { pixels[(i * 1091 + j * 2387) % pixels.count] ^= UInt32(i * 257 + j) }
      _ = try submit(0.5 + Float(i) / 60)
    }
    try verify(s.latest)
    a = try submit(3, true)
    try expect(a.pending == 0, "coalesced drain")
    try verify(s.output)
    print("PASS", n, "px /", s.count, "tiles / 70 evolving frames / exact BGRA")
  }
  // 120 changing inputs in one second. Two zone clocks must not fragment into per-tile clocks.
  func frame(_ width: Int, _ height: Int, _ i: Int) -> MTLTexture {
    let desc = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm,
      width: width, height: height, mipmapped: false)
    desc.storageMode = .shared
    let texture = gpu.device.makeTexture(descriptor: desc)!
    let data = Pixels(repeating: 0xff00_0000 | UInt32(i) * 0x010101, count: width * height)
    data.withUnsafeBytes {
      texture.replace(region: MTLRegionMake2D(0, 0, width, height), mipmapLevel: 0,
        withBytes: $0.baseAddress!, bytesPerRow: width * 4)
    }
    return texture
  }
  let rateSurface = try Surface(gpu, 320, 180, 32)
  var rates = Policy()
  rates.side = 32
  rates.fast = 30
  rates.slow = 2
  var fastBatches = 0
  var slowBatches = 0
  for i in 0..<120 {
    let t = Float(i) / 120
    let cmd = gpu.queue.makeCommandBuffer()!
    let src = frame(320, 180, i)
    try rateSurface.encode(cmd, src, rates, t)
    cmd.commit()
    cmd.waitUntilCompleted()
    try expect(cmd.status == .completed, "clock dispatch")
    let s = rateSurface.sample(rates)
    fastBatches += s.focus > 0 ? 1 : 0
    slowBatches += s.outer > 0 ? 1 : 0
  }
  try expect(fastBatches == 30 && slowBatches == 2, "region rates")
  print("PASS 120 inputs / 30 ROI batches / 2 ambient batches")
  let s = try Surface(gpu, 256, 128, 64)
  var p = Policy()
  p.adaptive = true
  p.slow = 60
  p.region = .zero
  func step(_ i: Int, _ dirty: [CGRect]?, _ audit: Bool) throws -> Sample {
    let cmd = gpu.queue.makeCommandBuffer()!
    let src = frame(256, 128, i)
    try s.encode(cmd, src, p, Float(i) / 60, dirty: dirty, verify: audit)
    cmd.commit()
    cmd.waitUntilCompleted()
    try expect(cmd.status == .completed, "metal")
    return s.sample(p)
  }
  _ = try step(0, nil, false)
  let hint = [CGRect(x: 2, y: 2, width: 3, height: 3)]
  let sparse = try step(1, hint, false)
  try expect(sparse.scanned == 1 && sparse.changed == 1, "sparse")
  let audit = try step(2, hint, true)
  try expect(audit.missed == 7 && audit.changed == 8, "audit")
  for i in 3...10 { _ = try step(i, nil, false) }
  let hz = s.activity.contents().assumingMemoryBound(to: V4.self)[0].z
  try expect(hz == 60, "active promotion")
  var sound = SoundRing()
  let tone = (0..<4800).map { Float(sin(Double($0) * 2 * Double.pi * 440 / 48000)) * 0.5 }
  for _ in 0..<30 { tone.withUnsafeBufferPointer { sound.ingest($0) } }
  try expect(abs(sound.level + 9.031) < 0.01 && sound.parts.count <= 20, "audio RMS and capacity")
  try expect(sound.pull(0)["gap"] as? Bool == true, "audio overrun")
  try expect(sound.pull(30)["pcm"] as? String == "", "audio repeat")
  print("PASS PCM / RMS / bounded ring / gap")
  print("PASS sparse candidate, full audit repair, adaptive rise")
}
