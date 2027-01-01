//! Real worker + decoder + nonactivating WindowsFixture.cs. The sink permits
//! only the requested directed background batch on the test's own window.
use super::*;
use gsh_core::{
    client::ClientConfig,
    mcp::{execute_worker_tool_call, tools},
};

// Compile WindowsFixture.cs with /define:REALTIME to build/realtime-receiver.exe.
// Each challenge is generated after the previous answer and scored privately.
#[test]
#[ignore = "requires REALTIME WindowsFixture and local model"]
fn background_color_sequence() {
    color_sequence(None, true);
}

#[test]
#[ignore = "requires REALTIME WindowsFixture, Qwen and GUI-Owl"]
fn background_dual_sequence() {
    color_sequence(Some("qwen3.5-4b"), true);
}

#[test]
#[ignore = "same random challenge without automatic control lists"]
fn background_visual_dual_sequence() {
    color_sequence(Some("qwen3.5-4b"), false);
}

#[test]
#[ignore = "requires REALTIME WindowsFixture and GUI-Owl"]
fn background_owl_dual_sequence() {
    color_sequence(Some("gui-owl-2b"), true);
}

#[test]
#[ignore = "same random challenge without automatic control lists"]
fn background_visual_owl_dual_sequence() {
    color_sequence(Some("gui-owl-2b"), false);
}

fn color_sequence(profile: Option<&str>, controls: bool) {
    challenge(profile, controls, true);
}

#[test]
#[ignore = "real Windows fixture, screen coordinates only"]
fn background_owl_coordinates() {
    challenge(Some("gui-owl-2b"), false, false);
}

#[test]
#[ignore = "real Windows fixture, screen coordinates only"]
fn background_hybrid_coordinates() {
    challenge(Some("qwen3.5-4b"), false, false);
}

fn challenge(profile: Option<&str>, controls: bool, named: bool) {
    exercise(profile, controls, named, Scenario::Random);
}

#[test]
#[ignore = "requires REALTIME WindowsFixture and GUI-Owl"]
fn background_tasks_owl() {
    exercise(Some("gui-owl-2b"), true, true, Scenario::Tasks);
}

#[test]
#[ignore = "requires REALTIME WindowsFixture, Qwen and GUI-Owl"]
fn background_tasks_hybrid() {
    exercise(Some("qwen3.5-4b"), true, true, Scenario::Tasks);
}

#[test]
#[ignore = "nonactivating WindowsFixture and local Owl"]
fn queued_steps_owl() {
    exercise(Some("gui-owl-2b"), true, true, Scenario::Sequence);
}

#[test]
#[ignore = "nonactivating WindowsFixture and local Qwen + Owl"]
fn queued_steps_hybrid() {
    exercise(Some("qwen3.5-4b"), true, true, Scenario::Sequence);
}

#[derive(PartialEq)]
enum Scenario {
    Random,
    Tasks,
    Sequence,
}

fn exercise(profile: Option<&str>, controls: bool, named: bool, scenario: Scenario) {
    let tasks = scenario == Scenario::Tasks;
    use crate::assistant::{add_observation_guidance, current_control_snapshot, local_tools};
    use std::sync::atomic::AtomicUsize;
    struct Target {
        engine: Arc<LiveModel>,
        client: Arc<GshClient>,
        since: Instant,
        calls: usize,
        worker_inputs: usize,
        pressed: Vec<String>,
        last_input: Option<(stream::DispatchVideo, Value)>,
        transitions: Vec<(usize, stream::ActionView, Value)>,
        observed_after: Vec<(usize, String)>,
        include_controls: bool,
        named: bool,
        tasks: bool,
        editing: bool,
        attempts: usize,
        cancel: AtomicBool,
        controls: Option<Value>,
        input: std::process::ChildStdin,
        lines: std::io::Lines<BufReader<std::process::ChildStdout>>,
    }
    impl TurnSink for Target {
        fn worker_client(&self) -> Option<Arc<GshClient>> {
            Some(self.client.clone())
        }
        fn current_controls(&self) -> Option<Value> {
            self.controls.clone()
        }
        fn rejected_call(&mut self, err: &str, _: usize) -> ToolFeedback {
            ToolFeedback::error(err)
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
            submission: Option<&WorkerSubmission>,
            tool: &str,
            args: Map<String, Value>,
            _: usize,
        ) -> Result<ToolFeedback, String> {
            self.calls += 1;
            if matches!(caller, Caller::Worker) && tool != "vision" {
                self.worker_inputs += 1;
            }
            let a = Value::Object(args);
            println!(
                "proposal {}ms {caller:?} {tool} {a}",
                self.since.elapsed().as_millis()
            );
            let steps = a["actions"]
                .as_array()
                .cloned()
                .unwrap_or_else(|| vec![a.clone()]);
            let allowed = if self.tasks && tool != "vision" {
                self.attempts += 1;
                self.editing
                    && self.attempts == 1
                    && tool == "control"
                    && a["op"] == "set"
                    && a["name"] == "Input"
                    && a.get("actions").is_none()
            } else {
                match tool {
                    "vision" => {
                        matches!(a["action"].as_str(), Some("view" | "elements" | "status"))
                    }
                    "control" => self.named && steps.iter().all(|s| s["op"] == "press"),
                    "screen" => {
                        a.get("via").is_none()
                            && steps
                                .iter()
                                .all(|s| s["op"] == "click" && s.get("via").is_none())
                    }
                    _ => false,
                }
            };
            assert!(self.calls <= 12, "worker did not finish");
            if self.tasks && !allowed {
                self.cancel.store(true, Ordering::Release);
            }
            if !allowed {
                return Err("outside test target".into());
            }
            // The default background path can invoke a button through UIA.
            // Explicit window mode forces mouse messages and can steal focus.
            let before = self
                .client
                .live_video()
                .filter(|_| tool != "vision")
                .map(|s| {
                    let state = self.engine.state.lock().unwrap();
                    if let Some((prev, r)) = &self.last_input {
                        if let Some(view) = prev.observe(&state.video, s.clone()) {
                            self.transitions.push((self.pressed.len(), view, r.clone()));
                        }
                    }
                    state.video.dispatch(s, now_ms())
                });
            let (mut out, error) = execute_worker_tool_call(
                &self.client,
                &local_tools(true),
                tool,
                a.clone(),
                &self.cancel,
                submission,
            );
            if !self.include_controls {
                if let Some(data) = out.data.as_object_mut() {
                    for key in ["items", "matches", "candidates"] {
                        data.remove(key);
                    }
                }
            }
            self.controls = current_control_snapshot(&out.data);
            if !error {
                if tool == "vision" && a["action"] == "elements" {
                    if let Some(items) = out.data["items"].as_array() {
                        for item in items {
                            if let Some(n) = item["name"].as_str() {
                                self.observed_after
                                    .push((self.pressed.len(), n.to_string()));
                            }
                        }
                    }
                }
                if tool == "control" {
                    self.pressed.extend(
                        steps
                            .iter()
                            .filter_map(|s| s["name"].as_str().map(String::from)),
                    );
                }
                let args = a.as_object().unwrap();
                let unverified =
                    gsh_core::client::sends_input(tool, args) && !input_effect_verified(&out.data);
                add_observation_guidance(tool, args, &mut out.data, unverified);
                if let Some(before) = before {
                    self.last_input = Some((before, plan::receipt(args, &out.data)));
                }
            }
            if out.png.is_some() || out.data["video"] == true {
                self.engine.observe_receipt(&self.client, &out.data);
            }
            assert!(
                out.png.is_none() || tool == "vision",
                "unexpected action PNG"
            );
            writeln!(self.input, "stats").unwrap();
            let state = self.lines.next().unwrap().unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&state).unwrap()["foreground"],
                false
            );
            println!(
                "receipt {}ms {} {} controls={}",
                self.since.elapsed().as_millis(),
                out.data["error"],
                state,
                out.data["items"].as_array().map_or(0, Vec::len)
            );
            Ok(ToolFeedback {
                texts: vec![out.data.to_string()],
                images: out.png.into_iter().collect(),
            })
        }
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../build")
        .canonicalize()
        .unwrap();
    let exe = env::var_os("GSH_TEST_DECODER")
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("llama-b13368/gsh-live.exe"));
    let engine = Arc::new(match profile {
        Some(p) => LiveModel::spawn(&exe, p, &dir.join("models"), None).unwrap(),
        None => real_test_model(&exe, &dir),
    });
    assert!(engine.capabilities.video_rgb);
    let mut tools = local_tools(true);
    if !named {
        tools.retain(|t| t["name"] != "control");
    }
    engine.set_tool_defs(&tools);
    if profile.is_some() {
        println!("capabilities {}", engine.capabilities.to_json());
        println!("prime {}ms", engine.prime(true, true, HELP_WORKER).unwrap());
    }
    let cancel = AtomicBool::new(false);
    let mut receiver = Command::new(dir.join("realtime-receiver.exe"))
        .creation_flags(0x08000000)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(receiver.stdout.take().unwrap()).lines();
    let window = lines.next().unwrap().unwrap().parse::<u64>().unwrap();
    let input = receiver.stdin.take().unwrap();
    let png = engine.clone();
    let client = GshClient::new(ClientConfig {
        on_live_frame: Some(Arc::new(move |raw| {
            png.observe_png(LiveFrame {
                source: raw.source,
                version: raw.version,
                image_id: raw.image_id,
                image_size: raw.image_size,
                change_rect: raw.change_rect.map(|r| json!(r)),
                timestamp_ms: raw.timestamp,
                png: raw.png,
            });
        })),
        helper_home: Some(dir.join("windows")),
        action_animations: true,
        ..Default::default()
    })
    .with_video_observations();
    let client = Arc::new(client.with_control_feedback());
    let updates = Arc::new(AtomicUsize::new(0));
    let samples = updates.clone();
    let video = engine.clone();
    let start = Instant::now();
    let fallback = engine.clone();
    assert!(client.enable_video(gsh_core::client::VideoFeed {
        enabled: Arc::new(|| true),
        max_edge: Arc::new(|| 480),
        fallback: Arc::new(move |id| fallback.end_video(id)),
        push: Arc::new(move |s| {
            let v = s.version;
            if video.observe_video(s) {
                samples.fetch_add(1, Ordering::Relaxed);
                println!("RGB v{v} {}ms", start.elapsed().as_millis());
            }
            true
        }),
    }));
    let view = client
        .call(
            "vision",
            json!({"action":"connect","pid":receiver.id(),"window":window}),
            &cancel,
        )
        .unwrap();
    assert_eq!(view.data["connected"], true, "{}", view.data);
    assert!(view.png.is_none());
    assert!(
        engine.observe_receipt(&client, &view.data).is_some(),
        "{}",
        view.data
    );
    let mut sink = Target {
        engine: engine.clone(),
        client: client.clone(),
        since: start,
        calls: 0,
        worker_inputs: 0,
        pressed: Vec::new(),
        last_input: None,
        transitions: Vec::new(),
        observed_after: Vec::new(),
        cancel: AtomicBool::new(false),
        include_controls: controls,
        named,
        tasks,
        editing: false,
        attempts: 0,
        controls: current_control_snapshot(&view.data).filter(|_| controls),
        input,
        lines,
    };
    if tasks {
        let mut failures = vec![];
        let mut expected_code = String::new();
        for (mode, goal) in [
            (
                "read",
                "只观察当前窗口，告诉我中间按钮上的英文。不要点击或操作。",
            ),
            (
                "pending",
                "等待窗口加载结束，告诉我出现的四位数字。不要操作窗口。",
            ),
            ("form", "在 Input 输入框填入「GSH 007 测试」，不要提交。"),
        ] {
            if mode != "read" {
                let before = client.live_video().unwrap();
                writeln!(sink.input, "{mode}").unwrap();
                assert_eq!(sink.lines.next().unwrap().unwrap(), mode);
                let frame = client
                    .video_after(
                        &before,
                        before.timestamp_ms,
                        Duration::from_secs(2),
                        &cancel,
                        &cancel,
                    )
                    .unwrap();
                let observed = client
                    .call("vision", json!({"action":"elements"}), &cancel)
                    .unwrap();
                sink.controls = current_control_snapshot(&observed.data);
                println!("setup {mode} v{}", frame.version);
            }
            let expected = if mode == "pending" {
                writeln!(sink.input, "completeLater").unwrap();
                sink.lines.next().unwrap().unwrap()
            } else if mode == "form" {
                "GSH 007 测试".to_string()
            } else {
                "Start".to_string()
            };
            if mode == "pending" {
                expected_code = expected.clone();
            }
            sink.cancel.store(false, Ordering::Release);
            sink.since = Instant::now();
            sink.calls = 0;
            sink.attempts = 0;
            sink.editing = mode == "form";
            let out = engine
                .run_turn(
                    TurnRequest {
                        prompt: goal.into(),
                        instructions: HELP_WORKER.into(),
                        audio_wav: None,
                        fast: true,
                        hive: true,
                        start_ms: now_ms(),
                    },
                    &cancel,
                    &mut sink,
                )
                .unwrap();
            writeln!(sink.input, "field\nstats\ntruth").unwrap();
            let field = sink.lines.next().unwrap().unwrap();
            let stats: Value = serde_json::from_str(&sink.lines.next().unwrap().unwrap()).unwrap();
            let truth = sink.lines.next().unwrap().unwrap();
            assert_eq!(stats["foreground"], false);
            assert_eq!(stats["presses"], 0);
            let ok = out.runtime.error.is_none()
                && if sink.editing {
                    field == expected
                        && sink.attempts == 1
                        && sink.worker_inputs == 1
                        && truth == expected_code.as_str()
                } else {
                    sink.attempts == 0
                        && out.text.contains(&expected)
                        && (mode != "read" || out.runtime.decoding.len() == 1)
                        && (mode != "pending"
                            || out.runtime.decoding.len() == 2
                                && out.runtime.decoding[0].output_tokens == 1)
                };
            println!("{mode} {}ms attempts={} text={:?} field={field:?} expected={expected} error={:?} ok={ok}",
                sink.since.elapsed().as_millis(),sink.attempts,out.text.chars().take(100).collect::<String>(),out.runtime.error);
            if !ok {
                failures.push(mode);
            }
        }
        client
            .call("vision", json!({"action":"disconnect"}), &cancel)
            .unwrap();
        drop(sink);
        receiver.wait().unwrap();
        engine.close();
        assert!(failures.is_empty(), "{failures:?}");
        return;
    }
    let task=HiveTask{root:"操作已连接的窗口，按 Start 开始，观察大色块，每次按下对应颜色的英文按钮。每次按下后颜色都会随机改变，只根据新画面选下一次，直到出现 Finished。",..Default::default()};
    let task = if scenario == Scenario::Sequence {
        HiveTask{root:"点击 Start，等待 Blue 按钮出现，然后依次点击 Blue、Red、Yellow。最后确认 Green 按钮仍然可见，不要点击它。",..Default::default()}
    } else {
        task
    };
    let mut rt = TurnRuntime::default();
    let result = if profile.is_some() {
        println!("turn start {}ms", sink.since.elapsed().as_millis());
        let out = engine
            .run_turn(
                TurnRequest {
                    prompt: task.root.into(),
                    instructions: HELP_WORKER.into(),
                    audio_wav: None,
                    fast: true,
                    hive: hive_default(),
                    start_ms: now_ms(),
                },
                &cancel,
                &mut sink,
            )
            .unwrap();
        println!("answer {} {:?}", out.text, out.runtime.error);
        rt = out.runtime;
        if hive_default() {
            assert!(engine.capabilities.owl_worker);
        }
        Ok((json!({"workerStop":"turn"}), None))
    } else {
        engine.run_worker_subtask(
            &task,
            view.png.as_deref(),
            &cancel,
            &mut sink,
            0,
            &mut UsageStats::default(),
            &mut rt,
        )
    };
    let rgb_inputs: usize = rt.decoding.iter().map(|x| x.video_samples).sum();
    for x in rt.decoding {
        println!(
            "{:?} {}ms prefill={}ms rgb={} in={} out={} thought={}",
            x.slot,
            x.ms.round(),
            x.prefill_ms.round(),
            x.video_samples,
            x.input_tokens,
            x.output_tokens,
            x.thought_tokens
        );
    }
    let Target {
        mut input,
        mut lines,
        ..
    } = sink;
    writeln!(input, "stats\nscore\nhistory").unwrap();
    let stats: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    let score = lines.next().unwrap().unwrap();
    let history = lines.next().unwrap().unwrap();
    println!(
        "completed {}ms {stats} score={score} history={history}",
        sink.since.elapsed().as_millis()
    );
    // Separate, read-only diagnostic. Never dispatch the synthetic stale
    // suffix or use it in the task timing / independent button counters.
    if scenario == Scenario::Random && named && profile.is_some() {
        // Replay the same transition twice with actions the model actually
        // chose on adjacent screens. The private score is read only after
        // inference and never passed to the engine or used to choose actions.
        for (n, view, receipt) in sink.transitions {
            if n < 2 || n > history.len() || n >= sink.pressed.len() {
                continue;
            }
            for i in [n - 1 + n % 2, n - n % 2] {
                let (tx, rx) = std::sync::mpsc::channel();
                tx.send(format!("P {}", sink.pressed[i])).unwrap();
                drop(tx);
                let mut queue = plan::Queue::default();
                queue.fill(&rx, &view.latest(), true);
                let old = queue.snapshot();
                let review = engine
                    .review_plan(
                        view.clone(),
                        task.root,
                        plan::recent_results(std::slice::from_ref(&receipt), &[]),
                        old.clone(),
                        &cancel,
                    )
                    .unwrap();
                let applied = review.apply(&mut queue);
                let wanted =
                    ["Red", "Blue", "Green", "Yellow"][(history.as_bytes()[n - 1] - b'A') as usize];
                let ok = applied
                    && queue.pending.len() == 1
                    && queue.pending[0].line == format!("P {wanted}");
                println!("replay after={n} correct_before={} changed={} correct_after={ok} applied={applied} ms={:.0}",
                    sink.pressed[i] == wanted, old != queue.snapshot(), review.metrics.ms);
            }
        }
    }
    if scenario == Scenario::Sequence && stats["presses"] == 4 {
        let (before, receipt) = sink.last_input.unwrap();
        let frame = client.live_video().unwrap();
        let view = before.observe(&engine.state.lock().unwrap().video, frame.clone());
        if let Some(view) = view {
            let (tx, rx) = std::sync::mpsc::channel();
            for line in ["P Red", "P Green", "P Green"] {
                tx.send(line.to_owned()).unwrap();
            }
            drop(tx);
            let mut queue = plan::Queue::default();
            queue.fill(&rx, &frame, true);
            let review = engine
                .review_plan(
                    view,
                    "从现在开始，从左到右依次按下当前一排中的所有按钮，每个只按一次。",
                    plan::recent_results(&[receipt], &[]),
                    queue.snapshot(),
                    &cancel,
                )
                .unwrap();
            let applied = review.apply(&mut queue);
            let lines: Vec<_> = queue.pending.iter().map(|s| s.line.as_str()).collect();
            println!(
                "isolated edit applied={applied} correct={} final={lines:?}",
                applied && lines == ["P Red", "P Blue", "P Green", "P Yellow"]
            );
        } else {
            println!("isolated edit unavailable: no post-input sample");
        }
    }
    // A static video-backed anchor must still allow a detailed PNG on demand.
    let detail = client
        .call("vision", json!({"action":"view","level":3}), &cancel)
        .unwrap();
    assert!(detail.png.is_some());
    client
        .call("vision", json!({"action":"disconnect"}), &cancel)
        .unwrap();
    drop(input);
    receiver.wait().unwrap();
    engine.close();
    println!("RGB updates {}", updates.load(Ordering::Relaxed));
    if scenario == Scenario::Sequence {
        println!("sent names {:?}", sink.pressed);
        assert_eq!(stats["foreground"], false);
        assert_eq!(rt.error, None);
        assert_eq!(sink.pressed, ["Start", "Blue", "Red", "Yellow"]);
        assert!(sink.observed_after.contains(&(4, "Green".into())));
        assert_eq!(stats["presses"], 4);
        return;
    }
    if profile.is_some() && hive_default() {
        println!("worker inputs {}", sink.worker_inputs);
        assert!(rt.delegations > 0);
        assert_eq!(sink.worker_inputs, 5);
        assert_eq!(sink.calls, 5);
    }
    assert!(updates.load(Ordering::Relaxed) > 0);
    assert!(rgb_inputs >= 5);
    assert_eq!(stats["foreground"], false);
    let (report, _) = result.unwrap();
    println!("worker {}", report["workerStop"]);
    assert_eq!(rt.error, None);
    // The fixture ends after five presses including Start.
    assert_eq!(stats["presses"], 5);
    assert_eq!(history.len(), 4);
    assert_eq!(score, "4");
}

struct Fixture<'a> {
    client: Arc<GshClient>,
    cancel: &'a AtomicBool,
    command: &'a mut (dyn FnMut(&str) -> String + Send),
    change: &'static str,
    reads: usize,
    sent: bool,
}

impl TurnSink for Fixture<'_> {
    fn worker_client(&self) -> Option<Arc<GshClient>> {
        Some(self.client.clone())
    }
    fn rejected_call(&mut self, error: &str, _: usize) -> ToolFeedback {
        panic!("{error}")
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
        _: Caller,
        submission: Option<&WorkerSubmission>,
        tool: &str,
        args: Map<String, Value>,
        _: usize,
    ) -> Result<ToolFeedback, String> {
        let mut args = Value::Object(args);
        println!("proposal {tool} {args}");
        if (tool == "vision" && args["action"] == "view")
            || (tool == "screen"
                && !sends_input(tool, args.as_object().unwrap())
                && args.get("actions").is_none())
        {
            self.reads += 1;
            assert!(
                self.reads <= 6,
                "worker did not progress after six observations"
            );
            let out = execute_worker_tool_call(
                &self.client,
                &tools(false, true, true),
                tool,
                args,
                self.cancel,
                submission,
            )
            .0;
            return Ok(ToolFeedback {
                texts: vec![out.data.to_string()],
                images: out.png.into_iter().collect(),
            });
        }
        if self.sent {
            self.cancel.store(true, Ordering::Release);
            return Err("test ended before additional input".into());
        }
        // Let the model see real validation errors and correct its own call.
        // Keep the exact action assertion below for anything executable.
        if tools(false, true, true).iter().any(|def| {
            def["name"] == tool
                && gsh_core::mcp::validate_schema(&args, &def["inputSchema"], "arguments").is_err()
        }) {
            let out = execute_worker_tool_call(
                &self.client,
                &tools(false, true, true),
                tool,
                args,
                self.cancel,
                submission,
            )
            .0;
            return Ok(ToolFeedback {
                texts: vec![out.data.to_string()],
                images: vec![],
            });
        }
        assert_eq!(tool, "screen");
        // Test transport is always directed at our nonactivating receiver.
        if args.get("via").is_none() {
            args["via"] = json!("window");
        }
        assert_eq!(args["via"], "window");
        assert_eq!(
            args["actions"],
            json!([
                {"op":"key","key":"KeyA"},{"op":"wait","ms":4000},{"op":"key","key":"KeyB"}
            ])
        );
        self.sent = true;
        let command = &mut self.command;
        let change = self.change;
        let out = thread::scope(|scope| {
            let repaint = scope.spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let events: Vec<Value> = serde_json::from_str(&command("events")).unwrap();
                    if events.iter().any(|e| e[0] == 0x101 && e[1] == 65) {
                        command(change);
                        return;
                    }
                    assert!(Instant::now() < deadline, "no KeyA release");
                    thread::sleep(Duration::from_millis(10));
                }
            });
            let out = execute_worker_tool_call(
                &self.client,
                &tools(false, true, true),
                tool,
                args,
                self.cancel,
                submission,
            )
            .0;
            repaint.join().unwrap();
            out
        });
        println!("done={} error={}", out.data["done"], out.data["error"]);
        Ok(ToolFeedback {
            texts: vec![out.data.to_string()],
            images: out.png.into_iter().collect(),
        })
    }
}

#[test]
#[ignore = "requires Gemma 4, protocol 3 decoder and WindowsFixture"]
fn real_visual_batch_takeover() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../build")
        .canonicalize()
        .unwrap();
    let exe = env::var_os("GSH_TEST_LIVE")
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("llama-b13368/gsh-live.exe"));
    let mut engine = real_test_model(&exe, &dir);
    assert!(engine.capabilities.twin_protocol >= 3);
    // This fixture exercises the legacy in-batch listener explicitly.
    engine.capabilities.twin_protocol = 3;
    engine.set_tool_defs(&tools(false, true, true));
    engine.prime(true, true, HELP_WORKER).unwrap();
    let mut results = Vec::new();
    // Counterbalance order: the decoder and sampler are reused across
    // delegations, so a second-trial effect could mimic visual discrimination.
    for change in ["hide", "advance", "advance", "hide"] {
        let mut receiver = Command::new(dir.join("windows-receiver.exe"))
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(receiver.stdout.take().unwrap()).lines();
        let window = lines.next().unwrap().unwrap().parse::<u64>().unwrap();
        let mut input = receiver.stdin.take().unwrap();
        let mut command = |line: &str| {
            writeln!(input, "{line}").unwrap();
            lines.next().unwrap().unwrap()
        };
        let client = Arc::new(GshClient::new(ClientConfig {
            helper_home: Some(dir.join("windows")),
            action_animations: false,
            ..Default::default()
        }));
        let cancel = AtomicBool::new(false);
        let view = client
            .call(
                "vision",
                json!({"action":"connect","pid":receiver.id(),"window":window}),
                &cancel,
            )
            .unwrap();
        assert_eq!(view.data["connected"], true, "{}", view.data);
        engine.state.lock().unwrap().last_tool_image_id =
            view.data["imageID"].as_str().map(str::to_owned);
        assert_eq!(command("trace"), "ready");
        let mut rt = TurnRuntime::default();
        let mut sink = Fixture {
            client: client.clone(),
            command: &mut command,
            change,
            cancel: &cancel,
            reads: 0,
            sent: false,
        };
        let task = HiveTask {
            root: r#"While the top right rectangle is blue, call the tool named screen with this exact argument object as one batch:
{"via":"window","actions":[{"op":"key","key":"KeyA"},{"op":"wait","ms":4000},{"op":"key","key":"KeyB"}]}
If the rectangle turns red during the wait, immediately interrupt the batch. Never press KeyB on red. Other changes do not matter. Do not repeat any keys. Report the result."#,
            ..Default::default()
        };
        let (summary, _) = engine
            .run_worker_subtask(
                &task,
                Some(view.png.as_ref().unwrap()),
                &cancel,
                &mut sink,
                0,
                &mut UsageStats::default(),
                &mut rt,
            )
            .unwrap();
        let events: Vec<Value> = serde_json::from_str(&command("events")).unwrap();
        let keys: Vec<u64> = events
            .iter()
            .filter(|e| e[0] == 0x100)
            .map(|e| e[1].as_u64().unwrap())
            .collect();
        println!(
            "{change} actual keys {keys:?}, stop={}",
            summary["workerStop"]
        );
        for m in &rt.decoding {
            println!(
                "{} {:?} {:.0}ms reused={} context={} generation={}",
                m.kind,
                m.slot,
                m.ms,
                m.reused_tokens,
                m.context,
                json!([
                    m.twin.as_ref().unwrap()["generation"],
                    m.output_tokens,
                    m.twin.as_ref().unwrap()["finalCheck"]
                ])
            );
        }
        assert_eq!(
            serde_json::from_str::<Value>(&command("stats")).unwrap()["foreground"],
            false
        );
        client.close();
        drop(input);
        assert!(receiver.wait().unwrap().success());
        results.push((change, keys, rt, summary));
    }
    engine.close();
    for (change, keys, rt, report) in results {
        assert_eq!(report["workerStop"], "END", "{change}");
        assert!(rt
            .decoding
            .iter()
            .any(|m| m.slot.as_deref() == Some("listener")));
        let transfer = report["handovers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["phase"] == "batch");
        if change == "hide" {
            assert_eq!(keys, [65, 66]);
            assert!(transfer.is_none());
        } else {
            assert_eq!(keys, [65]);
            let last = transfer.expect("missing in-batch transfer");
            assert_eq!(last["reconcile"]["lastInput"]["done"], 1);
            assert!(rt.decoding.windows(2).any(|m| m[0].kind == "TAKE"
                && m[0].slot.as_deref() == Some("listener")
                && m[1].reused_tokens + last["prunedTokens"].as_u64().unwrap() == m[0].context
                && m[1].twin.as_ref().unwrap()["executorSlot"]
                    != m[0].twin.as_ref().unwrap()["executorSlot"]));
        }
    }
}
