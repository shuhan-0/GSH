//! Real worker + decoder + nonactivating WindowsFixture.cs. The sink permits
//! only the requested directed background batch on the test's own window.
use super::*;
use gsh_core::{
    client::ClientConfig,
    mcp::{execute_worker_tool_call, tools},
};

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
            || (tool == "screen" && !sends_input(tool, args.as_object().unwrap()) && args.get("actions").is_none())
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
        if tools(false, true, true).iter().any(|def| def["name"] == tool
            && gsh_core::mcp::validate_schema(&args, &def["inputSchema"], "arguments").is_err()) {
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
