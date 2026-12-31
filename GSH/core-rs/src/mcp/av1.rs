use super::*;
use std::{
    cell::RefCell,
    io::Read,
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc::{sync_channel, Receiver, SyncSender},
    time::Duration,
};

fn executable() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name("gsh-av1.exe"))
}
pub(super) fn installed() -> bool {
    executable().is_some_and(|p| p.is_file())
}

// Each connection owns a dedicated pump thread. Its codec cannot outlive
// the subscription or carry reference pictures across windows or crops.
thread_local! {
    static ENCODER: RefCell<Option<Encoder>> = const { RefCell::new(None) };
}

#[derive(PartialEq)]
struct Source(u64, u64, [f64; 4], [f64; 2], [u32; 2]);
struct Encoder {
    source: Source,
    child: Child,
    send: SyncSender<Vec<u8>>,
    recv: Receiver<(bool, Vec<u8>)>,
    index: u64,
}
impl Drop for Encoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Encoder {
    fn start(source: Source, [w, h]: [u32; 2]) -> Option<Self> {
        let mut child = Command::new(executable()?)
            .args([w.to_string(), h.to_string()])
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut input = child.stdin.take()?;
        let mut output = child.stdout.take()?;
        let (send, frames) = sync_channel::<Vec<u8>>(1);
        let (reply, recv) = sync_channel(1);
        let encoder = Self {
            source,
            child,
            send,
            recv,
            index: 0,
        };
        // Bound both pipe writes and reads, including driver startup.
        thread::Builder::new()
            .name("av1-pipe".into())
            .spawn(move || {
                while let Ok(frame) = frames.recv() {
                    let mut header = [0; 5];
                    if input.write_all(&frame).is_err() || output.read_exact(&mut header).is_err() {
                        break;
                    }
                    let len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
                    if !(1..=4 * 1024 * 1024).contains(&len) || header[4] > 1 {
                        break;
                    }
                    let mut data = vec![0; len];
                    if output.read_exact(&mut data).is_err()
                        || reply.send((header[4] == 1, data)).is_err()
                    {
                        break;
                    }
                }
            })
            .ok()?;
        Some(encoder)
    }
}

pub(super) fn event(mut s: VideoSample) -> Option<Value> {
    let [w, h] = s.extent;
    let coded = [w.next_multiple_of(2), h.next_multiple_of(2)];
    if coded != s.extent {
        // NV12 needs even dimensions. Extend the last column/row only.
        let mut padded = Vec::with_capacity((coded[0] * coded[1] * 3) as usize);
        for row in s.rgb.chunks_exact(w as usize * 3) {
            padded.extend_from_slice(row);
            if w % 2 != 0 {
                padded.extend_from_slice(&row[row.len() - 3..]);
            }
        }
        if h % 2 != 0 {
            padded.extend_from_within(padded.len() - coded[0] as usize * 3..);
        }
        s.rgb = padded;
    }
    let source = Source(s.connection, s.epoch, s.pixels, s.size, s.extent);
    let (index, key, data) = ENCODER.with(|state| {
        let mut state = state.borrow_mut();
        if state.as_ref().is_none_or(|e| e.source != source) {
            *state = None;
            *state = Some(Encoder::start(source, coded)?);
        }
        let e = state.as_mut()?;
        let index = e.index;
        let wait = Duration::from_millis(if index == 0 { 2000 } else { 400 });
        let response = e
            .send
            .try_send(s.rgb)
            .ok()
            .and_then(|_| e.recv.recv_timeout(wait).ok());
        match response {
            Some((key, data)) if index != 0 || key => {
                e.index += 1;
                Some((index, key, data))
            }
            _ => {
                *state = None;
                None
            }
        }
    })?;
    Some(
        json!({"jsonrpc":"2.0","method":"notifications/gsh/video","params":{
            "connection":s.connection,"captureEpoch":s.epoch,"version":s.version,
            "timestamp":s.timestamp_ms,"imageID":s.image_id,"imageSize":s.extent,
            "size":s.size,"pixels":s.pixels,"codedSize":coded,"index":index,
            "encoding":"av1","format":"obu-stream","keyFrame":key,"data":B64.encode(data)
        }}),
    )
}
