import AudioToolbox
import CoreMedia
import Foundation
import QuartzCore

// Bounded, volatile application audio. No microphone or device capture.
struct SoundRing {
  struct Part {
    let id: Int, time: Double, samples: Data
  }
  private(set) var parts = [Part]()
  private(set) var seq = 0, peak = -96.0, level = -96.0
  private(set) var seen = 0.0
  var current: Double { CACurrentMediaTime() - seen < 0.4 ? level : -96 }
  mutating func expire() {
    let cutoff = CACurrentMediaTime() - 2
    parts.removeAll { $0.time < cutoff }
  }
  mutating func ingest(_ samples: UnsafeBufferPointer<Float>) {
    guard !samples.isEmpty && samples.count <= 48000 else { return }
    var sum = 0.0
    var high = 0.0
    var pcm = [Int16]()
    pcm.reserveCapacity(samples.count)
    for s in samples {
      let v = s.isFinite ? min(1, max(-1, Double(s))) : 0
      high = max(high, abs(v))
      sum += v * v
      pcm.append(Int16((v * 32767).rounded()).littleEndian)
    }
    level = max(-96, 10 * log10(max(1e-12, sum / Double(samples.count))))
    peak = max(-96, 20 * log10(max(1e-12, high)))
    seq += 1
    seen = CACurrentMediaTime()
    parts.append(Part(id: seq, time: seen, samples: pcm.withUnsafeBytes { Data($0) }))
    expire()
    while parts.count > 512 || parts.reduce(0, { $0 + $1.samples.count }) > 192000 {
      parts.removeFirst()
    }
  }
  mutating func accept(_ sample: CMSampleBuffer) throws {
    guard let format = sample.formatDescription?.audioStreamBasicDescription,
      format.mFormatID == kAudioFormatLinearPCM, format.mFormatFlags & kAudioFormatFlagIsFloat != 0,
      format.mBitsPerChannel == 32, format.mChannelsPerFrame == 1, format.mSampleRate == 48000
    else { throw Problem("无法识别音频格式") }
    try sample.withAudioBufferList { list, _ in
      guard let buf = list.first, let base = buf.mData else { return }
      ingest(
        .init(start: base.assumingMemoryBound(to: Float.self), count: Int(buf.mDataByteSize) / 4))
    }
  }
  mutating func pull(_ since: Int) -> Object {
    expire()
    var out = Data()
    for b in parts where b.id > since { out.append(b.samples) }
    return [
      "seq": seq, "gap": since < (parts.first?.id ?? (seq + 1)) - 1, "sampleRate": 48000,
      "channels": 1, "format": "s16le", "pcm": out.base64EncodedString(), "db": current,
    ]
  }
}
