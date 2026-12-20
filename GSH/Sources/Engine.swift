import CoreVideo
import Foundation
import Metal
import QuartzCore

typealias V4 = SIMD4<Float>
struct Policy {
  static var initial: Policy {
    var p = Policy()
    p.adaptive = true
    p.slow = 30
    return p
  }
  var adaptive = false
  var sparse = true
  var side = 64
  var fast = 60
  var slow = 2
  var region = CGRect(x: 0.25, y: 0.08, width: 0.5, height: 0.8)
  func args(_ time: Float, first: Bool = false, drain: Bool = false) -> [V4] {
    [
      V4(time, Float(side), Float(fast), Float(slow)),
      V4(Float(region.minX), Float(region.minY), Float(region.maxX), Float(region.maxY)),
      V4(first ? 1 : 0, drain ? 1 : 0, 0, 0),
    ]
  }
}
final class GPU {
  let device: MTLDevice
  let queue: MTLCommandQueue
  let pipelines: [String: MTLComputePipelineState]
  let render: MTLRenderPipelineState
  let cache: CVMetalTextureCache
  init() throws {
    guard let d = MTLCreateSystemDefaultDevice(), let q = d.makeCommandQueue()
    else { throw Problem("没有可用的 Metal 设备") }
    device = d
    queue = q
    var cc: CVMetalTextureCache?
    guard CVMetalTextureCacheCreate(nil, nil, d, nil, &cc) == kCVReturnSuccess, let cc else {
      throw Problem("无法创建纹理缓存")
    }
    cache = cc
    guard let url = Bundle.main.url(forResource: "Canvas", withExtension: "metal") else {
      throw Problem("缺少 Canvas.metal")
    }
    let lib = try d.makeLibrary(source: String(contentsOf: url, encoding: .utf8), options: nil)
    var result = [String: MTLComputePipelineState]()
    let kernels = ["compareTiles", "copyTiles", "drainTiles"]
    for name in kernels {
      guard let fn = lib.makeFunction(name: name) else { throw Problem("无法加载 " + name) }
      result[name] = try d.makeComputePipelineState(function: fn)
    }
    pipelines = result
    let desc = MTLRenderPipelineDescriptor()
    desc.vertexFunction = lib.makeFunction(name: "fullScreen")
    desc.fragmentFunction = lib.makeFunction(name: "preview")
    desc.colorAttachments[0].pixelFormat = .bgra8Unorm
    render = try d.makeRenderPipelineState(descriptor: desc)
  }
  func map(_ b: CVPixelBuffer) throws -> CVMetalTexture {
    var ref: CVMetalTexture?
    let rc = CVMetalTextureCacheCreateTextureFromImage(
      nil, cache, b, nil, .bgra8Unorm,
      CVPixelBufferGetWidth(b), CVPixelBufferGetHeight(b), 0, &ref)
    guard rc == kCVReturnSuccess, let ref else { throw Problem("无法映射 BGRA 纹理 (\(rc))") }
    return ref
  }
  func texture(_ w: Int, _ h: Int) throws -> MTLTexture {
    guard w > 0, h > 0, w <= 16384, h <= 16384, w * h <= 34_000_000 else {
      throw Problem("画布超出 3400 万像素上限")
    }
    let desc = MTLTextureDescriptor.texture2DDescriptor(
      pixelFormat: .bgra8Unorm, width: w, height: h, mipmapped: false)
    desc.storageMode = .private
    desc.usage = [.shaderRead, .shaderWrite]
    guard let t = device.makeTexture(descriptor: desc) else { throw Problem("GPU 画布分配失败") }
    return t
  }
}
struct Sample {
  var published = [Int]()
  var mutations = [Int]()
  var changedRegions = 0
  var scanned = 0, missed = 0
  var changed = 0, copied = 0, pending = 0, focus = 0, outer = 0, bytes = 0
  var next = Double.infinity
}
final class Surface {
  let gpu: GPU
  let w: Int, h: Int, n: Int, cols: Int, rows: Int
  let latest: MTLTexture, output: MTLTexture
  let tiles: MTLBuffer
  let activity: MTLBuffer, candidates: MTLBuffer
  private var lastTime: Double = 0
  private var scanned = 0
  private var audit: [UInt32]?
  var first = true
  var writing = false  // Gate readback until tile metadata for this GPU write is consumed.
  private var slots = [-1, -1], rates = [0, 0]
  private var deadline = [Double.infinity, Double.infinity]
  var count: Int { cols * rows }
  init(_ gpu: GPU, _ w: Int, _ h: Int, _ side: Int) throws {
    self.gpu = gpu
    self.w = w
    self.h = h
    n = side
    cols = (w + side - 1) / side
    rows = (h + side - 1) / side
    latest = try gpu.texture(w, h)
    output = try gpu.texture(w, h)
    guard let b = gpu.device.makeBuffer(length: cols * rows * 16, options: .storageModeShared)
    else { throw Problem("无法创建分区表") }
    tiles = b
    guard let c = gpu.device.makeBuffer(length: cols * rows * 16, options: .storageModeShared),
      let m = gpu.device.makeBuffer(length: cols * rows * 4, options: .storageModeShared)
    else { throw Problem("区域元数据分配失败") }
    activity = c
    candidates = m
  }
  // One writer in flight. Queue order also serializes preview reads.
  func encode(
    _ cmd: MTLCommandBuffer, _ src: MTLTexture?, _ policy: Policy, _ time: Float,
    dirty: [CGRect]? = nil, verify: Bool = false, regions: [(Box, Int)] = []
  ) throws {
    guard policy.side == n, src != nil || !first,
      src == nil || (src!.width == w && src!.height == h)
    else { throw Problem("来源尺寸或分块基线无效") }
    var args = policy.args(time, first: first, drain: src == nil)
    // All tiles in a zone share a cadence. Skip missed slots instead of replaying.
    var gates = V4.zero
    for (i, rate) in [policy.fast, policy.slow].enumerated() {
      let slot = Int(floor((Double(time) + 0.000001) * Double(rate)))
      gates[i] = (first || rates[i] != rate || slots[i] != slot) ? 1 : 0
      slots[i] = slot
      rates[i] = rate
      deadline[i] = Double(slot + 1) / Double(rate)
    }
    gates.z = policy.adaptive ? 1 : 0
    args.append(gates)
    try ensure(regions.count <= 8, "区域过多")
    args.append(V4(Float(regions.count), 0, 0, 0))
    for (r, threshold) in regions {
      args.append(V4(Float(r.x), Float(r.y), Float(r.x + r.w), Float(r.y + r.h)))
      args.append(V4(Float(threshold), 0, 0, 0))
    }
    lastTime = Double(time)
    let m = candidates.contents().bindMemory(to: UInt32.self, capacity: count)
    audit = nil
    scanned = src == nil ? 0 : count
    if !first, src != nil, policy.sparse, let rects = dirty, !rects.isEmpty, rects.count <= 256,
      rects.allSatisfy({ !$0.isEmpty && CGRect(x: 0, y: 0, width: w, height: h).contains($0) })
    {
      var flags = [UInt32](repeating: 0, count: count)
      for r in rects {
        for y in Int(r.minY) / n...min(rows - 1, (Int(ceil(r.maxY)) - 1) / n) {
          for x in Int(r.minX) / n...min(cols - 1, (Int(ceil(r.maxX)) - 1) / n) {
            flags[y * cols + x] = 1
          }
        }
      }
      let pending = tiles.contents().assumingMemoryBound(to: V4.self)
      for i in 0..<count where pending[i].z > 0 { flags[i] = 1 }
      if verify {
        audit = flags
        m.update(repeating: 1, count: count)
      } else {
        scanned = flags.reduce(0) { $0 + Int($1) }
        flags.withUnsafeBufferPointer { m.update(from: $0.baseAddress!, count: count) }
      }
    } else {
      m.update(repeating: 1, count: count)
    }
    for name in ["compareTiles", src == nil ? "drainTiles" : "copyTiles"] {
      guard let e = cmd.makeComputeCommandEncoder() else { throw Problem("无法调度 " + name) }
      e.setComputePipelineState(gpu.pipelines[name]!)
      let textures = name == "drainTiles" ? [latest, output] : [src ?? latest, latest, output]
      for (i, t) in textures.enumerated() { e.setTexture(t, index: i) }
      e.setBuffer(tiles, offset: 0, index: 0)
      if name == "compareTiles" {
        e.setBuffer(activity, offset: 0, index: 2)
        e.setBuffer(candidates, offset: 0, index: 3)
      }
      args.withUnsafeBytes { e.setBytes($0.baseAddress!, length: $0.count, index: 1) }
      e.dispatchThreadgroups(
        .init(width: cols, height: rows, depth: 1),
        threadsPerThreadgroup: .init(width: 16, height: 16, depth: 1))
      e.endEncoding()
    }
    first = false
  }
  func sample(_ policy: Policy) -> Sample {
    var s = Sample()
    s.scanned = scanned
    let a = activity.contents().bindMemory(to: V4.self, capacity: count)
    let p = tiles.contents().bindMemory(to: V4.self, capacity: count)
    for i in 0..<count {
      let t = p[i]
      let mask = Int(t.w)
      s.changedRegions |= mask >> 3
      let hot = mask & 4 != 0
      if mask & 1 != 0 {
        s.changed += 1
        s.mutations.append(i)
        if audit?[i] == 0 { s.missed += 1 }
      }
      if mask & 2 != 0 {
        s.copied += 1
        s.published.append(i)
        if hot { s.focus += 1 } else { s.outer += 1 }
        s.bytes += 4 * min(n, w - i % cols * n) * min(n, h - i / cols * n)
      }
      if t.z > 0 {
        s.pending += 1
        let hz = Double(a[i].z)
        let due =
          policy.adaptive && !hot
          ? (floor((lastTime + 0.000001) * hz) + 1) / hz : deadline[hot ? 0 : 1]
        s.next = min(s.next, due)
      }
    }
    return s
  }
}
