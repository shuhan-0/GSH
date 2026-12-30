//! Private anonymous-pipe Chromium/Edge CDP driver (`--remote-debugging-pipe`, zero open TCP ports)
//! plus CSS viewport coordinate mapping & page history. Input events live in client/actions.rs.
use crate::screen::CoreError;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    env,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Sender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

static PROFILE_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn find_browser() -> Result<PathBuf, CoreError> {
    if let Ok(p) = env::var("GSH_BROWSER") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Ok(pb);
        }
    }
    #[cfg(windows)]
    {
        let mut roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(env::var_os)
            .map(PathBuf::from)
            .collect();
        if let Some(profile) = env::var_os("USERPROFILE") {
            roots.push(PathBuf::from(profile).join(r"AppData\Local"));
        }
        for rel in [
            "Google\\Chrome\\Application\\chrome.exe",
            "Microsoft\\Edge\\Application\\msedge.exe",
        ] {
            for root in &roots {
                let candidate = root.join(rel);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }
    Err(CoreError::new("browser_unavailable"))
}

pub fn page_point(
    x: f64,
    y: f64,
    size: [f64; 2],
    bounds: Option<[f64; 4]>,
    viewport: Option<&Value>,
) -> Result<(f64, f64), CoreError> {
    let (Some([left, top, w, h]), Some(metrics)) = (bounds, viewport) else {
        return Err(CoreError::new("document_unavailable"));
    };
    let vp = metrics.get("cssVisualViewport").unwrap_or(metrics);
    let (Some(vw), Some(vh)) = (vp["clientWidth"].as_f64(), vp["clientHeight"].as_f64()) else {
        return Err(CoreError::new("invalid_page_geometry"));
    };
    let [width, height] = size;
    let nums = [x, y, width, height, left, top, w, h, vw, vh];
    if !nums.iter().all(|n| n.is_finite())
        || [w, h, vw, vh, width, height].iter().any(|&n| n <= 0.0)
    {
        return Err(CoreError::new("invalid_page_geometry"));
    }
    let px = x * width - left;
    let py = y * height - top;
    if px < 0.0 || py < 0.0 || px >= w || py >= h {
        return Err(CoreError::new("outside_webpage"));
    }
    let estimate = (vw / w).max(vh / h);
    if ((vw / w) - (vh / h)).abs() > estimate * 0.08 {
        return Err(CoreError::new("page_geometry_changed"));
    }
    // AXDocument includes scrollbar gutters. Both CDP viewports exclude them
    // and describe the same rectangle in physical and CSS pixels. Dividing
    // by the AX extent instead shifts clicks when both scrollbars are visible.
    let scale = if let Some(physical) = metrics.get("visualViewport") {
        let (Some(pw), Some(ph)) = (physical["clientWidth"].as_f64(), physical["clientHeight"].as_f64()) else {
            return Err(CoreError::new("invalid_page_geometry"));
        };
        let pinch = vp["scale"].as_f64().unwrap_or(1.0);
        if [pw, ph, pinch].iter().any(|n| !n.is_finite() || *n <= 0.) {
            return Err(CoreError::new("invalid_page_geometry"));
        }
        let sx = vw / pw / pinch;
        let sy = vh / ph / pinch;
        if (sx - sy).abs() > sx * 0.01 || (sx - estimate).abs() > sx * 0.08 {
            return Err(CoreError::new("page_geometry_changed"));
        }
        sx
    } else {
        estimate
    };
    Ok((px * scale, py * scale))
}

/// Browser history uses the page's own entries, never an OS shortcut.
pub fn page_history<F>(mut send: F, forward: bool) -> Result<(), CoreError>
where
    F: FnMut(&str, Value) -> Result<Value, CoreError>,
{
    let hist = send("Page.getNavigationHistory", json!({}))?;
    let current = hist["currentIndex"].as_u64().ok_or_else(|| CoreError::new("no_page_history"))?;
    let index = if forward { current.checked_add(1) } else { current.checked_sub(1) };
    let entry = index.and_then(|i| hist["entries"].get(i as usize))
        .filter(|e| e["url"].as_str().is_some_and(|url| {
            let url = url.to_ascii_lowercase();
            url.starts_with("http://") || url.starts_with("https://")
        })).ok_or_else(|| CoreError::new("no_page_history"))?;
    send("Page.navigateToHistoryEntry", json!({"entryId":entry["id"]}))?;
    Ok(())
}

#[cfg(windows)]
mod win_spawn {
    use super::*;
    use std::{
        ffi::OsStr,
        os::windows::{
            ffi::OsStrExt,
            io::{FromRawHandle, OwnedHandle},
        },
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
        },
        Security::SECURITY_ATTRIBUTES,
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
        System::{
            Pipes::CreatePipe,
            Threading::{
                CreateProcessW, GetExitCodeProcess, TerminateProcess, WaitForSingleObject,
                CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
                STARTF_USESTDHANDLES, STARTUPINFOW,
            },
        },
    };

    pub struct BrowserProcess {
        pub pid: u32,
        pub(super) process: OwnedHandle,
    }

    // SAFETY: Win32 process handles are thread-safe kernel handles.
    unsafe impl Send for BrowserProcess {}
    unsafe impl Sync for BrowserProcess {}

    impl BrowserProcess {
        pub fn wait_timeout(&self, ms: u32) -> bool {
            use std::os::windows::io::AsRawHandle;
            unsafe { WaitForSingleObject(self.process.as_raw_handle(), ms) == 0 }
        }

        pub fn is_alive(&self) -> bool {
            self.exit_code().is_none()
        }

        pub fn exit_code(&self) -> Option<u32> {
            use std::os::windows::io::AsRawHandle;
            let mut code: u32 = 0;
            unsafe {
                if GetExitCodeProcess(self.process.as_raw_handle(), &mut code) != 0 && code != 259 {
                    Some(code)
                } else {
                    None
                }
            }
        }

        pub fn kill(&self) {
            use std::os::windows::io::AsRawHandle;
            unsafe {
                let _ = TerminateProcess(self.process.as_raw_handle(), 1);
            }
        }
    }

    fn quote_arg(arg: &str) -> String {
        if !arg.is_empty() && !arg.bytes().any(|b| matches!(b, b' ' | b'\t' | b'"')) {
            return arg.to_string();
        }
        let mut out = String::with_capacity(arg.len() + 2);
        out.push('"');
        let mut backslashes = 0usize;
        for ch in arg.chars() {
            if ch == '\\' {
                backslashes += 1;
            } else if ch == '"' {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            } else {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
        for _ in 0..(backslashes * 2) {
            out.push('\\');
        }
        out.push('"');
        out
    }

    fn build_env_block(profile_dir: Option<&Path>) -> Vec<u16> {
        let mut pairs: Vec<(String, String)> = env::vars().collect();
        if let Some(dir) = profile_dir {
            let dir_str = dir.to_string_lossy().into_owned();
            pairs.retain(|(k, _)| !k.eq_ignore_ascii_case("TEMP") && !k.eq_ignore_ascii_case("TMP"));
            pairs.push(("TEMP".into(), dir_str.clone()));
            pairs.push(("TMP".into(), dir_str));
        }
        pairs.sort_by_key(|a| a.0.to_ascii_uppercase());
        let mut block = Vec::new();
        for (k, v) in pairs {
            let entry = format!("{k}={v}");
            block.extend(OsStr::new(&entry).encode_wide());
            block.push(0);
        }
        block.push(0);
        block
    }

    /// Spawn Chromium/Edge with private inherited Win32 pipe handles.
    pub fn spawn_with_cdp_pipes(
        exe: &Path,
        args: &[String],
        temp_override: Option<&Path>,
    ) -> Result<(BrowserProcess, File, File, File), CoreError> {
        unsafe {
            let sa = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: null_mut(),
                bInheritHandle: 1,
            };

            // Pipe 1: parent writes -> child reads
            let mut c_read: HANDLE = null_mut();
            let mut p_write: HANDLE = null_mut();
            if CreatePipe(&mut c_read, &mut p_write, &sa, 0) == 0 {
                return Err(CoreError::new("browser_unavailable"));
            }
            let _ = SetHandleInformation(p_write, HANDLE_FLAG_INHERIT, 0);

            // Pipe 2: child writes -> parent reads
            let mut p_read: HANDLE = null_mut();
            let mut c_write: HANDLE = null_mut();
            if CreatePipe(&mut p_read, &mut c_write, &sa, 0) == 0 {
                CloseHandle(c_read);
                CloseHandle(p_write);
                return Err(CoreError::new("browser_unavailable"));
            }
            let _ = SetHandleInformation(p_read, HANDLE_FLAG_INHERIT, 0);

            // Pipe 3: child stderr -> parent reads bounded diagnostic tail if Chrome exits early
            let mut err_read: HANDLE = null_mut();
            let mut err_write: HANDLE = null_mut();
            if CreatePipe(&mut err_read, &mut err_write, &sa, 0) == 0 {
                CloseHandle(c_read);
                CloseHandle(p_write);
                CloseHandle(p_read);
                CloseHandle(c_write);
                return Err(CoreError::new("browser_unavailable"));
            }
            let _ = SetHandleInformation(err_read, HANDLE_FLAG_INHERIT, 0);

            // Open NUL for stdio 0/1 so Chrome never touches our own MCP stdio pipes!
            let nul_w: Vec<u16> = OsStr::new("NUL").encode_wide().chain([0]).collect();
            let nul_in = CreateFileW(
                nul_w.as_ptr(),
                FILE_GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                &sa,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            );
            let nul_out = CreateFileW(
                nul_w.as_ptr(),
                FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                &sa,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            );

            // Leave lpReserved2 empty. Chromium adopts the handles below itself,
            // and injecting a CRT descriptor table can crash a child at startup.
            let mut si: STARTUPINFOW = std::mem::zeroed();
            si.cb = size_of::<STARTUPINFOW>() as u32;
            si.dwFlags = STARTF_USESTDHANDLES;
            si.hStdInput = nul_in;
            si.hStdOutput = nul_out;
            si.hStdError = err_write;

            let mut cmdline = quote_arg(&exe.to_string_lossy());
            for a in args {
                cmdline.push(' ');
                cmdline.push_str(&quote_arg(a));
            }
            if args.iter().any(|arg| arg == "--remote-debugging-pipe") {
                cmdline.push(' ');
                cmdline.push_str(&quote_arg(&format!(
                    "--remote-debugging-io-pipes={},{}",
                    c_read as u32, c_write as u32
                )));
            }
            let mut cmdline_w: Vec<u16> = OsStr::new(&cmdline).encode_wide().chain([0]).collect();
            let mut env_block = build_env_block(temp_override);
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();

            let ok = CreateProcessW(
                null(),
                cmdline_w.as_mut_ptr(),
                null(),
                null(),
                1, // bInheritHandles = TRUE
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                env_block.as_mut_ptr().cast(),
                null(),
                &si,
                &mut pi,
            );

            // Always close child-side handles in parent immediately!
            CloseHandle(c_read);
            CloseHandle(c_write);
            CloseHandle(err_write);
            if nul_in != INVALID_HANDLE_VALUE {
                CloseHandle(nul_in);
            }
            if nul_out != INVALID_HANDLE_VALUE {
                CloseHandle(nul_out);
            }

            if ok == 0 {
                CloseHandle(p_write);
                CloseHandle(p_read);
                CloseHandle(err_read);
                return Err(CoreError::new("browser_unavailable"));
            }
            CloseHandle(pi.hThread);

            let proc = BrowserProcess {
                pid: pi.dwProcessId,
                process: OwnedHandle::from_raw_handle(pi.hProcess),
            };
            let writer = File::from_raw_handle(p_write);
            let reader = File::from_raw_handle(p_read);
            let stderr_reader = File::from_raw_handle(err_read);
            Ok((proc, writer, reader, stderr_reader))
        }
    }
}

type CdpResult = Result<Value, String>;
pub type DomReadyCallback = Arc<dyn Fn(&str) + Send + Sync>;

fn stopped(cancel: Option<&AtomicBool>, stops: &[&AtomicBool]) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
        || stops.iter().any(|flag| flag.load(Ordering::Relaxed))
}

// A new document can be exposed to UIA before it has reached the compositor.
// Track only top-level lifecycle events for the session we opened, never
// subframes, and do not treat a previous loader's paint as the new one.
#[derive(Default)]
struct PagePaint {
    session: String,
    frame: String,
    loader: String,
    started: Option<Instant>,
    painted: Option<Instant>,
}

impl PagePaint {
    fn update(&mut self, message: &Value) {
        if self.session.is_empty() || message["sessionId"] != self.session { return; }
        let p = &message["params"];
        let method = message["method"].as_str().unwrap_or("");
        if method == "Page.frameNavigated" && p["frame"].get("parentId").is_none() {
            let f = &p["frame"];
            self.frame = f["id"].as_str().unwrap_or("").to_owned();
            self.loader = f["loaderId"].as_str().unwrap_or("").to_owned();
            self.started = Some(Instant::now());
            self.painted = None;
        } else if !self.frame.is_empty() && p["frameId"] == self.frame {
            match method {
                "Page.frameStartedLoading" => {
                    self.started = Some(Instant::now());
                    self.painted = None;
                    self.loader.clear();
                }
                "Page.lifecycleEvent" if p["name"] == "firstContentfulPaint"
                    && !self.loader.is_empty() && p["loaderId"] == self.loader => {
                    self.painted = Some(Instant::now());
                }
                // Same-document navigation, BFCache and empty pages may have
                // no new firstContentfulPaint event.
                "Page.frameStoppedLoading" if self.painted.is_none() => {
                    self.painted = Some(Instant::now());
                }
                _ => {}
            }
        }
    }

    fn waiting(&self) -> bool {
        self.started.is_some_and(|at| at.elapsed() < Duration::from_millis(1800))
            && self.painted.is_none_or(|at| at.elapsed() < Duration::from_millis(65))
    }
}

pub struct ChromiumSession {
    pub pid: u32,
    exe_name: String,
    profile_dir: PathBuf,
    serial: AtomicU64,
    closed: Arc<AtomicBool>,
    closing: AtomicBool,
    pending: Arc<Mutex<HashMap<u64, Sender<CdpResult>>>>,
    paint: Arc<Mutex<PagePaint>>,
    stderr_tail: Arc<Mutex<String>>,
    stderr_done: Arc<AtomicBool>,
    writer: Mutex<Option<File>>,
    #[cfg(windows)]
    process: win_spawn::BrowserProcess,
}

impl ChromiumSession {
    #[cfg(not(windows))]
    pub fn start(_: bool, _: Option<DomReadyCallback>, _: Option<&crate::job::JobGroup>) -> Result<Arc<Self>, CoreError> {
        Err(CoreError::new("browser_unavailable"))
    }

    #[cfg(windows)]
    pub fn start(
        windowed: bool,
        on_document_ready: Option<DomReadyCallback>,
        job: Option<&crate::job::JobGroup>,
    ) -> Result<Arc<Self>, CoreError> {
        let exe = find_browser()?;
        let parent = env::temp_dir();
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let profile_dir = parent.join(format!("gsh-page-{}-{ts}-{seq}", std::process::id()));
        fs::create_dir_all(&profile_dir).map_err(|_| CoreError::new("browser_unavailable"))?;

        let mut args: Vec<String> = if windowed {
            vec!["--disable-features=CalculateNativeWinOcclusion,Translate".into()]
        } else {
            vec![
                "--headless=new".into(),
                "--disable-background-timer-throttling".into(),
                "--disable-renderer-backgrounding".into(),
            ]
        };
        // Keep Chromium's own sandbox in every host. An unsupported host
        // must surface the startup error instead of changing the isolation.
        args.extend([
            "--remote-debugging-pipe".into(),
            format!("--user-data-dir={}", profile_dir.to_string_lossy()),
            "--enable-logging=stderr".into(),
            "--log-level=2".into(),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            "--disable-background-networking".into(),
            "--disable-sync".into(),
            "--disable-extensions".into(),
            "--no-startup-window".into(),
        ]);

        #[cfg(windows)]
        let (process, writer, mut reader, mut stderr_reader) = match win_spawn::spawn_with_cdp_pipes(
            &exe,
            &args,
            if windowed { Some(&profile_dir) } else { None },
        ) {
            Ok(v) => v,
            Err(e) => {
                let _ = fs::remove_dir_all(&profile_dir);
                return Err(e);
            }
        };

        #[cfg(windows)]
        if let Some(j) = job {
            j.assign_handle(&process.process);
        }

        let pid = process.pid;
        let exe_name = exe
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "browser".into());
        let closed = Arc::new(AtomicBool::new(false));
        let pending: Arc<Mutex<HashMap<u64, Sender<CdpResult>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let stderr_done = Arc::new(AtomicBool::new(false));

        #[cfg(windows)]
        {
            let tail_bg = Arc::clone(&stderr_tail);
            let done_bg = Arc::clone(&stderr_done);
            thread::spawn(move || {
                let mut buf = [0u8; 1024];
                loop {
                    match stderr_reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let chunk = String::from_utf8_lossy(&buf[..n]);
                            let mut g = tail_bg.lock().unwrap();
                            g.push_str(&chunk);
                            if g.len() > 2400 {
                                let mut cut = g.len() - 2400;
                                while cut < g.len() && !g.is_char_boundary(cut) {
                                    cut += 1;
                                }
                                g.drain(..cut);
                            }
                        }
                    }
                }
                done_bg.store(true, Ordering::SeqCst);
            });
        }

        let closed_bg = Arc::clone(&closed);
        let pending_bg = Arc::clone(&pending);
        let paint = Arc::new(Mutex::new(PagePaint::default()));
        let paint_bg = Arc::clone(&paint);
        thread::spawn(move || {
            let mut acc: Vec<u8> = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        acc.extend_from_slice(&buf[..n]);
                        while let Some(pos) = acc.iter().position(|&b| b == 0) {
                            let piece: Vec<u8> = acc.drain(..=pos).collect();
                            let raw = &piece[..piece.len() - 1];
                            let Ok(msg) = serde_json::from_slice::<Value>(raw) else {
                                continue;
                            };
                            if let Some(id) = msg["id"].as_u64() {
                                let tx = pending_bg.lock().unwrap().remove(&id);
                                if let Some(tx) = tx {
                                    let res = if msg["error"].is_object() {
                                        Err(msg["error"]["message"]
                                            .as_str()
                                            .unwrap_or("cdp_error")
                                            .to_string())
                                    } else {
                                        Ok(msg["result"].clone())
                                    };
                                    let _ = tx.send(res);
                                }
                            } else if msg["method"].as_str() == Some("Page.domContentEventFired") {
                                if let (Some(ref cb), Some(sid)) =
                                    (&on_document_ready, msg["sessionId"].as_str())
                                {
                                    cb(sid);
                                }
                            } else if msg["method"].as_str().is_some_and(|m| m.starts_with("Page.")) {
                                paint_bg.lock().unwrap().update(&msg);
                            }
                        }
                    }
                }
            }
            closed_bg.store(true, Ordering::SeqCst);
            let drained: Vec<_> = pending_bg.lock().unwrap().drain().map(|(_, tx)| tx).collect();
            for tx in drained {
                let _ = tx.send(Err("browser_closed".into()));
            }
        });

        Ok(Arc::new(Self {
            pid,
            exe_name,
            profile_dir,
            serial: AtomicU64::new(0),
            closed,
            closing: AtomicBool::new(false),
            pending,
            paint,
            stderr_tail,
            stderr_done,
            writer: Mutex::new(Some(writer)),
            #[cfg(windows)]
            process,
        }))
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(crate) fn track_page(&self, session: &str, cancel: &AtomicBool) {
        self.paint.lock().unwrap().session = session.to_owned();
        let _ = self.call("Page.setLifecycleEventsEnabled", json!({"enabled":true}), Some(session), Some(cancel));
    }

    pub(crate) fn waiting_for_paint(&self) -> bool {
        self.paint.lock().unwrap().waiting()
    }

    fn browser_closed_err(&self, method: Option<&str>) -> CoreError {
        // Give the stderr reader & OS exit status a tiny window to flush after pipe EOF.
        let wait_until = Instant::now() + Duration::from_millis(80);
        while !self.stderr_done.load(Ordering::SeqCst) && Instant::now() < wait_until {
            thread::sleep(Duration::from_millis(8));
        }
        let code_str = match method {
            Some(m) => format!("{m} browser_closed"),
            None => "browser_closed".to_string(),
        };
        let mut parts: Vec<String> = Vec::new();
        parts.push(format!("{} (pid={})", self.exe_name, self.pid));
        #[cfg(windows)]
        if let Some(exit) = self.process.exit_code() {
            parts.push(format!("exit={exit} (0x{exit:08x})"));
        }
        let tail = self.stderr_tail.lock().unwrap().trim().to_string();
        if !tail.is_empty() {
            let compact: String = tail
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" | ");
            let clipped: String = if compact.chars().count() > 420 {
                compact
                    .chars()
                    .rev()
                    .take(420)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect()
            } else {
                compact
            };
            if !clipped.is_empty() {
                parts.push(format!("stderr: {clipped}"));
            }
        }
        CoreError::with_hint(code_str, parts.join("; "))
    }

    pub fn call(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value, CoreError> {
        self.call_with_stops(method, params, session_id, cancel, &[])
    }

    pub fn call_with_stops(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        cancel: Option<&AtomicBool>,
        stops: &[&AtomicBool],
    ) -> Result<Value, CoreError> {
        self.call_with_stops_timeout(
            method,
            params,
            session_id,
            cancel,
            stops,
            Duration::from_secs(15),
        )
    }

    pub fn call_with_stops_timeout(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        cancel: Option<&AtomicBool>,
        stops: &[&AtomicBool],
        timeout: Duration,
    ) -> Result<Value, CoreError> {
        if self.is_closed() {
            return Err(self.browser_closed_err(Some(method)));
        }
        let id = self.serial.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, tx);

        let mut payload = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            payload["sessionId"] = json!(sid);
        }
        let mut bytes = serde_json::to_vec(&payload).map_err(|_| CoreError::new("invalid_json"))?;
        bytes.push(0);

        let write_res = {
            let mut guard = self.writer.lock().unwrap();
            if stopped(cancel, stops) {
                drop(guard);
                self.pending.lock().unwrap().remove(&id);
                return Err(CoreError::new("aborted"));
            }
            match guard.as_mut() {
                Some(w) => w.write_all(&bytes).and_then(|_| w.flush()),
                None => Err(std::io::Error::other("browser_closed")),
            }
        };
        if write_res.is_err() {
            self.pending.lock().unwrap().remove(&id);
            self.closed.store(true, Ordering::SeqCst);
            return Err(self.browser_closed_err(Some(method)));
        }

        let deadline = Instant::now() + timeout;
        loop {
            if stopped(cancel, stops) {
                self.pending.lock().unwrap().remove(&id);
                return Err(CoreError::new("aborted"));
            }
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(Ok(val)) => return Ok(val),
                Ok(Err(msg)) => {
                    if msg == "browser_closed" {
                        return Err(self.browser_closed_err(Some(method)));
                    }
                    return Err(CoreError::new(format!("{method} {msg}")));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if Instant::now() >= deadline {
                        self.pending.lock().unwrap().remove(&id);
                        return Err(CoreError::new("timeout"));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.pending.lock().unwrap().remove(&id);
                    return Err(self.browser_closed_err(Some(method)));
                }
            }
        }
    }

    pub fn close(&self) -> Result<(), CoreError> {
        if self.closing.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        if !self.is_closed() {
            // Fire-and-forget Browser.close so a slow browser never stalls shutdown for 15s.
            let id = self.serial.fetch_add(1, Ordering::Relaxed) + 1;
            if let Ok(mut bytes) =
                serde_json::to_vec(&json!({ "id": id, "method": "Browser.close", "params": {} }))
            {
                bytes.push(0);
                if let Some(w) = self.writer.lock().unwrap().as_mut() {
                    let _ = w.write_all(&bytes).and_then(|_| w.flush());
                }
            }
        }
        self.closed.store(true, Ordering::SeqCst);
        {
            self.writer.lock().unwrap().take();
        }
        #[cfg(windows)]
        {
            if !self.process.wait_timeout(3000) && self.process.is_alive() {
                self.process.kill();
                let _ = self.process.wait_timeout(2000);
            }
        }
        for attempt in 0..5 {
            if !self.profile_dir.exists() {
                return Ok(());
            }
            if fs::remove_dir_all(&self.profile_dir).is_ok() {
                return Ok(());
            }
            if attempt < 4 {
                thread::sleep(Duration::from_millis(120 * (attempt + 1)));
            }
        }
        if self.profile_dir.exists() {
            Err(CoreError::new("temporary_profile_cleanup_failed"))
        } else {
            Ok(())
        }
    }
}

impl Drop for ChromiumSession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_frame_ignores_other_loaders_and_subframes() {
        let mut paint = PagePaint { session: "s".into(), ..Default::default() };
        paint.update(&json!({"sessionId":"s","method":"Page.frameNavigated",
            "params":{"frame":{"id":"main","loaderId":"new"}}}));
        paint.update(&json!({"sessionId":"s","method":"Page.frameNavigated",
            "params":{"frame":{"id":"child","parentId":"main","loaderId":"sub"}}}));
        for (session, frame, loader) in [("s","main","old"), ("s","child","sub"), ("other","main","new")] {
            paint.update(&json!({"sessionId":session,"method":"Page.lifecycleEvent",
                "params":{"frameId":frame,"loaderId":loader,"name":"firstContentfulPaint"}}));
            assert!(paint.painted.is_none());
        }
        paint.update(&json!({"sessionId":"s","method":"Page.lifecycleEvent",
            "params":{"frameId":"main","loaderId":"new","name":"firstContentfulPaint"}}));
        assert!(paint.painted.is_some());
        paint.update(&json!({"sessionId":"s","method":"Page.frameStartedLoading","params":{"frameId":"main"}}));
        assert!(paint.painted.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn cdp_spawn_captures_stderr_and_exit_code_instead_of_nul() {
        let cmd = PathBuf::from(env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into()));
        let args = vec![
            "/C".to_string(),
            "echo gsh_chromium_diag_test 1>&2 & exit /B 21".to_string(),
        ];
        let (proc, _writer, _reader, mut stderr_reader) =
            win_spawn::spawn_with_cdp_pipes(&cmd, &args, None).expect("spawn");
        assert!(proc.wait_timeout(5000), "child should exit promptly");
        assert_eq!(proc.exit_code(), Some(21));
        let mut stderr = String::new();
        stderr_reader.read_to_string(&mut stderr).expect("read stderr");
        assert!(
            stderr.contains("gsh_chromium_diag_test"),
            "expected stderr pipe output, got: {stderr:?}"
        );
    }

    #[test]
    #[ignore]
    fn live_cdp_pipe_smoke() {
        let job = crate::job::JobGroup::new().expect("job");
        let browser = ChromiumSession::start(true, None, Some(&job)).expect("start chromium");
        assert!(browser.pid > 0);
        let ver = browser
            .call("Browser.getVersion", json!({}), None, None)
            .expect("Browser.getVersion");
        assert!(ver["product"].as_str().is_some(), "version={ver}");
        let profile = browser.profile_dir.clone();
        browser.close().expect("clean close");
        assert!(!profile.exists(), "temp profile leaked: {}", profile.display());
    }
}
