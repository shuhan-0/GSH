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
        action_view: Option<stream::ActionView>,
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
        let frames = if let Some(view) = &action_view {
            view.media(
                std::mem::take(&mut prefix),
                &format!("{data}\n"),
                self.capabilities.video_pairs,
            )
        } else if let Some(v) = video {
            if name == "route" {
                v.model_media(std::mem::take(&mut prefix), self.capabilities.video_pairs)
            } else {
                v.current(std::mem::take(&mut prefix))
            }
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
        let mut after = if name == "control" || action_view.is_some() {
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
    Packet {
        op: 1,
        seq,
        arg: 2,
        frames: vec![frame],
        after,
    }
}

impl LiveModel {
    pub(super) fn propose_point(
        &self,
        packet: &Packet,
        task: &str,
    ) -> Option<mpsc::Receiver<Proposal>> {
        let worker = self.owl.as_ref()?.clone();
        if worker.is_busy() || self.has_steers() {
            return None;
        }
        let mut frame = packet.frames.last()?.clone();
        if frame.kind != MEDIA_IMAGE && !frame.is_video() {
            return None;
        }
        let image_id = self.state.lock().unwrap().last_consumed_frame_key.clone();
        frame.text = USER.into();
        let after=format!("\n定位任务中的目标物体或控件。{}\n只输出目标中心点坐标x,y，图像左上角(0,0)，右下角(1000,1000)。找不到目标时输出 NONE。{END}{ASSISTANT}",safe(task));
        let (tx, rx) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut text = String::new();
            let pkt = Packet {
                op: 1,
                seq: 0,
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
        });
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
        if args.get("op").and_then(Value::as_str) != Some("click") {
            return false;
        }
        let (Some(qx), Some(qy)) = (
            args.get("x").and_then(Value::as_u64),
            args.get("y").and_then(Value::as_u64),
        ) else {
            return false;
        };
        if !same_click([qx, qy], [x, y]) {
            return false;
        }
        args.insert("x".into(), json!(x));
        args.insert("y".into(), json!(y));
        true
    }
}

// Same-frame model proposals can straddle a single rounding boundary.
// Never turn invalid coordinates or a different target into a valid click.
fn same_click(queen: [u64; 2], worker: [u64; 2]) -> bool {
    (0..2).all(|i| queen[i].max(worker[i]) <= 1000 && queen[i].abs_diff(worker[i]) <= 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_agreement_is_limited_to_one_grid_step_per_axis() {
        assert!(same_click([0, 1000], [1, 999]));
        assert!(!same_click([240, 350], [242, 350]));
        assert!(!same_click([240, 350], [240, 348]));
        assert!(!same_click([1001, 0], [1000, 0]));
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
