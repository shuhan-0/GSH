//! In-process pure-Rust local engine bridge for the Win32 GUI.
//! Keeps inference orchestration, MCP I/O, and PNG decoding off the window thread
//! with zero Node worker process or base64 screenshot IPC overhead.
use base64::{engine::general_purpose::STANDARD, Engine};
use gsh_local_engine::assistant::{Assistant, EnginePaths, NativeRecording};
use serde_json::{json, Value};
use std::{
    env, io,
    sync::{
        mpsc::{channel, Receiver, Sender},
        Arc,
    },
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

pub const UPDATE: u32 = WM_APP + 1;

pub struct Picture {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

impl Picture {
    fn decode_bytes(raw: &[u8]) -> Option<Self> {
        let mut png = png::Decoder::new(raw);
        png.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = png.read_info().ok()?;
        let mut bytes = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut bytes).ok()?;
        let mut pixels = Vec::with_capacity(info.width as usize * info.height as usize * 4);
        for px in bytes[..info.buffer_size()].chunks_exact(info.color_type.samples()) {
            let v = if px.len() < 3 {
                [px[0], px[0], px[0], 0]
            } else {
                [px[2], px[1], px[0], 0]
            };
            pixels.extend_from_slice(&v);
        }
        Some(Self {
            width: info.width as i32,
            height: info.height as i32,
            pixels,
        })
    }
}

pub enum Event {
    State(Value),
    Image(usize, Option<Picture>),
    Steered(String),
}

pub struct Runtime {
    pub events: Receiver<Event>,
    input: Sender<Value>,
    assistant: Arc<Assistant>,
    worker: Option<JoinHandle<()>>,
}

impl Runtime {
    pub fn start(hwnd: HWND) -> io::Result<Self> {
        let exe = env::current_exe()?;
        let home = exe
            .parent()
            .ok_or_else(|| io::Error::other("missing executable parent directory"))?;
        let paths = EnginePaths::from_runtime_root(home);

        let (send, events) = channel();
        let window = hwnd as isize;
        let post = Arc::new(move |e: Event| {
            if send.send(e).is_err() {
                return;
            }
            unsafe {
                let _ = PostMessageW(window as HWND, UPDATE, 0, 0);
            }
        });

        let post_state = Arc::clone(&post);
        let assistant = Assistant::new(
            paths,
            Arc::new(move |msg: Value| {
                post_state(Event::State(msg));
            }),
        );

        let (input, rx) = channel::<Value>();
        let app = Arc::clone(&assistant);
        let post_img = Arc::clone(&post);
        let worker = thread::spawn(move || {
            let mut started = false;
            for msg in rx {
                let kind = msg["type"].as_str().unwrap_or("");
                if kind == "close" {
                    break;
                }
                if kind == "start" && !started {
                    started = true;
                    app.start();
                    continue;
                }
                if msg["id"].as_str() != Some(app.session_id().as_str()) {
                    app.emit_error("对话已切换，请重新发送。");
                    continue;
                }
                let res: Result<(), String> = match kind {
                    "config" => {
                        app.configure(&msg);
                        Ok(())
                    }
                    "send" => app.send(&msg),
                    // A task may finish between Enter and the engine receiving the update.
                    // Only acknowledge an accepted update so rejected drafts stay editable.
                    "steer" => app.steer(&msg).map(|()| {
                        post_img(Event::Steered(msg["text"].as_str().unwrap_or_default().to_owned()));
                    }),
                    "voice" => {
                        app.handle_voice(msg);
                        Ok(())
                    }
                    "voice_lab" => {
                        let mut voice_msg = msg;
                        if let Some(id) = voice_msg["id"].as_str() {
                            if let Ok(Some(stream_result)) = app.finish_voice_lab_stream(id) {
                                voice_msg["streamXasr"] = stream_result;
                            }
                        }
                        app.handle_voice_lab(voice_msg);
                        Ok(())
                    }
                    "voice_lab_stream_start" => app.start_voice_lab_stream(&msg),
                    "voice_lab_stream_chunk" => {
                        let id = msg["id"].as_str().unwrap_or("");
                        let pcm = msg["pcmBase64"]
                            .as_str()
                            .ok_or_else(|| "语音流缺少音频块".to_string())
                            .and_then(|b64| {
                                STANDARD
                                    .decode(b64)
                                    .map_err(|_| "语音流音频块无效".to_string())
                            });
                        match pcm {
                            Ok(pcm) => app.push_voice_lab_stream(id, &pcm),
                            Err(error) => Err(error),
                        }
                    }
                    "voice_lab_stream_cancel" => {
                        app.cancel_voice_lab_stream(msg["id"].as_str().unwrap_or(""))
                    }
                    "listening" => {
                        app.notify_listening(msg["active"].as_bool().unwrap_or(true));
                        Ok(())
                    }
                    "clear_annotations" => {
                        app.clear_annotations();
                        Ok(())
                    }
                    "stop" => {
                        app.stop();
                        Ok(())
                    }
                    "reset" => app.reset(),
                    "image" => {
                        if let Some(shot_id) = msg["image"].as_u64() {
                            let id_str = msg["id"].as_str().unwrap_or("");
                            let pic = app
                                .screenshot(id_str, shot_id as usize)
                                .and_then(|raw| Picture::decode_bytes(&raw));
                            post_img(Event::Image(shot_id as usize, pic));
                        }
                        Ok(())
                    }
                    _ => Ok(()),
                };
                if let Err(err) = res {
                    app.emit_error(&err);
                }
            }
        });

        let runtime = Self {
            events,
            input,
            assistant,
            worker: Some(worker),
        };
        runtime.send(json!({ "type": "start" }));
        Ok(runtime)
    }

    pub fn send(&self, msg: Value) {
        if self.input.send(msg).is_err() {
            self.assistant.emit_error("本地服务连接已断开，请重新打开应用。");
        }
    }

    pub fn input_sender(&self) -> Sender<Value> {
        self.input.clone()
    }

    pub fn start_native_recording(&self, session: &str, model: &str) -> Option<NativeRecording> {
        self.assistant.start_native_recording(session, model)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.input.send(json!({ "type": "close" }));
        self.assistant.close();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
