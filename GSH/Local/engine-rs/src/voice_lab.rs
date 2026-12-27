//! Isolated X-ASR + SenseVoiceSmall voice path.
//!
//! This module is intentionally separate from the existing voice path. It is
//! enabled only when `GSH_VOICE_LAB=1`. X-ASR can use its existing HTTP or
//! WebSocket endpoints, while SenseVoiceSmall can use either HTTP or the local
//! FunASR GGUF runtime. The main model never receives audio from this path. It
//! receives a final transcript plus explicitly marked, low-confidence acoustic
//! hints.

use crate::job::{assign_opt, JobGroup};
use base64::Engine;
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static FILE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
struct Endpoint {
    url: String,
    model: Option<String>,
    key: Option<String>,
}

#[derive(Clone, Debug)]
struct StreamEndpoint {
    url: String,
    model: Option<String>,
    key: Option<String>,
}

#[derive(Clone, Debug)]
struct SenseVoiceRuntime {
    exe: PathBuf,
    model: PathBuf,
    vad: Option<PathBuf>,
    backend: String,
}

enum VoiceBackend {
    Http(Endpoint),
    Local(SenseVoiceRuntime),
}

fn first_env(names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

fn endpoint(url_names: &[&str], model_names: &[&str], key_names: &[&str]) -> Option<Endpoint> {
    Some(Endpoint {
        url: first_env(url_names)?,
        model: first_env(model_names),
        key: first_env(key_names),
    })
}

fn xasr_endpoint() -> Option<Endpoint> {
    endpoint(
        &["GSH_VOICE_LAB_XASR_URL", "GSH_XASR_URL"],
        &["GSH_VOICE_LAB_XASR_MODEL", "GSH_XASR_MODEL"],
        &["GSH_VOICE_LAB_XASR_KEY", "GSH_XASR_KEY"],
    )
}

fn sensevoice_endpoint() -> Option<Endpoint> {
    endpoint(
        &["GSH_VOICE_LAB_SENSEVOICE_URL", "GSH_SENSEVOICE_URL"],
        &["GSH_VOICE_LAB_SENSEVOICE_MODEL", "GSH_SENSEVOICE_MODEL"],
        &["GSH_VOICE_LAB_SENSEVOICE_KEY", "GSH_SENSEVOICE_KEY"],
    )
}

fn sensevoice_runtime() -> Option<SenseVoiceRuntime> {
    let home = first_env(&["GSH_VOICE_LAB_HOME", "GSH_VOICE_HOME"]).map(PathBuf::from);
    let exe = first_env(&["GSH_VOICE_LAB_SENSEVOICE_EXE", "GSH_SENSEVOICE_EXE"])
        .map(PathBuf::from)
        .or_else(|| {
            home.as_ref().map(|root| {
                root.join("runtime").join(if cfg!(windows) {
                    "llama-funasr-sensevoice.exe"
                } else {
                    "llama-funasr-sensevoice"
                })
            })
        })?;
    let model = first_env(&[
        "GSH_VOICE_LAB_SENSEVOICE_MODEL_PATH",
        "GSH_SENSEVOICE_MODEL_PATH",
    ])
    .map(PathBuf::from)
    .or_else(|| {
        home.as_ref().map(|root| {
            root.join("sensevoice-small-gguf")
                .join("sensevoice-small-q8.gguf")
        })
    })?;
    // The microphone already provides one bounded utterance. Segmentation is opt-in.
    let vad = first_env(&[
        "GSH_VOICE_LAB_SENSEVOICE_VAD_PATH",
        "GSH_SENSEVOICE_VAD_PATH",
    ])
    .map(PathBuf::from);
    let backend = first_env(&["GSH_VOICE_LAB_SENSEVOICE_BACKEND", "GSH_SENSEVOICE_BACKEND"])
        .unwrap_or_else(|| "cpu".into());
    Some(SenseVoiceRuntime {
        exe,
        model,
        vad,
        backend,
    })
}

fn xasr_stream_endpoint() -> Option<StreamEndpoint> {
    Some(StreamEndpoint {
        url: first_env(&[
            "GSH_VOICE_LAB_XASR_STREAM_URL",
            "GSH_XASR_STREAM_URL",
        ])?,
        model: first_env(&[
            "GSH_VOICE_LAB_XASR_STREAM_MODEL",
            "GSH_XASR_STREAM_MODEL",
        ]),
        key: first_env(&[
            "GSH_VOICE_LAB_XASR_STREAM_KEY",
            "GSH_XASR_STREAM_KEY",
        ]),
    })
}

fn temp_wav() -> PathBuf {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!(
        "gsh-voice-lab-{}-{now}-{seq}.wav",
        std::process::id()
    ))
}

fn remove_temp(path: &Path) {
    if fs::remove_file(path).is_err() {
        thread::sleep(Duration::from_millis(120));
        let _ = fs::remove_file(path);
    }
}

fn command_name() -> &'static str {
    if cfg!(windows) {
        "curl.exe"
    } else {
        "curl"
    }
}

static WS_SEQ: AtomicU64 = AtomicU64::new(1);

enum StreamCommand {
    Chunk(Vec<u8>),
    End,
    Cancel,
}

pub struct StreamingHandle {
    tx: Sender<StreamCommand>,
    join: Option<thread::JoinHandle<Result<Value, String>>>,
}

impl StreamingHandle {
    pub fn push(&self, pcm: &[u8]) -> Result<(), String> {
        if pcm.is_empty() {
            return Ok(());
        }
        self.tx
            .send(StreamCommand::Chunk(pcm.to_vec()))
            .map_err(|_| "X-ASR 流式连接已结束".to_string())
    }

    pub fn finish(mut self) -> Result<Value, String> {
        let _ = self.tx.send(StreamCommand::End);
        self.join
            .take()
            .ok_or_else(|| "X-ASR 流式连接已结束".to_string())?
            .join()
            .map_err(|_| "X-ASR 流式线程异常退出".to_string())?
    }

    pub fn cancel(mut self) {
        let _ = self.tx.send(StreamCommand::Cancel);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for StreamingHandle {
    fn drop(&mut self) {
        if self.join.is_some() {
            let _ = self.tx.send(StreamCommand::Cancel);
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }
}

fn parse_ws_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("ws://")
        .ok_or_else(|| "X-ASR 流式地址必须使用 ws://".to_string())?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.is_empty() {
        return Err("X-ASR 流式地址缺少主机名".into());
    }
    let (host, port) = if let Some((host, port)) = authority.rsplit_once(':') {
        let port = port
            .parse::<u16>()
            .map_err(|_| "X-ASR 流式地址端口无效".to_string())?;
        (host.to_string(), port)
    } else {
        (authority.to_string(), 80)
    };
    let path = if path.is_empty() {
        "/".to_string()
    } else {
        format!("/{path}")
    };
    Ok((host, port, path))
}

fn websocket_key() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = WS_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = u128::from(std::process::id());
    let mut bytes = [0u8; 16];
    for (i, byte) in bytes.iter_mut().enumerate() {
        let shift = (i % 8) * 8;
        *byte = ((now >> shift) ^ (pid >> ((i % 4) * 8)) ^ (u128::from(seq) >> shift)) as u8;
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn connect_websocket(endpoint: &StreamEndpoint) -> Result<TcpStream, String> {
    let (host, port, path) = parse_ws_url(&endpoint.url)?;
    let mut stream = TcpStream::connect((host.as_str(), port))
        .map_err(|err| format!("无法连接 X-ASR WebSocket {host}:{port}：{err}"))?;
    stream
        .set_nodelay(true)
        .map_err(|err| format!("无法设置 X-ASR 流式连接：{err}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|err| format!("无法设置 X-ASR 流式超时：{err}"))?;
    let key = websocket_key();
    let auth = endpoint
        .key
        .as_deref()
        .map(|key| format!("Authorization: Bearer {key}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n{auth}\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|err| format!("无法发送 X-ASR WebSocket 握手：{err}"))?;
    let mut response = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    while response.len() < 16 * 1024 {
        let n = stream
            .read(&mut byte)
            .map_err(|err| format!("X-ASR WebSocket 握手失败：{err}"))?;
        if n == 0 {
            break;
        }
        response.push(byte[0]);
        if response.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header = String::from_utf8_lossy(&response);
    if !header.starts_with("HTTP/1.1 101") && !header.starts_with("HTTP/1.0 101") {
        return Err(format!("X-ASR WebSocket 握手被拒绝：{}", header.lines().next().unwrap_or("unknown")));
    }
    stream
        .set_read_timeout(Some(Duration::from_millis(120)))
        .map_err(|err| format!("无法设置 X-ASR WebSocket 读取节奏：{err}"))?;
    Ok(stream)
}

fn send_ws_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut header = Vec::with_capacity(14);
    header.push(0x80 | (opcode & 0x0f));
    match payload.len() {
        0..=125 => header.push(0x80 | payload.len() as u8),
        126..=65_535 => {
            header.push(0x80 | 126);
            header.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        _ => {
            header.push(0x80 | 127);
            header.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
    }
    let mask = [
        (WS_SEQ.fetch_add(1, Ordering::Relaxed) & 0xff) as u8,
        (WS_SEQ.fetch_add(1, Ordering::Relaxed) & 0xff) as u8,
        (WS_SEQ.fetch_add(1, Ordering::Relaxed) & 0xff) as u8,
        (WS_SEQ.fetch_add(1, Ordering::Relaxed) & 0xff) as u8,
    ];
    header.extend_from_slice(&mask);
    stream.write_all(&header)?;
    let mut masked = Vec::with_capacity(payload.len());
    for (idx, byte) in payload.iter().enumerate() {
        masked.push(*byte ^ mask[idx % 4]);
    }
    stream.write_all(&masked)
}

fn read_ws_frame(stream: &mut TcpStream) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut first = [0u8; 2];
    match stream.read(&mut first[..1]) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
            return Ok(None)
        }
        Err(err) => return Err(err),
    }
    stream.read_exact(&mut first[1..])?;
    stream.set_read_timeout(None)?;
    let mut len = u64::from(first[1] & 0x7f);
    if len == 126 {
        let mut bytes = [0u8; 2];
        stream.read_exact(&mut bytes)?;
        len = u64::from(u16::from_be_bytes(bytes));
    } else if len == 127 {
        let mut bytes = [0u8; 8];
        stream.read_exact(&mut bytes)?;
        len = u64::from_be_bytes(bytes);
    }
    if len > 4 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "X-ASR WebSocket 帧过大",
        ));
    }
    let masked = first[1] & 0x80 != 0;
    let mut mask = [0u8; 4];
    if masked {
        stream.read_exact(&mut mask)?;
    }
    let mut payload = vec![0u8; len as usize];
    stream.read_exact(&mut payload)?;
    if masked {
        for (idx, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[idx % 4];
        }
    }
    stream.set_read_timeout(Some(Duration::from_millis(120)))?;
    Ok(Some((first[0] & 0x0f, payload)))
}

fn stream_event(payload: &[u8]) -> Value {
    let text = String::from_utf8_lossy(payload).trim().to_string();
    serde_json::from_str(&text).unwrap_or_else(|_| json!({ "text": text }))
}

pub(crate) fn stream_event_is_final(value: &Value) -> bool {
    value["type"].as_str() == Some("final")
        || value["final"].as_bool() == Some(true)
        || value["isFinal"].as_bool() == Some(true)
        || value["is_final"].as_bool() == Some(true)
}

fn final_transcript(value: &Value) -> bool {
    stream_event_is_final(value) && response_text(value).is_some_and(|s| !s.trim().is_empty())
}

fn run_xasr_stream(
    endpoint: StreamEndpoint,
    sample_rate: u32,
    rx: Receiver<StreamCommand>,
    on_event: Arc<dyn Fn(Value) + Send + Sync>,
) -> Result<Value, String> {
    let mut socket = connect_websocket(&endpoint)?;
    let mut start = json!({
        "type": "start",
        "sample_rate": sample_rate,
    });
    if let Some(model) = endpoint.model.as_deref() {
        start["model"] = json!(model);
    }
    send_ws_frame(&mut socket, 0x1, start.to_string().as_bytes())
        .map_err(|err| format!("无法发送 X-ASR 流式开始消息：{err}"))?;

    let mut latest_final: Option<Value> = None;
    let mut ended = false;
    let mut final_seen = false;
    let mut end_deadline = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(12)) {
            Ok(StreamCommand::Chunk(chunk)) => {
                send_ws_frame(&mut socket, 0x2, &chunk)
                    .map_err(|err| format!("无法发送 X-ASR 音频块：{err}"))?;
            }
            Ok(StreamCommand::End) => {
                send_ws_frame(&mut socket, 0x1, br#"{"type":"end"}"#)
                    .map_err(|err| format!("无法发送 X-ASR 流式结束消息：{err}"))?;
                ended = true;
                end_deadline = Some(Instant::now() + Duration::from_secs(6));
            }
            Ok(StreamCommand::Cancel) => {
                let _ = send_ws_frame(&mut socket, 0x8, &[]);
                return Err("aborted".into());
            }
            Err(RecvTimeoutError::Disconnected) => return Err("X-ASR 流式输入已断开".into()),
            Err(RecvTimeoutError::Timeout) => {}
        }

        match read_ws_frame(&mut socket) {
            Ok(Some((0x1, payload))) => {
                let event = stream_event(&payload);
                if final_transcript(&event) {
                    latest_final = Some(event.clone());
                }
                final_seen |= stream_event_is_final(&event);
                on_event(event);
            }
            Ok(Some((0x8, _))) => break,
            Ok(Some((0x9, payload))) => {
                let _ = send_ws_frame(&mut socket, 0xA, &payload);
            }
            Ok(Some((_opcode, _payload))) => {}
            Ok(None) => {}
            Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(err) => return Err(format!("读取 X-ASR 流式结果失败：{err}")),
        }
        if ended && (final_seen || end_deadline.is_some_and(|deadline| Instant::now() >= deadline)) {
            break;
        }
    }
    let _ = send_ws_frame(&mut socket, 0x8, &[]);
    latest_final.ok_or_else(|| "X-ASR 流式服务没有返回完整转写".to_string())
}

pub fn start_xasr_stream(
    sample_rate: u32,
    on_event: Arc<dyn Fn(Value) + Send + Sync>,
) -> Result<StreamingHandle, String> {
    let endpoint = xasr_stream_endpoint()
        .ok_or_else(|| "未设置 GSH_VOICE_LAB_XASR_STREAM_URL".to_string())?;
    let _ = parse_ws_url(&endpoint.url)?;
    let (tx, rx) = mpsc::channel();
    let join = thread::spawn(move || run_xasr_stream(endpoint, sample_rate, rx, on_event));
    Ok(StreamingHandle {
        tx,
        join: Some(join),
    })
}

fn run_curl(
    endpoint: &Endpoint,
    wav: &Path,
    cancel: &AtomicBool,
    job: Option<&JobGroup>,
) -> Result<Value, String> {
    let mut cmd = Command::new(command_name());
    cmd.args([
        "--silent",
        "--show-error",
        "--fail-with-body",
        "--connect-timeout",
        "3",
        "--max-time",
        "20",
        "-X",
        "POST",
    ])
    .arg(&endpoint.url)
    .arg("-F")
    .arg(format!("file=@{};type=audio/wav", wav.display()));
    if let Some(model) = endpoint.model.as_deref() {
        cmd.arg("-F").arg(format!("model={model}"));
    }
    if let Some(key) = endpoint.key.as_deref() {
        cmd.arg("-H").arg(format!("Authorization: Bearer {key}"));
    }
    let body = run_voice_command(cmd, "语音 HTTP 请求", 25, cancel, job)?;
    Ok(serde_json::from_str(&body).unwrap_or_else(|_| json!({ "text": body })))
}

fn run_local_sensevoice(
    runtime: &SenseVoiceRuntime,
    wav: &Path,
    cancel: &AtomicBool,
    job: Option<&JobGroup>,
) -> Result<Value, String> {
    for file in [&runtime.exe, &runtime.model]
        .into_iter()
        .chain(runtime.vad.iter())
    {
        if !file.is_file() {
            return Err(format!(
                "缺少 SenseVoice 文件 {}，请检查路径或运行 install-sensevoice.ps1",
                file.display()
            ));
        }
    }
    let mut cmd = Command::new(&runtime.exe);
    cmd.arg("-m")
        .arg(&runtime.model)
        .arg("-a")
        .arg(wav)
        .arg("--keep-tags")
        .arg("--backend")
        .arg(&runtime.backend);
    if let Some(vad) = &runtime.vad {
        cmd.arg("--vad").arg(vad);
    }
    let text = run_voice_command(cmd, "本地 SenseVoiceSmall", 60, cancel, job)?;
    Ok(json!({ "text": text }))
}

fn read_pipe(mut reader: impl Read) -> Result<String, String> {
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .map_err(|err| err.to_string())?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

fn run_voice_command(
    mut cmd: Command,
    name: &str,
    timeout_secs: u64,
    cancel: &AtomicBool,
    job: Option<&JobGroup>,
) -> Result<String, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("aborted".into());
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("无法启动{name}：{err}"))?;
    assign_opt(job, &child);
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    thread::scope(|scope| {
        // Vulkan logs and HTTP responses can fill their pipes before the process exits.
        let stdout = scope.spawn(move || read_pipe(out));
        let stderr = scope.spawn(move || read_pipe(err));
        let status = loop {
            let failure = if cancel.load(Ordering::Relaxed) {
                "aborted".into()
            } else if Instant::now() >= deadline {
                format!("{name}超时")
            } else {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) => {
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    Err(err) => format!("{name}执行失败：{err}"),
                }
            };
            let _ = child.kill();
            let _ = child.wait();
            return Err(failure);
        };
        let body = stdout.join().map_err(|_| format!("{name}读取输出失败"))??;
        let log = stderr.join().map_err(|_| format!("{name}读取日志失败"))??;
        if !status.success() {
            let detail = if log.is_empty() { body } else { log };
            let tail = detail.char_indices().rev().nth(599).map_or(0, |(i, _)| i);
            return Err(format!("{name}失败 ({status}) {}", &detail[tail..]));
        }
        if body.is_empty() {
            return Err(format!("{name}未返回内容"));
        }
        Ok(body)
    })
}

fn path_value<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter()
        .try_fold(value, |current, key| current.get(*key))
}

fn first_value<'a>(value: &'a Value, paths: &[&[&str]]) -> Option<&'a Value> {
    paths.iter().find_map(|path| path_value(value, path))
}

fn clean_tag(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    Some(
        text.trim_matches('<')
            .trim_matches('>')
            .trim_matches('|')
            .to_string(),
    )
}

fn split_tagged_text(value: &str) -> (String, Vec<String>) {
    let mut rest = value.trim();
    let mut tags = Vec::new();
    while let Some(after_open) = rest.strip_prefix("<|") {
        let Some(end) = after_open.find("|>") else {
            break;
        };
        let tag = after_open[..end].trim();
        if tag.is_empty() {
            break;
        }
        tags.push(tag.to_string());
        rest = after_open[end + 2..].trim_start();
    }
    (rest.trim().to_string(), tags)
}

fn raw_response_text(value: &Value) -> Option<String> {
    let found = first_value(
        value,
        &[
            &["text"],
            &["transcript"],
            &["result", "text"],
            &["data", "text"],
            &["result", "transcript"],
            &["data", "transcript"],
        ],
    )?;
    let text = found.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn response_text(value: &Value) -> Option<String> {
    raw_response_text(value).and_then(|text| {
        let (text, _) = split_tagged_text(&text);
        (!text.is_empty()).then_some(text)
    })
}

fn response_summary(value: &Value) -> Value {
    let raw_text = raw_response_text(value);
    let (text, tags) = raw_text
        .as_deref()
        .map(split_tagged_text)
        .unwrap_or_default();
    let inferred_language = tags.first().filter(|tag| {
        let tag = tag.to_ascii_lowercase();
        matches!(
            tag.as_str(),
            "zh" | "yue" | "en" | "ja" | "ko" | "de" | "fr" | "es" | "it" | "ru"
        )
    });
    let inferred_emotion = tags.iter().find(|tag| {
        matches!(
            tag.to_ascii_uppercase().as_str(),
            "HAPPY" | "SAD" | "ANGRY" | "NEUTRAL" | "FEAR" | "DISGUST" | "SURPRISE"
        )
    });
    let inferred_event = tags.iter().find(|tag| {
        matches!(
            tag.to_ascii_lowercase().as_str(),
            "speech" | "applause" | "laughter" | "cry" | "cough" | "sneeze" | "music" | "noise"
        )
    });
    json!({
        "text": if text.is_empty() { response_text(value) } else { Some(text) },
        "language": clean_tag(first_value(value, &[
            &["lang"],
            &["language"],
            &["result", "lang"],
            &["result", "language"],
            &["data", "lang"],
            &["data", "language"],
        ]))
            .or_else(|| inferred_language.map(|tag| tag.to_string())),
        "emotion": clean_tag(first_value(value, &[&["emotion"], &["result", "emotion"], &["data", "emotion"]]))
            .or_else(|| inferred_emotion.map(|tag| tag.to_string())),
        "event": clean_tag(first_value(value, &[&["event"], &["result", "event"], &["data", "event"]]))
            .or_else(|| inferred_event.map(|tag| tag.to_string())),
    })
}

fn normalized_text(value: Option<&Value>) -> String {
    value
        .and_then(response_text)
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn run_backend(
    name: &str,
    backend: Option<&VoiceBackend>,
    path: &Path,
    cancel: &AtomicBool,
    job: Option<&JobGroup>,
) -> Value {
    let start = Instant::now();
    let (transport, result) = match backend {
        None => return json!({ "name": name, "status": "disabled" }),
        Some(VoiceBackend::Http(endpoint)) => ("http", run_curl(endpoint, path, cancel, job)),
        Some(VoiceBackend::Local(runtime)) => {
            ("local", run_local_sensevoice(runtime, path, cancel, job))
        }
    };
    match result {
        Ok(raw) => ok_endpoint_result(name, transport, raw, start.elapsed().as_millis() as u64),
        Err(error) => json!({
            "name": name,
            "transport": transport,
            "status": if error == "aborted" { "aborted" } else { "error" },
            "error": error,
        }),
    }
}

fn ok_endpoint_result(name: &str, transport: &str, raw: Value, elapsed_ms: u64) -> Value {
    json!({
        "name": name,
        "transport": transport,
        "status": "ok",
        "elapsedMs": elapsed_ms,
        "streamed": transport == "websocket",
        "summary": response_summary(&raw),
    })
}

/// Run the isolated voice path and return a compact structured observation.
/// Keep errors from one recognizer visible when the other provides a transcript.
pub fn analyze(wav: &[u8], cancel: &AtomicBool, job: Option<&JobGroup>) -> Result<Value, String> {
    analyze_with_stream(wav, cancel, job, None)
}

pub fn analyze_with_stream(
    wav: &[u8],
    cancel: &AtomicBool,
    job: Option<&JobGroup>,
    streamed_xasr: Option<Value>,
) -> Result<Value, String> {
    if wav.len() <= 44 {
        return Err("empty_audio".into());
    }
    // A stream's last event may be a partial. Only an explicit final marker is
    // allowed to become the primary transcript. The local SenseVoice result
    // remains the fallback when the stream ended without a final event.
    let streamed_xasr = streamed_xasr.filter(final_transcript);
    let xasr = xasr_endpoint().map(VoiceBackend::Http);
    let sensevoice = sensevoice_endpoint()
        .map(VoiceBackend::Http)
        .or_else(|| sensevoice_runtime().map(VoiceBackend::Local));
    if streamed_xasr.is_none() && xasr.is_none() && sensevoice.is_none() {
        return Err(
            "请运行 install-sensevoice.ps1 并使用 GSH-VoiceLab.cmd 启动，或配置语音端点".into(),
        );
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("aborted".into());
    }

    let path = temp_wav();
    if let Err(err) = fs::write(&path, wav) {
        remove_temp(&path);
        return Err(err.to_string());
    }
    let (asr_result, sense_result) = thread::scope(|scope| {
        let asr_thread = scope.spawn(|| match streamed_xasr {
            Some(raw) => ok_endpoint_result("x-asr", "websocket", raw, 0),
            None => run_backend("x-asr", xasr.as_ref(), &path, cancel, job),
        });
        let sense_thread = scope
            .spawn(|| run_backend("sensevoice-small", sensevoice.as_ref(), &path, cancel, job));
        (
            asr_thread.join().unwrap_or_else(|_| json!({
                "name": "x-asr", "status": "error", "error": "X-ASR worker panicked"
            })),
            sense_thread.join().unwrap_or_else(|_| json!({
                "name": "sensevoice-small", "status": "error", "error": "SenseVoiceSmall worker panicked"
            })),
        )
    });
    remove_temp(&path);
    if cancel.load(Ordering::Relaxed) {
        return Err("aborted".into());
    }

    let asr_text = asr_result["summary"]["text"].as_str().unwrap_or("").trim();
    let sense_text = sense_result["summary"]["text"]
        .as_str()
        .unwrap_or("")
        .trim();
    let transcript = if !asr_text.is_empty() {
        asr_text.to_string()
    } else {
        sense_text.to_string()
    };
    if transcript.is_empty() {
        let errors = [asr_result["error"].as_str(), sense_result["error"].as_str()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        return Err(if errors.is_empty() {
            "voice_lab_empty_transcript".into()
        } else {
            format!("voice_lab_empty_transcript: {}", errors.join("; "))
        });
    }
    let conflict = !asr_text.is_empty()
        && !sense_text.is_empty()
        && normalized_text(asr_result.get("summary"))
            != normalized_text(sense_result.get("summary"));
    let backend = match (
        asr_result["status"].as_str(),
        sense_result["status"].as_str(),
    ) {
        (Some("disabled"), _) => "sensevoice-small",
        (_, Some("disabled")) => "x-asr",
        _ => "x-asr+sensevoice-small",
    };
    Ok(json!({
        "backend": backend,
        "transcript": transcript,
        "conflict": conflict,
        "asr": asr_result,
        "senseVoice": sense_result,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_or_empty_final_cannot_supply_an_instruction() {
        assert!(!final_transcript(&json!({"type":"partial","text":"选择"})));
        assert!(!final_transcript(&json!({"text":"选择"})));
        assert!(!final_transcript(&json!({"type":"final","text":""})));
        assert!(final_transcript(&json!({"is_final":true,"text":"选择第二个"})));
    }

    #[test]
    fn normalizes_common_sensevoice_tags() {
        assert_eq!(clean_tag(Some(&json!("<|zh|>"))), Some("zh".into()));
        assert_eq!(
            clean_tag(Some(&json!("<|NEUTRAL|>"))),
            Some("NEUTRAL".into())
        );
    }

    #[test]
    fn extracts_whisper_and_sensevoice_shapes() {
        assert_eq!(
            response_text(&json!({"text": "hello"})),
            Some("hello".into())
        );
        assert_eq!(
            response_text(&json!({"result": {"transcript": "你好"}})),
            Some("你好".into())
        );
        let summary = response_summary(&json!({
            "lang": "<|en|>",
            "emotion": "<|HAPPY|>",
            "event": "<|Speech|>",
            "text": "  hello  world "
        }));
        assert_eq!(summary["text"], "hello  world");
        assert_eq!(summary["language"], "en");
        assert_eq!(summary["emotion"], "HAPPY");
        assert_eq!(summary["event"], "Speech");
    }

    #[test]
    fn extracts_sensevoice_tags_embedded_in_text() {
        let summary = response_summary(&json!({
            "text": "<|zh|><|HAPPY|><|Speech|><|withitn|>请打开设置"
        }));
        assert_eq!(summary["text"], "请打开设置");
        assert_eq!(summary["language"], "zh");
        assert_eq!(summary["emotion"], "HAPPY");
        assert_eq!(summary["event"], "Speech");
    }

    #[test]
    #[ignore = "requires installed SenseVoiceSmall and GSH_VOICE_LAB_TEST_WAV"]
    fn local_sensevoice_from_wav() {
        // This check must never upload the sample to a configured endpoint.
        assert!(xasr_endpoint().is_none() && sensevoice_endpoint().is_none());
        let wav = fs::read(env::var_os("GSH_VOICE_LAB_TEST_WAV").unwrap()).unwrap();
        let job = JobGroup::new().unwrap();
        let result = analyze(&wav, &AtomicBool::new(false), Some(&job)).unwrap();
        println!("{result}");
        assert_eq!(result["backend"], "sensevoice-small");
        assert_eq!(result["senseVoice"]["transport"], "local");
        let summary = &result["senseVoice"]["summary"];
        assert_eq!(summary["text"], result["transcript"]);
        assert!(!result["transcript"].as_str().unwrap().contains("<|"));
        assert!(summary["language"].is_string());
        assert!(summary["emotion"].is_string());
        assert_eq!(summary["event"], "Speech");
    }

    #[test]
    fn normalizes_transcript_for_conflict_check() {
        let left = json!({"summary": {"text": "Hello   WORLD"}});
        let right = json!({"summary": {"text": "hello world"}});
        assert_eq!(
            normalized_text(left.get("summary")),
            normalized_text(right.get("summary"))
        );
    }
}
