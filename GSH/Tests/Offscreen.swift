import AppKit
import Metal

// Hidden AppKit content view. No screen capture, event posting or AX authorization.
extension Lab {
  func bitmap(_ gpu: GPU) throws -> MTLTexture {
    guard let view = window.contentView,
      let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds)
    else { throw Problem("offscreen_view") }
    view.cacheDisplay(in: view.bounds, to: rep)
    let w = 560
    let h = 310
    var pixels = Pixels(repeating: 0, count: w * h)
    try pixels.withUnsafeMutableBytes { bytes in
      guard let image = rep.cgImage,
        let ctx = CGContext(
          data: bytes.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
          space: CGColorSpaceCreateDeviceRGB(),
          bitmapInfo: CGBitmapInfo.byteOrder32Little.rawValue
            | CGImageAlphaInfo.premultipliedFirst.rawValue)
      else { throw Problem("offscreen_image") }
      ctx.setFillColor(gray: 0.14, alpha: 1)
      ctx.fill(view.bounds)
      ctx.draw(image, in: view.bounds)
    }
    let desc = MTLTextureDescriptor.texture2DDescriptor(
      pixelFormat: .bgra8Unorm, width: w, height: h, mipmapped: false)
    desc.usage = .shaderRead
    desc.storageMode = .shared
    guard let texture = gpu.device.makeTexture(descriptor: desc) else {
      throw Problem("offscreen_texture")
    }
    pixels.withUnsafeBytes {
      texture.replace(
        region: MTLRegionMake2D(0, 0, w, h), mipmapLevel: 0, withBytes: $0.baseAddress!,
        bytesPerRow: w * 4)
    }
    return texture
  }
  func click(_ input: Object) throws {
    guard let x = input["x"] as? Double, let y = input["y"] as? Double,
      (0..<1).contains(x), (0..<1).contains(y), let view = window.contentView,
      (input["button"] as? String ?? "left") == "left", (input["count"] as? Int ?? 1) == 1,
      let hit = view.hitTest(NSPoint(x: x * 560, y: (1 - y) * 310)) as? NSButton, hit.isEnabled
    else { throw Problem("offscreen_button_miss") }
    hit.sendAction(hit.action!, to: hit.target)
  }
}

@MainActor func isolatedExercise() async throws {
  try ensure(CommandLine.arguments.contains("--isolated"), "use --isolated")
  let model = Inspector(try GPU())
  let lab = Lab()
  let cells = [lab.start, lab.reset, lab.block]
  let frames = cells.map { $0.frame }.shuffled()
  for (button, frame) in zip(cells, frames) { button.frame = frame }
  try ensure(!lab.window.isVisible, "unexpected_visible_window")
  try model.mountExercise(lab)
  try await eventually(5, "offscreen_frame") { model.processed > 0 }
  let shell = model.shell
  shell.toggle()
  try ensure(shell.online, "exercise_rpc")
  print("SOCKET", shell.path)
  fflush(stdout)
  let end = CACurrentMediaTime() + 300
  defer { model.stop() }
  var last = ""
  while CACurrentMediaTime() < end && shell.online && !model.exerciseDone {
    let key = "\(lab.label.stringValue):\(lab.field.stringValue):\(lab.bar.doubleValue)"
    if last != key && model.exerciseReady {
      try model.paintExercise(lab)
      last = key
    }
    try await Task.sleep(nanoseconds: 20_000_000)
  }
}
