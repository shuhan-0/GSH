//! Bounded, volatile Windows WASAPI loopback audio ring (system/app output).
//! Starts lazily on demand, auto-recovers on output device switch, never writes
//! audio to disk, and shuts down cleanly on drop.
use anyhow::{anyhow, ensure, Result};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    core::GUID,
    Win32::{
        Media::Audio::*,
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
            COINIT_MULTITHREADED,
        },
    },
};

const TARGET_RATE: u32 = 16_000;
const MAX_AGE: Duration = Duration::from_millis(2500);
const MAX_BYTES: usize = (TARGET_RATE as usize) * 2 * 3; // ~3 seconds of mono s16le
const WAVE_FORMAT_PCM_TAG: u16 = 0x0001;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 0x0003;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const AUDCLNT_E_DEVICE_INVALIDATED_HR: i32 = 0x8889_0004_u32 as i32;
const AUDCLNT_E_SERVICE_NOT_RUNNING_HR: i32 = 0x8889_0010_u32 as i32;

struct Part {
    id: u64,
    at: Instant,
    bytes: Vec<u8>,
}

struct Ring {
    parts: VecDeque<Part>,
    total_bytes: usize,
    seq: u64,
    level_db: f64,
    peak_db: f64,
    seen: Option<Instant>,
    error: Option<String>,
}

impl Ring {
    fn new() -> Self {
        Self {
            parts: VecDeque::new(),
            total_bytes: 0,
            seq: 0,
            level_db: -96.0,
            peak_db: -96.0,
            seen: None,
            error: None,
        }
    }

    fn expire(&mut self, now: Instant) {
        while let Some(front) = self.parts.front() {
            if now.saturating_duration_since(front.at) > MAX_AGE || self.total_bytes > MAX_BYTES {
                if let Some(old) = self.parts.pop_front() {
                    self.total_bytes = self.total_bytes.saturating_sub(old.bytes.len());
                }
            } else {
                break;
            }
        }
    }

    fn ingest_mono_f32(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let mut sum = 0.0f64;
        let mut peak = 0.0f64;
        let mut pcm = Vec::with_capacity(samples.len() * 2);
        for &raw in samples {
            let v = if raw.is_finite() {
                (raw as f64).clamp(-1.0, 1.0)
            } else {
                0.0
            };
            peak = peak.max(v.abs());
            sum += v * v;
            let s = (v * 32767.0).round() as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
        }
        let now = Instant::now();
        self.level_db = (-96.0f64).max(10.0 * (sum / samples.len() as f64).max(1e-12).log10());
        self.peak_db = (-96.0f64).max(20.0 * peak.max(1e-12).log10());
        self.seq += 1;
        self.seen = Some(now);
        self.total_bytes += pcm.len();
        self.parts.push_back(Part {
            id: self.seq,
            at: now,
            bytes: pcm,
        });
        self.expire(now);
    }

    fn pull(&mut self, since: u64) -> Value {
        let now = Instant::now();
        self.expire(now);
        let mut out = Vec::new();
        for p in &self.parts {
            if p.id > since {
                out.extend_from_slice(&p.bytes);
            }
        }
        let first_id = self.parts.front().map_or(self.seq.saturating_add(1), |p| p.id);
        let gap = since > self.seq || (since > 0 && since.saturating_add(1) < first_id);
        let fresh = self
            .seen
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(500));
        let db = if fresh { self.level_db } else { -96.0 };
        let peak_db = if fresh { self.peak_db } else { -96.0 };
        json!({
            "enabled": true,
            "seq": self.seq,
            "gap": gap,
            "sampleRate": TARGET_RATE,
            "channels": 1,
            "format": "s16le",
            "pcm": encode_base64(&out),
            "bytes": out.len(),
            "db": (db * 10.0).round() / 10.0,
            "peakDb": (peak_db * 10.0).round() / 10.0,
            "error": self.error,
        })
    }
}

pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// Streaming mono linear resampler preserving fractional phase across packets.
struct Resampler {
    ratio: f64,
    phase: f64,
    prev: f32,
    has_prev: bool,
}

impl Resampler {
    fn new(src_rate: u32, dst_rate: u32) -> Self {
        Self {
            ratio: if dst_rate == 0 {
                1.0
            } else {
                src_rate as f64 / dst_rate as f64
            },
            phase: 0.0,
            prev: 0.0,
            has_prev: false,
        }
    }

    fn push(&mut self, input: &[f32]) -> Vec<f32> {
        if input.is_empty() || self.ratio <= 0.0 {
            return Vec::new();
        }
        if (self.ratio - 1.0).abs() < 1e-9 {
            self.prev = *input.last().unwrap_or(&0.0);
            self.has_prev = true;
            return input.to_vec();
        }
        let est = ((input.len() as f64) / self.ratio).ceil() as usize + 2;
        let mut out = Vec::with_capacity(est);
        let n = input.len() as f64;
        while self.phase < n {
            let idx = self.phase.floor() as isize;
            let frac = (self.phase - idx as f64) as f32;
            let s0 = if idx < 0 {
                if self.has_prev {
                    self.prev
                } else {
                    input[0]
                }
            } else {
                input[idx as usize]
            };
            let s1 = input[((idx + 1).max(0) as usize).min(input.len() - 1)];
            out.push(s0 * (1.0 - frac) + s1 * frac);
            self.phase += self.ratio;
        }
        self.phase -= n;
        self.prev = *input.last().unwrap_or(&0.0);
        self.has_prev = true;
        out
    }
}

enum SampleKind {
    F32,
    I16,
}

unsafe fn detect_format(wf: *const WAVEFORMATEX) -> Result<(u32, usize, SampleKind)> {
    let base = ptr::read_unaligned(wf);
    let rate = base.nSamplesPerSec;
    ensure!(rate > 0 && base.nChannels >= 1, "invalid_audio_format");
    let channels = base.nChannels as usize;
    let bits = base.wBitsPerSample;
    let kind = match base.wFormatTag {
        WAVE_FORMAT_IEEE_FLOAT_TAG if bits == 32 => SampleKind::F32,
        WAVE_FORMAT_PCM_TAG if bits == 16 => SampleKind::I16,
        WAVE_FORMAT_EXTENSIBLE_TAG => {
            ensure!(base.cbSize >= 22, "invalid_audio_extensible");
            let ext = ptr::read_unaligned(wf.cast::<WAVEFORMATEXTENSIBLE>());
            let sub = ptr::read_unaligned(ptr::addr_of!(ext.SubFormat));
            if sub == SUBTYPE_IEEE_FLOAT && bits == 32 {
                SampleKind::F32
            } else if sub == SUBTYPE_PCM && bits == 16 {
                SampleKind::I16
            } else {
                anyhow::bail!("unsupported_audio_subformat")
            }
        }
        _ => anyhow::bail!("unsupported_audio_format"),
    };
    Ok((rate, channels, kind))
}

struct ComGuard(bool);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn is_device_reset(err: &anyhow::Error) -> bool {
    err.downcast_ref::<windows::core::Error>().is_some_and(|e| {
        matches!(
            e.code().0,
            AUDCLNT_E_DEVICE_INVALIDATED_HR | AUDCLNT_E_SERVICE_NOT_RUNNING_HR
        )
    })
}

unsafe fn run_once(
    ring: &Arc<Mutex<Ring>>,
    stop: &Arc<AtomicBool>,
    ready: &mut Option<mpsc::Sender<Result<()>>>,
) -> Result<()> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let wf = client.GetMixFormat()?;
    let (src_rate, channels, kind) = match detect_format(wf) {
        Ok(v) => v,
        Err(e) => {
            CoTaskMemFree(Some(wf.cast()));
            return Err(e);
        }
    };
    let init = client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK,
        1_000_000, // 100ms buffer
        0,
        wf,
        None,
    );
    CoTaskMemFree(Some(wf.cast()));
    init?;
    let capture: IAudioCaptureClient = client.GetService()?;
    client.Start()?;
    if let Ok(mut guard) = ring.lock() {
        guard.error = None;
    }
    if let Some(tx) = ready.take() {
        let _ = tx.send(Ok(()));
    }

    let mut mono = Vec::with_capacity(4096);
    let mut resampler = Resampler::new(src_rate, TARGET_RATE);
    let sample_bytes = match kind {
        SampleKind::F32 => 4usize,
        SampleKind::I16 => 2usize,
    };

    while !stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(20));
        loop {
            let packet_len = capture.GetNextPacketSize()?;
            if packet_len == 0 {
                break;
            }
            let mut data_ptr = ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            capture.GetBuffer(&mut data_ptr, &mut frames, &mut flags, None, None)?;
            if frames == 0 {
                break;
            }
            mono.clear();
            let n = frames as usize;
            if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                mono.resize(n, 0.0);
            } else {
                let byte_len = n
                    .checked_mul(channels)
                    .and_then(|v| v.checked_mul(sample_bytes))
                    .ok_or_else(|| anyhow!("audio_frame_overflow"))?;
                let raw = std::slice::from_raw_parts(data_ptr, byte_len);
                let frame_stride = channels * sample_bytes;
                match kind {
                    SampleKind::F32 => {
                        for frame in raw.chunks_exact(frame_stride) {
                            let mut sum = 0.0f32;
                            for ch in frame.as_chunks::<4>().0 {
                                sum += f32::from_le_bytes(*ch);
                            }
                            mono.push(sum / channels as f32);
                        }
                    }
                    SampleKind::I16 => {
                        for frame in raw.chunks_exact(frame_stride) {
                            let mut sum = 0.0f32;
                            for ch in frame.as_chunks::<2>().0 {
                                sum += i16::from_le_bytes(*ch) as f32 / 32768.0;
                            }
                            mono.push(sum / channels as f32);
                        }
                    }
                }
            }
            capture.ReleaseBuffer(frames)?;
            if !mono.is_empty() {
                let resampled = resampler.push(&mono);
                if let Ok(mut guard) = ring.lock() {
                    guard.ingest_mono_f32(&resampled);
                }
            }
        }
    }
    let _ = client.Stop();
    Ok(())
}

unsafe fn run_loopback(
    ring: Arc<Mutex<Ring>>,
    stop: Arc<AtomicBool>,
    mut ready: Option<mpsc::Sender<Result<()>>>,
) {
    let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
    let _com = ComGuard(com_ok);
    while !stop.load(Ordering::Acquire) {
        match run_once(&ring, &stop, &mut ready) {
            Ok(()) => break,
            Err(e) => {
                let msg = e.to_string();
                if let Ok(mut guard) = ring.lock() {
                    guard.error = Some(msg.clone());
                }
                if let Some(tx) = ready.take() {
                    let _ = tx.send(Err(anyhow!(msg)));
                    return;
                }
                if !is_device_reset(&e) {
                    return;
                }
                for _ in 0..15 {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }
}

pub struct AudioLoopback {
    ring: Arc<Mutex<Ring>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AudioLoopback {
    pub fn start() -> Result<Self> {
        let ring = Arc::new(Mutex::new(Ring::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let r = ring.clone();
        let s = stop.clone();
        let thread = thread::spawn(move || unsafe {
            run_loopback(r, s, Some(ready_tx));
        });
        match ready_rx.recv_timeout(Duration::from_millis(1500)) {
            Ok(Ok(())) => Ok(Self {
                ring,
                stop,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                stop.store(true, Ordering::Release);
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::Release);
                let _ = thread.join();
                Err(anyhow!("audio_init_timeout"))
            }
        }
    }

    pub fn pull(&self, since: u64) -> Result<Value> {
        let mut guard = self.ring.lock().map_err(|_| anyhow!("audio_lock"))?;
        Ok(guard.pull(since))
    }
}

impl Drop for AudioLoopback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_and_streaming_resampler_work() {
        assert_eq!(encode_base64(b"hello"), "aGVsbG8=");
        assert_eq!(encode_base64(b"a"), "YQ==");
        assert_eq!(encode_base64(b""), "");

        let src: Vec<f32> = (0..480).map(|i| i as f32 / 480.0).collect();
        let mut r = Resampler::new(48_000, 16_000);
        let a = r.push(&src[..240]);
        let b = r.push(&src[240..]);
        assert_eq!(a.len() + b.len(), 160);
        assert!((a[0] - 0.0).abs() < 1e-4);
        assert!((b[0] - 0.5).abs() < 0.02);
    }

    #[test]
    fn ring_tracks_seq_gap_overflow_and_db() {
        let mut ring = Ring::new();
        ring.ingest_mono_f32(&[0.5; 160]);
        let v = ring.pull(0);
        assert_eq!(v["seq"], 1);
        assert_eq!(v["bytes"], 320);
        assert_eq!(v["gap"], false);
        assert!(v["db"].as_f64().unwrap() > -8.0);
        let empty = ring.pull(1);
        assert_eq!(empty["bytes"], 0);
        assert_eq!(empty["gap"], false);
        // u64::MAX must not panic and must report gap: true (cursor ahead of ring).
        let huge = ring.pull(u64::MAX);
        assert_eq!(huge["gap"], true);
    }
}
