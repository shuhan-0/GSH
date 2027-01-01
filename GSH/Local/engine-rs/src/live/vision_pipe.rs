//! Latest-only RGB channel, independent of commands, interrupts and KV state.
use super::*;
use std::io::{self, pipe};
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::sync::{atomic::AtomicUsize, Condvar};

#[derive(Default)]
struct Queue {
    next: Option<VideoClip>,
    closed: bool,
}

#[derive(Default)]
pub(super) struct VisionPipe {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    pub encoded: Arc<AtomicUsize>,
    pub during_decode: Arc<AtomicUsize>,
    #[cfg(test)]
    acknowledged: Arc<AtomicUsize>,
}

// Give only this child the two requested pipe ends. No globally named
// endpoints or inheritable handles. Child exit releases its copies.
fn send_handle(child: &Child, end: &impl AsRawHandle) -> io::Result<usize> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> RawHandle;
        fn DuplicateHandle(
            src: RawHandle,
            handle: RawHandle,
            dst: RawHandle,
            copy: *mut RawHandle,
            access: u32,
            inherit: i32,
            options: u32,
        ) -> i32;
    }
    let mut copy = std::ptr::null_mut();
    // SAFETY: borrowed handles stay live until DuplicateHandle returns.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            end.as_raw_handle(),
            child.as_raw_handle(),
            &mut copy,
            0,
            0,
            2,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(copy as usize)
    }
}

impl VisionPipe {
    pub fn open(child: &Child, control: &mut ChildStdin) -> io::Result<Self> {
        let (input, mut rgb) = pipe()?;
        let (mut status, ack) = pipe()?;
        let handles = [send_handle(child, &input)?, send_handle(child, &ack)?];
        writeln!(control, "13 0 0 0 {}", std::mem::size_of_val(&handles))?;
        for h in handles {
            control.write_all(&h.to_ne_bytes())?;
        }
        control.flush()?;
        let worker = Self::default();
        let queue = worker.queue.clone();
        let encoded = worker.encoded.clone();
        let overlap = worker.during_decode.clone();
        #[cfg(test)]
        let acknowledged = worker.acknowledged.clone();
        thread::Builder::new()
            .name("gsh-vision".into())
            .spawn(move || -> io::Result<()> {
                let (lock, wake) = &*queue;
                loop {
                    let clip = {
                        let mut q = lock.lock().unwrap();
                        while !q.closed && q.next.is_none() {
                            q = wake.wait(q).unwrap();
                        }
                        if q.closed {
                            return Ok(());
                        }
                        q.next.take().unwrap()
                    };
                    clip.write_rgb(&mut rgb)?;
                    let mut reply = [0];
                    status.read_exact(&mut reply)?;
                    if reply[0] >= 2 {
                        encoded.fetch_add(1, Ordering::Relaxed);
                    }
                    if reply[0] == 3 {
                        overlap.fetch_add(1, Ordering::Relaxed);
                    }
                    #[cfg(test)]
                    acknowledged.fetch_add(1, Ordering::Release);
                }
            })?;
        Ok(worker)
    }
    pub fn offer(&self, clip: VideoClip) {
        let mut q = self.queue.0.lock().unwrap();
        if !q.closed {
            q.next = Some(clip);
            self.queue.1.notify_one();
        }
    }
    // Replay one update at a time to distinguish a dropped update from
    // incorrect temporal ordering in the decoder cache.
    #[cfg(test)]
    pub fn replay(&self, clip: VideoClip) {
        let n = self.acknowledged.load(Ordering::Acquire);
        self.offer(clip);
        let start = Instant::now();
        while self.acknowledged.load(Ordering::Acquire) == n {
            assert!(start.elapsed() < Duration::from_secs(5), "no RGB ack");
            thread::sleep(Duration::from_millis(1));
        }
    }
    pub fn stop(&self) {
        let mut q = self.queue.0.lock().unwrap();
        q.closed = true;
        q.next = None;
        self.queue.1.notify_all();
    }
}
