//! Headless browser exercise. Only rendered pixels reach the engine.
//! Place Three.js r160 (build/three.min.js) in build/three.r160.min.js.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use gsh_core::{
    chromium::ChromiumSession,
    client::VideoSample,
    motion::{Follow, Frame},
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
        let (size, rgb) = gsh_core::motion::thumbnail(&png).unwrap();
        assert_eq!(size, [480, 300]);
        rgb.as_flattened().to_vec()
    }
    fn mouse(&self, pos: [i32; 2], buttons: u8) {
        self.call(
            "Input.dispatchMouseEvent",
            json!({"type":"mouseMoved","x":pos[0],"y":pos[1],"buttons":buttons}),
        );
    }
}

struct Trial<'a> {
    game: &'a Game,
    engine: &'a LiveModel,
    sample: Arc<VideoSample>,
    start: Instant,
    cancel: &'a AtomicBool,
    moves: Vec<u128>,
    dispatches: usize,
}

impl TurnSink for Trial<'_> {
    fn fixed_view(&self, _: &AtomicBool) -> Option<Arc<VideoSample>> {
        Some(self.sample.clone())
    }
    fn rejected_call(&mut self, e: &str, _: usize) -> ToolFeedback {
        println!("rejected {e}");
        self.cancel.store(true, Ordering::Release);
        ToolFeedback::error("invalid_call")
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
        self.dispatches += 1;
        println!(
            "dispatch {:?} {caller:?} {name} {args:?}",
            self.start.elapsed()
        );
        let input =
            gsh_core::client::normalize_call(name, &Value::Object(args)).unwrap_or_default();
        let a = &input["actions"][0];
        if name != "screen"
            || a["op"] != "look"
            || self.dispatches != 1
            || a["trackMs"].as_u64() != Some(3000)
        {
            self.cancel.store(true, Ordering::Release);
            return Err("expected_one_tracking_turn".into());
        }
        let anchor = Frame::from_rgb(self.sample.extent, &self.sample.rgb).unwrap();
        let target = anchor.point(a["x"].as_i64().unwrap(), a["y"].as_i64().unwrap());
        let mut tracker = Follow::new(target, [240, 150]);
        let start = Instant::now();
        let mut pos = [240, 150];
        self.game.mouse(pos, 0);
        let (last, centered, error) = loop {
            let rgb = self.game.frame();
            let next = Frame::from_rgb(self.sample.extent, &rgb).unwrap();
            let delta = match tracker.step(&anchor, &next) {
                Ok((_, d)) => d,
                Err(e) => break (rgb, false, Some(e)),
            };
            if start.elapsed().as_millis() >= 3000 || self.start.elapsed().as_millis() >= 3600 {
                break (rgb, delta == [0, 0], None);
            }
            if delta != [0, 0] {
                for i in 0..2 {
                    pos[i] += delta[i];
                }
                self.game.mouse(pos, 1);
                self.moves.push(self.start.elapsed().as_millis());
            }
        };
        println!(
            "end {:?} centered={centered} error={error:?}",
            self.start.elapsed()
        );
        self.engine.observe_video(VideoSample {
            version: 2,
            timestamp_ms: now_ms(),
            image_id: "after".into(),
            rgb: last,
            ..(*self.sample).clone()
        });
        Ok(ToolFeedback{images:vec![],texts:vec![json!({"ok":error.is_none(),"error":error,"sent":!self.moves.is_empty(),"centered":centered,"done":usize::from(error.is_none()),"video":true,"imageID":"after","hiddenCenterCursor":true,"lookMs":start.elapsed().as_millis()}).to_string()]})
    }
}

#[test]
#[ignore = "Requires local Chromium, Three.js and both GGUFs. Only virtual page input."]
fn moving_view_models() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../build")
        .canonicalize()
        .unwrap();
    assert!(dir.join("three.r160.min.js").exists());
    let exe = env::var_os("GSH_TEST_DECODER")
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("llama-b13368/gsh-live.exe"));
    let game = Game::open();
    let mut passed = true;
    for profile in ["gui-owl-2b", "qwen3.5-4b"] {
        let engine = LiveModel::spawn(&exe, profile, &dir.join("models"), None).unwrap();
        assert!(engine.compact_worker().is_some());
        engine.set_tool_defs(&crate::assistant::local_tools(true));
        for round in 0..2 {
            *engine.state.lock().unwrap() = LiveState::default();
            engine.prime(true, true, HELP_WORKER).unwrap();
            let start = Instant::now();
            game.js(&format!("startRound({round})"));
            let sample = VideoSample {
                version: 1,
                connection: 1,
                epoch: 1,
                timestamp_ms: now_ms(),
                image_id: "start".into(),
                size: [480., 300.],
                pixels: [0., 0., 480., 300.],
                extent: [480, 300],
                rgb: game.frame(),
            };
            engine.observe_video(sample.clone());
            let flag = AtomicBool::new(false);
            let mut trial = Trial {
                game: &game,
                engine: &engine,
                sample: Arc::new(sample),
                start,
                cancel: &flag,
                moves: vec![],
                dispatches: 0,
            };
            let req = TurnRequest {
                prompt: "让准星持续跟随移动的青色球三秒，不要点击。".into(),
                instructions: HELP_WORKER.into(),
                audio_wav: None,
                fast: true,
                hive: true,
                start_ms: now_ms(),
            };
            let out = engine.run_turn(req, &flag, &mut trial);
            thread::sleep(Duration::from_millis(3620).saturating_sub(start.elapsed()));
            let result = game.js("score()");
            let mut gaps: Vec<_> = trial.moves.windows(2).map(|v| v[1] - v[0]).collect();
            gaps.sort();
            println!("RESULT {profile} {round} moves={} first={:?} medianGap={:?} calls={} game={result}",trial.moves.len(),trial.moves.first(),gaps.get(gaps.len()/2),trial.dispatches);
            passed &= out.as_ref().is_ok_and(|v| v.runtime.error.is_none())
                && !flag.load(Ordering::Acquire)
                && trial.dispatches == 1
                && result["sectionsMs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|v| v.as_u64().unwrap() >= 500);
        }
        engine.close();
    }
    game.browser.close().unwrap();
    assert!(
        passed,
        "failed to sustain a single continuous follow on every trajectory"
    );
}
