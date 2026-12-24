import CoreGraphics
import Foundation
import Metal

typealias Pixels = [UInt32]
struct Box: Equatable {
  var x: Int, y: Int, w: Int, h: Int
  var count: Int { w * h }
  func inside(_ width: Int, _ height: Int) -> Bool {
    x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= width && y + h <= height
  }
  var pitch: Int { ((w * 4 + 255) / 256) * 256 }
  var vector: [Int] { [x, y, w, h] }
  var storage: Int { pitch * h }
  func contains(_ b: Box) -> Bool {
    b.x >= x && b.y >= y && b.x + b.w <= x + w && b.y + b.h <= y + h
  }
}

// One immutable readback for a captured region. OCR and PNG share its row layout.
struct Staging {
  let buffer: MTLBuffer
  let area: Box

  func image(_ crop: Box) throws -> CGImage {
    guard area.contains(crop) else { throw Problem("invalid_crop") }
    let start = (crop.y - area.y) * area.pitch + (crop.x - area.x) * 4
    let bytes = buffer.contents().advanced(by: start)
    let row = crop.w * 4
    var data = Data(count: row * crop.h)
    data.withUnsafeMutableBytes { dest in
      for y in 0..<crop.h { memcpy(dest.baseAddress! + y * row, bytes + y * area.pitch, row) }
    }
    guard let provider = CGDataProvider(data: data as CFData),
      let image = CGImage(
        width: crop.w, height: crop.h, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: row,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: [.byteOrder32Little, CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue)],
        provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
    else { throw Problem("image_failed") }
    return image
  }
}

func download(
  _ gpu: GPU, _ texture: MTLTexture, _ b: Box,
  _ finish: @escaping (Result<Staging, Error>) -> Void
) {
  guard b.inside(texture.width, texture.height) else {
    finish(.failure(Problem("区域越界")))
    return
  }
  guard let buffer = gpu.device.makeBuffer(length: b.storage, options: .storageModeShared),
    let cmd = gpu.queue.makeCommandBuffer(), let blit = cmd.makeBlitCommandEncoder()
  else {
    finish(.failure(Problem("无法分配下载缓冲")))
    return
  }
  blit.copy(
    from: texture, sourceSlice: 0, sourceLevel: 0, sourceOrigin: .init(x: b.x, y: b.y, z: 0),
    sourceSize: .init(width: b.w, height: b.h, depth: 1), to: buffer, destinationOffset: 0,
    destinationBytesPerRow: b.pitch, destinationBytesPerImage: b.storage)
  blit.endEncoding()
  cmd.addCompletedHandler { c in
    if c.status == .completed {
      finish(.success(Staging(buffer: buffer, area: b)))
    } else {
      finish(.failure(Problem("GPU 读回失败")))
    }
  }
  cmd.commit()
}
