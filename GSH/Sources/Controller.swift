import CoreMedia
import MetalKit
import ScreenCaptureKit
import SwiftUI

struct Report {
  var scan = 0.0, misses = 0, fps = 0.0, p95 = 0.0, changeRate = 0.0
  var hot = 0.0, cold = 0.0, pending = 0
}
struct Bucket {
  var scanned = 0, inputs = 0, changed = 0
  var perTile = [Int: Int](), focusPeak = 0, ambientPeak = 0
  var times = [Double]()
  mutating func record(_ sample: Sample, _ time: Double, _ surface: Surface) {
    let flags = surface.tiles.contents().assumingMemoryBound(to: V4.self)
    for id in sample.published {
      perTile[id, default: 0] += 1
      let total = perTile[id]!
      if Int(flags[id].w) & 4 != 0 {
        focusPeak = max(focusPeak, total)
      } else {
        ambientPeak = max(ambientPeak, total)
      }
    }
    scanned += sample.scanned
    changed += sample.changed
    times.append(time)
  }
}
final class Inspector: NSObject, ObservableObject, SCContentSharingPickerObserver, SCStreamOutput,
  SCStreamDelegate
{
  let gpu: GPU
#if GSH_TESTS
  var lab: Lab?, labToken = UUID()
#else
  var lab: ExerciseWindow? { nil }
  let exercise = false
#endif
  lazy var shell = Session(self)
  private var rects: [CGRect]?, lastAudit = -2.0, misses = 0
  private(set) var sharedDisplay: CGDirectDisplayID?
  private(set) var selected: SCWindow?
  private var receivedAt = 0.0
  private(set) var geometryID = 0
  private(set) var coveredInputs = 0
  private(set) var previousGeometry: [Double]?
  private var idleCheck: (CVPixelBuffer, [CGRect], Double)?
  @Published var policy = Policy.initial {
    didSet {
      if oldValue.side != policy.side { rebuild() }
      if oldValue.slow != policy.slow || oldValue.fast != policy.fast
        || oldValue.region != policy.region || oldValue.adaptive != policy.adaptive
      {
        nextDue = 0
        bucket.perTile.removeAll()
      }
      redraw()
    }
  }
  @Published var size = CGSize(width: 1280, height: 720)
  @Published var live = false
  @Published var picking = false
  @Published var running = false
  @Published var note = ""
  @Published var stats = Report()
  weak var view: MTKView?
  var canvas: Surface?
  private var stream: SCStream?
  private var streamConfig: SCStreamConfiguration?
  private var resize: DispatchWorkItem?
  @Published var soundOn = false
  @Published var soundChanging = false
  var sound = SoundRing()
  private var wasLoud = false
  func setSound(_ enable: Bool) {
    guard !soundChanging, let stream, let cfg = streamConfig, live, lab == nil else { return }
    soundChanging = true
    sound = SoundRing()
    wasLoud = false
    if !enable { soundOn = false }
    cfg.capturesAudio = enable
    stream.updateConfiguration(cfg) { [weak self, weak stream] error in
      DispatchQueue.main.async {
        guard let self, let stream, self.stream === stream else { return }
        self.soundChanging = false
        if let error {
          self.stop(error.localizedDescription)
          return
        }
        self.soundOn = enable
        self.shell.event(enable ? "audio.on" : "audio.off")
      }
    }
  }
  private var tickTimer: Timer?
  private func updateTimer() {
    let interval =
      running
      ? (waiting > 0 || latestBuffer != nil || rebase != nil ? 1.0 / 60 : 0.5) : 0
    if (tickTimer?.timeInterval ?? 0) == interval { return }
    tickTimer?.invalidate()
    tickTimer = nil
    guard interval > 0 else { return }
    let timer = Timer(timeInterval: interval, repeats: true) { [weak self] _ in self?.tick() }
    RunLoop.main.add(timer, forMode: .common)
    tickTimer = timer
  }
  private var lastReport = 0.0, origin = CACurrentMediaTime(), nextDue = Double.infinity
  private var bucket = Bucket(), waiting = 0
  private var busy = false, latestBuffer: CVPixelBuffer?, rebase: MTLTexture?
  private var epoch = 0, generation = 0

  var clock: Double { CACurrentMediaTime() - origin }
  var processed: Int { generation }
  private(set) var revision = 0
  var shape: String { "\(Int(size.width)) × \(Int(size.height))" }
  var cols: Int { (Int(size.width) + policy.side - 1) / policy.side }
  var rows: Int { (Int(size.height) + policy.side - 1) / policy.side }
  init(_ gpu: GPU) {
    self.gpu = gpu
    super.init()
    let picker = SCContentSharingPicker.shared
    picker.add(self)
    var c = SCContentSharingPickerConfiguration()
    c.allowedPickerModes = dshHelper ? [.singleWindow,.singleDisplay] : [.singleWindow]
    c.excludedBundleIDs = [Bundle.main.bundleIdentifier ?? "local.gsh.inspector"]
    c.allowsChangingSelectedContent = false
    picker.defaultConfiguration = c
  }
  private var shareDSH=false
  func pick(dsh:Bool=false) {
    guard !picking else { return }
    shareDSH=dsh
    picking = true
    let p = SCContentSharingPicker.shared
    p.isActive = true
    p.present()
  }
  func contentSharingPicker(_ picker: SCContentSharingPicker, didCancelFor stream: SCStream?) {
    DispatchQueue.main.async {
      self.picking = false
      if !self.live { picker.isActive = false }
    }
  }
  func contentSharingPickerStartDidFailWithError(_ error: Error) {
    DispatchQueue.main.async {
      self.picking = false
      self.note = error.localizedDescription
    }
  }
  func contentSharingPicker(
    _ picker: SCContentSharingPicker, didUpdateWith filter: SCContentFilter, for stream: SCStream?
  ) {
    DispatchQueue.main.async {
      guard self.picking || (stream != nil && self.stream === stream) else { return }
      let connect=self.picking && self.shareDSH
      self.picking = false
      self.shareDSH=false
      self.start(filter)
      if connect {
        let source=self.stream
        Task { @MainActor in
          for _ in 0..<120 {
            guard self.stream === source && self.running else {return}
            if self.processed>0 {if !self.shell.online {self.shell.toggle()};return}
            try? await Task.sleep(nanoseconds:50_000_000)
          }
          self.shell.info="尚未收到首帧，请重新选择窗口"
        }
      }
    }
  }
  func start(_ filter: SCContentFilter, testSource: Bool = false) {
    clear()
    if #available(macOS 15.2, *), filter.style == .window, filter.includedWindows.count == 1 {
      selected = filter.includedWindows.first
    } else if #available(macOS 15.2, *), dshHelper, filter.style == .display, filter.includedDisplays.count == 1 {
      sharedDisplay = filter.includedDisplays.first?.displayID
    }
    let c = SCStreamConfiguration()
    let scale = CGFloat(filter.pointPixelScale)
    c.width = max(1, Int(ceil(filter.contentRect.width * scale)))
    c.height = max(1, Int(ceil(filter.contentRect.height * scale)))
    c.minimumFrameInterval = CMTime(value: 1, timescale: 60)
    c.queueDepth = 5
    c.capturesAudio = false
    if #available(macOS 14.0, *) { c.ignoreShadowsSingleWindow = true }
    c.showsCursor = !testSource
    c.sampleRate = 48000
    c.channelCount = 1
    c.excludesCurrentProcessAudio = true
    streamConfig = c
    c.pixelFormat = kCVPixelFormatType_32BGRA
    c.scalesToFit = true
    c.ignoreGlobalClipSingleWindow = true
    let s = SCStream(filter: filter, configuration: c, delegate: self)
    stream = s
    live = true
    running = true
    size = CGSize(width: c.width, height: c.height)
    note = "等待首帧…"
    updateTimer()
    do {
      try s.addStreamOutput(self, type: .screen, sampleHandlerQueue: .main)
      try s.addStreamOutput(self, type: .audio, sampleHandlerQueue: .main)
      s.startCapture { [weak self, weak s] error in
        if let error {
          DispatchQueue.main.async {
            guard let self, let s, self.stream === s else { return }
            self.stop(error.localizedDescription)
          }
        }
      }
    } catch { stop(error.localizedDescription) }
  }
  func pauseStream(temporary: Bool) {
    resize?.cancel()
    if soundOn || soundChanging {
      stop("音频会话已停止")
      return
    }
    if !temporary && shell.suspended { shell.invalidate() }
    if canvas != nil {
      lastAudit = -2
      previousGeometry = nil
      latestBuffer = nil
      rebase = nil
      idleCheck = nil
      epoch += 1
      canvas = nil
      generation = 0
      waiting = 0
      if temporary { shell.suspendCapture() } else { shell.invalidate() }
      resetStats()
      redraw()
    }
    note = "窗口暂停，等待系统恢复"

  }
  func stream(_ stream: SCStream, didStopWithError error: Error) {
    DispatchQueue.main.async {
      if self.stream === stream { self.stop(error.localizedDescription) }
    }
  }
  func stream(
    _ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
    of type: SCStreamOutputType
  ) {
    if stream === self.stream, type == .audio, soundOn, running, canvas != nil {
      do {
        try sound.accept(sampleBuffer)
        let loud = sound.current > (wasLoud ? -55 : -42)
        if loud != wasLoud {
          shell.event(loud ? "audio.start" : "audio.quiet")
          wasLoud = loud
        }
      } catch {
        setSound(false)
        shell.info = error.localizedDescription
      }
      return
    }
    guard stream === self.stream, type == .screen, running,
      let meta = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false)
        as? [[SCStreamFrameInfo: Any]],
      let raw = meta.first?[.status] as? Int, let status = SCFrameStatus(rawValue: raw)
    else { return }
    switch status {
    case .idle, .started: return
    case .complete: break
    case .blank, .suspended:
      pauseStream(temporary: status == .suspended || selected != nil)
      return
    default:
      stop("窗口暂不可用，请重新选择")
      return
    }
    guard let b = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
    let sz = CGSize(width: CVPixelBufferGetWidth(b), height: CVPixelBufferGetHeight(b))
    if sz != size {
      size = sz
      rebase = nil
      rebuild()
    }
    if !note.isEmpty { note = "" }
    let values = meta.first ?? [:]
    func rect(_ key: SCStreamFrameInfo) -> CGRect? {
      if let dict = values[key] as? NSDictionary { return CGRect(dictionaryRepresentation: dict) }
      return values[key] as? CGRect
    }
    let content = rect(.contentRect) ?? .zero
    let geometry: [Double] = [
      content.minX, content.minY, content.width, content.height,
      (values[.contentScale] as? NSNumber)?.doubleValue ?? 1,
      (values[.scaleFactor] as? NSNumber)?.doubleValue ?? 1,
    ]
    if previousGeometry != geometry {
      geometryID += 1
      // A single-window stream keeps its old output size across fullscreen
      // transitions. Match the new window so hand coordinates exclude padding.
      if selected != nil, let cfg = streamConfig, let frame = rect(.screenRect),
         !frame.isEmpty, geometry[5] > 0 {
        let width = Int((frame.width * geometry[5]).rounded())
        let height = Int((frame.height * geometry[5]).rounded())
        resize?.cancel()
        if width > 0 && height > 0 && (width != cfg.width || height != cfg.height) {
          let update = DispatchWorkItem { [weak stream] in
            cfg.width = width
            cfg.height = height
            stream?.updateConfiguration(cfg, completionHandler: nil)
          }
          resize = update
          DispatchQueue.main.asyncAfter(deadline: .now() + 0.10, execute: update)
        }
      }
    }
    receivedAt = CACurrentMediaTime()
    rects = nil
    if latestBuffer != nil {
      coveredInputs += 1
    } else if previousGeometry == geometry, misses == 0 {
      if let list = values[.dirtyRects] as? [CGRect] {
        rects = list
      } else if let list = values[.dirtyRects] as? [NSValue] {
        rects = list.filter { String(cString: $0.objCType).hasPrefix("{CGRect") }.map {
          $0.rectValue
        }
        if rects?.count != list.count { rects = nil }
      }
    }
    previousGeometry = geometry
    idleCheck = nil
    latestBuffer = b
    pump()
  }
  private func clear() {
    resize?.cancel()
    resize = nil
    streamConfig = nil
    soundOn = false
    soundChanging = false
    sound = SoundRing()
    wasLoud = false
#if GSH_TESTS
    labToken = UUID()
    lab?.closed = nil
    lab?.window.close()
    lab = nil
#endif
    let old = stream
    stream = nil
    selected = nil
    sharedDisplay = nil
    previousGeometry = nil
    old?.stopCapture(completionHandler: { _ in })
    live = false
    running = false
    picking = false
    note = ""
    rebase = nil
    latestBuffer = nil
    rebuild()
  }
  func stop(_ message: String = "已停止，画布已释放") {
    clear()
    SCContentSharingPicker.shared.isActive = false
    note = message
  }
  private func rebuild() {
    if live, latestBuffer == nil, let old = canvas, old.w == Int(size.width),
      old.h == Int(size.height), !old.first
    {
      rebase = old.latest
    }
    if live && selected != nil && shell.online { shell.suspendCapture() }
    else { shell.invalidate() }
    coveredInputs = 0
    geometryID += 1
    rects = nil
    lastAudit = -2
    misses = 0
    idleCheck = nil
    epoch += 1
    canvas = nil
    origin = CACurrentMediaTime()
    generation = 0
    lastReport = 0
    nextDue = .infinity
    waiting = 0
    resetStats()
    redraw()
    updateTimer()
  }
  func resetStats() {
    stats = Report()
    bucket = Bucket()
    lastReport = clock
  }
  func redraw() {
    guard let v = view else { return }
    v.setNeedsDisplay(v.bounds)
  }
#if GSH_TESTS
  private(set) var exercise = false
  var exerciseDone = false
  var exerciseReady: Bool { !busy && exercise }
  func mountExercise(_ fixture: Lab) throws {
    clear()
    exercise = true
    lab = fixture
    size = CGSize(width: 560, height: 310)
    previousGeometry = [0, 0, 560, 310, 1, 1]
    running = true
    try paintExercise(fixture)
  }
  func paintExercise(_ fixture: Lab) throws {
    try ensure(exercise && fixture === lab && !fixture.window.isVisible, "invalid_fixture")
    submit(nil, prior: try fixture.bitmap(gpu))
  }
#endif
  private func tick() {
    if exercise { return }
    guard running else { return }
    let t = clock
    if t - lastReport >= 0.495 { report(t) }
    updateTimer()
    pump()
  }
  private func pump() {
    guard running && !busy else { return }
    if let b = latestBuffer {
      latestBuffer = nil
      rebase = nil
      submit(b, dirty: rects)
      rects = nil
    } else if let t = rebase {
      rebase = nil
      submit(nil, prior: t)
    } else if let (image, regions, at) = idleCheck, clock >= at {
      idleCheck = nil
      submit(image, dirty: regions, idleAudit: true)
    } else if waiting > 0 && clock >= nextDue && canvas != nil {
      submit(nil)
    }
  }
  private func submit(
    _ buffer: CVPixelBuffer?, prior: MTLTexture? = nil,
    dirty: [CGRect]? = nil, idleAudit: Bool = false
  ) {
    do {
      let t = clock
      let token = epoch
      var pol = policy
      let drain = buffer == nil && prior == nil
      if canvas == nil { canvas = try Surface(gpu, Int(size.width), Int(size.height), pol.side) }
      guard let s = canvas, let cmd = gpu.queue.makeCommandBuffer() else {
        throw Problem("无法创建命令缓冲")
      }
      var texture: MTLTexture? = prior
      var ref: CVMetalTexture?
      if let buffer {
        let cv = try gpu.map(buffer)
        ref = cv
        texture = CVMetalTextureGetTexture(cv)
        if texture == nil { throw Problem("无可用的输入纹理") }
      }
      let sensors = shell.eye.active
      // An armed one-shot must not rely on delayed audit of a source dirty hint.
      if sensors.contains(where: { $0.retain }) { pol.sparse = false }
      let audit = !drain && (idleAudit || t - lastAudit >= 1 || generation % 120 == 0)
      if !audit, pol.sparse, let buffer, let dirty, !dirty.isEmpty, dirty.count <= 256 {
        idleCheck = (buffer, dirty, t + 0.24)
      }
      if audit { lastAudit = t }
      let arrival = buffer == nil ? CACurrentMediaTime() : receivedAt
      let geometry = geometryID
      let skipped = coveredInputs
      try s.encode(
        cmd, texture, pol, Float(t), dirty: dirty, verify: audit,
        regions: sensors.map { ($0.box, $0.minDelta) })
      if !drain { revision += 1 }
      s.writing = true
      busy = true
      let retained = ref
      cmd.addCompletedHandler { [weak self] c in
        withExtendedLifetime((retained, buffer)) {}
        let duration = max(0, c.gpuEndTime - c.gpuStartTime) * 1000
        let error = c.status != .completed ? (c.error?.localizedDescription ?? "Metal 执行失败") : nil
        DispatchQueue.main.async {
          guard let self else { return }
          s.writing = false
          self.busy = false
          guard token == self.epoch else { self.pump(); return }
          if let error {
            self.stop(error)
            return
          }
          let a = s.sample(pol)
          if !drain && (!idleAudit || a.changed > 0) {
            self.generation += 1
            self.bucket.inputs += 1
          }
          self.waiting = a.pending
          self.nextDue =
            (pol.fast != self.policy.fast || pol.slow != self.policy.slow
              || pol.region != self.policy.region) ? 0 : a.next
          self.misses += a.missed
          if a.missed > 0 { self.rects = nil }
          self.shell.observe(
            a, s, sensors: sensors, arrival: arrival, geometry: geometry, skipped: skipped)
          var measured = a
          if idleAudit && a.changed == 0 { measured.scanned = 0 }
          self.bucket.record(measured, duration, s)
          if a.changed > 0 || a.copied > 0 {
            self.redraw()
          }
          self.updateTimer()
          if self.latestBuffer != nil { self.pump() }
        }
      }
      cmd.commit()
    } catch { stop(error.localizedDescription) }
  }
  private func report(_ t: Double) {
    sound.expire()
    let dt = t - lastReport
    var r = Report()
    r.misses = misses
    let total = cols * rows
    r.pending = waiting
    r.fps = Double(bucket.inputs) / dt
    r.hot = Double(bucket.focusPeak) / dt
    r.cold = Double(bucket.ambientPeak) / dt
    if bucket.inputs > 0 {
      let samples = Double(bucket.inputs * total)
      r.scan = 100 * Double(bucket.scanned) / samples
      r.changeRate = 100 * Double(bucket.changed) / samples
    }
    let v = bucket.times.sorted()
    if !v.isEmpty {
      r.p95 = v[Int(ceil(Double(v.count) * 0.95)) - 1]
    }
    stats = r
    bucket = Bucket()
    lastReport = t
  }
}
