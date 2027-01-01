//! Headless browser exercise. Only rendered pixels reach the engine.
//! Place Three.js r160 (build/three.min.js) in build/three.r160.min.js.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use gsh_core::{
    chromium::ChromiumSession,
    client::VideoSample,
    client::{ClientConfig, GshClient},
};

struct Game {
    browser: Arc<ChromiumSession>,
    sid: String,
}

impl Game {
    fn open() -> Self {
        let browser = ChromiumSession::start(false, None, None).unwrap();
        let page = browser
            .call(
                "Target.createTarget",
                json!({"url":"about:blank"}),
                None,
                None,
            )
            .unwrap();
        let session = browser
            .call(
                "Target.attachToTarget",
                json!({"targetId":page["targetId"],"flatten":true}),
                None,
                None,
            )
            .unwrap();
        let game = Self {
            browser,
            sid: session["sessionId"].as_str().unwrap().into(),
        };
        game.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":480,"height":300,"mobile":false,"deviceScaleFactor":1}),
        );
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Tests/follow.html")
            .canonicalize()
            .unwrap();
        let url = format!(
            "file:///{}",
            path.to_string_lossy()
                .trim_start_matches(r"\\?\")
                .replace('\\', "/")
        );
        game.call("Page.navigate", json!({"url":url}));
        for _ in 0..60 {
            if game.js("typeof active==='boolean' && !!renderer.getContext()") == true {
                return game;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!(
            "Game failed to load (local Three.js r160 or WebGL missing): {:?}",
            game.js("[location.href,typeof THREE,typeof renderer]")
        )
    }

    fn call(&self, method: &str, params: Value) -> Value {
        self.browser
            .call(method, params, Some(&self.sid), None)
            .unwrap()
    }
    fn js(&self, expression: &str) -> Value {
        let v = self.call(
            "Runtime.evaluate",
            json!({"expression":expression,"returnByValue":true}),
        );
        assert!(v["exceptionDetails"].is_null(), "{v}");
        v["result"]["value"].clone()
    }
    fn frame(&self) -> Vec<u8> {
        let shot = self.call(
            "Page.captureScreenshot",
            json!({"format":"png","fromSurface":true,"optimizeForSpeed":true}),
        );
        let png = STANDARD.decode(shot["data"].as_str().unwrap()).unwrap();
        let mut reader = png::Decoder::new(png.as_slice()).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        let meta = reader.next_frame(&mut pixels).unwrap();
        assert_eq!([meta.width, meta.height], [480, 300]);
        match meta.color_type {
            png::ColorType::Rgb => pixels,
            png::ColorType::Rgba => pixels
                .chunks_exact(4)
                .flat_map(|p| p[..3].iter().copied())
                .collect(),
            _ => panic!("unexpected browser output"),
        }
    }
    fn mouse(&self, pos: [i32; 2], buttons: u8) {
        self.call(
            "Input.dispatchMouseEvent",
            json!({"type":"mouseMoved","x":pos[0],"y":pos[1],"buttons":buttons}),
        );
    }
}

// Only the adapter owns the virtual pointer. The game exposes no scene
// coordinates to the workers. Read the private score after the timer ends.
struct Trial<'a> {
    game: &'a Game,
    client: Arc<GshClient>,
    frame: Arc<Mutex<Arc<VideoSample>>>,
    start: Instant,
    moves: Vec<u128>,
    pointer: [i32; 2],
    fixed: bool,
}
impl Game {
    fn sample(&self, version: u64) -> VideoSample {
        let timestamp_ms = now_ms();
        VideoSample {
            connection: 1,
            epoch: 1,
            version,
            timestamp_ms,
            image_id: format!("rgb-{version}"),
            size: [480., 300.],
            pixels: [0., 0., 480., 300.],
            extent: [480, 300],
            rgb: self.frame(),
        }
    }
}
impl TurnSink for Trial<'_> {
    fn worker_client(&self) -> Option<Arc<GshClient>> {
        Some(self.client.clone())
    }
    fn live_video(&self) -> Option<Arc<VideoSample>> {
        Some(self.frame.lock().unwrap().clone())
    }
    fn video_after(
        &self,
        prev: &VideoSample,
        since: u64,
        timeout: Duration,
        cancel: &AtomicBool,
        steer: &AtomicBool,
    ) -> Option<Arc<VideoSample>> {
        let start = Instant::now();
        while start.elapsed() < timeout
            && !cancel.load(Ordering::Acquire)
            && !steer.load(Ordering::Acquire)
        {
            let frame = self.live_video()?;
            if frame.version > prev.version && frame.timestamp_ms >= since {
                return Some(frame);
            }
            thread::sleep(Duration::from_millis(3));
        }
        None
    }
    fn rejected_call(&mut self, e: &str, _: usize) -> ToolFeedback {
        ToolFeedback::error(e)
    }
    fn on_text(&mut self, _: &str) {}
    fn on_stage(&mut self, _: u64, _: Option<&str>) {}
    fn on_steer_recorded(&mut self, _: &str, _: usize, _: u64, _: Option<&str>) {}
    fn on_turn_metrics(&mut self, _: &TurnRuntime) {}
    fn step_summaries(&self) -> Vec<TurnStepSummary> {
        vec![]
    }
    fn dispatch_tool(
        &mut self,
        caller: Caller,
        _: Option<&WorkerSubmission>,
        name: &str,
        args: Map<String, Value>,
        _: usize,
    ) -> Result<ToolFeedback, String> {
        let at = self.start.elapsed().as_millis();
        println!("proposal {at}ms {caller:?} {name} {}", json!(args));
        if at >= 3600 || name != "screen" {
            return Err("outside virtual session".into());
        }
        let a = gsh_core::client::normalize_call(name, &Value::Object(args)).map_err(|e| e.code)?;
        let steps = a["actions"].as_array().ok_or("bad arguments")?;
        for step in steps {
            let val = |k: &str| {
                step[k]
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or("missing coordinate")
            };
            match step["op"].as_str() {
                Some("moveBy") => {
                    let (dx, dy) = (val("dx")?, val("dy")?);
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    if self.fixed {
                        // Pointer lock reports displacement, independent of the
                        // virtual pointer position. Only the page consumes it.
                        if dx.unsigned_abs() > 239 || dy.unsigned_abs() > 149 {
                            return Err("outside virtual viewport".into());
                        }
                        self.game.mouse([240, 150], 0);
                        self.game.mouse([240 + dx, 150 + dy], 1);
                    } else {
                        let next = [
                            self.pointer[0].saturating_add(dx),
                            self.pointer[1].saturating_add(dy),
                        ];
                        if !(0..480).contains(&next[0]) || !(0..300).contains(&next[1]) {
                            return Err("outside virtual viewport".into());
                        }
                        self.game.mouse(next, 0);
                        self.pointer = next;
                    }
                }
                Some("move") if !self.fixed => {
                    let next = [
                        (val("x")? * 479 + 500) / 1000,
                        (val("y")? * 299 + 500) / 1000,
                    ];
                    if next == self.pointer {
                        continue;
                    }
                    self.game.mouse(next, 0);
                    self.pointer = next;
                }
                _ => return Err("motion only".into()),
            }
            self.moves.push(self.start.elapsed().as_millis());
        }
        Ok(ToolFeedback {
            images: vec![],
            texts: vec![
                json!({"ok":true,"sent":true,"inputEffect":"unverified","video":true}).to_string(),
            ],
        })
    }
}
#[test]
#[ignore = "headless Three.js and local Owl, virtual input only"]
fn moving_view_owl() {
    moving_view("gui-owl-2b");
}

#[test]
#[ignore = "headless Three.js and both local models, virtual input only"]
fn moving_view_hybrid() {
    moving_view("qwen3.5-4b");
}

fn moving_view(profile: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../build")
        .canonicalize()
        .unwrap();
    let exe = PathBuf::from(env::var_os("GSH_TEST_DECODER").unwrap());
    let game = Game::open();
    let mut passed = true;
    {
        let engine = LiveModel::spawn(&exe, profile, &dir.join("models"), None).unwrap();
        let mut tools = crate::assistant::local_tools(true);
        tools.retain(|t| t["name"] != "control");
        engine.set_tool_defs(&tools);
        if engine.compact_worker().is_none() {
            engine.close();
            game.browser.close().unwrap();
            panic!("{profile} GPU worker unavailable");
        }
        for fixed in [false, true] {
            for round in 0..2 {
                *engine.state.lock().unwrap() = LiveState::default();
                engine.prime(true, true, HELP_WORKER).unwrap();
                game.js(&format!("startRound({round},false,{fixed})"));
                let initial = game.sample(1);
                engine.observe_video(initial.clone());
                let mut trial = Trial {
                    game: &game,
                    client: Arc::new(GshClient::new(ClientConfig::default())),
                    start: Instant::now(),
                    frame: Arc::new(Mutex::new(Arc::new(initial))),
                    moves: vec![],
                    pointer: [240, 150],
                    fixed,
                };
                let cancel = AtomicBool::new(false);
                let goal = if fixed {
                    "固定准星。持续用相对鼠标移动转动视角，让准星跟随移动的青色球三秒，不要点击。"
                } else {
                    "持续移动鼠标指针跟随移动的青色球三秒，不要点击。"
                };
                let req = TurnRequest {
                    prompt: goal.into(),
                    instructions: HELP_WORKER.into(),
                    audio_wav: None,
                    fast: true,
                    hive: true,
                    start_ms: now_ms(),
                };
                let start = Instant::now();
                let pipe = engine
                    .owl
                    .as_ref()
                    .unwrap_or(&engine.decoder)
                    .vision_pipe
                    .as_ref();
                let counts = || {
                    pipe.map(|p| {
                        (
                            p.encoded.load(Ordering::Relaxed),
                            p.during_decode.load(Ordering::Relaxed),
                        )
                    })
                    .unwrap_or_default()
                };
                let (encoded, overlap) = counts();
                trial.start = start;
                game.js(&format!("startRound({round},true,{fixed})"));
                let frames = trial.frame.clone();
                // Publish independently of decoding and input, as with a window subscription.
                let out = thread::scope(|scope| {
                    scope.spawn(|| {
                        let mut version = 1;
                        while start.elapsed().as_millis() < 3600 {
                            let tick = Instant::now();
                            version += 1;
                            let sample = game.sample(version);
                            engine.observe_video(sample.clone());
                            *frames.lock().unwrap() = Arc::new(sample);
                            thread::sleep(Duration::from_millis(70).saturating_sub(tick.elapsed()));
                        }
                        cancel.store(true, Ordering::Release);
                        engine.interrupt();
                    });
                    engine.run_turn(req, &cancel, &mut trial)
                });
                let result = game.js("score()");
                if let Ok(turn) = &out {
                    let steps = &turn.runtime.decoding;
                    let (now, concurrent) = counts();
                    println!(
                        "ASYNC encoded={} during_decode={} consumed={}",
                        now - encoded,
                        concurrent - overlap,
                        steps.iter().map(|m| m.streamed_features).sum::<usize>()
                    );
                    println!(
                        "INPUT {profile} fixed={fixed} round={round} samples={} pairs={}",
                        steps.iter().map(|m| m.video_samples).sum::<usize>(),
                        steps.iter().map(|m| m.video_pairs).sum::<usize>()
                    );
                    for m in steps {
                        println!(
                            "DECODE {} {} total={:.0}ms prefill={:.0}ms tokens={} samples={}",
                            m.slot.as_deref().unwrap_or("main"),
                            m.kind,
                            m.ms,
                            m.prefill_ms,
                            m.output_tokens,
                            m.video_samples
                        );
                    }
                }
                let mut gaps: Vec<_> = trial.moves.windows(2).map(|w| w[1] - w[0]).collect();
                gaps.sort();
                println!("RESULT {profile} fixed={fixed} round={round} frames={} moves={} first={:?} medianGap={:?} game={result} error={:?}",
                frames.lock().unwrap().version,trial.moves.len(),trial.moves.first(),gaps.get(gaps.len()/2),out.as_ref().map(|v|&v.runtime.error));
                passed &= out.is_ok()
                    && !trial.moves.is_empty()
                    && result["sectionsMs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|s| s.as_u64().unwrap() >= 500);
            }
        }
        engine.close();
    }
    game.browser.close().unwrap();
    assert!(passed, "not sustained across every trajectory");
}
