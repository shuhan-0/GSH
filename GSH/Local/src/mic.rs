//! Pure-Rust Win32 `waveIn` 16 kHz mono 16-bit PCM microphone recorder.
//! Zero external dependencies, bounded 30-second in-memory capture, live RMS level meter.
use std::{
    ffi::c_void,
    mem::size_of,
    ptr::{self, null, null_mut},
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
};

pub type ChunkCallback = Arc<dyn Fn(&[u8]) + Send + Sync + 'static>;
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::Threading::{CreateEventW, SetEvent, WaitForSingleObject},
};

pub const SAMPLE_RATE: u32 = 16_000;
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;
const MAX_PCM_BYTES: usize = (SAMPLE_RATE as usize) * 2 * 30; // 30s cap
const BUF_FRAMES: usize = 1280; // 80 ms per buffer at 16 kHz
const BUF_BYTES: usize = BUF_FRAMES * 2;
const NUM_BUFS: usize = 4;

const WAVE_MAPPER: u32 = u32::MAX;
const WAVE_FORMAT_PCM: u16 = 1;
const CALLBACK_EVENT: u32 = 0x0005_0000;
const WHDR_DONE: u32 = 0x0000_0001;
const MMSYSERR_NOERROR: u32 = 0;

#[repr(C)]
struct WaveFormatEx {
    w_format_tag: u16,
    n_channels: u16,
    n_samples_per_sec: u32,
    n_avg_bytes_per_sec: u32,
    n_block_align: u16,
    w_bits_per_sample: u16,
    cb_size: u16,
}

#[repr(C)]
struct WaveHdr {
    lp_data: *mut u8,
    dw_buffer_length: u32,
    dw_bytes_recorded: u32,
    dw_user: usize,
    dw_flags: u32,
    dw_loops: u32,
    lp_next: *mut WaveHdr,
    reserved: usize,
}

#[link(name = "winmm")]
extern "system" {
    fn waveInGetNumDevs() -> u32;
    fn waveInOpen(
        phwi: *mut *mut c_void,
        u_device_id: u32,
        pwfx: *const WaveFormatEx,
        dw_callback: usize,
        dw_instance: usize,
        fdw_open: u32,
    ) -> u32;
    fn waveInPrepareHeader(hwi: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveInUnprepareHeader(hwi: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveInAddBuffer(hwi: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveInStart(hwi: *mut c_void) -> u32;
    fn waveInStop(hwi: *mut c_void) -> u32;
    fn waveInReset(hwi: *mut c_void) -> u32;
    fn waveInClose(hwi: *mut c_void) -> u32;
}

pub fn rms_level(pcm: &[u8]) -> u8 {
    if pcm.len() < 2 {
        return 0;
    }
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for s in pcm.as_chunks::<2>().0 {
        let v = i16::from_le_bytes([s[0], s[1]]) as f64 / 32768.0;
        sum += v * v;
        count += 1;
    }
    if count == 0 {
        return 0;
    }
    let rms = (sum / count as f64).sqrt();
    ((rms * 280.0).clamp(0.0, 100.0)).round() as u8
}

pub struct Recorder {
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    event: isize,
    level: Arc<AtomicU8>,
    pcm: Arc<Mutex<Vec<u8>>>,
    thread: Option<JoinHandle<()>>,
}

impl Recorder {
    #[allow(dead_code)]
    pub fn start() -> Result<Self, String> {
        Self::start_with_callback(None)
    }

    pub fn start_with_callback(callback: Option<ChunkCallback>) -> Result<Self, String> {
        unsafe {
            if waveInGetNumDevs() == 0 {
                return Err("未检测到可用麦克风设备。".into());
            }
            let event = CreateEventW(null(), 0, 0, null());
            if event.is_null() {
                return Err("无法初始化录音事件。".into());
            }
            let fmt = WaveFormatEx {
                w_format_tag: WAVE_FORMAT_PCM,
                n_channels: CHANNELS,
                n_samples_per_sec: SAMPLE_RATE,
                n_avg_bytes_per_sec: SAMPLE_RATE * u32::from(CHANNELS) * u32::from(BITS_PER_SAMPLE / 8),
                n_block_align: CHANNELS * (BITS_PER_SAMPLE / 8),
                w_bits_per_sample: BITS_PER_SAMPLE,
                cb_size: 0,
            };
            let mut hwi: *mut c_void = null_mut();
            let rc = waveInOpen(
                &mut hwi,
                WAVE_MAPPER,
                &fmt,
                event as usize,
                0,
                CALLBACK_EVENT,
            );
            if rc != MMSYSERR_NOERROR || hwi.is_null() {
                CloseHandle(event);
                return Err(format!("无法打开麦克风（错误码 {rc}），请检查系统麦克风权限。"));
            }

            let stop = Arc::new(AtomicBool::new(false));
            let finished = Arc::new(AtomicBool::new(false));
            let error = Arc::new(Mutex::new(None));
            let level = Arc::new(AtomicU8::new(0));
            let pcm = Arc::new(Mutex::new(Vec::with_capacity(SAMPLE_RATE as usize * 4)));
            let stop_c = stop.clone();
            let finished_c = finished.clone();
            let error_c = error.clone();
            let level_c = level.clone();
            let pcm_c = pcm.clone();
            let callback_c = callback.clone();
            let hwi_raw = hwi as usize;
            let ev_raw = event as isize;

            let handle = thread::spawn(move || {
                let hwi = hwi_raw as *mut c_void;
                let ev = ev_raw as HANDLE;
                let hdr_size = size_of::<WaveHdr>() as u32;
                let mut buffers: Vec<Box<[u8; BUF_BYTES]>> =
                    (0..NUM_BUFS).map(|_| Box::new([0u8; BUF_BYTES])).collect();
                let mut headers: Vec<Box<WaveHdr>> = buffers
                    .iter_mut()
                    .map(|b| {
                        Box::new(WaveHdr {
                            lp_data: b.as_mut_ptr(),
                            dw_buffer_length: BUF_BYTES as u32,
                            dw_bytes_recorded: 0,
                            dw_user: 0,
                            dw_flags: 0,
                            dw_loops: 0,
                            lp_next: null_mut(),
                            reserved: 0,
                        })
                    })
                    .collect();
                let hdr_ptrs: Vec<*mut WaveHdr> = headers.iter_mut().map(|h| h.as_mut() as *mut WaveHdr).collect();
                let mut prepared = [false; NUM_BUFS];
                let mut queued = [false; NUM_BUFS];
                let mut fail_msg: Option<String> = None;

                for i in 0..NUM_BUFS {
                    let p = hdr_ptrs[i];
                    let rc_p = waveInPrepareHeader(hwi, p, hdr_size);
                    if rc_p != MMSYSERR_NOERROR {
                        fail_msg = Some(format!("麦克风缓冲区初始化失败（错误码 {rc_p}）"));
                        break;
                    }
                    prepared[i] = true;
                    let rc_a = waveInAddBuffer(hwi, p, hdr_size);
                    if rc_a != MMSYSERR_NOERROR {
                        fail_msg = Some(format!("麦克风缓冲区入队失败（错误码 {rc_a}）"));
                        break;
                    }
                    queued[i] = true;
                }
                if fail_msg.is_none() {
                    let rc_s = waveInStart(hwi);
                    if rc_s != MMSYSERR_NOERROR {
                        fail_msg = Some(format!("无法启动麦克风录音（错误码 {rc_s}）"));
                    }
                }

                let mut idle_ticks = 0u32;
                while fail_msg.is_none() && !stop_c.load(Ordering::Acquire) {
                    WaitForSingleObject(ev, 100);
                    let mut full = false;
                    let mut got_audio = false;
                    for i in 0..NUM_BUFS {
                        if !queued[i] {
                            continue;
                        }
                        let p = hdr_ptrs[i];
                        let flags = ptr::read_volatile(ptr::addr_of!((*p).dw_flags));
                        if (flags & WHDR_DONE) == 0 {
                            continue;
                        }
                        queued[i] = false;
                        let n = (ptr::read_volatile(ptr::addr_of!((*p).dw_bytes_recorded)) as usize)
                            .min(BUF_BYTES);
                        // Clear immediately so post-waveInReset drain never copies this buffer twice.
                        ptr::write_volatile(ptr::addr_of_mut!((*p).dw_bytes_recorded), 0);
                        if n > 0 {
                            got_audio = true;
                            let data_ptr = ptr::read_volatile(ptr::addr_of!((*p).lp_data));
                            let slice = std::slice::from_raw_parts(data_ptr, n);
                            level_c.store(rms_level(slice), Ordering::Relaxed);
                            if let Some(callback) = callback_c.as_ref() {
                                callback(slice);
                            }
                            if let Ok(mut guard) = pcm_c.lock() {
                                let room = MAX_PCM_BYTES.saturating_sub(guard.len());
                                if room > 0 {
                                    guard.extend_from_slice(&slice[..n.min(room)]);
                                }
                                if guard.len() >= MAX_PCM_BYTES {
                                    full = true;
                                }
                            }
                        }
                        if !stop_c.load(Ordering::Acquire) && !full {
                            let rc_a = waveInAddBuffer(hwi, p, hdr_size);
                            if rc_a != MMSYSERR_NOERROR {
                                fail_msg = Some("麦克风设备已断开或不可用".into());
                                break;
                            }
                            queued[i] = true;
                        }
                    }
                    if got_audio {
                        idle_ticks = 0;
                    } else {
                        idle_ticks += 1;
                        if idle_ticks >= 3 {
                            level_c.store(0, Ordering::Relaxed);
                        }
                    }
                    if full {
                        break;
                    }
                }

                let _ = waveInStop(hwi);
                let _ = waveInReset(hwi);
                // Drain only buffers that were still queued when waveInReset returned them.
                for i in 0..NUM_BUFS {
                    let p = hdr_ptrs[i];
                    if queued[i] {
                        let flags = ptr::read_volatile(ptr::addr_of!((*p).dw_flags));
                        let n = (ptr::read_volatile(ptr::addr_of!((*p).dw_bytes_recorded)) as usize)
                            .min(BUF_BYTES);
                        if n > 0 && (flags & WHDR_DONE) != 0 {
                            let data_ptr = ptr::read_volatile(ptr::addr_of!((*p).lp_data));
                            let slice = std::slice::from_raw_parts(data_ptr, n);
                            if let Some(callback) = callback_c.as_ref() {
                                callback(slice);
                            }
                            if let Ok(mut guard) = pcm_c.lock() {
                                let room = MAX_PCM_BYTES.saturating_sub(guard.len());
                                if room > 0 {
                                    guard.extend_from_slice(&slice[..n.min(room)]);
                                }
                            }
                        }
                        queued[i] = false;
                    }
                    if prepared[i] {
                        let _ = waveInUnprepareHeader(hwi, p, hdr_size);
                    }
                }
                let _ = waveInClose(hwi);
                drop(headers);
                drop(buffers);
                level_c.store(0, Ordering::Relaxed);
                if let Some(err) = fail_msg {
                    if let Ok(mut guard) = error_c.lock() {
                        *guard = Some(err);
                    }
                }
                finished_c.store(true, Ordering::Release);
            });

            Ok(Self {
                stop,
                finished,
                error,
                event: ev_raw,
                level,
                pcm,
                thread: Some(handle),
            })
        }
    }

    pub fn level(&self) -> u8 {
        self.level.load(Ordering::Relaxed)
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    pub fn take_error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|mut g| g.take())
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.stop_inner();
        self.pcm.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default()
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::Release);
        if self.event != 0 {
            unsafe {
                SetEvent(self.event as HANDLE);
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        if self.event != 0 {
            unsafe {
                CloseHandle(self.event as HANDLE);
            }
            self.event = 0;
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rms_level_detects_silence_vs_signal() {
        let silence = vec![0u8; 320];
        assert_eq!(rms_level(&silence), 0);
        let mut loud = Vec::with_capacity(320);
        for _ in 0..160 {
            loud.extend_from_slice(&12000i16.to_le_bytes());
        }
        assert!(rms_level(&loud) > 50);
    }
}
