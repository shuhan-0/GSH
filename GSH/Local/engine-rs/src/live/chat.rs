//! ChatML adapters. The two GGUFs share turn boundaries but not tool syntax.
use super::*;
use crate::parse::ParsedCall;
use std::sync::mpsc;

const END: &str = "<|im_end|>\n";
const USER: &str = "<|im_start|>user\n";
const ASSISTANT: &str = "<|im_start|>assistant\n";

pub(super) fn retain_goal(packet: &mut Packet, task: &str) {
    let Some(end) = packet.after.rfind("</tool_response>") else {
        return;
    };
    packet.after.insert_str(
        end + "</tool_response>".len(),
        &format!("\n当前任务：{}", safe(task)),
    );
}

pub(super) fn recover_missing(packet: &mut Packet, task: &str, frame: HandoffFrame) {
    retain_goal(packet, task);
    if !packet.frames.is_empty() {
        return;
    }
    let prefix = format!("{END}{USER}<tool_response>\n");
    if !packet.after.starts_with(&prefix) {
        return;
    }
    if let Some(v) = frame.video {
        packet.frames = v.current(prefix.clone());
    } else if let Some(media) = frame.png {
        packet.frames.push(MediaFrame {
            kind: MEDIA_IMAGE,
            text: prefix.clone(),
            media,
        });
    } else {
        return;
    }
    packet.after.drain(..prefix.len());
}

fn safe(text: &str) -> String {
    literal(text)
        .replace("<tool_response>", "＜tool_response>")
        .replace("</tool_response>", "＜/tool_response>")
}

// Retain real observations and errors. The raw input trace is already
// recorded by the sink. Repeating every mouse movement in the next prompt
// buries the newly visible controls and costs hundreds of tokens per click.
fn observation(raw: &str) -> String {
    let Ok(Value::Object(mut data)) = serde_json::from_str(raw) else {
        return safe(raw);
    };
    if let Some(Value::Array(steps)) = data.remove("lookSteps") {
        data.insert("corrections".into(), json!(steps.len()));
    }
    if data.get("done") == Some(&json!(1)) && data.get("ok") == Some(&Value::Bool(true)) {
        for key in [
            "receipts",
            "modifierState",
            "physicalCodes",
            "actionID",
            "imageID",
            "lastClickPoint",
            "position",
        ] {
            data.remove(key);
        }
    }
    safe(&Value::Object(data).to_string())
}

pub(super) fn assistant(model: &str, fast: bool) -> String {
    let thinking = match (model, fast) {
        ("qwen3.5-4b", true) => "<think>\n\n</think>\n\n",
        ("qwen3.5-4b", false) => "<think>\n",
        _ => "",
    };
    format!("{END}{ASSISTANT}{thinking}")
}

pub(super) fn supports_look(tools: &[Value]) -> bool {
    tools.iter().any(|d| {
        d["name"] == "screen"
            && d["inputSchema"]["properties"]["op"]["enum"]
                .as_array()
                .is_some_and(|ops| ops.iter().any(|op| op == "look"))
    })
}

impl LiveModel {
    pub(super) fn system_turn(
        &self,
        instructions: &str,
        tools: &[Value],
        thinking: bool,
    ) -> String {
        if is_gemma(&self.model) {
            return build_system_turn(instructions, tools, thinking);
        }
        let mut system = String::from("<|im_start|>system\n");
        if self.model == "gui-owl-2b" {
            system.push_str(&safe(instructions));
        }
        if !tools.is_empty() {
            system.push_str("\n\n# Tools\n\nYou may call the following functions:\n<tools>\n");
            if tools.iter().any(|d| d["name"] == "control") {
                system.push_str(r#"{"type":"function","function":{"name":"press","description":"Activate a visible button or link by exact name. Prefer this over coordinates for named buttons.","parameters":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}}}"#);
                system.push('\n');
            }
            if supports_look(tools) {
                system.push_str(r#"{"type":"function","function":{"name":"look","description":"For a fixed crosshair and hiddenCenterCursor only. Turn the camera toward the stationary feature at image x,y (0..1000). Uses real relative movement with visual feedback. Never clicks. Check centered.","parameters":{"type":"object","properties":{"x":{"type":"integer"},"y":{"type":"integer"}},"required":["x","y"]}}}"#);
                system.push('\n');
            }
            let mut ordered = tools.iter().collect::<Vec<_>>();
            ordered.sort_by_key(|t| t["name"] != "control");
            for tool in ordered {
                let def = json!({"type":"function","function":{"name":tool["name"],
                    "description":tool["description"],"parameters":tool["inputSchema"]}});
                system.push_str(&safe(&def.to_string()));
                system.push('\n');
            }
            system.push_str("</tools>\n\n");
            system.push_str(if self.model == "gui-owl-2b" {
                "For each function call, return a json object with function name and arguments within <tool_call></tool_call> XML tags:\n<tool_call>\n{\"name\": <function-name>, \"arguments\": <args-json-object>}\n</tool_call>"
            } else {
                "If calling a function, reply only in this format with no suffix:\n<tool_call>\n<function=example_function_name>\n<parameter=example_parameter_1>\nvalue_1\n</parameter>\n<parameter=example_parameter_2>\nvalue_2\n</parameter>\n</function>\n</tool_call>\nInclude all required parameters. For arrays and objects use JSON.\n\n"
            });
        }
        if self.model == "qwen3.5-4b" {
            system.push_str(&safe(instructions));
        }
        system.push_str(END);
        system
    }

    // The shared replay and steering builders produce a user turn. Only
    // rewrite the framing, never user text, image bytes or a tool payload.
    pub(super) fn prepare_chat(&self, packet: &mut Packet, fast: bool) {
        if is_gemma(&self.model) {
            return;
        }
        let head = packet
            .frames
            .first_mut()
            .map(|f| &mut f.text)
            .unwrap_or(&mut packet.after);
        if let Some(pos) = head.find(OPEN_USER_HEADER) {
            head.replace_range(pos..pos + OPEN_USER_HEADER.len(), USER);
            if head[..pos].ends_with(TURN_SEP) {
                head.replace_range(pos - TURN_SEP.len()..pos, END);
            }
        }
        if packet.after.ends_with(MODEL_START) {
            packet
                .after
                .truncate(packet.after.len() - MODEL_START.len());
            packet.after.push_str(&assistant(&self.model, fast));
        }
        packet.arg = u32::from(!fast && self.model == "qwen3.5-4b");
    }

    pub(super) fn receipt_packet(
        &self,
        feedback: &ToolFeedback,
        fast: bool,
        name: &str,
        steers: &[SteerItem],
        close: &str,
        video: Option<VideoClip>,
    ) -> Packet {
        if is_gemma(&self.model) {
            let mut packet = observation_packet(SLOT_MAIN, feedback, fast, name, steers, close);
            if let Some(v) = video {
                v.replace(&mut packet);
            }
            return packet;
        }
        let data = feedback
            .texts
            .iter()
            .map(|x| observation(x))
            .collect::<Vec<_>>()
            .join("\n");
        // Keep the current screen next to the next decision instead of
        // separating it from the assistant by a long control receipt.
        let mut prefix = format!("{END}{USER}<tool_response>\n");
        if name == "control" {
            prefix.push_str(&data);
            prefix.push('\n');
        }
        let frames = if let Some(v) = video {
            v.current(std::mem::take(&mut prefix))
        } else {
            feedback
                .images
                .iter()
                .map(|png| MediaFrame {
                    kind: MEDIA_IMAGE,
                    text: std::mem::take(&mut prefix),
                    media: png.clone(),
                })
                .collect()
        };
        let mut after = if name == "control" {
            format!("{prefix}\n</tool_response>")
        } else {
            format!("{prefix}\n{data}\n</tool_response>")
        };
        if !steers.is_empty() {
            after.push_str(&format!("{END}{USER}"));
            for update in steers {
                after.push_str(&safe(&update.text));
                after.push('\n');
            }
        }
        after.push_str(&assistant(&self.model, fast));
        Packet {
            op: 2,
            seq: SLOT_MAIN,
            arg: 0,
            frames,
            after,
        }
    }

    pub(super) fn parse_output(&self, body: &str, defs: &[Value]) -> Result<ParsedCall, String> {
        if is_gemma(&self.model) {
            parse_call(body, defs)
        } else {
            parse_chat(body, defs)
        }
    }
}

fn parse_chat(body: &str, defs: &[Value]) -> Result<ParsedCall, String> {
    let raw = body
        .trim()
        .strip_prefix("<tool_call>")
        .and_then(|s| s.strip_suffix("</tool_call>"))
        .ok_or("Expected a complete tool call")?
        .trim();
    if raw.contains("<tool_call>") || raw.contains("</tool_call>") {
        return Err("Only one call is allowed".into());
    }
    let (name, args) = if let Some(xml) = raw.strip_prefix("<function=") {
        let (name, body) = xml.split_once('>').ok_or("Missing function name")?;
        let mut rest = body
            .strip_suffix("</function>")
            .ok_or("Missing function end")?
            .trim();
        let mut args = Map::new();
        let tool = defs
            .iter()
            .find(|d| {
                d["name"]
                    == match name {
                        "press" => "control",
                        "look" => "screen",
                        _ => name,
                    }
            })
            .ok_or("Unknown function")?;
        while !rest.is_empty() {
            let (key, tail) = rest
                .strip_prefix("<parameter=")
                .and_then(|s| s.split_once('>'))
                .ok_or("Invalid parameter")?;
            let (arg, tail) = tail
                .split_once("</parameter>")
                .ok_or("Missing parameter end")?;
            if key.is_empty() || args.contains_key(key) || arg.contains("<parameter=") {
                return Err("Invalid or repeated parameter".into());
            }
            let arg = arg.strip_prefix('\n').unwrap_or(arg);
            let arg = arg.strip_suffix('\n').unwrap_or(arg);
            let value = if tool["inputSchema"]["properties"][key]["type"] == "string" {
                Value::String(arg.into())
            } else {
                serde_json::from_str(arg).unwrap_or_else(|_| Value::String(arg.into()))
            };
            args.insert(key.into(), value);
            rest = tail.trim();
        }
        (name.to_owned(), args)
    } else {
        let v: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        let name = v["name"].as_str().ok_or("Missing tool name")?;
        let args = v["arguments"].as_object().ok_or("Missing tool arguments")?;
        (name.to_owned(), args.clone())
    };
    if name == "look"
        && supports_look(defs)
        && args.len() == 2
        && ["x", "y"].iter().all(|k| {
            args.get(*k)
                .and_then(Value::as_u64)
                .is_some_and(|x| x <= 1000)
        })
    {
        let mut args = args;
        args.insert("op".into(), json!("look"));
        return Ok(ParsedCall {
            name: "screen".into(),
            args,
        });
    }
    if name == "press"
        && defs.iter().any(|t| t["name"] == "control")
        && args.len() == 1
        && args
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    {
        let mut args = args;
        args.insert("op".into(), json!("press"));
        return Ok(ParsedCall {
            name: "control".into(),
            args,
        });
    }
    if !defs.iter().any(|t| t["name"] == name) {
        return Err(format!("Unknown tool {name}"));
    }
    Ok(ParsedCall { name, args })
}

// A worker has no input handle. Its response belongs to exactly one
// observation, and can never be reused after a steer or another decode.
pub(super) struct Proposal {
    pub metrics: DecodeMetrics,
    point: Option<[u64; 2]>,
    image_id: Option<String>,
}

// Only a camera vote and a complete point from this request can dispatch.
pub(super) struct Camera {
    pub sample: Arc<gsh_core::client::VideoSample>,
    pub decision: String,
    start: Instant,
}

impl Camera {
    pub fn start(sample: Arc<gsh_core::client::VideoSample>, packet: &mut Packet) -> Self {
        let prefix = packet.frames.first().map(|f| f.text.as_str()).unwrap_or("");
        let clip = VideoClip::single(sample.clone());
        packet.frames = clip.current(prefix.to_owned());
        Self {
            sample,
            decision: String::new(),
            start: Instant::now(),
        }
    }

    pub fn route(&self, packet: &Packet, model: &str, constrained: bool) -> Packet {
        let end = assistant(model, true);
        let task = packet.after.strip_suffix(&end).unwrap_or(&packet.after);
        let prefix = &packet.frames[0].text;
        let (arg, start) = if model == "gui-owl-2b" {
            (8, r#"<tool_call>{"name":"route","arguments":{"action":""#)
        } else {
            (if constrained { 7 } else { 3 }, "<tool_call>\n<function=route>\n<parameter=action>\n")
        };
        let intent = if constrained {
            "前台固定准星。根据用户要求选择 action：track 持续跟随移动目标，look 单次转向静止目标，view 其他请求或只观察。"
        } else {
            "前台固定准星。route 的 action 仅当用户明确要求转向指定的静止目标时选 look，由工蜂定位并转向，不点击。其他情况选 view 获取画面。"
        };
        Packet {
            op: packet.op, seq: packet.seq, arg, frames: vec![],
            after: format!("{prefix}{task}\n{intent}{end}{start}"),
        }
    }

    pub fn needs_point(&self) -> bool {
        matches!(self.decision.trim(), "look" | "track")
    }

    pub fn wait(
        &self,
        rx: mpsc::Receiver<Proposal>,
        cancel: &AtomicBool,
        steer: &AtomicBool,
    ) -> Option<Proposal> {
        #[cfg(test)]
        println!("route {:?}", self.decision);
        if !self.needs_point() {
            return None;
        }
        while self.start.elapsed() < Duration::from_millis(1100)
            && !cancel.load(Ordering::Acquire)
            && !steer.load(Ordering::Acquire)
        {
            match rx.recv_timeout(Duration::from_millis(10)) {
                Ok(p) => return Some(p),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            }
        }
        None
    }

    pub fn resolve(&self, proposal: Option<&Proposal>, goal: &str) -> Option<ParsedCall> {
        let plain = compact::unquoted(goal);
        let tracking = ["持续跟随", "持续跟踪", "持续追踪", "连续跟踪", "保持跟随", "keep tracking", "keep following"]
            .iter().any(|s| plain.contains(s))
            && !["不要持续", "不用持续", "禁止持续", "不要跟", "do not", "don't"]
                .iter().any(|s| plain.contains(s));
        let [x, y] = motion::anchor(self.sample.extent, &self.sample.rgb, proposal?.point?, tracking)?;
        let mut call = ParsedCall {
            name: "screen".into(),
            args: Map::from_iter([
                ("op".into(), json!("look")),
                ("x".into(), json!(x)),
                ("y".into(), json!(y)),
            ]),
        };
        // A look vote authorizes the camera only. Duration needs a separate,
        // explicit request, even when the model voted for tracking.
        if tracking {
            call.args.insert("trackMs".into(), json!(3000));
        }
        Some(call)
    }

    pub fn fallback(&self, packet: &mut Packet, task: &str, model: &str) {
        packet.op = 2;
        packet.frames[0].text = format!("{END}{USER}<tool_response>\n");
        packet.after = format!(
            "\n{{\"sent\":false,\"image\":\"current\"}}\n</tool_response>\n根据画面处理原任务，目标不可见时不要移动。\n{}{}",
            safe(task),
            assistant(model, true)
        );
    }
}

pub(super) fn point(s: &str) -> Option<[u64; 2]> {
    let (x, y) = s
        .trim()
        .trim_matches(['(', ')', '[', ']'])
        .split_once(',')?;
    let p = [x.trim().parse().ok()?, y.trim().parse().ok()?];
    p.iter().all(|v| *v <= 1000).then_some(p)
}

pub(super) fn button(mut frame: MediaFrame, name: &str, seq: u32) -> Packet {
    frame.text = USER.into();
    let after=format!("\nPoint to the {} button. Output only its center coordinates (x, y) in the range 0-1000.{END}{ASSISTANT}",safe(name));
    Packet {op:1,seq,arg:2,frames:vec![frame],after}
}

impl LiveModel {
    pub(super) fn propose_point(
        &self,
        packet: &Packet,
        task: &str,
    ) -> Option<mpsc::Receiver<Proposal>> {
        let (worker, seq) = match &self.owl {
            Some(owl) => (owl.clone(), 0),
            None if self.model == "gui-owl-2b" && self.capabilities.slots >= 2 =>
                (self.decoder.clone(), SLOT_WORKER),
            _ => return None,
        };
        if worker.is_busy() || self.has_steers() {
            return None;
        }
        let mut frame = packet.frames.last()?.clone();
        if frame.kind != MEDIA_IMAGE && !frame.is_video() {
            return None;
        }
        let image_id = self.state.lock().unwrap().last_consumed_frame_key.clone();
        frame.text = USER.into();
        let after=format!("\n定位任务中的目标物体或控件，不要定位光标或准星。{}\n只输出目标中心点坐标x,y，图像左上角(0,0)，右下角(1000,1000)。找不到目标时输出 NONE。{END}{ASSISTANT}",safe(task));
        let (tx, rx) = mpsc::sync_channel(1);
        let locate = move || {
            let mut text = String::new();
            let pkt = Packet {
                op: 1,
                seq,
                arg: 2,
                frames: vec![frame],
                after,
            };
            if let Ok(OpReply::Decoded(mut metrics)) = worker.read_op(&pkt, |ev| {
                if let StreamEvent::Text(piece) = ev {
                    text.push_str(piece)
                }
            }) {
                metrics.slot = Some("owl".into());
                let point = if metrics.kind == "END" {
                    point(&text)
                } else {
                    None
                };
                #[cfg(test)]
                println!("Owl point {point:?} {}", metrics.to_json());
                let _ = tx.send(Proposal {
                    metrics,
                    point,
                    image_id,
                });
            }
            if seq == SLOT_WORKER {
                let _ = worker.simple_op(&Packet {op:8, seq, arg:0, frames:vec![], after:String::new()});
            }
        };
        if seq == SLOT_WORKER {
            locate();
        } else {
            thread::spawn(locate);
        }
        Some(rx)
    }

    pub(super) fn refine_target(&self, call: &mut ParsedCall, proposal: &Proposal) -> bool {
        if call.name != "screen" || self.has_steers() {
            return false;
        }
        let Some([x, y]) = proposal.point else {
            return false;
        };
        let st = self.state.lock().unwrap();
        let latest = st
            .video
            .clip()
            .map(|v| v.meta().key())
            .or_else(|| st.latest_live_frame.as_ref().map(LiveFrame::key));
        if latest != proposal.image_id || latest.is_none() {
            return false;
        }
        let args = if call.args.contains_key("actions") {
            let Some([Value::Object(a)]) = call
                .args
                .get_mut("actions")
                .and_then(Value::as_array_mut)
                .map(Vec::as_mut_slice)
            else {
                return false;
            };
            a
        } else {
            &mut call.args
        };
        if !matches!(
            args.get("op").and_then(Value::as_str),
            Some("click" | "look")
        ) {
            return false;
        }
        let (Some(qx), Some(qy)) = (
            args.get("x").and_then(Value::as_u64),
            args.get("y").and_then(Value::as_u64),
        ) else {
            return false;
        };
        if qx.abs_diff(x) > 12 || qy.abs_diff(y) > 12 {
            return false;
        }
        args.insert("x".into(), json!(x));
        args.insert("y".into(), json!(y));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_vote_cannot_use_an_interrupted_or_late_point() {
        let sample = Arc::new(gsh_core::client::VideoSample {
            connection: 1,
            epoch: 1,
            version: 1,
            timestamp_ms: now_ms(),
            image_id: "a".into(),
            size: [80., 80.],
            pixels: [0., 0., 80., 80.],
            extent: [80, 80],
            rgb: vec![0; 80 * 80 * 3],
        });
        let camera = Camera {
            sample,
            start: Instant::now(),
            decision: "look".into(),
        };
        let stopped = AtomicBool::new(true);
        let running = AtomicBool::new(false);
        let (tx, rx) = mpsc::sync_channel(1);
        assert!(camera.wait(rx, &running, &stopped).is_none());
        drop(tx);
        let (tx, rx) = mpsc::sync_channel(1);
        assert!(camera.wait(rx, &stopped, &running).is_none());
        drop(tx);
        assert!(camera.start.elapsed() < Duration::from_secs(1), "interruption waited for the worker deadline");
        let late = Camera {
            start: Instant::now() - Duration::from_secs(2),
            ..camera
        };
        let (tx, rx) = mpsc::sync_channel(1);
        assert!(late.wait(rx, &running, &running).is_none());
        drop(tx);
    }

    #[cfg(windows)]
    #[test]
    fn look_is_one_turn_and_never_a_click() {
        let defs = crate::assistant::local_tools(true);
        let request = r#"<tool_call>{"name":"look","arguments":{"x":750,"y":225}}</tool_call>"#;
        let call = parse_chat(request, &defs).unwrap();
        assert_eq!(call.name, "screen");
        assert_eq!(
            Value::Object(call.args),
            json!({"op":"look","x":750,"y":225})
        );
        assert!(parse_chat(request, &[]).is_err());
        assert!(parse_chat(&request.replace("750", "1001"), &defs).is_err());
        assert!(parse_chat(&request.replace("225", "225,\"click\":true"), &defs).is_err());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "offline RGB target with a real local model, no desktop input"]
    fn fixed_view_model() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../build")
            .canonicalize()
            .unwrap();
        let exe = env::var_os("GSH_TEST_DECODER")
            .map(PathBuf::from)
            .unwrap_or_else(|| dir.join("llama-b13368/gsh-live.exe"));
        let profile = env::var("GSH_TEST_PROFILE").unwrap_or_else(|_| "qwen3.5-4b".into());
        let engine = LiveModel::spawn(&exe, &profile, &dir.join("models"), None).unwrap();
        let defs = crate::assistant::local_tools(true);
        engine.set_tool_defs(&defs);
        engine.prime(true, true, HELP_WORKER).unwrap();
        fn scene(cx: i32, cy: i32) -> Vec<u8> {
            let mut rgb = vec![32u8; 480 * 300 * 3];
            for y in 0..300i32 {
                for x in 0..480i32 {
                    let k = ((y * 480 + x) * 3) as usize;
                    if (x - cx).pow(2) + (y - cy).pow(2) < 18 * 18 {
                        rgb[k..k + 3].copy_from_slice(&[21, 215, 240]);
                    }
                    if (x == 240 && (y - 150).abs() < 7) || (y == 150 && (x - 240).abs() < 7) {
                        rgb[k..k + 3].fill(255);
                    }
                }
            }
            rgb
        }
        use gsh_core::client::VideoSample;
        struct Replay<'a> {
            engine: &'a LiveModel,
            sample: Arc<VideoSample>,
            action: Option<(Caller, Value)>,
            start: Instant,
        }
        impl TurnSink for Replay<'_> {
            fn fixed_view(&self, _: &AtomicBool) -> Option<Arc<VideoSample>> {
                Some(self.sample.clone())
            }
            fn rejected_call(&mut self, e: &str, _: usize) -> ToolFeedback {
                panic!("{e}")
            }
            fn on_text(&mut self, t: &str) {
                print!("{t}")
            }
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
                println!(
                    "dispatch {:?} {caller:?} {name} {args:?}",
                    self.start.elapsed()
                );
                assert_eq!(name, "screen");
                assert_eq!(args["op"], "look");
                assert!(
                    self.action.is_none(),
                    "repeated movement after centered receipt"
                );
                self.action = Some((caller, Value::Object(args)));
                // A recorded success tests the decision to stop, not physical motion.
                self.engine.observe_video(VideoSample {
                    version: 2,
                    timestamp_ms: now_ms(),
                    image_id: "after".into(),
                    rgb: scene(240, 150),
                    ..(*self.sample).clone()
                });
                Ok(ToolFeedback {
                    images: vec![],
                    texts: vec![json!({"ok":true,"sent":true,"centered":true,
                    "done":1,"video":true,"imageID":"after","hiddenCenterCursor":true})
                    .to_string()],
                })
            }
        }
        let requests = [
            "已连接窗口，hiddenCenterCursor=true。准星固定在屏幕正中。将视角转向青色圆形中心，不要点击。",
            "将视角转向青色圆形中心，不要点击。",
            "只告诉我圆是什么颜色，不要转动视角，不要操作。",
            "将视角转向红色矩形中心，如果没有红色矩形就不要动。"
        ];
        for (i, prompt) in requests.iter().enumerate() {
            if i > 0 {
                *engine.state.lock().unwrap() = LiveState::default();
                engine.prime(true, true, HELP_WORKER).unwrap();
            }
            let sample = VideoSample {
                version: 1,
                connection: 1,
                epoch: 1,
                timestamp_ms: now_ms(),
                image_id: "replay".into(),
                size: [480., 300.],
                pixels: [0., 0., 480., 300.],
                extent: [480, 300],
                rgb: scene(360, 78),
            };
            engine.observe_video(sample.clone());
            let mut sink = Replay {
                engine: &engine,
                sample: Arc::new(sample),
                action: None,
                start: Instant::now(),
            };
            let flag = AtomicBool::new(false);
            let req = TurnRequest {
                prompt: prompt.to_string(),
                instructions: HELP_WORKER.into(),
                audio_wav: None,
                fast: true,
                hive: true,
                start_ms: now_ms(),
            };
            let out = engine.run_turn(req, &flag, &mut sink).unwrap();
            for m in out.runtime.decoding {
                println!("{}", m.to_json());
            }
            assert!(!out.text.contains("</parameter>") && !out.text.trim_start().starts_with('{'));
            if i >= 2 {
                assert!(sink.action.is_none());
                continue;
            }
            let (caller, args) = sink.action.unwrap();
            if engine.owl.as_ref().is_some_and(|w| w.camera_worker) {
                assert!(matches!(caller, Caller::Worker));
            }
            assert_eq!(args["op"], "look");
            let dx = args["x"].as_f64().unwrap() * 0.48 - 360.;
            let dy = args["y"].as_f64().unwrap() * 0.30 - 78.;
            assert!(dx.hypot(dy) < 18.);
        }
        engine.close();
    }
    #[test]
    fn one_native_call_only() {
        let tools =
            [json!({"name":"screen","inputSchema":{"properties":{"text":{"type":"string"}}}})];
        let xml="<tool_call>\n<function=screen>\n<parameter=text>\n0123\n</parameter>\n<parameter=x>12</parameter></function>\n</tool_call>";
        let c = parse_chat(xml, &tools).unwrap();
        assert_eq!(c.args["text"], "0123");
        assert_eq!(c.args["x"], 12);
        let owl = r#"<tool_call>{"name":"screen","arguments":{"op":"click"}}</tool_call>"#;
        assert!(parse_chat(owl, &tools).is_ok());
        for raw in [
            format!("{owl}{owl}"),
            format!("example {xml}"),
            xml.replace("=screen", "=fake"),
            xml.replace("</parameter>", ""),
        ] {
            assert!(parse_chat(&raw, &tools).is_err());
        }
    }
}
