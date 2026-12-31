//! Full end-to-end live verification of pure-Rust `gsh-local-engine` + in-process `gsh-core`
//! against real `gsh-live.exe` (Vulkan GPU), real `gsh-windows.exe`, real background Chromium,
//! and real Windows desktop apps (MS Paint) — zero Node.js, zero Codex.
//!
//! Marked `#[ignore]` so headless `cargo test` never spawns desktop/browser windows.
//! Run explicitly with:
//!   cargo test --offline --manifest-path GSH/Local/engine-rs/Cargo.toml --test live_e2e -- --ignored --nocapture
use base64::{engine::general_purpose::STANDARD, Engine};
use gsh_local_engine::assistant::{Assistant, EnginePaths};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const CONSOLE_HTML: &str = r#"<!doctype html><meta charset="utf-8"><title>GSH Live E2E Console</title>
<style>
  body{font-family:sans-serif;margin:20px;background:#f8fafc;color:#0f172a}
  .tabs{display:flex;gap:8px;margin-bottom:16px}
  .tabs button{padding:8px 16px;font-size:15px;border:1px solid #cbd5e1;background:#fff;cursor:pointer}
  .tabs button.active{background:#2563eb;color:#fff;border-color:#2563eb}
  .panel{display:none;background:#fff;padding:18px;border:1px solid #cbd5e1;border-radius:8px}
  .panel.active{display:block}
  .spacer{height:760px;background:repeating-linear-gradient(180deg,#f1f5f9 0,#f1f5f9 40px,#e2e8f0 40px,#e2e8f0 80px);margin:14px 0;padding:12px}
  .code{font-size:24px;font-weight:700;color:#15803d;padding:12px;border:2px solid #16a34a;display:inline-block}
</style>
<h2>任务控制台 · 概览码 SIMPLE-4021</h2>
<div class="tabs">
  <button id="t0" class="active" onclick="show(0)">总览</button>
  <button id="t1" onclick="show(1)">配置</button>
  <button id="t2" class="active-none" onclick="show(2)">审核</button>
  <button id="t3" onclick="show(3)">结果</button>
</div>
<div id="p0" class="panel active"><p>欢迎进入控制台。当前概览码：<b>SIMPLE-4021</b>。</p></div>
<div id="p1" class="panel">
  <label for="keyInput">访问密钥</label>
  <input id="keyInput" aria-label="访问密钥" type="text" style="padding:6px;width:220px" />
  <button id="saveBtn" onclick="saveKey()">保存配置</button>
  <p id="cfgStatus">尚未保存</p>
</div>
<div id="p2" class="panel">
  <label><input id="chk" type="checkbox" aria-label="我已核对" /> 我已核对</label><br><br>
  <button id="approveBtn" onclick="approve()">提交审核</button>
  <p id="revStatus">待审核</p>
</div>
<div id="p3" class="panel">
  <p id="resHead">请先完成配置与审核。</p>
  <div class="spacer">向下滚动查看最终令牌…</div>
  <div id="finalBox" class="code">LOCKED</div>
</div>
<script>
  let saved = '', approved = false;
  function show(n){
    document.querySelectorAll('.tabs button').forEach((b,i)=>b.classList.toggle('active',i===n));
    document.querySelectorAll('.panel').forEach((p,i)=>p.classList.toggle('active',i===n));
  }
  function saveKey(){
    saved = document.getElementById('keyInput').value.trim();
    document.getElementById('cfgStatus').textContent = saved ? '已保存: ' + saved : '密钥为空';
    updateFinal();
    fetch('/ev?save=' + encodeURIComponent(saved)).catch(()=>{});
  }
  function approve(){
    const ok = document.getElementById('chk').checked;
    approved = ok && saved === 'KEY-7781';
    document.getElementById('revStatus').textContent = approved ? '审核通过' : '请先保存 KEY-7781 并勾选核对';
    updateFinal();
    fetch('/ev?approve=' + ok + '&saved=' + encodeURIComponent(saved)).catch(()=>{});
  }
  function updateFinal(){
    if (approved) {
      document.getElementById('resHead').textContent = '审核已通过，请向下滚动读取最终令牌。';
      document.getElementById('finalBox').textContent = 'FINAL-9315';
    }
  }
</script>"#;

struct TestServer {
    url: String,
    stop: Arc<AtomicBool>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        thread::spawn(move || {
            let body = CONSOLE_HTML.as_bytes();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 2048];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req_line = String::from_utf8_lossy(&buf[..n]);
                        let first = req_line.lines().next().unwrap_or("");
                        if first.contains("/ev?") {
                            println!("[BROWSER_EV] {first}");
                            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
                            let _ = stream.flush();
                            continue;
                        }
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(body);
                        let _ = stream.flush();
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(15));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}/"),
            stop,
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct StateWatcher {
    pair: Arc<(Mutex<StateLog>, Condvar)>,
}

#[derive(Default)]
struct StateLog {
    latest: Value,
    errors: Vec<String>,
    saw_stages: Vec<String>,
    saw_voice_asr: bool,
    saw_speculated: bool,
    peak_context: u64,
}

impl StateWatcher {
    fn new() -> (Self, Arc<dyn Fn(Value) + Send + Sync>) {
        let pair = Arc::new((Mutex::new(StateLog::default()), Condvar::new()));
        let p = Arc::clone(&pair);
        let cb = Arc::new(move |msg: Value| {
            let mut g = p.0.lock().unwrap();
            if let Some(err) = msg["error"].as_str() {
                g.errors.push(err.to_string());
            } else {
                if msg["voiceStatus"].is_string() {
                    g.saw_voice_asr = true;
                }
                if msg["liveStream"]["speculated"] == true {
                    g.saw_speculated = true;
                }
                if let Some(st) = msg["turn"]["generating"]["stage"].as_str() {
                    if g.saw_stages.last().map(String::as_str) != Some(st) {
                        g.saw_stages.push(st.to_string());
                    }
                }
                if let Some(ctx) = msg["turn"]["context"].as_u64() {
                    g.peak_context = g.peak_context.max(ctx);
                }
                g.latest = msg;
            }
            p.1.notify_all();
        });
        (Self { pair }, cb)
    }

    fn reset_turn_telemetry(&self) {
        let mut g = self.pair.0.lock().unwrap();
        g.saw_stages.clear();
        g.peak_context = 0;
        g.saw_voice_asr = false;
    }

    fn wait_for<F>(&self, timeout: Duration, mut pred: F) -> Value
    where
        F: FnMut(&Value) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let mut g = self.pair.0.lock().unwrap();
        loop {
            if pred(&g.latest) {
                return g.latest.clone();
            }
            let now = Instant::now();
            if now >= deadline {
                panic!(
                    "timeout waiting for state; latest={} errors={:?}",
                    g.latest, g.errors
                );
            }
            let (ng, _) = self.pair.1.wait_timeout(g, deadline - now).unwrap();
            g = ng;
        }
    }

    fn telemetry(&self) -> (Vec<String>, u64, bool, bool, Vec<String>) {
        let g = self.pair.0.lock().unwrap();
        (
            g.saw_stages.clone(),
            g.peak_context,
            g.saw_voice_asr,
            g.saw_speculated,
            g.errors.clone(),
        )
    }
}

fn turn_text(turn: &Value) -> String {
    turn["flow"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn turn_steps(turn: &Value) -> Vec<Value> {
    turn["flow"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["label"].is_string())
        .cloned()
        .collect()
}

fn turn_steers(turn: &Value) -> Vec<String> {
    turn["flow"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["steer"].as_str().map(str::to_string))
        .collect()
}

/// Synthesize a real spoken 16 kHz mono 16-bit PCM WAV using Windows built-in SAPI TTS.
fn synthesize_spoken_wav(phrase: &str) -> Option<Vec<u8>> {
    let script = r#"
Add-Type -AssemblyName System.Speech
$fmt = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000, [System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen, [System.Speech.AudioFormat.AudioChannel]::Mono)
$s2 = New-Object System.Speech.Synthesis.SpeechSynthesizer
$tmp = [IO.Path]::Combine([IO.Path]::GetTempPath(), "gsh-tts-" + [Guid]::NewGuid().ToString() + ".wav")
try {
  $s2.SetOutputToWaveFile($tmp, $fmt)
  $s2.Speak($env:GSH_TTS_TEXT)
  $s2.SetOutputToNull()
  $s2.Dispose()
  $bytes = [IO.File]::ReadAllBytes($tmp)
  [Console]::Out.Write([Convert]::ToBase64String($bytes))
} finally {
  if (Test-Path $tmp) { Remove-Item $tmp -Force -ErrorAction SilentlyContinue }
}
"#;
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("GSH_TTS_TEXT", phrase)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let b64 = String::from_utf8_lossy(&out.stdout).trim().to_string();
    STANDARD.decode(b64).ok()
}

fn make_app() -> (Arc<Assistant>, StateWatcher) {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let app_home = repo_root.join("build/GSH-Local");
    let paths = EnginePaths::from_runtime_root(&app_home);
    let (watcher, cb) = StateWatcher::new();
    let app = Assistant::new(paths, cb);
    app.configure(&json!({"model":"gemma4-e4b","fast":false}));
    (app, watcher)
}

#[test]
#[ignore]
fn live_e2e_1_fast_chat_browser_annotate_steer_stop() {
    let srv = TestServer::start();
    let (app, watcher) = make_app();

    // 1. Warm-up & capabilities
    app.start();
    let warmed = watcher.wait_for(Duration::from_secs(60), |s| {
        s["phase"] == "idle" && s["warmMs"].is_number()
    });
    println!(
        "[1_WARM] model={} warmMs={} hive={} caps={}",
        warmed["model"], warmed["warmMs"], warmed["hive"], warmed["capabilities"]
    );
    assert_eq!(warmed["model"], "gemma4-e4b");
    assert_eq!(warmed["hive"], gsh_local_engine::live::hive_default());
    assert_eq!(warmed["capabilities"]["audio"], true);
    assert!(warmed["capabilities"]["slots"].as_u64().unwrap() >= 4);

    // 2. Simple chat (0 steps, fast path, escalated = false)
    watcher.reset_turn_telemetry();
    let sid = app.session_id();
    app.send(&json!({
        "id": sid,
        "text": "请只用阿拉伯数字回答：7+5等于几？",
        "model": "gemma4-e4b",
        "control": true,
        "fast": true,
        "hive": true
    }))
    .expect("send chat");
    let s2 = watcher.wait_for(Duration::from_secs(45), |s| {
        s["count"] == 1 && s["phase"] == "idle" && s["turn"]["elapsed"].is_number()
    });
    let t2 = &s2["turn"];
    let ans2 = turn_text(t2);
    println!(
        "[2_CHAT] elapsed={}ms firstToken={}ms escalated={} steps={} ans={:?}",
        t2["elapsed"],
        t2["firstTokenMs"],
        t2["escalated"],
        turn_steps(t2).len(),
        ans2
    );
    assert!(ans2.contains("12"), "expected 12 in chat answer: {ans2}");
    assert_ne!(t2["escalated"], true);
    assert_eq!(turn_steps(t2).len(), 0);

    // 3. Simple real browser task + click-through annotation + in-memory PNG screenshot retrieval
    watcher.reset_turn_telemetry();
    app.send(&json!({
        "id": sid,
        "text": format!("用临时浏览器打开 {} ，告诉我页面里的概览码是什么，并在页面上的“配置”按钮上画一个蓝色高亮框标注（annotate）。", srv.url),
        "model": "gemma4-e4b",
        "control": true,
        "fast": true,
        "hive": true
    }))
    .expect("send simple browser");
    let s3 = watcher.wait_for(Duration::from_secs(90), |s| {
        s["count"] == 2 && s["phase"] == "idle" && s["turn"]["elapsed"].is_number()
    });
    let t3 = &s3["turn"];
    let ans3 = turn_text(t3);
    let steps3 = turn_steps(t3);
    let shot_id = steps3.iter().filter_map(|st| st["image"].as_u64()).next();
    println!(
        "[3_SIMPLE_BROWSER] elapsed={}ms steps={} escalated={} annotated={} shot={:?} ans={:?}",
        t3["elapsed"],
        steps3.len(),
        t3["escalated"],
        s3["annotated"],
        shot_id,
        ans3
    );
    assert!(ans3.contains("SIMPLE-4021"), "expected SIMPLE-4021: {ans3}");
    let budget = t3["soloEstimate"].as_u64().unwrap_or(0);
    assert!(t3["mainGshCalls"].as_u64().unwrap() <= budget);
    assert!(budget > 0 || t3["escalated"] == true);
    let shot_num = shot_id.expect("expected screenshot") as usize;
    let raw_png = app.screenshot(&sid, shot_num).expect("raw PNG in cache");
    assert!(raw_png.len() > 100 && &raw_png[0..8] == b"\x89PNG\r\n\x1a\n");
    if s3["annotated"] == true {
        app.clear_annotations();
        let cleared = watcher.wait_for(Duration::from_secs(10), |s| s["annotated"] == false);
        assert_eq!(cleared["annotated"], false);
        println!("[3_ANNOTATE_CLEAR] cleared click-through overlay cleanly");
    }

    // 4. Real mid-turn Live Steering on connected window
    watcher.reset_turn_telemetry();
    app.send(&json!({
        "id": sid,
        "text": "请切回“总览”页签，详细列出你看到的每一个按钮和文字。",
        "model": "gemma4-e4b",
        "control": true,
        "fast": true,
        "hive": true
    }))
    .expect("send steer target");
    watcher.wait_for(Duration::from_secs(30), |s| {
        s["id"] == sid && s["count"] == 3 && matches!(s["phase"].as_str(), Some("thinking" | "working"))
    });
    thread::sleep(Duration::from_millis(250));
    let steer_res = app.steer(&json!({
        "id": sid,
        "text": "不用列按钮了，直接回复：已收到实时插话"
    }));
    let s4 = watcher.wait_for(Duration::from_secs(60), |s| {
        s["id"] == sid && s["count"] == 3 && s["phase"] == "idle" && s["turn"]["elapsed"].is_number()
    });
    let t4 = &s4["turn"];
    let steers4 = turn_steers(t4);
    println!(
        "[4_STEER] steer_res={:?} steers={:?} elapsed={}ms ans={:?}",
        steer_res,
        steers4,
        t4["elapsed"],
        turn_text(t4)
    );
    assert!(steer_res.is_ok());
    assert!(!steers4.is_empty());

    // 5. Clean mid-turn Stop / Interrupt safety
    watcher.reset_turn_telemetry();
    app.send(&json!({
        "id": sid,
        "text": "请写一篇 500 字关于操作系统的详细技术文章，分 5 个章节展开。",
        "model": "gemma4-e4b",
        "control": true,
        "fast": true,
        "hive": true
    }))
    .expect("send stop target");
    watcher.wait_for(Duration::from_secs(20), |s| {
        s["id"] == sid && s["count"] == 4 && s["phase"] == "thinking"
    });
    thread::sleep(Duration::from_millis(450));
    app.stop();
    let s5 = watcher.wait_for(Duration::from_secs(20), |s| {
        s["id"] == sid && s["count"] == 4 && s["phase"] == "idle" && s["turn"]["elapsed"].is_number()
    });
    let t5 = &s5["turn"];
    println!(
        "[5_STOP] stopped={} elapsed={}ms error={:?} partialLen={}",
        t5["stopped"],
        t5["elapsed"],
        t5["error"],
        turn_text(t5).len()
    );
    assert_eq!(t5["stopped"], true);

    app.close();
}

#[test]
#[ignore]
fn live_e2e_2_native_multimodal_voice() {
    let Some(wav) = synthesize_spoken_wav("请只用阿拉伯数字回答：三加五等于几？") else {
        println!("[VOICE] SKIPPED (no Windows SAPI TTS)");
        return;
    };
    let (app, watcher) = make_app();
    app.start();
    watcher.wait_for(Duration::from_secs(60), |s| {
        s["phase"] == "idle" && s["warmMs"].is_number()
    });
    let sid = app.session_id();
    watcher.reset_turn_telemetry();
    app.handle_voice(json!({
        "id": sid,
        "wavBase64": STANDARD.encode(&wav),
        "sampleRate": 16000,
        "text": "",
        "model": "gemma4-e4b",
        "control": true,
        "fast": true,
        "hive": true
    }));
    let done = watcher.wait_for(Duration::from_secs(60), |s| {
        s["id"] == sid && s["count"] == 1 && s["phase"] == "idle" && s["turn"]["elapsed"].is_number()
    });
    let t = &done["turn"];
    let (_, _, saw_asr, _, errs) = watcher.telemetry();
    let ans = turn_text(t);
    println!(
        "[VOICE] wavBytes={} sawAsrFallback={} prompt={:?} elapsed={}ms err={:?} ans={:?} errs={:?}",
        wav.len(),
        saw_asr,
        t["prompt"],
        t["elapsed"],
        t["error"],
        ans,
        errs
    );
    app.close();
    assert!(!saw_asr, "Gemma-4 must use native multimodal audio, not ASR fallback");
    assert_eq!(t["prompt"], "🎤 语音指令");
    assert!(t["error"].is_null(), "voice turn error: {:?}", t["error"]);
    assert!(
        ans.contains('8') || ans.contains('八'),
        "expected Gemma-4 to hear and answer 3+5=8, got: {ans}"
    );
}

#[test]
#[ignore]
fn live_e2e_3_multistep_hive_9step() {
    let srv = TestServer::start();
    let (app, watcher) = make_app();
    app.start();
    watcher.wait_for(Duration::from_secs(60), |s| {
        s["phase"] == "idle" && s["warmMs"].is_number()
    });

    // Also test post-reset lazy prime path explicitly!
    let sid0 = app.session_id();
    app.reset().expect("reset");
    let after_reset = watcher.wait_for(Duration::from_secs(20), |s| {
        s["id"].as_str() != Some(sid0.as_str()) && s["phase"] == "idle"
    });
    let sid = after_reset["id"].as_str().unwrap().to_string();

    watcher.reset_turn_telemetry();
    app.send(&json!({
        "id": sid,
        "text": format!(
            "用临时浏览器打开 {} ，按顺序完成：1) 点“配置”页签，在“访问密钥”里输入 KEY-7781 并点“保存配置”；2) 点“审核”页签，勾选“我已核对”并点“提交审核”；3) 点“结果”页签，向下滚动页面，告诉我绿色框里的最终令牌。",
            srv.url
        ),
        "model": "gemma4-e4b",
        "control": true,
        "fast": std::env::var("GSH_TEST_FAST").as_deref() != Ok("0"),
        "hive": true
    }))
    .expect("send 9-step workflow");
    let s = watcher.wait_for(Duration::from_secs(180), |s| {
        s["id"] == sid && s["count"] == 1 && s["phase"] == "idle" && s["turn"]["elapsed"].is_number()
    });
    let t = &s["turn"];
    let ans = turn_text(t);
    let steps = turn_steps(t);
    let (stages, peak, _, _, _) = watcher.telemetry();
    let step_trace: Vec<String> = steps
        .iter()
        .map(|st| {
            if st["ok"] == false { println!("[FAILED_CALL] {}", st["observation"]); }
            format!(
                "{} {}({}{})",
                st["caller"].as_str().unwrap_or("rejected"),
                st["label"].as_str().unwrap_or("?"),
                if st["ok"] == true { "ok" } else { "ERR:" },
                st["error"].as_str().unwrap_or("")
            )
        })
        .collect();
    println!(
        "[HIVE_9STEP] elapsed={}ms steps={} escalated={} prunedImages={} prunedTokens={} peakCtx={} stepTrace={:?} stages={:?} err={:?} ans={:?}",
        t["elapsed"],
        steps.len(),
        t["escalated"],
        t["prunedImages"],
        t["prunedTokens"],
        peak,
        step_trace,
        stages,
        t["error"],
        ans
    );
    println!("[HIVE] delegations={} workers={} caps={}", t["delegations"],t["workerGshCalls"],s["capabilities"]);
    app.close();
    assert!(
        ans.contains("FINAL-9315"),
        "expected FINAL-9315 in 9-step hive answer: {ans} (error={:?})",
        t["error"]
    );
    assert_eq!(t["escalated"], true, "expected Queen escalation");
    assert!(
        t["prunedImages"].as_u64().unwrap_or(0) > 0,
        "expected visual tape pruning"
    );
}

struct PaintGuard(std::process::Child);
impl Drop for PaintGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore]
fn live_e2e_4_mspaint_generalization() {
    use gsh_core::{
        client::{ClientConfig, GshClient},
        mcp::{execute_tool_call, tools as gsh_tools},
    };
    use std::fs;

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let out_dir = repo_root.join("build/paint_audit");
    let _ = fs::create_dir_all(&out_dir);

    // Launch real Windows 11 MS Paint in background.
    let child = Command::new("mspaint.exe")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mspaint.exe");
    let paint_pid = child.id();
    let _paint = PaintGuard(child);

    // Wait for Paint's main window to appear in gsh-windows catalog (note: modern UWP/WinUI
    // mspaint may hand off to an existing/new PID, so search by app == "mspaint" too!).
    let helper_home = repo_root.join("build/GSH-Local/runtime");
    let client = GshClient::new(ClientConfig {
        helper_home: Some(helper_home),
        ..ClientConfig::default()
    });
    let tool_list = gsh_tools(false, true, true);
    let cancel = AtomicBool::new(false);

    let deadline = Instant::now() + Duration::from_secs(12);
    let (paint_win, actual_pid) = loop {
        let (out, _) = execute_tool_call(
            &client,
            &tool_list,
            "vision",
            json!({ "action": "windows", "app": "mspaint" }),
            &cancel,
        );
        if let Some(arr) = out.data["windows"].as_array() {
            if let Some(w) = arr
                .iter()
                .find(|x| x["pid"].as_u64() == Some(paint_pid as u64))
                .or_else(|| arr.first())
            {
                let wid = w["window"].as_u64().unwrap_or(0);
                let pid = w["pid"].as_u64().unwrap_or(0);
                if wid > 0 && pid > 0 {
                    break (wid, pid);
                }
            }
        }
        assert!(Instant::now() < deadline, "mspaint window did not appear in catalog");
        thread::sleep(Duration::from_millis(250));
    };
    // Let Paint finish initial WinUI canvas layout.
    thread::sleep(Duration::from_millis(1200));

    let (conn, is_err) = execute_tool_call(
        &client,
        &tool_list,
        "vision",
        json!({ "action": "connect", "window": paint_win, "pid": actual_pid }),
        &cancel,
    );
    assert!(!is_err, "connect mspaint failed: {}", conn.data);
    let img_size = conn.data["imageSize"].clone();
    let iw = img_size[0].as_i64().unwrap_or(1024);
    let ih = img_size[1].as_i64().unwrap_or(700);
    println!(
        "[PAINT_PROBE] connected win={paint_win} pid={actual_pid} imageSize={img_size} backgroundOnly={} control={}",
        conn.data["backgroundOnly"], conn.data["control"]
    );
    if let Some(ref png) = conn.png {
        let _ = fs::write(out_dir.join("1_before.png"), png);
    }

    // Check UIA controls exposed by Win11 MS Paint.
    let (els, _) = execute_tool_call(
        &client,
        &tool_list,
        "vision",
        json!({ "action": "elements", "filter": { "limit": 40 } }),
        &cancel,
    );
    let el_names: Vec<String> = els.data["items"]
        .as_array()
        .into_iter()
        .flatten()
        .take(20)
        .map(|i| format!("{}:{}", i["role"].as_str().unwrap_or("?"), i["name"].as_str().unwrap_or("")))
        .collect();
    println!(
        "[PAINT_PROBE] UIA matched={} complete={} sample={:?}",
        els.data["matched"], els.data["complete"], el_names
    );

    // Check status foreground flag before probes.
    let (st, _) = execute_tool_call(&client, &tool_list, "vision", json!({ "action": "status" }), &cancel);
    println!("[PAINT_PROBE] status foreground={}", st.data["foreground"]);

    // Deterministic mechanism probe 1: UIA toolbar button press ("铅笔").
    let (pencil, pencil_err) = execute_tool_call(
        &client,
        &tool_list,
        "control",
        json!({ "op": "press", "role": "AXButton", "name": "铅笔" }),
        &cancel,
    );
    println!("[PAINT_PROBE] UIA press 铅笔 err={pencil_err} data={}", pencil.data);
    if let Some(ref png) = pencil.png {
        let _ = fs::write(out_dir.join("1b_after_pencil_uia.png"), png);
    }

    // Deterministic mechanism probe 2: drag across center of Paint canvas.
    let cx = iw / 2;
    let cy = (ih * 58) / 100;
    let (drag, drag_err) = execute_tool_call(
        &client,
        &tool_list,
        "screen",
        json!({ "op":"drag", "x": cx - 80, "y": cy - 30, "toX": cx + 80, "toY": cy + 30, "durationMs": 280, "waitMs": 300 }),
        &cancel,
    );
    let bytes_changed = match (&conn.png, &drag.png) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    };
    println!(
        "[PAINT_PROBE] drag err={drag_err} data={} pngChanged={bytes_changed}",
        drag.data
    );
    if let Some(ref png) = drag.png {
        let _ = fs::write(out_dir.join("2_probe_drag.png"), png);
    }

    // Disconnect probe client cleanly before handing off to autonomous Gemma-4-E4B Assistant.
    let _ = execute_tool_call(&client, &tool_list, "vision", json!({ "action": "disconnect" }), &cancel);
    let _ = client.close();

    // Stage 2: Autonomous 2B Assistant drawing on MS Paint!
    let (app, watcher) = make_app();
    app.start();
    watcher.wait_for(Duration::from_secs(60), |s| {
        s["phase"] == "idle" && s["warmMs"].is_number()
    });
    let sid = app.session_id();
    watcher.reset_turn_telemetry();
    app.send(&json!({
        "id": sid,
        "text": format!(
            "我已经打开了 Windows 画图（mspaint，window={}，pid={}）。请你连接这个画图窗口，观察白色画布区域，用 screen 拖动（x,y,toX,toY）在画布上画一个三角形（3 条首尾相连的线段），最后告诉我你画了什么以及画布上是否真的出现了线条。",
            paint_win, actual_pid
        ),
        "model": "gemma4-e4b",
        "control": true,
        "fast": true,
        "hive": true
    }))
    .expect("send paint task");

    let s = watcher.wait_for(Duration::from_secs(120), |s| {
        s["id"] == sid && s["count"] == 1 && s["phase"] == "idle" && s["turn"]["elapsed"].is_number()
    });
    let t = &s["turn"];
    let ans = turn_text(t);
    let steps = turn_steps(t);
    let step_trace: Vec<String> = steps
        .iter()
        .map(|st| {
            format!(
                "{}({}{})",
                st["label"].as_str().unwrap_or("?"),
                if st["ok"] == true { "ok" } else { "ERR:" },
                st["error"].as_str().unwrap_or("")
            )
        })
        .collect();
    if let Some(last_shot) = steps.iter().rev().find_map(|st| st["image"].as_u64()) {
        if let Some(png) = app.screenshot(&sid, last_shot as usize) {
            let _ = fs::write(out_dir.join("3_ai_final.png"), png);
        }
    }
    println!(
        "[PAINT_AI] elapsed={}ms steps={} escalated={} prunedImages={} stepTrace={:?} err={:?} ans={:?}",
        t["elapsed"],
        steps.len(),
        t["escalated"],
        t["prunedImages"],
        step_trace,
        t["error"],
        ans
    );
    app.close();

    // Also make sure any Win11 Store/WinUI mspaint child process matching actual_pid is terminated cleanly.
    if actual_pid != paint_pid as u64 {
        let _ = Command::new("taskkill.exe")
            .args(["/PID", &actual_pid.to_string(), "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[test]
#[ignore]
fn live_e2e_5_voice_skydive_cards_and_action_fx() {
    let Some(wav) = synthesize_spoken_wav("请告诉我当前页面的概览码是什么？") else {
        println!("[VOICE_SKYDIVE] SKIPPED (no Windows SAPI TTS)");
        return;
    };
    let srv = TestServer::start();
    let (app, watcher) = make_app();
    app.start();
    let warmed = watcher.wait_for(Duration::from_secs(60), |s| {
        s["phase"] == "idle" && s["warmMs"].is_number()
    });
    assert_eq!(warmed["animations"], true, "action animations should default to enabled");

    let sid = app.session_id();
    // 1. Open local console in real background Chromium & perform tab clicks so live 60fps
    //    action-fx (Banner + Click) exercise the overlay on a real browser window while keeping
    //    the overview code SIMPLE-4021 visible on screen for the follow-up voice query.
    watcher.reset_turn_telemetry();
    app.send(&json!({
        "id": sid,
        "text": format!(
            "用临时浏览器打开 {} ，先点击“配置”页签，再点回“总览”页签，然后简短回复“已就绪”。",
            srv.url
        ),
        "model": "gemma4-e4b",
        "control": true,
        "fast": true,
        "hive": true
    }))
    .expect("send setup browser turn");
    let s1 = watcher.wait_for(Duration::from_secs(120), |s| {
        s["id"] == sid && s["count"] == 1 && s["phase"] == "idle" && s["turn"]["elapsed"].is_number()
    });
    let t1 = &s1["turn"];
    let steps1 = turn_steps(t1);
    let trace1: Vec<String> = steps1
        .iter()
        .map(|st| {
            format!(
                "{}({}{})",
                st["label"].as_str().unwrap_or("?"),
                if st["ok"] == true { "ok" } else { "ERR:" },
                st["error"].as_str().unwrap_or("")
            )
        })
        .collect();
    println!(
        "[VOICE_SKYDIVE_1_FX] elapsed={}ms steps={} escalated={} trace={:?} err={:?} ans={:?}",
        t1["elapsed"],
        steps1.len(),
        t1["escalated"],
        trace1,
        t1["error"],
        turn_text(t1)
    );
    assert!(t1["error"].is_null(), "setup turn error: {:?}", t1["error"]);
    assert!(!steps1.is_empty(), "expected real browser steps triggering live action-fx");

    // 2. Simulate mic recording banner on the connected target window + real 16kHz Chinese voice query.
    app.notify_listening(true);
    thread::sleep(Duration::from_millis(120));
    watcher.reset_turn_telemetry();
    app.handle_voice(json!({
        "id": sid,
        "wavBase64": STANDARD.encode(&wav),
        "sampleRate": 16000,
        "text": "",
        "model": "gemma4-e4b",
        "control": true,
        "fast": true,
        "hive": true
    }));
    let s2 = watcher.wait_for(Duration::from_secs(90), |s| {
        s["id"] == sid && s["count"] == 2 && s["phase"] == "idle" && s["turn"]["elapsed"].is_number()
    });
    let t2 = &s2["turn"];
    let ans2 = turn_text(t2);
    let (_, _, saw_asr, _, errs) = watcher.telemetry();
    let steps2 = turn_steps(t2);
    if let Some(last_shot) = steps1.iter().rev().filter_map(|st| st["image"].as_u64()).next() {
        if let Some(png) = app.screenshot(&sid, last_shot as usize) {
            let dir = std::path::Path::new(r"C:\Users\han\.gemini\antigravity\brain\f8a36304-8f84-4740-8460-548d57d60173\scratch\skydive_shots");
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(dir.join("turn1_last.png"), png);
        }
    }
    let trace2: Vec<String> = steps2
        .iter()
        .map(|st| {
            format!(
                "{}({}{})",
                st["label"].as_str().unwrap_or("?"),
                if st["ok"] == true { "ok" } else { "ERR:" },
                st["error"].as_str().unwrap_or("")
            )
        })
        .collect();
    println!(
        "[VOICE_SKYDIVE_2_CARD] wavBytes={} sawAsrFallback={} annotated={} steps2={:?} specHit={} ctx={} elapsed={}ms err={:?} ans={:?} errs={:?}",
        wav.len(),
        saw_asr,
        s2["annotated"],
        trace2,
        t2["speculativeHit"],
        t2["context"],
        t2["elapsed"],
        t2["error"],
        ans2,
        errs
    );
    assert!(!saw_asr, "expected native Gemma-4 audio without ASR fallback");
    assert!(t2["error"].is_null(), "voice turn error: {:?}", t2["error"]);
    assert!(
        ans2.contains("SIMPLE-4021"),
        "expected model to read SIMPLE-4021 from connected browser via voice: {ans2}"
    );
    assert_eq!(
        s2["annotated"], true,
        "expected Skydive on-screen reply/question card on connected window after voice turn"
    );

    // 3. Clear on-screen card + verify live animations toggle.
    app.clear_annotations();
    let cleared = watcher.wait_for(Duration::from_secs(10), |s| s["annotated"] == false);
    assert_eq!(cleared["annotated"], false);

    app.configure(&json!({ "animations": false }));
    let anim_off = watcher.wait_for(Duration::from_secs(10), |s| s["animations"] == false);
    assert_eq!(anim_off["animations"], false);
    app.configure(&json!({ "animations": true }));
    let anim_on = watcher.wait_for(Duration::from_secs(10), |s| s["animations"] == true);
    assert_eq!(anim_on["animations"], true);

    app.close();
}

#[test]
#[ignore]
fn live_e2e_6_real_python_org_autonomy() {
    let (app, watcher) = make_app();
    app.start();
    watcher.wait_for(Duration::from_secs(60), |s| {
        s["phase"] == "idle" && s["warmMs"].is_number()
    });
    let sid = app.session_id();
    watcher.reset_turn_telemetry();
    let fast = std::env::var("GSH_TEST_FAST")
        .map(|v| v != "0")
        .unwrap_or(true);
    app.send(&json!({
        "id": sid,
        "text": "打开 https://www.python.org/ ，帮我找到页面上最新的两条新闻（Latest News）的标题和日期。",
        "model": "gemma4-e4b",
        "control": true,
        "fast": fast,
        "hive": true
    }))
    .expect("send python.org task");

    let s = watcher.wait_for(Duration::from_secs(120), |s| {
        s["id"] == sid && s["count"] == 1 && s["phase"] == "idle" && s["turn"]["elapsed"].is_number()
    });
    let t = &s["turn"];
    let ans = turn_text(t);
    let steps = turn_steps(t);
    let step_trace: Vec<String> = steps
        .iter()
        .map(|st| {
            format!(
                "{}({}{})",
                st["label"].as_str().unwrap_or("?"),
                if st["ok"] == true { "ok" } else { "ERR:" },
                st["error"].as_str().unwrap_or("")
            )
        })
        .collect();
    let dec_trace: Vec<String> = t["decoding"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            format!(
                "{}(in={} out={} th={} pre={:.0}ms)",
                d["kind"].as_str().unwrap_or("?"),
                d["inputTokens"].as_u64().unwrap_or(0),
                d["outputTokens"].as_u64().unwrap_or(0),
                d["thoughtTokens"].as_u64().unwrap_or(0),
                d["prefillMs"].as_f64().unwrap_or(0.0),
            )
        })
        .collect();
    if let Ok(dump_dir) = std::env::var("GSH_DUMP_SHOTS") {
        let _ = std::fs::create_dir_all(&dump_dir);
        for (idx, st) in steps.iter().enumerate() {
            if let Some(shot_num) = st["image"].as_u64() {
                if let Some(png) = app.screenshot(&sid, shot_num as usize) {
                    let p = std::path::Path::new(&dump_dir).join(format!("step_{idx}.png"));
                    let _ = std::fs::write(p, png);
                }
            }
            println!(
                "  [STEP {idx}] label={:?} ok={} err={:?} obs={}",
                st["label"], st["ok"], st["error"], st["observation"]
            );
        }
    }
    println!(
        "[PYTHON_ORG] elapsed={}ms steps={} escalated={} prunedImages={} stepTrace={:?} decTrace={:?} err={:?}\nANS:\n{}",
        t["elapsed"],
        steps.len(),
        t["escalated"],
        t["prunedImages"],
        step_trace,
        dec_trace,
        t["error"],
        ans
    );
    app.close();
    assert!(t["error"].is_null(), "unexpected error: {:?}", t["error"]);
    assert!(!steps.is_empty(), "expected autonomous browser steps");
    assert!(
        ans.trim().len() >= 20,
        "expected substantive news answer, got: {ans:?}"
    );
    assert!(
        !ans.contains("请您手动")
            && !ans.contains("云端AI模型")
            && !ans.contains("call:vision")
            && !ans.contains("Please wait while")
            && !ans.contains("I can't directly")
            && !ans.contains("```json"),
        "model should act autonomously rather than deferring or printing pseudo-tool JSON:\n{ans}"
    );
}
