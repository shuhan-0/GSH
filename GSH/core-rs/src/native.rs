//! Native discovery, Windows stdio or Studio Unix socket RPC, and frame sampling.
use crate::screen::{CoreError, FrameMeta};
use serde_json::{json, Map, Value};
#[cfg(not(target_os="macos"))]
use std::{collections::HashMap, sync::{atomic::AtomicU64, mpsc::Sender}};
use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RPC_TIMEOUT: Duration = Duration::from_secs(18);

pub fn helper_path(explicit_home: Option<&Path>) -> PathBuf {
    let helper = if cfg!(target_os = "macos") {
        "GSH Studio.app/Contents/MacOS/GSHInspector"
    } else { "gsh-windows.exe" };
    if let Some(h) = explicit_home {
        let p = h.join(helper);
        if p.is_file() {
            return p;
        }
    }
    if let Ok(h) = env::var("GSH_HOME") {
        let p = PathBuf::from(h).join(helper);
        if p.is_file() {
            return p;
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let direct = dir.join(helper);
            if direct.is_file() {
                return direct;
            }
            let rt = dir.join("runtime").join(helper);
            if rt.is_file() {
                return rt;
            }
        }
    }
    let cwd_direct = PathBuf::from(helper);
    if cwd_direct.is_file() {
        return cwd_direct;
    }
    let build_win = PathBuf::from("build").join(if cfg!(target_os="macos") {"release"} else {"windows"}).join(helper);
    if build_win.is_file() {
        return build_win;
    }
    PathBuf::from(helper)
}

pub fn catalog(
    helper: &Path,
    window: Option<u64>,
    cancel: &AtomicBool,
) -> Result<Value, CoreError> {
    let mut cmd = Command::new(helper);
    cmd.arg("--catalog");
    if let Some(w) = window {
        if w > 0 && w <= u32::MAX as u64 {
            cmd.arg(w.to_string());
        }
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CoreError::new("helper_unavailable")
        } else {
            CoreError::new("catalog_unavailable")
        }
    })?;
    let stdout = child.stdout.take();
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CoreError::new("aborted"));
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CoreError::new("catalog_unavailable"));
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CoreError::new("catalog_unavailable"));
            }
        }
    };
    let out = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(CoreError::new("catalog_unavailable"));
    }
    serde_json::from_slice(&out).map_err(|_| CoreError::new("catalog_unavailable"))
}

pub fn match_windows(windows: &[Value], args: &Value) -> Result<Vec<Value>, CoreError> {
    let app_filter = match args.get("app") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return Err(CoreError::new("invalid_app"));
            };
            Some(s.to_lowercase())
        }
    };
    let want_win = args.get("window").and_then(Value::as_u64);
    let want_pid = args.get("pid").and_then(Value::as_u64);

    let matched = windows
        .iter()
        .filter(|w| {
            let app_ok = match &app_filter {
                None => true,
                Some(name) => ["app", "appName", "bundleID"].iter().any(|k| {
                    w[*k]
                        .as_str()
                        .is_some_and(|s| s.to_lowercase() == *name)
                }),
            };
            let win_ok = want_win.is_none_or(|id| w["window"].as_u64() == Some(id));
            let pid_ok = want_pid.is_none_or(|p| w["pid"].as_u64() == Some(p));
            app_ok && win_ok && pid_ok
        })
        .cloned()
        .collect();
    Ok(matched)
}

#[derive(Clone, Debug)]
pub struct SourceSpec {
    pub display: Option<u64>,
    pub window: Option<u64>,
    pub pid: Option<u64>,
    pub app: Option<String>,
    pub spec: String,
    pub label: String,
}

pub enum SourceChoice {
    One(SourceSpec),
    Multiple(Vec<Value>),
}

pub fn source_for(data: &Value, args: &Value) -> Result<SourceChoice, CoreError> {
    if let Some(disp) = args.get("display").filter(|v| !v.is_null()) {
        if args.get("window").is_some_and(|v| !v.is_null())
            || args.get("pid").is_some_and(|v| !v.is_null())
            || args.get("app").is_some_and(|v| !v.is_null())
        {
            return Err(CoreError::new("choose_one_source"));
        }
        let want_main = disp.as_str() == Some("main");
        let disp_str = match disp {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let found = data["displays"].as_array().and_then(|arr| {
            arr.iter().find(|d| {
                if want_main {
                    d["main"].as_bool() == Some(true)
                } else {
                    let ds = match &d["display"] {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    ds == disp_str
                }
            })
        });
        let Some(d) = found else {
            return Err(CoreError::new("display_unavailable"));
        };
        let id = d["display"].as_u64().unwrap_or(0);
        return Ok(SourceChoice::One(SourceSpec {
            display: Some(id),
            window: None,
            pid: None,
            app: None,
            spec: format!("display:{id}"),
            label: format!("整屏 {id}"),
        }));
    }

    let list = data["windows"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let matches = match_windows(list, args)?;
    if matches.is_empty() {
        return Err(CoreError::new("window_unavailable"));
    }
    if matches.len() > 1 {
        return Ok(SourceChoice::Multiple(matches));
    }
    let m = &matches[0];
    let window = m["window"].as_u64().unwrap_or(0);
    let pid = m["pid"].as_u64().unwrap_or(0);
    let app = m["app"].as_str().unwrap_or("").to_string();
    Ok(SourceChoice::One(SourceSpec {
        display: None,
        window: Some(window),
        pid: Some(pid),
        app: Some(app.clone()),
        spec: format!("window:{window}:{pid}"),
        label: format!("{app} 窗口 {window}"),
    }))
}

pub fn window_at(data: &Value, norm_x: f64, norm_y: f64) -> Result<u64, CoreError> {
    let disp = data["display"]
        .as_array()
        .ok_or_else(|| CoreError::new("no_window_at_point"))?;
    if disp.len() != 4 {
        return Err(CoreError::new("no_window_at_point"));
    }
    let l = disp[0].as_f64().unwrap_or(0.0);
    let t = disp[1].as_f64().unwrap_or(0.0);
    let w = disp[2].as_f64().unwrap_or(0.0);
    let h = disp[3].as_f64().unwrap_or(0.0);
    let gx = l + norm_x.clamp(0.0, 0.999_999) * w;
    let gy = t + norm_y.clamp(0.0, 0.999_999) * h;
    for win in data["windows"].as_array().into_iter().flatten() {
        if win["onScreen"].as_bool() == Some(false) || win["onDisplay"].as_bool() == Some(false) {
            continue;
        }
        let Some(b) = win["bounds"].as_array().filter(|a| a.len() == 4) else {
            continue;
        };
        let (a, bb, c, d) = (
            b[0].as_f64().unwrap_or(0.0),
            b[1].as_f64().unwrap_or(0.0),
            b[2].as_f64().unwrap_or(0.0),
            b[3].as_f64().unwrap_or(0.0),
        );
        if gx >= a && gx < a + c && gy >= bb && gy < bb + d {
            if let Some(id) = win["window"].as_u64() {
                return Ok(id);
            }
        }
    }
    Err(CoreError::new("no_window_at_point"))
}

#[derive(Clone, Debug)]
pub struct NativeReply {
    pub json: Value,
    pub png: Option<Vec<u8>>,
}

// PNG and RGB24 have a binary tail. Loopback audio already embeds its PCM
// in JSON: "bytes" there is a decoded sample size, not another pipe read.
#[cfg(not(target_os="macos"))]
fn binary_tail_len(result: &Value) -> Option<usize> {
    if result["pcm"].is_string() { return Some(0); }
    match result.get("bytes") {
        None | Some(Value::Null) => Some(0),
        Some(n) => n.as_u64().filter(|n|*n<=64*1024*1024).map(|n|n as usize),
    }
}

#[cfg(all(test,not(target_os="macos")))]
#[test]
fn audio_does_not_consume_the_following_video_header() {
    assert_eq!(binary_tail_len(&json!({"format":"s16le","pcm":"AAAAAA==","bytes":4})),Some(0));
    for encoding in ["png","rgb24"] {
        assert_eq!(binary_tail_len(&json!({"encoding":encoding,"bytes":12})),Some(12));
    }
    assert_eq!(binary_tail_len(&json!({"bytes":88_000_000})),None);
}

#[cfg(not(target_os="macos"))]
struct PendingNative {
    tx: Sender<Result<NativeReply, CoreError>>,
    expect_image: bool,
}

pub struct NativeChannel {
    #[cfg(target_os="macos")]
    socket: PathBuf,
    #[cfg(target_os="macos")]
    frame: Mutex<(u64, String)>,
    #[cfg(not(target_os="macos"))]
    serial: AtomicU64,
    closed: Arc<AtomicBool>,
    #[cfg(not(target_os="macos"))]
    pending: Arc<Mutex<HashMap<u64, PendingNative>>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    child: Mutex<Option<Child>>,
}

impl NativeChannel {
    fn stopped(cancel: &AtomicBool, stops: &[&AtomicBool]) -> bool {
        cancel.load(Ordering::Acquire)
            || stops.iter().any(|stop| stop.load(Ordering::Acquire))
    }

    #[cfg(not(target_os="macos"))]
    fn write_request(
        &self,
        line: &[u8],
        cancel: &AtomicBool,
        stops: &[&AtomicBool],
        deadline: Instant,
    ) -> Result<(), CoreError> {
        // The pipe itself is the exclusive write slot. Never queue behind a
        // blocking write on an uninterruptible second mutex.
        let data = line.to_vec();
        let pipe = loop {
            let mut slot = self.stdin.lock().unwrap();
            if self.is_closed() {
                return Err(CoreError::new("source_unavailable"));
            }
            if Self::stopped(cancel, stops) {
                return Err(CoreError::new("aborted"));
            }
            if Instant::now() >= deadline {
                // This request has not written anything. Leave the active
                // writer and the connection intact.
                return Err(CoreError::new("timeout"));
            }
            if let Some(pipe) = slot.take() {
                break pipe;
            }
            drop(slot);
            thread::sleep(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(5)));
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let stdin = Arc::clone(&self.stdin);
        let closed = Arc::clone(&self.closed);
        thread::spawn(move || {
            let mut pipe = pipe;
            let result = pipe.write_all(&data).and_then(|_| pipe.flush());
            // Return the pipe before publishing the result. If the caller
            // stops while the write is completing, dropping `rx` must not
            // drop a successfully queued `ChildStdin` and strand the next
            // request without a transport.
            if result.is_ok() {
                let mut slot = stdin.lock().unwrap();
                if !closed.load(Ordering::Acquire) {
                    *slot = Some(pipe);
                }
            }
            let _ = tx.send(result);
        });
        loop {
            if let Ok(result) = rx.try_recv() {
                if self.is_closed() {
                    return Err(CoreError::new("source_unavailable"));
                }
                return result.map_err(|_| CoreError::new("source_unavailable"));
            }
            if Self::stopped(cancel, stops) {
                return Err(CoreError::new("aborted"));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.close();
                return Err(CoreError::new("timeout"));
            }
            match rx.recv_timeout(left.min(Duration::from_millis(20))) {
                Ok(result) => {
                    if self.is_closed() {
                        return Err(CoreError::new("source_unavailable"));
                    }
                    return result.map_err(|_| CoreError::new("source_unavailable"));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(CoreError::new("source_unavailable"));
                }
            }
        }
    }

    pub fn launch(
        helper: &Path,
        token: &str,
        spec: &str,
        cancel: &AtomicBool,
        on_exit: Option<Arc<dyn Fn() + Send + Sync>>,
        job: Option<&crate::job::JobGroup>,
    ) -> Result<Arc<Self>, CoreError> {
        Self::launch_with_audio(helper, token, spec, cancel, on_exit, job, false)
    }

    pub(crate) fn launch_with_audio(
        helper: &Path,
        token: &str,
        spec: &str,
        cancel: &AtomicBool,
        on_exit: Option<Arc<dyn Fn() + Send + Sync>>,
        job: Option<&crate::job::JobGroup>,
        allow_audio: bool,
    ) -> Result<Arc<Self>, CoreError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(CoreError::new("aborted"));
        }
        let mut cmd = Command::new(helper);
        cmd.args(["--dsh-share", "--isolated", &format!("--source={spec}")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if env::var("GSH_DEBUG").as_deref() == Ok("1") {
                Stdio::inherit()
            } else {
                Stdio::null()
            });
        if allow_audio && cfg!(windows) { cmd.arg("--allow-audio"); }
        // Minimal clean environment matching discovery.mjs
        cmd.env_clear();
        #[cfg(target_os="macos")]
        cmd.env("PATH", "/usr/bin:/bin");
        #[cfg(target_os="macos")]
        if let Some(home) = env::var_os("HOME") { cmd.env("HOME", home); }
        for key in ["SystemRoot", "TEMP", "TMP"] {
            if let Some(v) = env::var_os(key) {
                cmd.env(key, v);
            }
        }
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn().map_err(|_| CoreError::new("helper_unavailable"))?;
        crate::job::assign_opt(job, &child);
        let Some(mut stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CoreError::new("helper_unavailable"));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CoreError::new("helper_unavailable"));
        };

        if stdin
            .write_all(format!("{token}\n").as_bytes())
            .and_then(|_| stdin.flush())
            .is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CoreError::new("helper_failed"));
        }

        // Wait for initial `READY ...\n` line (up to 61s, interruptible via cancel).
        let (ready_tx, ready_rx) = mpsc::channel::<Result<BufReader<std::process::ChildStdout>, CoreError>>();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = ready_tx.send(Err(CoreError::new("window_selection_cancelled")));
                }
                Ok(_) => {
                    if line.starts_with("READY ") {
                        let _ = ready_tx.send(Ok(reader));
                    } else if let Some(rest) = line.strip_prefix("ERROR ") {
                        let _ = ready_tx.send(Err(CoreError::new(rest.trim())));
                    } else {
                        let _ = ready_tx.send(Err(CoreError::new("helper_failed")));
                    }
                }
            }
        });

        let deadline = Instant::now() + Duration::from_secs(61);
        let mut reader = loop {
            if cancel.load(Ordering::Relaxed) {
                drop(stdin);
                let _ = child.kill();
                let _ = child.wait();
                return Err(CoreError::new("cancelled"));
            }
            match ready_rx.recv_timeout(Duration::from_millis(25)) {
                Ok(Ok(r)) => break r,
                Ok(Err(e)) => {
                    drop(stdin);
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if Instant::now() >= deadline {
                        drop(stdin);
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(CoreError::new("selection_timeout"));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    drop(stdin);
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CoreError::new("window_selection_cancelled"));
                }
            }
        };

        #[cfg(target_os="macos")]
        let socket = {
            let tmp = Command::new("/usr/bin/getconf").arg("DARWIN_USER_TEMP_DIR")
                .output().ok().filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .filter(|s| Path::new(s.trim()).is_absolute());
            let Some(tmp) = tmp else {
                drop(stdin);
                let _ = child.wait();
                return Err(CoreError::new("helper_socket_unavailable"));
            };
            PathBuf::from(tmp.trim()).join("gsh-studio").join(format!("shell-{}.sock", child.id()))
        };
        let closed = Arc::new(AtomicBool::new(false));
        #[cfg(not(target_os="macos"))]
        let pending: Arc<Mutex<HashMap<u64, PendingNative>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let closed_bg = Arc::clone(&closed);
        #[cfg(not(target_os="macos"))]
        let pending_bg = Arc::clone(&pending);

        #[cfg(target_os="macos")]
        thread::spawn(move || {
            // Studio uses stdin EOF for shutdown. Stdout EOF signals its exit.
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
            closed_bg.store(true, Ordering::SeqCst);
            if let Some(cb) = on_exit { cb(); }
        });

        #[cfg(not(target_os="macos"))]
        thread::spawn(move || {
            let mut header_line = String::new();
            let err_reason: String = loop {
                header_line.clear();
                match reader.read_line(&mut header_line) {
                    Ok(0) | Err(_) => break "source_unavailable".into(),
                    Ok(_) => {}
                }
                let Ok(header) = serde_json::from_str::<Value>(&header_line) else {
                    break "source_unavailable".into();
                };
                let Some(bytes_len) = binary_tail_len(&header["result"]) else {
                    break "invalid_image".into();
                };
                let png = if bytes_len > 0 {
                    let mut buf = vec![0u8; bytes_len];
                    if reader.read_exact(&mut buf).is_err() {
                        break "source_unavailable".into();
                    }
                    Some(buf)
                } else {
                    None
                };
                let id = header["id"].as_u64().unwrap_or(0);
                let ok = header["ok"].as_bool() == Some(true);
                let job = pending_bg.lock().unwrap().remove(&id);
                if let Some(j) = job {
                    if j.expect_image && ok {
                        let valid_png = header["result"]["encoding"].as_str() == Some("png")
                            && png
                                .as_ref()
                                .is_some_and(|b| b.len() >= 8 && &b[0..4] == b"\x89PNG");
                        if !valid_png {
                            let _ = j.tx.send(Err(CoreError::new("invalid_image")));
                            break "invalid_image".into();
                        }
                    }
                    let reply = if ok {
                        Ok(NativeReply {
                            json: header["result"].clone(),
                            png,
                        })
                    } else {
                        Err(CoreError::new(
                            header["error"].as_str().unwrap_or("native_error"),
                        ))
                    };
                    let _ = j.tx.send(reply);
                }
            };
            closed_bg.store(true, Ordering::SeqCst);
            let drained: Vec<_> = pending_bg.lock().unwrap().drain().map(|(_, p)| p).collect();
            for p in drained {
                let _ = p.tx.send(Err(CoreError::new(&err_reason)));
            }
            if let Some(cb) = on_exit {
                cb();
            }
        });

        Ok(Arc::new(Self {
            #[cfg(target_os="macos")]
            socket,
            #[cfg(target_os="macos")]
            frame: Mutex::new((0, String::new())),
            #[cfg(not(target_os="macos"))]
            serial: AtomicU64::new(0),
            closed,
            #[cfg(not(target_os="macos"))]
            pending,
            stdin: Arc::new(Mutex::new(Some(stdin))),
            child: Mutex::new(Some(child)),
        }))
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    #[cfg(target_os="macos")]
    pub fn call(&self, params: Value, cancel: &AtomicBool) -> Result<NativeReply, CoreError> {
        self.call_with_stops(params, cancel, &[])
    }

    #[cfg(target_os="macos")]
    pub fn call_with_stops(
        &self,
        mut params: Value,
        cancel: &AtomicBool,
        stops: &[&AtomicBool],
    ) -> Result<NativeReply, CoreError> {
        self.call_with_stops_timeout(params, cancel, stops, RPC_TIMEOUT)
    }

    #[cfg(target_os="macos")]
    pub fn call_with_stops_timeout(
        &self,
        mut params: Value,
        cancel: &AtomicBool,
        stops: &[&AtomicBool],
        timeout: Duration,
    ) -> Result<NativeReply, CoreError> {
        use std::os::unix::net::UnixStream;
        if Self::stopped(cancel, stops) { return Err(CoreError::new("aborted")); }
        if self.is_closed() { return Err(CoreError::new("source_unavailable")); }
        let image = params["op"] == "image";
        let status = params["op"] == "status";
        // Swift uses an opaque UUID for the current content, including when
        // the geometry changes without a new revision. Never coerce it to 0.
        let requested = if image {
            let frame = self.frame.lock().unwrap();
            if frame.0 == 0 || params["version"].as_u64() != Some(frame.0) {
                return Err(CoreError::new("frame_changed"));
            }
            params["version"] = json!(frame.1);
            Some(frame.clone())
        } else { None };
        let mut line = serde_json::to_vec(&params).map_err(|_| CoreError::new("invalid_json"))?;
        line.push(b'\n');
        if line.len() > 65536 { return Err(CoreError::new("request_too_large")); }
        let unavailable = |_| CoreError::new("source_unavailable");
        let mut socket = UnixStream::connect(&self.socket).map_err(unavailable)?;
        socket.set_write_timeout(Some(Duration::from_secs(4))).map_err(unavailable)?;
        socket.set_read_timeout(Some(Duration::from_millis(50))).map_err(unavailable)?;
        if Self::stopped(cancel, stops) { return Err(CoreError::new("aborted")); }
        socket.write_all(&line).map_err(unavailable)?;
        let deadline = Instant::now() + timeout;
        let mut data = Vec::new();
        let mut buf = [0u8; 16384];
        loop {
            if Self::stopped(cancel, stops) { return Err(CoreError::new("aborted")); }
            if Instant::now() >= deadline {
                self.close();
                return Err(CoreError::new("timeout"));
            }
            match socket.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => data.extend_from_slice(&buf[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => continue,
                Err(e) => return Err(unavailable(e)),
            }
            if data.len() > 64 * 1024 * 1024 { return Err(CoreError::new("oversize")); }
        }
        let mut reply = parse_studio(&data, image)?;
        if params["op"] == "events" {
            // Only the current frame is eligible for the unchanged-crop
            // shortcut. Historical UUIDs must never acquire its version.
            let frame = self.frame.lock().unwrap();
            if let Some(events) = reply.json["events"].as_array_mut() {
                for event in events {
                    if frame.0 != 0 && event["version"].as_str() == Some(frame.1.as_str()) {
                        event["version"] = json!(frame.0);
                    }
                }
            }
        }
        if status {
            if let Some(id) = reply.json["vision"]["version"].as_str().filter(|s| !s.is_empty()) {
                let mut frame = self.frame.lock().unwrap();
                if frame.1 != id { frame.0 += 1; frame.1 = id.to_owned(); }
                reply.json["vision"]["version"] = json!(frame.0);
            }
        }
        if let Some((version, id)) = requested {
            if reply.json["version"] != id { return Err(CoreError::new("frame_changed")); }
            reply.json["version"] = json!(version);
        }
        Ok(reply)
    }

    #[cfg(not(target_os="macos"))]
    pub fn call(&self, params: Value, cancel: &AtomicBool) -> Result<NativeReply, CoreError> {
        self.call_with_stops(params, cancel, &[])
    }

    #[cfg(not(target_os="macos"))]
    pub fn call_with_stops(
        &self,
        params: Value,
        cancel: &AtomicBool,
        stops: &[&AtomicBool],
    ) -> Result<NativeReply, CoreError> {
        self.call_with_stops_timeout(params, cancel, stops, RPC_TIMEOUT)
    }

    #[cfg(not(target_os="macos"))]
    pub fn call_with_stops_timeout(
        &self,
        params: Value,
        cancel: &AtomicBool,
        stops: &[&AtomicBool],
        timeout: Duration,
    ) -> Result<NativeReply, CoreError> {
        if Self::stopped(cancel, stops) {
            return Err(CoreError::new("aborted"));
        }
        if self.is_closed() {
            return Err(CoreError::new("source_unavailable"));
        }
        let id = self.serial.fetch_add(1, Ordering::Relaxed) + 1;
        let expect_image = params["op"].as_str() == Some("image");
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(
            id,
            PendingNative {
                tx,
                expect_image,
            },
        );
        let line = match serde_json::to_string(&json!({ "id": id, "params": params })) {
            Ok(line) => line,
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                return Err(CoreError::new("invalid_json"));
            }
        };
        let write_deadline = Instant::now() + timeout;
        if let Err(error) = self.write_request(
            format!("{line}\n").as_bytes(),
            cancel,
            stops,
            write_deadline,
        ) {
            self.pending.lock().unwrap().remove(&id);
            return Err(error);
        }
        let deadline = write_deadline;
        loop {
            if Self::stopped(cancel, stops) {
                // A completed reply wins over cancellation while waiting for the pipe.
                if let Ok(reply) = rx.try_recv() { return reply; }
                self.pending.lock().unwrap().remove(&id);
                return Err(CoreError::new("aborted"));
            }
            if self.closed.load(Ordering::SeqCst) {
                self.pending.lock().unwrap().remove(&id);
                return Err(CoreError::new("source_unavailable"));
            }
            if Instant::now() >= deadline {
                self.pending.lock().unwrap().remove(&id);
                self.close();
                return Err(CoreError::new("timeout"));
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(res) => return res,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.pending.lock().unwrap().remove(&id);
                    return Err(CoreError::new("source_unavailable"));
                }
            }
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        {
            self.stdin.lock().unwrap().take();
        }
        let mut cg = self.child.lock().unwrap();
        if let Some(mut child) = cg.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        }
    }
}

#[cfg(any(test,target_os="macos"))]
fn parse_studio(data: &[u8], image: bool) -> Result<NativeReply, CoreError> {
    let n = data.iter().position(|&b| b == b'\n').ok_or_else(|| CoreError::new("truncated"))?;
    let mut header: Value = serde_json::from_slice(&data[..n]).map_err(|_| CoreError::new("invalid_header"))?;
    if header["ok"] != true {
        return Err(CoreError::new(header["error"].as_str().unwrap_or("native_error")));
    }
    let json = header["result"].take();
    let bytes = &data[n+1..];
    if image && (json["encoding"] != "png" || json["bytes"].as_u64() != Some(bytes.len() as u64)
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n")) {
        return Err(CoreError::new("invalid_image"));
    }
    Ok(NativeReply { json, png: image.then(|| bytes.to_vec()) })
}

#[test]
fn studio_binary_rpc() {
    let data = b"{\"ok\":true,\"result\":{\"encoding\":\"png\",\"bytes\":8}}\n\x89PNG\r\n\x1a\n";
    assert_eq!(parse_studio(data,true).unwrap().png.unwrap().len(),8);
    assert!(parse_studio(&data[..data.len()-1],true).is_err());
    assert!(parse_studio(b"{\"ok\":false,\"error\":\"refused\"}\n",false).is_err());
}

impl Drop for NativeChannel {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Clone, Debug)]
pub struct CapturedFrame {
    pub version: u64,
    pub capture_epoch: u64,
    pub image_id: String,
    pub size: [f64; 2],
    pub pixels: [f64; 4],
    pub image_size: [u32; 2],
    pub png: Vec<u8>,
}

impl CapturedFrame {
    pub fn meta(&self) -> FrameMeta {
        FrameMeta {
            image_id: self.image_id.clone(),
            size: self.size,
            pixels: self.pixels,
            image_size: self.image_size,
        }
    }
}

pub struct SampleOutput {
    pub hidden_center_cursor: bool,
    pub image_id: Option<String>,
    pub size: Option<[f64; 2]>,
    pub pixels: Option<[f64; 4]>,
    pub image_size: Option<[u32; 2]>,
    pub png: Option<Vec<u8>>,
    pub overview: Option<Vec<u8>>,
    pub unchanged: bool,
    pub identical_to: Option<String>,
}

pub fn outside_crop(batch: &Value, since: u64, state: &Value, raw: &CapturedFrame) -> bool {
    changes_outside(batch, since, state, raw, raw.pixels)
}

fn changes_outside(batch: &Value, since: u64, state: &Value, raw: &CapturedFrame, region: [f64; 4]) -> bool {
    if raw.capture_epoch != state["captureEpoch"].as_u64().unwrap_or(u64::MAX) {
        return false;
    }
    let Some(ss) = state["size"].as_array().filter(|a| a.len() == 2) else {
        return false;
    };
    if ss[0].as_f64() != Some(raw.size[0]) || ss[1].as_f64() != Some(raw.size[1]) {
        return false;
    }
    if batch["gap"].as_bool() != Some(false) {
        return false;
    }
    let Some(events) = batch["events"].as_array() else {
        return false;
    };
    let state_seq = state["seq"].as_u64().unwrap_or(0);
    if batch["seq"].as_u64().unwrap_or(0) < state_seq {
        return false;
    }
    let [l, t, w, h] = region;
    let mut cursor = since;
    let mut version = None;
    let mut content = None;
    for e in events {
        if cursor == state_seq {
            break;
        }
        cursor += 1;
        if e["seq"].as_u64() != Some(cursor) {
            return false;
        }
        if e["kind"].as_str() != Some("change") {
            continue;
        }
        let Some(p) = e["pixels"].as_array().filter(|a| a.len() == 4) else {
            return false;
        };
        let (Some(x), Some(y), Some(pw), Some(ph)) = (
            p[0].as_f64(),
            p[1].as_f64(),
            p[2].as_f64(),
            p[3].as_f64(),
        ) else {
            return false;
        };
        if x < 0.0
            || y < 0.0
            || pw < 1.0
            || ph < 1.0
            || x + pw > raw.size[0]
            || y + ph > raw.size[1]
        {
            return false;
        }
        if x < l + w && l < x + pw && y < t + h && t < y + ph {
            return false;
        }
        version = e["version"].as_u64();
        content = e.get("content").cloned();
    }
    cursor == state_seq
        && version == state["vision"]["version"].as_u64()
        && content.as_ref() == state.get("content")
}

#[test]
fn intermediate_changes_at_the_target_invalidate_a_click_even_if_the_last_is_distant() {
    let frame = CapturedFrame {version:1, capture_epoch:3, image_id:"shot".into(),
        size:[400.,300.], pixels:[0.,0.,400.,300.], image_size:[400,300], png:vec![]};
    let state = json!({"captureEpoch":3,"size":[400,300],"seq":12,"vision":{"version":3},"content":3});
    let mut history = json!({"gap":false,"seq":12,"events":[
        {"seq":11,"kind":"change","pixels":[1,1,12,12],"version":2,"content":2},
        {"seq":12,"kind":"change","pixels":[300,20,8,8],"version":3,"content":3}
    ]});
    let valid = |log:&Value| changes_outside(log,10,&state,&frame,[100.,100.,24.,24.]);
    assert!(valid(&history));
    history["gap"] = json!(true);
    assert!(!valid(&history));
    history["gap"] = json!(false);
    history["events"][0]["pixels"] = json!([110,110,8,8]);
    assert!(!valid(&history));
}

pub struct TailState {
    pub live: bool,
    pub level: u8,
    pub rect: Option<[f64; 4]>,
    pub overview_pending: bool,
    pub raw: Option<CapturedFrame>,
    last_version: Option<u64>,
    cursor: Option<u64>,
    checks: u64,
    reads: u64,
    unchanged: u64,
    outside: u64,
    identical: u64,
}

impl Default for TailState {
    fn default() -> Self {
        Self {
            live: true,
            level: 2,
            rect: None,
            overview_pending: false,
            raw: None,
            last_version: None,
            cursor: None,
            checks: 0,
            reads: 0,
            unchanged: 0,
            outside: 0,
            identical: 0,
        }
    }
}

impl TailState {
    pub(crate) fn bind_video(&mut self, frame: CapturedFrame) {
        self.raw = Some(frame);
        // Explicit views still need a full read even on a static revision.
        self.last_version = None;
        self.cursor = None;
    }

    /// Preserve geometry and the event cursor without copying a screenshot.
    pub(crate) fn point_checkpoint(&self, id: &str) -> Option<Self> {
        let frame = self.raw.as_ref().filter(|r| r.image_id == id)?;
        Some(Self {
            raw: Some(CapturedFrame {
                image_id: frame.image_id.clone(), version: frame.version,
                capture_epoch: frame.capture_epoch, pixels: frame.pixels,
                size: frame.size, image_size: frame.image_size, png: vec![],
            }),
            live: self.live,
            level: self.level,
            rect: self.rect,
            last_version: self.last_version,
            cursor: self.cursor,
            ..Self::default()
        })
    }

    pub fn status_json(&self) -> Value {
        json!({
            "live": self.live,
            "level": self.level,
            "rect": self.rect,
            "overviewPending": self.overview_pending,
            "remaining": Value::Null,
            "stats": {
                "checks": self.checks,
                "reads": self.reads,
                "unchanged": self.unchanged,
                "outside": self.outside,
                "identical": self.identical,
            }
        })
    }

    pub fn set_level(&mut self, value: u8) -> Result<(), CoreError> {
        if !(1..=3).contains(&value) {
            return Err(CoreError::new("invalid_level"));
        }
        if self.level != value {
            self.level = value;
            self.last_version = None;
        }
        Ok(())
    }

    pub fn set_crop(&mut self, rect: Option<[f64; 4]>, overview: bool) -> Result<(), CoreError> {
        if let Some([x, y, w, h]) = rect {
            if ![x, y, w, h].iter().all(|v| v.is_finite())
                || x < 0.0
                || y < 0.0
                || w <= 0.0
                || h <= 0.0
                || x + w > 1.000_000_1
                || y + h > 1.000_000_1
            {
                return Err(CoreError::new("invalid_crop"));
            }
        } else if overview {
            return Err(CoreError::new("invalid_overview"));
        }
        self.rect = rect;
        self.overview_pending = overview;
        self.cursor = None;
        self.raw = None;
        self.last_version = None;
        Ok(())
    }

    pub fn max_edge(&self) -> u32 {
        match self.level {
            1 => 512,
            2 => 1024,
            _ => 0,
        }
    }

    pub fn sample(
        &mut self,
        channel: &NativeChannel,
        session: &str,
        refresh: bool,
        cancel: &AtomicBool,
    ) -> Result<SampleOutput, CoreError> {
        self.sample_with_stops(channel, session, refresh, cancel, &[])
    }

    pub fn sample_with_stops(
        &mut self,
        channel: &NativeChannel,
        session: &str,
        refresh: bool,
        cancel: &AtomicBool,
        stops: &[&AtomicBool],
    ) -> Result<SampleOutput, CoreError> {
        if !self.live {
            return Err(CoreError::new("binding_changed"));
        }
        self.checks += 1;
        let st_reply = channel.call_with_stops(
            json!({ "op": "status", "session": session }),
            cancel,
            stops,
        )?;
        let state = &st_reply.json;
        if state["session"].as_str() == Some(session) && state["suspended"].as_bool() == Some(true)
        {
            self.raw = None;
            self.cursor = None;
            self.last_version = None;
            return Err(CoreError::new("suspended"));
        }
        let version = state["vision"]["version"].as_u64().filter(|&v| v > 0);
        if state["session"].as_str() != Some(session)
            || state["active"].as_bool() != Some(true)
            || version.is_none()
        {
            self.live = false;
            return Err(CoreError::new("source_unavailable"));
        }
        let version = version.unwrap();
        let epoch = state["captureEpoch"].as_u64().unwrap_or(0);
        let overview_wanted = self.overview_pending;
        let comparable = !refresh
            && self.last_version.is_some()
            && !overview_wanted
            && self.raw.as_ref().is_some_and(|r| r.capture_epoch == epoch);

        if comparable && self.last_version == Some(version) {
            self.unchanged += 1;
            return Ok(SampleOutput {
                hidden_center_cursor: state["hiddenCenterCursor"] == true,
                image_id: self.raw.as_ref().map(|r| r.image_id.clone()),
                size: None,
                pixels: None,
                image_size: None,
                png: None,
                overview: None,
                unchanged: true,
                identical_to: None,
            });
        }

        let state_seq = state["seq"].as_u64();
        if comparable && self.rect.is_some() {
            if let (Some(cur), Some(sseq), Some(raw_ref)) = (self.cursor, state_seq, self.raw.as_ref())
            {
                if sseq > cur && sseq - cur <= 256 {
                    if let Ok(batch) = channel.call_with_stops(
                        json!({ "op": "events", "session": session, "since": cur }),
                        cancel,
                        stops,
                    ) {
                        if outside_crop(&batch.json, cur, state, raw_ref) {
                            self.last_version = Some(version);
                            self.cursor = state_seq;
                            self.outside += 1;
                            self.unchanged += 1;
                            return Ok(SampleOutput {
                                hidden_center_cursor: state["hiddenCenterCursor"] == true,
                                image_id: Some(raw_ref.image_id.clone()),
                                size: None,
                                pixels: None,
                                image_size: None,
                                png: None,
                                overview: None,
                                unchanged: true,
                                identical_to: None,
                            });
                        }
                    }
                }
            }
        }

        self.reads += 1;
        let mut req = Map::new();
        req.insert("op".into(), json!("image"));
        req.insert("session".into(), json!(session));
        req.insert("version".into(), json!(version));
        req.insert("maxEdge".into(), json!(self.max_edge()));
        req.insert("delivery".into(), json!("binary"));
        if let Some(r) = self.rect {
            req.insert("rect".into(), json!(r));
        }
        let img = channel.call_with_stops(Value::Object(req), cancel, stops)?;
        let fjson = &img.json;
        if fjson["session"].as_str() != Some(session)
            || fjson["version"].as_u64() != Some(version)
            || fjson["captureEpoch"].as_u64() != Some(epoch)
        {
            return Err(CoreError::new("frame_changed"));
        }
        let png = img.png.ok_or_else(|| CoreError::new("invalid_image"))?;

        let mut overview = None;
        if overview_wanted {
            if let Ok(wide) = channel.call_with_stops(
                json!({ "op": "image", "session": session, "version": version, "maxEdge": 512, "delivery": "binary" }),
                cancel,
                stops,
            ) {
                if wide.json["session"].as_str() == Some(session)
                    && wide.json["version"].as_u64() == Some(version)
                    && wide.json["captureEpoch"].as_u64() == Some(epoch)
                {
                    overview = wide.png;
                }
            }
        }

        let size = parse_f64_2(&fjson["size"]).unwrap_or([0.0, 0.0]);
        let pixels = parse_f64_4(&fjson["pixels"]).unwrap_or([0.0, 0.0, size[0], size[1]]);
        let image_size = parse_u32_2(&fjson["imageSize"]).unwrap_or([0, 0]);
        // A forced read after an input action can return the same PNG with a
        // fresh backend UUID. Keep the observation identity stable when the
        // pixels and geometry are identical; otherwise the model sees a
        // change that exists only in metadata.
        let image_id = self
            .raw
            .as_ref()
            .filter(|prev| {
                prev.capture_epoch == epoch
                    && prev.size == size
                    && prev.pixels == pixels
                    && prev.image_size == image_size
                    && prev.png == png
            })
            .map(|prev| prev.image_id.clone())
            .unwrap_or_else(|| fjson["imageID"].as_str().unwrap_or("").to_string());

        if comparable {
            if let Some(prev) = self.raw.as_ref() {
                if prev.size == size
                    && prev.pixels == pixels
                    && prev.image_size == image_size
                    && prev.png == png
                {
                    self.last_version = Some(version);
                    self.cursor = state_seq;
                    self.identical += 1;
                    self.unchanged += 1;
                    return Ok(SampleOutput {
                        hidden_center_cursor: state["hiddenCenterCursor"] == true,
                        image_id: Some(prev.image_id.clone()),
                        size: None,
                        pixels: None,
                        image_size: None,
                        png: None,
                        overview: None,
                        unchanged: true,
                        identical_to: None,
                    });
                }
            }
        }

        let identical_to = self
            .raw
            .as_ref()
            .filter(|prev| {
                prev.capture_epoch == epoch && prev.png == png && prev.image_id != image_id
            })
            .map(|prev| prev.image_id.clone());

        let captured = CapturedFrame {
            version,
            capture_epoch: epoch,
            image_id: image_id.clone(),
            size,
            pixels,
            image_size,
            png: png.clone(),
        };
        self.raw = Some(captured);
        self.overview_pending = false;
        self.last_version = Some(version);
        self.cursor = state_seq;

        Ok(SampleOutput {
            hidden_center_cursor: state["hiddenCenterCursor"] == true,
            image_id: Some(image_id),
            size: Some(size),
            pixels: Some(pixels),
            image_size: Some(image_size),
            png: Some(png),
            overview,
            unchanged: false,
            identical_to,
        })
    }
}

pub fn parse_f64_2(v: &Value) -> Option<[f64; 2]> {
    let a = v.as_array()?;
    if a.len() != 2 {
        return None;
    }
    Some([a[0].as_f64()?, a[1].as_f64()?])
}

pub fn parse_f64_4(v: &Value) -> Option<[f64; 4]> {
    let a = v.as_array()?;
    if a.len() != 4 {
        return None;
    }
    Some([a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?, a[3].as_f64()?])
}

pub fn parse_u32_2(v: &Value) -> Option<[u32; 2]> {
    let a = v.as_array()?;
    if a.len() != 2 {
        return None;
    }
    Some([a[0].as_u64()? as u32, a[1].as_u64()? as u32])
}
