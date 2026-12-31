//! Pure-Rust local assistant state machine, display flow builder, and tool labeler.
//! Embeds `gsh-core` directly in-process — zero `node.exe` subprocess, zero base64 screenshot IPC.
use crate::{
    job::JobGroup,
    live::{
        input_effect_verified, model_files, Caller, LiveFrame, LiveModel, ToolFeedback, TurnRequest, TurnRuntime, TurnSink,
        TurnStepSummary, PROFILE_KEYS,
    },
    voice::{pcm16_to_wav, transcribe_audio},
    voice_lab,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use gsh_core::{
    client::{sends_input, ClientConfig, GshClient, LiveFrame as CoreLiveFrame, WorkerSubmission},
    mcp::{execute_tool_call, tools as gsh_tools},
};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    env,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering},
        mpsc::{sync_channel, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CHAT_PROMPT: &str =
    "You are GSH, a local assistant on the user's Windows PC. Reply naturally in the user's language.";
const OPERATE_PROMPT: &str = crate::live::HELP_WORKER;

pub(crate) fn local_tools(video:bool) -> Vec<Value> {
    let windows = cfg!(windows);
    let mut tools = gsh_tools(false,windows,windows);
    if windows && video {
        if let Some(vision) = tools.iter_mut().find(|t| t["name"] == "vision") {
            vision["inputSchema"]["properties"]["level"]["description"] = json!(
                "For view: 1 fast, 2 normal, 3 detail. Use 3 or rect for small targets, then 2. Also adjusts live video resolution when available."
            );
        }
    }
    tools
}

#[derive(Default)]
struct FailureHistory {
    last: Option<(String, String)>,
    count: usize,
}

#[cfg(test)]
#[test]
fn repeated_failure_retains_evidence_and_clears_on_a_normal_return() {
    let mut history = FailureHistory::default();
    let response = json!({"hint":"inspect", "done":1});
    let mut data = response.clone();
    history.observe("screen", Some("outside_webpage"), &mut data);
    assert_eq!(data, response);
    history.observe("screen", Some("outside_webpage"), &mut data);
    assert_eq!(data["consecutiveErrors"], 2);
    assert_eq!(data["done"], 1);
    assert_eq!(data["hint"], "inspect");
    history.observe("vision", None, &mut json!({}));
    let mut next = response.clone();
    history.observe("screen", Some("outside_webpage"), &mut next);
    assert_eq!(next, response);
}

impl FailureHistory {
    fn observe(&mut self, tool: &str, error: Option<&str>, data: &mut Value) {
        let Some(error) = error else {
            *self = Self::default();
            return;
        };
        let key = (tool.to_owned(), error.to_owned());
        if self.last.as_ref() != Some(&key) {
            self.last = Some(key);
            self.count = 0;
        }
        self.count += 1;
        if self.count > 1 && data.is_object() {
            data["consecutiveErrors"] = json!(self.count);
            data["recovery"] = json!("Same error again. Check the arguments or inspect the target another way. If blocked, report what remains.");
        }
    }
}

fn prompt_for(control: bool) -> &'static str {
    if control {
        OPERATE_PROMPT
    } else {
        CHAT_PROMPT
    }
}

// The shared vision schema also exposes read's top-level label fields.
// Only relocate an unambiguous, read-only elements filter. Leave conflicting
// forms intact for the normal tool validator.
fn element_filter_args(tool: &str, mut args: Map<String, Value>) -> Map<String, Value> {
    if tool == "vision" && args.get("action").and_then(Value::as_str) == Some("elements")
        && !["filter", "query", "within", "mode"].iter().any(|k| args.contains_key(*k))
    {
        let mut filter = Map::new();
        for key in ["contains", "role", "limit"] {
            if let Some(value) = args.remove(key) {
                filter.insert(key.into(), value);
            }
        }
        if !filter.is_empty() {
            args.insert("filter".into(), Value::Object(filter));
        }
    }
    args
}

// Only compare the position sampled at the final click. A later move in
// the same batch would make the comparison meaningless.
fn pointer_displaced(args: &Map<String, Value>, data: &Value) -> bool {
    let last = args.get("actions").and_then(Value::as_array)
        .and_then(|a| a.last()).and_then(Value::as_object).unwrap_or(args);
    if !last.contains_key("x") || !last.contains_key("y")
        || data["via"] != "system" || data["receipts"].as_array()
        .and_then(|r| r.last()).is_none_or(|r| r["op"] != "click") {
        return false;
    }
    (0..2).any(|i| {
        let (Some(requested), Some(reported), Some(span)) = (
            data["lastClickPoint"][i].as_i64(), data["position"][i].as_i64(),
            data["pixels"][i + 2].as_f64(),
        ) else { return false };
        // Both positions use the current crop's 0..1000 grid. Allow for
        // quantization of the grid and of the native cursor pixel.
        span > 0. && requested.abs_diff(reported) as f64 > 1. + 1000. / span
    })
}

pub(crate) fn add_observation_guidance(tool: &str, args: &Map<String, Value>, data: &mut Value, unverified: bool) {
    if !data.is_object() { return; }
    if unverified {
        data["inputEffect"] = json!("unverified");
        if tool == "screen" && pointer_displaced(args, data) {
            data["pointerDisplaced"] = json!(true);
            data["hint"] = json!("The cursor differs from lastClickPoint. Check the new frame. For a fixed crosshair, turn with screen op moveBy (dx right, dy down, negative left/up). Measure target shift after a small move. Align with the center before clicking without x,y.");
        }
    } else if tool == "vision" && args.get("action").and_then(Value::as_str) == Some("elements")
        && data["complete"] == true && data["items"].as_array().is_some_and(Vec::is_empty)
    {
        data["hint"] = json!("No matching accessibility labels. This is not OCR. Inspect the screenshot for visible targets, or use vision view to refresh. Do not search for the task instruction as a button name.");
    }
    if data["hiddenCenterCursor"] == true && !data["error"].is_string() && data["centered"] != true {
        data["cameraHint"] = json!("Hidden cursor at center. If the view turns around a fixed focus, use screen op look with target x,y alone. Inspect centered and the image before any other action. moveBy uses raw relative counts.");
    }
}

#[test]
fn visual_recovery_preserves_query_scope_and_dispatch_evidence() {
    let args = json!({"action":"elements","contains":"Quick start","role":"button","limit":3,"feedback":"both"});
    let normalized = element_filter_args("vision", args.as_object().unwrap().clone());
    assert_eq!(Value::Object(normalized.clone()), json!({"action":"elements","feedback":"both",
        "filter":{"contains":"Quick start","role":"button","limit":3}}));
    for other in [json!({"action":"read","contains":"A"}),
        json!({"action":"elements","filter":{"contains":"A"},"contains":"B"}),
        json!({"action":"elements","query":"A","contains":"B"})] {
        assert_eq!(Value::Object(element_filter_args("vision", other.as_object().unwrap().clone())), other);
    }
    let mut empty = json!({"complete":true,"items":[]});
    add_observation_guidance("vision", &normalized, &mut empty, false);
    assert!(empty["hint"].is_string());
    let mut receipt = json!({"result":"dispatched","observation":"pixels_changed","lastClickPoint":[120,450]});
    add_observation_guidance("screen", &Map::new(), &mut receipt, true);
    assert_eq!(receipt["inputEffect"], "unverified");
    assert_eq!(receipt["lastClickPoint"], json!([120,450]));
    let mut locked = json!({"via":"system","lastClickPoint":[482,208],"position":[500,500],
        "pixels":[0,0,2560,1440],"receipts":[{"op":"move"},{"op":"click"}]});
    let click = json!({"actions":[{"op":"click","x":482,"y":208}]});
    let args = click.as_object().unwrap();
    add_observation_guidance("screen", args, &mut locked, true);
    assert_eq!(locked["pointerDisplaced"], true);
    assert!(!pointer_displaced(&Map::new(), &locked));
    locked["position"] = json!([482,207]);
    assert!(!pointer_displaced(args, &locked));
    locked["position"] = json!([500,500]);
    locked["receipts"].as_array_mut().unwrap().push(json!({"op":"move"}));
    assert!(!pointer_displaced(args, &locked));
}

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

fn new_session_id() -> String {
    let ts = now_ms();
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("gsh-{}-{ts}-{seq}", std::process::id())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn op_label(op: &str) -> Option<&'static str> {
    match op {
        "windows" => Some("列出窗口"),
        "connect" => Some("连接窗口"),
        "launch" => Some("启动应用"),
        "browser" => Some("打开网页"),
        "view" => Some("查看画面"),
        "wait" => Some("等待画面"),
        "disconnect" => Some("断开窗口"),
        "context" => Some("读取窗口"),
        "elements" => Some("查看控件"),
        "status" => Some("检查连接"),
        "recall" => Some("回看记录"),
        "receipt" => Some("读取回执"),
        "audio" => Some("系统音频"),
        "press" => Some("点击控件"),
        "set" => Some("填写内容"),
        "check" => Some("切换勾选"),
        "reveal" => Some("定位控件"),
        "center" => Some("居中控件"),
        "read" => Some("读取内容"),
        "screen" => Some("查看画面"),
        "annotate" => Some("屏幕标注"),
        _ => None,
    }
}

fn extract_url_host(url: &str) -> Option<String> {
    let (_, after_scheme) = url.split_once("://")?;
    let authority = after_scheme.split(&['/', '?', '#'][..]).next()?;
    if authority.is_empty() {
        return None;
    }
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.is_empty() {
        return None;
    }
    Some(host_port.to_ascii_lowercase())
}

fn take_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn looks_like_question(text: &str) -> bool {
    let t = text.trim();
    t.ends_with('?')
        || t.ends_with('？')
        || t.contains("请问")
        || t.contains("需要确认")
        || t.contains("是否")
        || t.contains("要不要")
        || t.contains("你想")
}

fn normalize_voice_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Combine typed draft and speech once. Recording a sentence while the same
/// sentence is already in the draft must not feed it to the model twice.
fn combine_voice_text(draft: &str, transcript: &str) -> String {
    let draft = draft.trim();
    let transcript = transcript.trim();
    if draft.is_empty() {
        return transcript.to_string();
    }
    if transcript.is_empty() {
        return draft.to_string();
    }
    let d = normalize_voice_text(draft);
    let t = normalize_voice_text(transcript);
    if d == t {
        draft.to_string()
    } else {
        format!("{draft} {transcript}")
    }
}

#[test]
fn event_batches_distinguish_observation_from_dispatch() {
    let mut request = json!({"via":"window","actions":[{"op":"state"},{"op":"wait","ms":1}]});
    assert!(!sends_input("screen",request.as_object().unwrap()));
    request["actions"].as_array_mut().unwrap().push(json!({"op":"keyDown","key":"ShiftLeft"}));
    assert!(sends_input("screen",request.as_object().unwrap()));
}

// Keep the evidence paper trail useful to the model and to the UI without
// replaying a full accessibility tree into the next prompt.
fn compact_tool_evidence(tool: &str, args: &Map<String, Value>, data: &Value) -> Option<Value> {
    let mut out = Map::new();
    for key in [
        "pageTitle",
        "pageUrl",
        "source",
        "connected",
        "contentDetected",
        "complete",
        "matched",
        "omitted",
    ] {
        if let Some(value) = data.get(key).filter(|v| !v.is_null()) {
            out.insert(key.into(), value.clone());
        }
    }
    if tool == "vision" && matches!(args.get("action").and_then(Value::as_str), Some("elements")) {
        if let Some(items) = data.get("items").and_then(Value::as_array) {
            let compact: Vec<Value> = items.iter().take(8).cloned().collect();
            if !compact.is_empty() {
                out.insert("items".into(), Value::Array(compact));
            }
        }
    }
    if tool == "vision" && args.get("action").and_then(Value::as_str) == Some("context") {
        if let Some(rows) = data.get("rows").and_then(Value::as_array) {
            let compact: Vec<Value> = rows.iter().take(8).cloned().collect();
            if !compact.is_empty() {
                out.insert("rows".into(), Value::Array(compact));
            }
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

#[test]
fn dispatch_is_not_evidence_of_effect() {
    assert!(input_effect_verified(&json!({
        "result": "dispatched",
        "documentScroll": {"movedY": 616}
    })));
    assert!(!input_effect_verified(&json!({
        "result": "dispatched",
        "observation": "timeout"
    })));
    assert!(!input_effect_verified(&json!({
        "result": "dispatched", "observation": "pixels_changed"
    })));
    assert!(input_effect_verified(&json!({"result":"dispatched","valueMatched":true})));
    assert!(!input_effect_verified(&json!({"observation":"pixels_changed","valueMatched":false})));
    assert!(input_effect_verified(&json!({"ok":true,"checked":false,"result":"dispatched"})));
    assert!(!input_effect_verified(&json!({"ok":false,"checked":true,"error":"element_timeout"})));
    assert!(!input_effect_verified(&json!({"ok":true,"receipts":[{"checked":true},{"result":"dispatched"}]})));
}

/// Human-readable Chinese label for a tool call.
pub fn describe(tool: &str, args: &Map<String, Value>) -> String {
    if tool == "annotate" {
        if args.get("clear").and_then(Value::as_bool) == Some(true)
            && args.get("marks").and_then(Value::as_array).is_none_or(Vec::is_empty)
        {
            return "清除屏幕标注".into();
        }
        let summary: String = args
            .get("marks")
            .and_then(Value::as_array)
            .map(|marks| {
                marks
                    .iter()
                    .filter_map(|m| {
                        m.get("label")
                            .or_else(|| m.get("text"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .or_else(|| m.get("type").and_then(Value::as_str).filter(|s| !s.is_empty()))
                    })
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .unwrap_or_default();
        let has_question = args
            .get("marks")
            .and_then(Value::as_array)
            .is_some_and(|m| m.iter().any(|x| x["type"].as_str() == Some("question")));
        let has_reply = args
            .get("marks")
            .and_then(Value::as_array)
            .is_some_and(|m| m.iter().any(|x| x["type"].as_str() == Some("reply")));
        let head = if has_question {
            "屏幕提问"
        } else if has_reply {
            "屏幕回复"
        } else {
            "屏幕标注"
        };
        let clipped = take_chars(&summary, 80);
        return if clipped.is_empty() {
            head.into()
        } else {
            format!("{head} · {clipped}")
        };
    }
    if matches!(tool, "screen" | "control") {
        if let Some(actions) = args.get("actions").and_then(Value::as_array) {
            let label = if tool == "screen" { "键鼠操作" } else { "控件操作" };
            // The coordinator sees these labels too. Keep targets and click
            // points when an operation is wrapped in an actions array.
            let steps = actions.iter().take(6).filter_map(Value::as_object)
                .filter(|a| !a.contains_key("actions"))
                .map(|a| describe(tool, a)).collect::<Vec<_>>();
            if let [step] = steps.as_slice() {
                if actions.len() == 1 { return step.clone(); }
            }
            let ops = steps.join(" → ");
            return format!("{label} · {} 步（{}）", actions.len(), take_chars(&ops, 80));
        }
    }
    if tool == "screen" {
        let op = args.get("op").and_then(Value::as_str).unwrap_or("");
        return match op {
            "scroll" if args.contains_key("dy") => {
                let dy = args.get("dy").and_then(value_as_finite_f64).unwrap_or_default();
                let dir = if dy > 0.0 { "向下" } else if dy < 0.0 { "向上" } else { "" };
                format!("{dir}滚动 {}", dy.abs())
            }
            "click" if args.contains_key("x") && args.contains_key("y") =>
                format!("点击 ({}, {})", args["x"], args["y"]),
            "look" => format!("转动视角至 ({}, {})", args["x"], args["y"]),
            "moveBy" => format!("相对移动 ({}, {})", args["dx"], args["dy"]),
            "drag" => "拖动".into(),
            "type" => "输入文字".into(),
            "key" => format!("按键 {}", take_chars(args.get("key").and_then(Value::as_str).unwrap_or(""), 24)),
            "wait" => format!("等待 {} 毫秒", args.get("ms").and_then(Value::as_u64).unwrap_or(0)),
            _ => format!("键鼠操作 · {}", take_chars(op, 24)),
        };
    }
    let op = args
        .get("action")
        .or_else(|| args.get("op"))
        .and_then(Value::as_str)
        .unwrap_or(tool);
    let mut target = args
        .get("name")
        .or_else(|| args.get("app"))
        .or_else(|| args.get("query"))
        .or_else(|| args.get("contains"))
        .or_else(|| args.get("ref"))
        .and_then(|v| {
            if v.is_null() {
                None
            } else {
                Some(value_to_js_str(v))
            }
        })
        .unwrap_or_default();
    if op == "browser" {
        if let Some(url) = args.get("url").and_then(Value::as_str) {
            if let Some(host) = extract_url_host(url) {
                target = host;
            }
        }
    }
    let head = if tool == "control" && op == "wait" { "等待控件" } else { op_label(op).unwrap_or(tool) };
    let tail = take_chars(&target, 95);
    if tail.is_empty() {
        head.to_string()
    } else {
        format!("{head} · {tail}")
    }
}

fn value_as_finite_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn value_to_js_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

#[derive(Clone, Debug)]
pub struct StepRecord {
    pub label: String,
    pub tool: String,
    pub caller: Option<Caller>,
    pub unverified: bool,
    pub start: u64,
    pub elapsed: Option<u64>,
    pub offset: usize,
    pub ok: Option<bool>,
    pub image: Option<usize>,
    pub error: Option<String>,
    pub observation: Option<Value>,
}

impl StepRecord {
    fn to_flow_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("label".into(), json!(self.label));
        obj.insert("tool".into(), json!(self.tool));
        if let Some(caller) = self.caller {
            obj.insert("caller".into(), json!(match caller {
                Caller::Main => "main", Caller::Queen => "queen", Caller::Worker => "worker",
            }));
        }
        if self.unverified {
            obj.insert("inputEffect".into(), json!("unverified"));
        }
        obj.insert("start".into(), json!(self.start));
        if let Some(e) = self.elapsed {
            obj.insert("elapsed".into(), json!(e));
        }
        if let Some(ok) = self.ok {
            obj.insert("ok".into(), json!(ok));
        }
        if let Some(img) = self.image {
            obj.insert("image".into(), json!(img));
        }
        if let Some(ref err) = self.error {
            obj.insert("error".into(), json!(err));
        }
        if let Some(ref obs) = self.observation {
            obj.insert("observation".into(), obs.clone());
        }
        Value::Object(obj)
    }
}

#[derive(Clone, Debug)]
pub struct SteerRecord {
    pub text: String,
    pub offset: usize,
    pub at: u64,
    pub kind: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TurnRecord {
    pub prompt: String,
    pub final_reply: Option<String>,
    pub displayed_cards: Vec<Value>,
    pub start: u64,
    pub ready_ms: Option<u64>,
    pub first_token_ms: Option<u64>,
    pub first_decode_ms: Option<f64>,
    pub first_action_ms: Option<u64>,
    pub first_text_ms: Option<u64>,
    pub elapsed: Option<u64>,
    pub requests: Option<usize>,
    pub primed_tokens: Option<u64>,
    pub speculative_hit: bool,
    pub speculative_prefill_ms: Option<f64>,
    pub escalated: bool,
    pub hive_requested: bool,
    pub main_gsh_calls: u64,
    pub queen_gsh_calls: u64,
    pub worker_gsh_calls: u64,
    pub delegations: u64,
    pub tool_unverified: u64,
    pub tool_observed: u64,
    pub tool_errors: u64,
    pub pruned_images: u64,
    pub pruned_tokens: u64,
    pub compactions: u64,
    pub stopped: bool,
    pub error: Option<String>,
    pub generating: Option<(u64, String)>,
    pub text: String,
    pub steps: Vec<StepRecord>,
    pub steers: Vec<SteerRecord>,
    pub last_context: Option<u64>,
}

fn agent_path(hive_requested: bool, escalated: bool) -> &'static str {
    if escalated {
        "hive_escalated"
    } else if hive_requested {
        "hive_requested"
    } else {
        "single"
    }
}

#[cfg(test)]
#[test]
fn agent_path_distinguishes_request_from_actual_hive_escalation() {
    assert_eq!(agent_path(false, false), "single");
    assert_eq!(agent_path(true, false), "hive_requested");
    assert_eq!(agent_path(true, true), "hive_escalated");
}

/// Build the exact interleaved `flow` array expected by `view.rs` (`display()` parity).
pub fn build_flow(text: &str, steps: &[StepRecord], steers: &[SteerRecord]) -> Vec<Value> {
    enum Event<'a> {
        Step(usize, usize, &'a StepRecord),
        Steer(usize, usize, &'a SteerRecord),
    }
    impl Event<'_> {
        fn sort_key(&self) -> (usize, u64, usize) {
            match self {
                Event::Step(off, ord, step) => (*off, step.start, *ord),
                Event::Steer(off, ord, steer) => (*off, steer.at, *ord),
            }
        }
    }
    let mut events: Vec<Event<'_>> = Vec::with_capacity(steps.len() + steers.len());
    for (idx, s) in steps.iter().enumerate() {
        events.push(Event::Step(s.offset.min(text.len()), idx, s));
    }
    for (idx, st) in steers.iter().enumerate() {
        events.push(Event::Steer(st.offset.min(text.len()), steps.len() + idx, st));
    }
    events.sort_by_key(Event::sort_key);

    let mut flow = Vec::new();
    let mut offset = 0usize;
    let clamp_boundary = |mut idx: usize| {
        if idx > text.len() {
            idx = text.len();
        }
        while idx > 0 && !text.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    };

    for ev in events {
        let (target_raw, payload) = match ev {
            Event::Step(off, _, s) => (off, s.to_flow_json()),
            Event::Steer(off, _, st) => {
                let mut item = json!({ "steer": st.text });
                if let Some(kind) = &st.kind {
                    item["kind"] = json!(kind);
                }
                (off, item)
            }
        };
        let to = clamp_boundary(target_raw).max(offset);
        let part = text[offset..to].trim();
        if !part.is_empty() {
            flow.push(json!({ "text": part }));
        }
        offset = to;
        flow.push(payload);
    }
    let tail = text[offset..].trim();
    if !tail.is_empty() {
        flow.push(json!({ "text": tail }));
    }
    flow
}

impl TurnRecord {
    pub fn to_display_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("prompt".into(), json!(self.prompt));
        obj.insert("start".into(), json!(self.start));
        if let Some(v) = self.ready_ms {
            obj.insert("readyMs".into(), json!(v));
        }
        if let Some(v) = self.first_token_ms {
            obj.insert("firstTokenMs".into(), json!(v));
        }
        if let Some(v) = self.first_decode_ms {
            obj.insert("firstDecodeMs".into(), json!(v));
        }
        if let Some(v) = self.first_action_ms {
            obj.insert("firstActionMs".into(), json!(v));
        }
        if let Some(v) = self.first_text_ms {
            obj.insert("firstTextMs".into(), json!(v));
        }
        if let Some(v) = self.elapsed {
            obj.insert("elapsed".into(), json!(v));
        }
        if let Some(v) = self.requests {
            obj.insert("requests".into(), json!(v));
        }
        if let Some(v) = self.primed_tokens {
            obj.insert("primedTokens".into(), json!(v));
        }
        if self.speculative_hit {
            obj.insert("speculativeHit".into(), json!(true));
        }
        if let Some(v) = self.speculative_prefill_ms {
            obj.insert("speculativePrefillMs".into(), json!(v));
        }
        if self.escalated {
            obj.insert("escalated".into(), json!(true));
        }
        obj.insert(
            "agentPath".into(),
            json!(agent_path(self.hive_requested, self.escalated)),
        );
        obj.insert("mainGshCalls".into(), json!(self.main_gsh_calls));
        obj.insert("queenGshCalls".into(), json!(self.queen_gsh_calls));
        obj.insert("workerGshCalls".into(), json!(self.worker_gsh_calls));
        obj.insert("delegations".into(), json!(self.delegations));
        obj.insert("toolCalls".into(), json!(self.main_gsh_calls + self.queen_gsh_calls + self.worker_gsh_calls));
        obj.insert("toolUnverified".into(), json!(self.tool_unverified));
        obj.insert("toolObserved".into(), json!(self.tool_observed));
        obj.insert("toolErrors".into(), json!(self.tool_errors));
        if self.pruned_images > 0 {
            obj.insert("prunedImages".into(), json!(self.pruned_images));
            obj.insert("prunedTokens".into(), json!(self.pruned_tokens));
        }
        if self.compactions > 0 {
            obj.insert("compactions".into(), json!(self.compactions));
        }
        if self.stopped {
            obj.insert("stopped".into(), json!(true));
        }
        if let Some(ref e) = self.error {
            obj.insert("error".into(), json!(e));
        }
        if let Some((tokens, ref stage)) = self.generating {
            obj.insert("generating".into(), json!({ "tokens": tokens, "stage": stage }));
        }
        obj.insert("flow".into(), Value::Array(build_flow(&self.text, &self.steps, &self.steers)));
        if let Some(final_reply) = &self.final_reply {
            obj.insert("finalReply".into(), json!(final_reply));
        }
        if let Some(ctx) = self.last_context {
            obj.insert("context".into(), json!(ctx));
        }
        Value::Object(obj)
    }
}

#[derive(Clone, Debug)]
pub struct EnginePaths {
    pub runtime_root: PathBuf,
    pub live_exe: PathBuf,
    pub models_dir: PathBuf,
}

impl EnginePaths {
    pub fn from_runtime_root(home: &Path) -> Self {
        let root = home.join("runtime");
        let models_dir = env::var_os("GSH_MODELS")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let direct = home.join("models");
                if PROFILE_KEYS.iter().any(|name| Self::has_model(&direct, name)) {
                    direct
                } else {
                    home.join("../models")
                }
            });
        // The decoder runs in its own directory. Resolve relative overrides here.
        let models_dir = std::path::absolute(&models_dir).unwrap_or(models_dir);
        Self {
            live_exe: root.join("build").join("llama-b13368").join("gsh-live.exe"),
            runtime_root: root,
            models_dir,
        }
    }

    fn has_model(dir: &Path, name: &str) -> bool {
        model_files(name, dir).is_some_and(|files| files.iter().all(|f| f.is_file()))
    }

    pub fn discover_models(&self) -> Vec<String> {
        PROFILE_KEYS
            .iter()
            .filter(|&&k| Self::has_model(&self.models_dir, k))
            .map(|&s| s.to_string())
            .collect()
    }
}

#[derive(Clone)]
enum StepImage {
    Png(Vec<u8>),
    Video(Arc<gsh_core::client::VideoSample>),
}

struct AssistantState {
    id: String,
    models: Vec<String>,
    model: String,
    control: bool,
    fast: bool,
    live: bool,
    stream: bool,
    hive: bool,
    animations: bool,
    annotated: bool,
    warming: bool,
    warm_ms: Option<u64>,
    warm_error: Option<String>,
    voice_status: Option<String>,
    voice_lab: Option<Value>,
    capabilities: Option<Value>,
    runtime: Option<Value>,
    live_stream: Option<Value>,
    usage: Option<Value>,
    phase: String,
    turns: Vec<TurnRecord>,
    screenshots: HashMap<usize, StepImage>,
    next_shot: usize,
    user_stopped: bool,
    last_publish: Instant,
}

impl AssistantState {
    fn new(models: Vec<String>) -> Self {
        let default_model = models.first().cloned().unwrap_or_default();
        let hive = crate::live::hive_default();
        let animations = env::var("GSH_ANIMATIONS").as_deref() != Ok("0");
        Self {
            id: new_session_id(),
            models,
            model: default_model,
            control: true,
            // Thinking mode is the default for computer control. The small
            // local model is materially less reliable when tool calls are
            // forced into the fast path, while the UI still exposes fast mode
            // for short, low-risk requests.
            fast: false,
            live: true,
            stream: true,
            hive,
            animations,
            annotated: false,
            warming: false,
            warm_ms: None,
            warm_error: None,
            voice_status: None,
            voice_lab: None,
            capabilities: None,
            runtime: None,
            live_stream: None,
            usage: None,
            phase: "idle".into(),
            turns: Vec::new(),
            screenshots: HashMap::new(),
            next_shot: 0,
            user_stopped: false,
            last_publish: Instant::now() - Duration::from_secs(1),
        }
    }

    fn snapshot(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("id".into(), json!(self.id));
        obj.insert("models".into(), json!(self.models));
        obj.insert("model".into(), json!(self.model));
        obj.insert("control".into(), json!(self.control));
        obj.insert("fast".into(), json!(self.fast));
        obj.insert("live".into(), json!(self.live));
        obj.insert("stream".into(), json!(self.stream));
        obj.insert("hive".into(), json!(self.hive));
        obj.insert("animations".into(), json!(self.animations));
        obj.insert("annotated".into(), json!(self.annotated));
        obj.insert("warming".into(), json!(self.warming));
        obj.insert("phase".into(), json!(self.phase));
        obj.insert("count".into(), json!(self.turns.len()));
        if let Some(v) = self.warm_ms {
            obj.insert("warmMs".into(), json!(v));
        }
        if let Some(ref e) = self.warm_error {
            obj.insert("warmError".into(), json!(e));
        }
        if let Some(ref vs) = self.voice_status {
            obj.insert("voiceStatus".into(), json!(vs));
        }
        if let Some(ref vl) = self.voice_lab {
            obj.insert("voiceLab".into(), vl.clone());
        }
        if let Some(ref c) = self.capabilities {
            obj.insert("capabilities".into(), c.clone());
        }
        if let Some(ref r) = self.runtime {
            obj.insert("runtime".into(), r.clone());
        }
        if let Some(ref ls) = self.live_stream {
            obj.insert("liveStream".into(), ls.clone());
        }
        if let Some(ref u) = self.usage {
            obj.insert("usage".into(), u.clone());
        }
        if let Some(last) = self.turns.last() {
            obj.insert("turn".into(), last.to_display_json());
        }
        Value::Object(obj)
    }
}

pub type StateCallback = Arc<dyn Fn(Value) + Send + Sync>;

pub(crate) fn current_control_snapshot(data: &Value) -> Option<Value> {
    let mut snapshot = Map::new();
    for key in ["items", "candidates", "matches"] {
        let Some(items) = data.get(key).and_then(Value::as_array) else { continue };
        let rows: Vec<Value> = items.iter().filter_map(|item| {
            let object = item.as_object()?;
            let mut row = Map::new();
            for field in ["name", "role", "ref", "bounds", "imageBounds", "pressable", "checked", "selected", "value"] {
                if let Some(value) = object.get(field) {
                    row.insert(field.to_string(), value.clone());
                }
            }
            (!row.is_empty()).then_some(Value::Object(row))
        }).collect();
        if !rows.is_empty() {
            snapshot.insert(key.to_string(), Value::Array(rows));
        }
    }
    (!snapshot.is_empty()).then_some(Value::Object(snapshot))
}

#[test]
fn current_control_snapshot_keeps_actionable_fields_only() {
    let data = json!({
        "items": [{
            "name": "Search",
            "role": "AXButton",
            "ref": "e7",
            "bounds": [1, 2, 30, 20],
            "imageBounds": [10, 20, 300, 200],
            "checked": false,
            "ignored": "large decoration"
        }],
        "visibleText": ["unrelated page text"]
    });
    let snapshot = current_control_snapshot(&data).expect("controls");
    assert_eq!(snapshot["items"][0]["name"], "Search");
    assert_eq!(snapshot["items"][0]["role"], "AXButton");
    assert_eq!(snapshot["items"][0]["ref"], "e7");
    assert_eq!(snapshot["items"][0]["imageBounds"], json!([10, 20, 300, 200]));
    assert!(snapshot["items"][0].get("ignored").is_none());
    assert!(snapshot.get("visibleText").is_none());
}

struct GshSession {
    client: Arc<GshClient>,
    current_controls: Mutex<Option<Value>>,
    tools: Vec<Value>,
    version: Value,
}

// A separate queue per microphone take. The recorder always keeps the original
// PCM, so losing any prefix chunk can safely disable this optimization.
pub struct NativeRecording {
    id: u64,
    phase: Arc<AtomicU8>,
    sender: SyncSender<Vec<u8>>,
}

impl NativeRecording {
    const OPEN: u8 = 0;
    const FROZEN: u8 = 1;
    const SUBMITTED: u8 = 2;
    const FAILED: u8 = 3;

    fn start(model: &Arc<LiveModel>) -> Option<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        const SAMPLES: usize = 16_000 * 640 / 1000;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (sender, rx) = sync_channel::<Vec<u8>>(12);
        let phase = Arc::new(AtomicU8::new(Self::OPEN));
        let state = phase.clone();
        let model = Arc::downgrade(model);
        thread::Builder::new().name("gsh-mic-prefill".into()).spawn(move || {
            let mut samples = Vec::with_capacity(SAMPLES);
            let mut offset = 0;
            while let Ok(chunk) = rx.recv() {
                match state.load(Ordering::Acquire) {
                    Self::OPEN => {}
                    Self::FAILED => break,
                    // The UI freezes before waveInReset, then either submits
                    // the complete take or drops the sender to cancel it.
                    _ => continue,
                }
                samples.extend(chunk.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
                if samples.len() < SAMPLES || state.load(Ordering::Acquire) != Self::OPEN {
                    continue;
                }
                let Some(engine) = model.upgrade() else { return };
                if !engine.push_recording(id, offset, &samples[..SAMPLES]) {
                    state.store(Self::FAILED, Ordering::Release);
                    break;
                }
                samples.drain(..SAMPLES);
                offset += SAMPLES;
            }
            if state.load(Ordering::Acquire) != Self::SUBMITTED {
                if let Some(engine) = model.upgrade() {
                    engine.cancel_recording(id);
                }
            }
        }).ok()?;
        Some(Self { id, phase, sender })
    }

    pub fn callback(&self) -> Arc<dyn Fn(&[u8]) + Send + Sync> {
        let sender = self.sender.clone();
        let phase = self.phase.clone();
        Arc::new(move |bytes| {
            if phase.load(Ordering::Acquire) == Self::OPEN
                && (bytes.len() % 2 != 0 || sender.try_send(bytes.to_vec()).is_err())
            {
                phase.store(Self::FAILED, Ordering::Release);
            }
        })
    }

    pub fn freeze(&self) {
        let _ = self.phase.compare_exchange(Self::OPEN, Self::FROZEN, Ordering::AcqRel, Ordering::Acquire);
    }

    pub fn submit(self) -> Option<u64> {
        self.phase.compare_exchange(Self::FROZEN, Self::SUBMITTED, Ordering::AcqRel, Ordering::Acquire)
            .ok().map(|_| self.id)
    }
}

impl Drop for NativeRecording {
    fn drop(&mut self) {
        self.freeze();
    }
}

pub struct Assistant {
    paths: EnginePaths,
    job: Option<Arc<JobGroup>>,
    on_state: StateCallback,
    state: Arc<Mutex<AssistantState>>,
    engine: Arc<Mutex<Option<Arc<LiveModel>>>>,
    gsh: Arc<Mutex<Option<Arc<GshSession>>>>,
    cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    voice_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    voice_stream: Arc<Mutex<Option<voice_lab::StreamingHandle>>>,
    turn_lock: Arc<Mutex<()>>,
    warm_lock: Arc<Mutex<()>>,
}

impl Assistant {
    pub fn new(paths: EnginePaths, on_state: StateCallback) -> Arc<Self> {
        let models = paths.discover_models();
        let job = JobGroup::new().ok().map(Arc::new);
        Arc::new(Self {
            paths,
            job,
            on_state,
            state: Arc::new(Mutex::new(AssistantState::new(models))),
            engine: Arc::new(Mutex::new(None)),
            gsh: Arc::new(Mutex::new(None)),
            cancel: Arc::new(Mutex::new(None)),
            voice_cancel: Arc::new(Mutex::new(None)),
            voice_stream: Arc::new(Mutex::new(None)),
            turn_lock: Arc::new(Mutex::new(())),
            warm_lock: Arc::new(Mutex::new(())),
        })
    }

    pub fn publish_now(&self) {
        let snap = {
            let mut st = self.state.lock().unwrap();
            st.last_publish = Instant::now();
            st.snapshot()
        };
        (self.on_state)(snap);
    }

    fn publish_throttled(&self) {
        let snap = {
            let mut st = self.state.lock().unwrap();
            if st.last_publish.elapsed() < Duration::from_millis(28) {
                return;
            }
            st.last_publish = Instant::now();
            st.snapshot()
        };
        (self.on_state)(snap);
    }

    pub fn emit_error(&self, msg: &str) {
        (self.on_state)(json!({ "error": msg }));
    }

    pub fn session_id(&self) -> String {
        self.state.lock().unwrap().id.clone()
    }

    pub fn screenshot(&self, session: &str, shot_id: usize) -> Option<Vec<u8>> {
        let st = self.state.lock().unwrap();
        if st.id != session {
            return None;
        }
        let image = st.screenshots.get(&shot_id)?.clone();
        drop(st);
        match image {
            StepImage::Png(bytes) => Some(bytes),
            StepImage::Video(frame) => frame.preview_png(),
        }
    }

    pub fn start(self: &Arc<Self>) {
        if env::var("GSH_PRELOAD").as_deref() != Ok("0") {
            self.warm();
        }
        self.publish_now();
    }

    pub fn warm(self: &Arc<Self>) {
        let session = {
            let mut st = self.state.lock().unwrap();
            if st.model.is_empty() || st.warming || !st.turns.is_empty() {
                return;
            }
            st.warming = true;
            st.warm_error = None;
            st.warm_ms = None;
            st.id.clone()
        };
        self.publish_now();

        let this = Arc::clone(self);
        thread::spawn(move || {
            // First send and preloading must never spawn two copies of the model.
            let _wg = this.warm_lock.lock().unwrap();
            let start = Instant::now();
            loop {
                let (model, control, fast) = {
                    let st = this.state.lock().unwrap();
                    if st.id != session || !st.warming {
                        return;
                    }
                    (st.model.clone(), st.control, st.fast)
                };
                let existing = this.engine.lock().unwrap().take();
                let loaded = match existing {
                    Some(eng) if eng.model == model => Ok(eng),
                    other => {
                        drop(other);
                        LiveModel::spawn(&this.paths.live_exe, &model, &this.paths.models_dir,
                            this.job.as_deref()).map(Arc::new)
                    }
                };
                let result = loaded.and_then(|eng| {
                    let defs = if control { local_tools(eng.capabilities.video_rgb) } else { Vec::new() };
                    eng.set_tool_defs(&defs);
                    eng.prime(control, fast, prompt_for(control))?;
                    Ok(eng)
                });
                let mut st = this.state.lock().unwrap();
                if st.id != session || !st.warming {
                    return;
                }
                // A settings change during loading supersedes this prefix. Keep
                // the weights for control/fast changes and prime only the latest.
                if st.model != model {
                    drop(st);
                    continue;
                }
                if st.control != control || st.fast != fast {
                    *this.engine.lock().unwrap() = result.ok();
                    continue;
                }
                match result {
                    Ok(eng) => {
                        st.capabilities = Some(eng.capabilities.to_json());
                        st.warm_ms = Some(start.elapsed().as_millis() as u64);
                        *this.engine.lock().unwrap() = Some(eng);
                    }
                    Err(error) => {
                        st.capabilities = None;
                        st.warm_error = Some(error);
                    }
                }
                st.warming = false;
                break;
            }
            this.publish_now();
        });
    }

    pub fn configure(self: &Arc<Self>, msg: &Value) {
        let animation = msg["animations"].as_bool();
        let (reprime, clear_stream) = {
            let mut st = self.state.lock().unwrap();
            if st.phase != "idle" {
                return;
            }
            let previous = (st.model.clone(), st.control, st.fast);
            let was_streaming = st.stream;
            st.stream = msg["stream"].as_bool().unwrap_or(st.stream);
            st.hive = msg["hive"].as_bool().unwrap_or(st.hive);
            st.animations = animation.unwrap_or(st.animations);
            if !st.stream {
                st.live_stream = None;
            }
            if st.turns.is_empty() {
                st.fast = msg["fast"].as_bool().unwrap_or(st.fast);
                st.control = msg["control"].as_bool().unwrap_or(st.control);
                if let Some(m) = msg["model"].as_str().filter(|m| st.models.iter().any(|k| k == m)) {
                    st.model = m.to_string();
                }
            }
            if previous.0 != st.model {
                st.capabilities = None;
            }
            (previous != (st.model.clone(), st.control, st.fast), was_streaming && !st.stream)
        };
        if let Some(v) = animation {
            if let Some(g) = self.gsh.lock().unwrap().as_ref() {
                g.client.set_action_animations(v);
            }
        }
        if clear_stream {
            let engine = self.engine.lock().unwrap().clone();
            if let Some(eng) = engine {
                eng.clear_live_frame();
            }
        }
        if reprime && env::var("GSH_PRELOAD").as_deref() != Ok("0") {
            self.warm();
        }
        self.publish_now();
    }

    /// Show a sleek unobtrusive voice-listening banner on the connected target window.
    pub fn notify_listening(&self, active: bool) {
        let enabled = self.state.lock().unwrap().animations;
        if !enabled {
            return;
        }
        let gsh = self.gsh.lock().unwrap().clone();
        if let Some(g) = gsh {
            if g.client.is_connected() {
                if active {
                    g.client.play_fx(json!({
                        "kind": "banner",
                        "text": "正在聆听语音…",
                        "color": "emerald",
                        "durationMs": 5500
                    }));
                } else {
                    g.client.play_fx(json!({
                        "kind": "banner",
                        "text": "正在理解语音指令…",
                        "color": "cyan",
                        "durationMs": 2200
                    }));
                }
            }
        }
    }

    pub fn steer(&self, msg: &Value) -> Result<(), String> {
        let id = msg["id"].as_str().unwrap_or("");
        let text = msg["text"].as_str().unwrap_or("");
        let audio_wav = msg["audioWav"]
            .as_str()
            .and_then(|b| STANDARD.decode(b).ok());
        self.steer_raw(id, text, audio_wav)
    }

    pub fn steer_raw(&self, id: &str, text: &str, audio_wav: Option<Vec<u8>>) -> Result<(), String> {
        {
            let st = self.state.lock().unwrap();
            if id != st.id {
                return Err("对话已切换，请重新发送".into());
            }
            if st.phase != "thinking" && st.phase != "working" {
                return Err("当前没有正在运行的任务".into());
            }
        }
        let eng = self
            .engine
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "当前无法插入实时补充".to_string())?;
        if !eng.steer(text, audio_wav) {
            return Err("当前无法插入实时补充".into());
        }
        self.publish_now();
        Ok(())
    }

    fn voice_lab_stream_event(self: &Arc<Self>, event: Value) {
        let text = event["text"]
            .as_str()
            .or_else(|| event["transcript"].as_str())
            .unwrap_or("")
            .trim();
        if text.is_empty() {
            return;
        }
        let is_final = voice_lab::stream_event_is_final(&event);
        {
            let mut st = self.state.lock().unwrap();
            let mut lab = st.voice_lab.take().unwrap_or_else(|| {
                json!({
                    "phase": "streaming",
                    "backend": "x-asr+sensevoice-small"
                })
            });
            if let Some(obj) = lab.as_object_mut() {
                obj.insert("phase".into(), json!(if is_final { "stream-final" } else { "streaming" }));
                obj.insert("partial".into(), json!(text));
                obj.insert("streamEvent".into(), event);
            }
            st.voice_lab = Some(lab);
        }
        self.publish_throttled();
    }

    pub fn start_voice_lab_stream(self: &Arc<Self>, msg: &Value) -> Result<(), String> {
        let enabled = env::var("GSH_VOICE_LAB").ok().is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on"
            )
        });
        if !enabled {
            return Err("语音实验链路未启用，请设置 GSH_VOICE_LAB=1".into());
        }
        let id = msg["id"].as_str().unwrap_or("");
        let sample_rate = msg["sampleRate"].as_u64().unwrap_or(16000) as u32;
        {
            let st = self.state.lock().unwrap();
            if id != st.id {
                return Err("对话已切换，请重新发送".into());
            }
            if matches!(st.phase.as_str(), "loading" | "stopping" | "closing") {
                return Err("当前正在切换状态，请稍后再试".into());
            }
        }
        if let Some(previous) = self.voice_stream.lock().unwrap().take() {
            previous.cancel();
        }
        let this = Arc::downgrade(self);
        let session = id.to_owned();
        let on_event: Arc<dyn Fn(Value) + Send + Sync> = Arc::new(move |event| {
            if let Some(app) = this.upgrade().filter(|app| app.session_id() == session) {
                app.voice_lab_stream_event(event);
            }
        });
        let stream = voice_lab::start_xasr_stream(sample_rate, on_event)?;
        *self.voice_stream.lock().unwrap() = Some(stream);
        {
            let mut st = self.state.lock().unwrap();
            st.voice_lab = Some(json!({
                "phase": "streaming",
                "backend": "x-asr+sensevoice-small"
            }));
        }
        self.publish_now();
        Ok(())
    }

    pub fn push_voice_lab_stream(&self, id: &str, pcm: &[u8]) -> Result<(), String> {
        if id != self.state.lock().unwrap().id {
            return Err("对话已切换，请重新发送".into());
        }
        if let Some(stream) = self.voice_stream.lock().unwrap().as_ref() {
            stream.push(pcm)?;
        }
        Ok(())
    }

    pub fn finish_voice_lab_stream(&self, id: &str) -> Result<Option<Value>, String> {
        if id != self.state.lock().unwrap().id {
            return Err("对话已切换，请重新发送".into());
        }
        let Some(stream) = self.voice_stream.lock().unwrap().take() else {
            return Ok(None);
        };
        match stream.finish() {
            Ok(result) => {
                {
                    let mut st = self.state.lock().unwrap();
                    let mut lab = st.voice_lab.take().unwrap_or_else(|| json!({}));
                    if let Some(obj) = lab.as_object_mut() {
                        obj.insert("phase".into(), json!("stream-finished"));
                        obj.insert("partial".into(), json!(
                            result["text"].as_str().or_else(|| result["transcript"].as_str()).unwrap_or("")
                        ));
                        obj.insert("streamResult".into(), result.clone());
                    }
                    st.voice_lab = Some(lab);
                }
                self.publish_now();
                Ok(Some(result))
            }
            Err(error) if error == "aborted" => Ok(None),
            Err(error) => {
                let mut st = self.state.lock().unwrap();
                st.voice_lab = Some(json!({
                    "phase": "stream-error",
                    "backend": "x-asr+sensevoice-small",
                    "error": error
                }));
                drop(st);
                self.publish_now();
                Ok(None)
            }
        }
    }

    pub fn cancel_voice_lab_stream(&self, id: &str) -> Result<(), String> {
        if id != self.state.lock().unwrap().id {
            return Err("对话已切换，请重新发送".into());
        }
        if let Some(stream) = self.voice_stream.lock().unwrap().take() {
            stream.cancel();
        }
        let mut st = self.state.lock().unwrap();
        st.voice_lab = Some(json!({
            "phase": "cancelled",
            "backend": "x-asr+sensevoice-small"
        }));
        drop(st);
        self.publish_now();
        Ok(())
    }

    pub fn start_native_recording(&self, session: &str, model: &str) -> Option<NativeRecording> {
        let engine = {
            let st = self.state.try_lock().ok()?;
            if st.id != session || st.phase != "idle" || st.model != model || st.warming {
                return None;
            }
            self.engine.try_lock().ok()?.clone()?
        };
        if engine.model != model || !engine.capabilities.audio_stream || engine.capabilities.sr != 16_000 {
            return None;
        }
        NativeRecording::start(&engine)
    }

    pub fn handle_voice(self: &Arc<Self>, msg: Value) {
        let prev_vc = self.voice_cancel.lock().unwrap().take();
        if let Some(prev) = prev_vc {
            prev.store(true, Ordering::SeqCst);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *self.voice_cancel.lock().unwrap() = Some(Arc::clone(&cancel));

        let this = Arc::clone(self);
        thread::spawn(move || {
            let res = this.run_voice(&msg, &cancel);
            if res.is_err() || cancel.load(Ordering::Acquire) {
                if let Some(id) = msg["recordingId"].as_u64() {
                    let engine = this.engine.lock().unwrap().clone();
                    if let Some(engine) = engine {
                        engine.cancel_recording(id);
                    }
                }
            }
            if let Err(e) = res {
                if !cancel.load(Ordering::Relaxed) {
                    this.emit_error(&e);
                }
            }
        });
    }

    /// Run the isolated X-ASR + SenseVoiceSmall path. This is opt-in through
    /// `GSH_VOICE_LAB=1` and never sends the recorded audio to the main model.
    pub fn handle_voice_lab(self: &Arc<Self>, msg: Value) {
        let enabled = env::var("GSH_VOICE_LAB").ok().is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on"
            )
        });
        if !enabled {
            self.emit_error("语音实验链路未启用，请设置 GSH_VOICE_LAB=1");
            return;
        }
        let prev_vc = self.voice_cancel.lock().unwrap().take();
        if let Some(prev) = prev_vc {
            prev.store(true, Ordering::SeqCst);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *self.voice_cancel.lock().unwrap() = Some(Arc::clone(&cancel));

        let this = Arc::clone(self);
        thread::spawn(move || {
            let res = this.run_voice_lab(&msg, &cancel);
            if let Err(err) = res {
                if !cancel.load(Ordering::Relaxed) {
                    this.emit_error(&err);
                }
            }
        });
    }

    fn run_voice_lab(self: &Arc<Self>, msg: &Value, cancel: &AtomicBool) -> Result<(), String> {
        let id = msg["id"].as_str().unwrap_or("");
        let sample_rate = msg["sampleRate"].as_u64().unwrap_or(16000) as u32;
        let draft = msg["text"].as_str().unwrap_or("").trim().to_string();
        let (target_model, target_control, target_fast, target_hive) = {
            let st = self.state.lock().unwrap();
            if id != st.id {
                return Err("对话已切换，请重新发送".into());
            }
            if matches!(st.phase.as_str(), "loading" | "stopping" | "closing") {
                return Err("当前正在切换状态，请稍后再试".into());
            }
            (
                if !st.turns.is_empty() {
                    st.model.clone()
                } else {
                    msg["model"].as_str().unwrap_or(&st.model).to_string()
                },
                if !st.turns.is_empty() {
                    st.control
                } else {
                    msg["control"].as_bool().unwrap_or(st.control)
                },
                if !st.turns.is_empty() {
                    st.fast
                } else {
                    msg["fast"].as_bool().unwrap_or(st.fast)
                },
                msg["hive"].as_bool().unwrap_or(st.hive),
            )
        };

        let wav = if let Some(b64) = msg["wavBase64"].as_str() {
            STANDARD.decode(b64).map_err(|_| "invalid_wav".to_string())?
        } else if let Some(b64) = msg["pcmBase64"].as_str() {
            let pcm = STANDARD.decode(b64).map_err(|_| "invalid_pcm".to_string())?;
            pcm16_to_wav(&pcm, sample_rate, 1)?
        } else {
            return Err("未检测到有效语音，请重试".into());
        };
        if wav.len() <= 44 {
            return Err("未检测到有效语音，请重试".into());
        }

        {
            let mut st = self.state.lock().unwrap();
            st.voice_status = Some("实验语音链路：正在识别语音…".into());
            st.voice_lab = Some(json!({
                "phase": "running",
                "backend": "x-asr+sensevoice-small"
            }));
        }
        self.publish_now();
        self.notify_listening(false);

        let streamed_xasr = msg["streamXasr"].as_object().map(|value| Value::Object(value.clone()));
        let result = voice_lab::analyze_with_stream(
            &wav,
            cancel,
            self.job.as_deref(),
            streamed_xasr,
        ).and_then(|result| {
            if draft.is_empty() && result["transcript"].as_str().unwrap_or("").trim().is_empty() {
                return Err("未识别到清晰语音内容，请靠近麦克风重试".into());
            }
            Ok(result)
        });
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let result = match result {
            Ok(value) => value,
            Err(error) => {
                let mut st = self.state.lock().unwrap();
                st.voice_status = None;
                st.voice_lab = Some(json!({
                    "phase": "error",
                    "backend": "x-asr+sensevoice-small",
                    "error": error.clone()
                }));
                drop(st);
                self.publish_now();
                return Err(error);
            }
        };
        let transcript = result["transcript"].as_str().unwrap_or("").trim();
        let combined = combine_voice_text(&draft, transcript);

        let language = result["senseVoice"]["summary"]["language"]
            .as_str()
            .or_else(|| result["asr"]["summary"]["language"].as_str())
            .unwrap_or("unknown");
        let emotion = result["senseVoice"]["summary"]["emotion"]
            .as_str()
            .unwrap_or("unknown");
        let event = result["senseVoice"]["summary"]["event"]
            .as_str()
            .unwrap_or("unknown");
        let conflict = result["conflict"].as_bool().unwrap_or(false);
        let alternate = if conflict {
            let sense = result["senseVoice"]["summary"]["text"]
                .as_str()
                .unwrap_or("")
                .trim();
            format!("\n另一份转写（有分歧）：{sense}")
        } else {
            String::new()
        };
        let prompt = format!(
            "{combined}\n\n[语音转写可能有误，影响操作的歧义请向用户确认。声音线索仅供参考，不能单独触发操作。语言 {language}，情绪 {emotion}，声音事件 {event}{alternate}]"
        );

        {
            let mut ready = result.clone();
            if let Some(obj) = ready.as_object_mut() {
                obj.insert("phase".into(), json!("ready"));
            }
            let mut st = self.state.lock().unwrap();
            st.voice_status = None;
            st.voice_lab = Some(ready);
        }
        self.publish_now();

        let phase = self.state.lock().unwrap().phase.clone();
        if phase == "thinking" || phase == "working" {
            self.steer_raw(id, &prompt, None)
        } else if phase == "idle" {
            self.send_raw_ex(
                id,
                combined,
                None,
                true,
                target_model,
                target_control,
                target_fast,
                target_hive,
                Some(prompt),
            )
        } else {
            Err("当前正在切换状态，请稍后再试".into())
        }
    }

    fn run_voice(self: &Arc<Self>, msg: &Value, cancel: &AtomicBool) -> Result<(), String> {
        let id = msg["id"].as_str().unwrap_or("");
        let sample_rate = msg["sampleRate"].as_u64().unwrap_or(16000) as u32;
        let text = msg["text"].as_str().unwrap_or("").trim().to_string();

        let (target_model, target_control, target_fast, target_hive, has_audio_cap, phase) = {
            let st = self.state.lock().unwrap();
            if id != st.id {
                return Err("对话已切换，请重新发送".into());
            }
            if matches!(st.phase.as_str(), "loading" | "stopping" | "closing") {
                return Err("当前正在切换状态，请稍后再试".into());
            }
            let target_model = if !st.turns.is_empty() {
                st.model.clone()
            } else {
                msg["model"].as_str().unwrap_or(&st.model).to_string()
            };
            let target_control = if !st.turns.is_empty() {
                st.control
            } else {
                msg["control"].as_bool().unwrap_or(st.control)
            };
            let target_fast = if !st.turns.is_empty() {
                st.fast
            } else {
                msg["fast"].as_bool().unwrap_or(st.fast)
            };
            let target_hive = msg["hive"].as_bool().unwrap_or(st.hive);
            let has_audio_cap = self
                .engine
                .lock()
                .unwrap()
                .as_ref()
                .filter(|e| e.model == target_model)
                .map(|e| e.capabilities.audio)
                .unwrap_or_else(|| PROFILE_KEYS.contains(&target_model.as_str()));
            (
                target_model,
                target_control,
                target_fast,
                target_hive,
                has_audio_cap,
                st.phase.clone(),
            )
        };

        let wav = if let Some(b64) = msg["wavBase64"].as_str() {
            STANDARD.decode(b64).map_err(|_| "invalid_wav".to_string())?
        } else if let Some(b64) = msg["pcmBase64"].as_str() {
            let pcm = STANDARD.decode(b64).map_err(|_| "invalid_pcm".to_string())?;
            pcm16_to_wav(&pcm, sample_rate, 1)?
        } else {
            return Err("未检测到有效语音，请重试".into());
        };
        if wav.len() <= 44 {
            return Err("未检测到有效语音，请重试".into());
        }

        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        if has_audio_cap {
            self.notify_listening(false);
            let caption = if text.is_empty() {
                "🎤 语音指令".to_string()
            } else {
                text
            };
            if phase == "thinking" || phase == "working" {
                self.steer_raw(id, &caption, Some(wav))?;
            } else {
                self.send_raw_ex(
                    id,
                    caption,
                    Some(wav),
                    true,
                    target_model,
                    target_control,
                    target_fast,
                    target_hive,
                    None,
                )?;
            }
            return Ok(());
        }

        {
            let mut st = self.state.lock().unwrap();
            st.voice_status = Some("正在识别语音…".into());
        }
        self.publish_now();

        let tr = transcribe_audio(&wav, cancel, self.job.as_deref());
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        {
            let mut st = self.state.lock().unwrap();
            st.voice_status = None;
        }
        self.publish_now();

        let tr = tr?;
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let combined = combine_voice_text(&text, tr.text.trim());
        if combined.is_empty() {
            return Err("未识别到清晰语音内容，请靠近麦克风重试".into());
        }
        let cur_phase = {
            let st = self.state.lock().unwrap();
            if id != st.id {
                return Err("对话已切换，请重新发送".into());
            }
            st.phase.clone()
        };
        if cur_phase == "thinking" || cur_phase == "working" {
            self.steer_raw(id, &combined, None)
        } else if cur_phase == "idle" {
            self.send_raw_ex(
                id,
                combined,
                None,
                true,
                target_model,
                target_control,
                target_fast,
                target_hive,
                None,
            )
        } else {
            Err("当前正在切换状态，请稍后再试".into())
        }
    }

    pub fn send(self: &Arc<Self>, msg: &Value) -> Result<(), String> {
        let id = msg["id"].as_str().unwrap_or("");
        let text = msg["text"].as_str().unwrap_or("").to_string();
        let (def_model, def_ctrl, def_fast, def_hive) = {
            let st = self.state.lock().unwrap();
            (st.model.clone(), st.control, st.fast, st.hive)
        };
        let model = msg["model"].as_str().unwrap_or(&def_model).to_string();
        let control = msg["control"].as_bool().unwrap_or(def_ctrl);
        let fast = msg["fast"].as_bool().unwrap_or(def_fast);
        let hive = msg["hive"].as_bool().unwrap_or(def_hive);
        self.send_raw(id, text, None, model, control, fast, hive)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn send_raw(
        self: &Arc<Self>,
        id: &str,
        text: String,
        audio_wav: Option<Vec<u8>>,
        model: String,
        control: bool,
        fast: bool,
        hive: bool,
    ) -> Result<(), String> {
        let is_voice = audio_wav.is_some();
        self.send_raw_ex(id, text, audio_wav, is_voice, model, control, fast, hive, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn send_raw_ex(
        self: &Arc<Self>,
        id: &str,
        text: String,
        audio_wav: Option<Vec<u8>>,
        is_voice: bool,
        model: String,
        control: bool,
        fast: bool,
        hive: bool,
        internal_prompt: Option<String>,
    ) -> Result<(), String> {
        let trimmed = text.trim().to_string();
        let inference_prompt = internal_prompt
            .unwrap_or_else(|| trimmed.clone())
            .trim()
            .to_string();
        let turn_start = now_ms();
        let has_gsh = self.gsh.lock().unwrap().is_some();
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut st = self.state.lock().unwrap();
            if st.phase != "idle" {
                return Err("当前对话正在执行".into());
            }
            if id != st.id {
                return Err("对话已切换，请重新发送".into());
            }
            if !st.models.iter().any(|m| m == &model) {
                return Err("未找到本地模型".into());
            }
            if trimmed.is_empty() {
                return Err("请输入消息".into());
            }
            if !st.turns.is_empty() && (model != st.model || control != st.control || fast != st.fast)
            {
                return Err("请在新对话中切换配置".into());
            }
            if !has_gsh && st.turns.iter().any(|turn| turn.ready_ms.is_some()) {
                return Err("连接已结束，请新建对话".into());
            }
            st.model = model;
            st.control = control;
            st.fast = fast;
            st.live = true;
            st.hive = hive;
            st.user_stopped = false;
            st.turns.push(TurnRecord {
                prompt: trimmed.clone(),
                final_reply: None,
                displayed_cards: Vec::new(),
                start: turn_start,
                ready_ms: None,
                first_token_ms: None,
                first_decode_ms: None,
                first_action_ms: None,
                first_text_ms: None,
                elapsed: None,
                requests: None,
                primed_tokens: None,
                speculative_hit: false,
                speculative_prefill_ms: None,
                escalated: false,
                hive_requested: hive,
                main_gsh_calls: 0,
                queen_gsh_calls: 0,
                worker_gsh_calls: 0,
                delegations: 0,
                tool_unverified: 0,
                tool_observed: 0,
                tool_errors: 0,
                pruned_images: 0,
                pruned_tokens: 0,
                compactions: 0,
                stopped: false,
                error: None,
                generating: None,
                text: String::new(),
                steps: Vec::new(),
                steers: Vec::new(),
                last_context: None,
            });
            st.phase = if has_gsh { "thinking" } else { "loading" }.into();
            *self.cancel.lock().unwrap() = Some(Arc::clone(&cancel));
        }
        self.publish_now();

        let this = Arc::clone(self);
        thread::spawn(move || {
            this.run_turn_thread(inference_prompt, audio_wav, is_voice, turn_start, cancel);
        });
        Ok(())
    }

    fn on_live_frame(&self, raw: CoreLiveFrame, session: &str, wake:&SyncSender<()>) {
        let frame = LiveFrame {
            source: if raw.source.is_empty() { "window".to_owned() } else { raw.source },
            version: raw.version,
            image_id: raw.image_id,
            image_size: raw.image_size,
            change_rect: raw.change_rect.map(|r| json!(r)),
            timestamp_ms: if raw.timestamp > 0 { raw.timestamp } else { now_ms() },
            png: raw.png,
        };
        let source = frame.source.clone();
        let version = frame.version;
        let engine = {
            let mut st = self.state.lock().unwrap();
            if st.id != session || !st.stream || !st.live {
                return;
            }
            let Some(engine) = self.engine.lock().unwrap().clone() else { return };
            st.live_stream = Some(json!({"source":source,"version":version,"speculated":false}));
            engine
        };
        if engine.observe_png(frame) { let _ = wake.try_send(()); }
    }

    fn stream_callbacks(self:&Arc<Self>, engine:&Arc<LiveModel>)
        -> (Option<gsh_core::client::LiveFrameCallback>,Option<gsh_core::client::VideoFeed>)
    {
        let session = self.session_id();
        let app = Arc::downgrade(self);
        let (tx,rx) = sync_channel(1);
        let worker = app.clone();
        let worker_session = session.clone();
        let model = Arc::downgrade(engine);
        // One wake token. Incoming media never waits on an encoder or KV lock.
        thread::spawn(move || {
            while rx.recv().is_ok() {
                thread::sleep(Duration::from_millis(120));
                let _ = rx.try_recv();
                let Some(engine) = model.upgrade() else { break };
                let Some((version,ms)) = engine.prefill_latest() else { continue };
                let Some(app) = worker.upgrade() else { break };
                let mut st = app.state.lock().unwrap();
                if st.id != worker_session { break; }
                let Some(stream) = st.live_stream.as_mut() else { continue };
                if stream["version"] != version { continue; }
                stream["speculated"] = json!(true);
                stream["prefillMs"] = json!(ms.round() as u64);
                drop(st);
                app.publish_now();
            }
        });
        let video = (cfg!(windows) && engine.capabilities.video_rgb).then(|| {
            let enabled_app = app.clone();
            let enabled_session = session.clone();
            let target = app.clone();
            let id = session.clone();
            let wake = tx.clone();
            let model = Arc::downgrade(engine);
            let fallback = model.clone();
            let quality = model.clone();
            gsh_core::client::VideoFeed {
                fallback: Arc::new(move |id| {
                    if let Some(engine) = fallback.upgrade() { engine.end_video(id); }
                }),
                max_edge: Arc::new(move || quality.upgrade().map_or(480,|e|e.video_edge())),
                enabled: Arc::new(move || enabled_app.upgrade().is_some_and(|a| {
                    let st = a.state.lock().unwrap();
                    st.id == enabled_session && st.stream && st.live
                })),
                push: Arc::new(move |sample| {
                    let (Some(app),Some(engine)) = (target.upgrade(), model.upgrade()) else { return true };
                    let mut st = app.state.lock().unwrap();
                    if st.id != id || !st.stream || !st.live { return true; }
                    let version = sample.version;
                    let time = sample.timestamp_ms;
                    if engine.observe_video(sample) {
                        st.live_stream = Some(json!({"source":"video","version":version,
                            "timestampMs":time,"speculated":false}));
                        let _ = wake.try_send(());
                    }
                    true
                }),
            }
        });
        let png = Arc::new(move |raw| {
            if let Some(a) = app.upgrade() { a.on_live_frame(raw,&session,&tx); }
        });
        (Some(png),video)
    }

    fn load_if_needed(
        self: &Arc<Self>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(Arc<LiveModel>, Arc<GshSession>), String> {
        // Serialize the entire load with warm-up, even when the first send
        // wins the race against the newly spawned preload thread.
        let _wg = self.warm_lock.lock().unwrap();
        if cancel.load(Ordering::Relaxed) {
            return Err("aborted".into());
        }
        let (model, control, animations) = {
            let mut st = self.state.lock().unwrap();
            st.warming = false;
            st.warm_error = None;
            (st.model.clone(), st.control, st.animations)
        };
        let stale = self.engine.lock().unwrap().as_ref().is_some_and(|e| e.model != model);
        if stale {
            self.release();
        }

        let current_engine = self.engine.lock().unwrap().clone();
        let engine = match current_engine {
            Some(e) => e,
            None => {
                let eng = Arc::new(LiveModel::spawn(
                    &self.paths.live_exe,
                    &model,
                    &self.paths.models_dir,
                    self.job.as_deref(),
                )?);
                *self.engine.lock().unwrap() = Some(Arc::clone(&eng));
                eng
            }
        };

        let current_gsh = self.gsh.lock().unwrap().clone();
        let gsh = match current_gsh {
            Some(g) => g,
            None => {
                let (on_live_frame,video) = if control { self.stream_callbacks(&engine) } else { (None,None) };
                let windows = cfg!(windows);
                let client = Arc::new(GshClient::new(ClientConfig {
                    allow_display: false,
                    allow_audio: false,
                    allow_downloads: true,
                    same_tab: windows,
                    page_input: windows,
                    isolated: false,
                    action_animations: animations,
                    helper_home: Some(self.paths.runtime_root.clone()),
                    on_live_frame,
                }).with_steering(engine.steering_signal()).with_control_feedback().with_video_observations());
                if let Some(feed) = video { client.enable_video(feed); }
                let tools = local_tools(engine.capabilities.video_rgb);
                let session = Arc::new(GshSession {
                    client,
                    current_controls: Mutex::default(),
                    tools,
                    version: json!({ "name": "gsh", "version": "2.0.0-rust" }),
                });
                *self.gsh.lock().unwrap() = Some(Arc::clone(&session));
                session
            }
        };

        engine.set_tool_defs(if control { &gsh.tools } else { &[] });

        {
            let mut st = self.state.lock().unwrap();
            st.capabilities = Some(engine.capabilities.to_json());
            st.runtime = Some(json!({
                "engine": "llama.cpp live-v3",
                "gsh": gsh.version,
                "context": engine.limit,
            }));
        }
        Ok((engine, gsh))
    }

    fn run_turn_thread(
        self: &Arc<Self>,
        prompt: String,
        audio_wav: Option<Vec<u8>>,
        is_voice: bool,
        start_ms: u64,
        cancel: Arc<AtomicBool>,
    ) {
        let _tg = self.turn_lock.lock().unwrap();
        let outcome = (|| -> Result<(), String> {
            let (engine, gsh) = self.load_if_needed(&cancel)?;
            if cancel.load(Ordering::Relaxed) {
                return Err("aborted".into());
            }
            *gsh.current_controls.lock().unwrap() = None;
            let (control, fast, hive, animations) = {
                let mut st = self.state.lock().unwrap();
                if cancel.load(Ordering::Acquire) { return Err("aborted".into()); }
                st.phase = "thinking".into();
                if let Some(t) = st.turns.last_mut() {
                    t.ready_ms = Some(now_ms().saturating_sub(start_ms));
                }
                (st.control, st.fast, st.hive, st.animations)
            };
            self.publish_now();

            let instructions = prompt_for(control).to_string();
            if gsh.client.is_connected() {
                gsh.client.set_fx_session(true, true);
            }

            let drew_card = Arc::new(AtomicBool::new(false));
            struct AssistantSink<'a> {
                app: &'a Arc<Assistant>,
                gsh: &'a Arc<GshSession>,
                engine: &'a Arc<LiveModel>,
                cancel: &'a AtomicBool,
                drew_card: &'a AtomicBool,
                failures: FailureHistory,
                control: bool,
                start_ms: u64,
            }

            impl TurnSink for AssistantSink<'_> {
                fn on_text(&mut self, delta: &str) {
                    if self.cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    {
                        let mut st = self.app.state.lock().unwrap();
                        if let Some(t) = st.turns.last_mut() {
                            t.text.push_str(delta);
                            if t.first_text_ms.is_none() && !t.text.trim().is_empty() {
                                t.first_text_ms = Some(now_ms().saturating_sub(self.start_ms));
                            }
                        }
                    }
                    self.app.publish_throttled();
                }

                fn on_stage(&mut self, tokens: u64, stage: Option<&str>) {
                    {
                        let mut st = self.app.state.lock().unwrap();
                        if let Some(t) = st.turns.last_mut() {
                            t.generating = stage.map(|s| (tokens, s.to_string()));
                        }
                    }
                    self.app.publish_throttled();
                }

                fn on_steer_recorded(
                    &mut self,
                    text: &str,
                    offset: usize,
                    at: u64,
                    kind: Option<&str>,
                ) {
                    {
                        let mut st = self.app.state.lock().unwrap();
                        if let Some(t) = st.turns.last_mut() {
                            t.steers.push(SteerRecord {
                                text: text.to_string(),
                                offset,
                                at,
                                kind: kind.map(str::to_string),
                            });
                        }
                    }
                    self.app.publish_now();
                }

                fn on_turn_metrics(&mut self, rt: &TurnRuntime) {
                    {
                        let mut st = self.app.state.lock().unwrap();
                        if let Some(t) = st.turns.last_mut() {
                            t.first_token_ms = rt.first_token_ms;
                            t.first_decode_ms = rt.first_decode_ms;
                            t.primed_tokens = rt.primed_tokens;
                            t.speculative_hit = rt.speculative_hit;
                            t.speculative_prefill_ms = rt.speculative_prefill_ms;
                            t.escalated = rt.escalated;
                            t.hive_requested = rt.hive_requested;
                            t.delegations = rt.delegations;
                            t.pruned_images = rt.pruned_images;
                            t.pruned_tokens = rt.pruned_tokens;
                            t.compactions = rt.compactions;
                            if let Some(ref e) = rt.error {
                                t.error = Some(e.clone());
                            }
                            t.last_context = rt.decoding.last().map(|d| d.context);
                        }
                    }
                    self.app.publish_throttled();
                }

                fn rejected_call(&mut self, error: &str, offset: usize) -> ToolFeedback {
                    let mut data = json!({"error": error, "sent": false,
                        "hint": "Use a declared tool and its argument object, or reply directly."});
                    self.failures.observe("invalid", Some(error), &mut data);
                    if let Some(t) = self.app.state.lock().unwrap().turns.last_mut() {
                        t.steps.push(StepRecord {
                            label: "调用未发送".into(),
                            tool: "invalid".into(),
                            caller: None,
                            unverified: false,
                            start: now_ms(),
                            elapsed: Some(0),
                            offset,
                            ok: Some(false),
                            image: None,
                            error: Some(error.to_owned()),
                            observation: None,
                        });
                    }
                    self.app.publish_now();
                    ToolFeedback { texts: vec![data.to_string()], images: vec![] }
                }

                fn worker_client(&self) -> Option<Arc<GshClient>> {
                    Some(self.gsh.client.clone())
                }

                fn dispatch_tool(
                    &mut self,
                    caller: Caller,
                    submission: Option<&WorkerSubmission>,
                    tool: &str,
                    args: Map<String, Value>,
                    offset: usize,
                ) -> Result<ToolFeedback, String> {
                    if self.cancel.load(Ordering::Relaxed) {
                        return Err("aborted".into());
                    }
                    if !self.control {
                        return Err("Computer tools are off".into());
                    }
                    if !matches!(tool, "vision" | "screen" | "control" | "annotate") {
                        return Err(format!("Unsupported tool {tool}"));
                    }
                    let args = element_filter_args(tool, args);
                    let step_start = now_ms();
                    let label = describe(tool, &args);
                    let step_idx = {
                        let mut st = self.app.state.lock().unwrap();
                        if self.cancel.load(Ordering::Acquire) { return Err("aborted".into()); }
                        st.phase = "working".into();
                        let t = st.turns.last_mut().unwrap();
                        if t.first_action_ms.is_none() {
                            t.first_action_ms = Some(step_start.saturating_sub(self.start_ms));
                        }
                        t.steps.push(StepRecord {
                            label,
                            tool: tool.to_string(),
                            caller: Some(caller),
                            unverified: false,
                            start: step_start,
                            elapsed: None,
                            offset,
                            ok: None,
                            image: None,
                            error: None,
                            observation: None,
                        });
                        t.steps.len() - 1
                    };
                    self.app.publish_now();
                    if self.gsh.client.is_connected() {
                        self.gsh.client.set_fx_session(true, false);
                    }

                    let (out, is_error) = gsh_core::mcp::execute_worker_tool_call(
                        &self.gsh.client, &self.gsh.tools, tool,
                        Value::Object(args.clone()), self.cancel, submission,
                    );
                    let mut fb = ToolFeedback::default();
                    let mut local_data = out.data.clone();
                    if matches!(tool, "vision" | "screen" | "control") {
                        *self.gsh.current_controls.lock().unwrap() = current_control_snapshot(&local_data);
                    }
                    if let Some(obj) = local_data.as_object_mut() {
                        if out.png.is_some() {
                            obj.insert("screenshotStep".into(), json!(step_idx + 1));
                            if out.overview.is_some() {
                                obj.insert("imageOrder".into(), json!(["overview", "detail"]));
                            }
                        }
                    }
                    let step_err = is_error.then(|| {
                        out.data["error"].as_str().filter(|s| !s.is_empty())
                            .unwrap_or("工具返回 ok=false").to_owned()
                    });
                    self.failures.observe(tool, step_err.as_deref(), &mut local_data);
                    // Give the model the same evidence boundary as the UI and the hive.
                    let unverified_input = !is_error && sends_input(tool, &args)
                        && !input_effect_verified(&out.data);
                    if !is_error {
                        if tool=="vision" && self.engine.capabilities.video_rgb {
                            match args.get("action").and_then(Value::as_str) {
                                Some("view") => {
                                    if let Some(level) = args.get("level").and_then(Value::as_u64) {
                                        self.engine.video_level(level);
                                    }
                                }
                                Some("connect" | "browser") => self.engine.video_level(2),
                                _ => {}
                            }
                        }
                        add_observation_guidance(tool, &args, &mut local_data, unverified_input);
                    }
                    let text_json =
                        serde_json::to_string(&local_data).unwrap_or_else(|_| "{}".into());
                    fb.texts.push(text_json);
                    let mut last_png: Option<Vec<u8>> = None;
                    if let Some(ov) = out.overview {
                        last_png = Some(ov.clone());
                        fb.images.push(ov);
                    }
                    if let Some(png) = out.png {
                        last_png = Some(png.clone());
                        fb.images.push(png);
                    }
                    let step_obs = if is_error {
                        Some(json!({"hint":out.data["hint"], "fields":args.keys().collect::<Vec<_>>(),
                            "done":out.data["done"], "step":out.data["step"], "sent":out.data["sent"]}))
                    } else if out.data["centered"].is_boolean() {
                        Some(json!({"centered":out.data["centered"], "trackedPoint":out.data["trackedPoint"]}))
                    } else if out.data["valueMatched"].is_boolean() {
                        Some(json!({ "valueMatched": out.data["valueMatched"] }))
                    } else if out.data["checked"].is_boolean() {
                        Some(json!({ "checked": out.data["checked"] }))
                    } else if out.data["documentScroll"].is_object() {
                        Some(out.data["documentScroll"].clone())
                    } else if !out.data["observation"].is_null() {
                        Some(out.data["observation"].clone())
                    } else if out.data["result"].is_string() {
                        Some(out.data["result"].clone())
                    } else {
                        compact_tool_evidence(tool, &args, &out.data)
                    };
                    let video = if last_png.is_some() || out.data["video"] == true {
                        self.engine.observe_receipt(&self.gsh.client, &out.data)
                    } else { None };
                    if tool == "annotate" && !is_error {
                        let mut st = self.app.state.lock().unwrap();
                        st.annotated = out.data["annotated"].as_bool() == Some(true);
                        if st.annotated {
                            for card in args.get("marks").and_then(Value::as_array).into_iter().flatten()
                                .filter(|m| matches!(m["type"].as_str(), Some("reply" | "question")))
                            {
                                self.drew_card.store(true, Ordering::Relaxed);
                                if let Some(t) = st.turns.last_mut() {
                                    t.displayed_cards.push(card.clone());
                                }
                            }
                        } else {
                            self.drew_card.store(false, Ordering::Relaxed);
                        }
                    }
                    if tool == "vision"
                        && !is_error
                        && args.get("action").and_then(Value::as_str) == Some("disconnect")
                    {
                        *self.gsh.current_controls.lock().unwrap() = None;
                        {
                            let mut st = self.app.state.lock().unwrap();
                            st.annotated = false;
                            st.live_stream = None;
                        }
                        self.engine.clear_live_frame();
                    }

                    if tool != "annotate" {
                        if let Some(t) = self.app.state.lock().unwrap().turns.last_mut() {
                            match caller {
                                Caller::Main => t.main_gsh_calls += 1,
                                Caller::Queen => t.queen_gsh_calls += 1,
                                Caller::Worker => t.worker_gsh_calls += 1,
                            }
                            if is_error {
                                t.tool_errors += 1;
                            } else if unverified_input {
                                t.tool_unverified += 1;
                            } else {
                                t.tool_observed += 1;
                            }
                        }
                    }
                    let result: Result<ToolFeedback, String> = if self.cancel.load(Ordering::Relaxed)
                        && step_err.as_deref() == Some("aborted")
                    {
                        let mut st = self.app.state.lock().unwrap();
                        if let Some(t) = st.turns.last_mut() {
                            if let Some(s) = t.steps.get_mut(step_idx) {
                                s.ok = Some(false);
                                s.error = Some("aborted".into());
                                s.elapsed = Some(now_ms().saturating_sub(step_start));
                            }
                        }
                        Err("aborted".into())
                    } else {
                        let mut st = self.app.state.lock().unwrap();
                        let shot_id = last_png.map(StepImage::Png).or_else(||video.map(StepImage::Video)).map(|image| {
                            st.next_shot += 1;
                            let id = st.next_shot;
                            st.screenshots.insert(id, image);
                            id
                        });
                        if let Some(t) = st.turns.last_mut() {
                            if let Some(s) = t.steps.get_mut(step_idx) {
                                s.ok = Some(!is_error);
                                s.unverified = unverified_input;
                                s.image = shot_id;
                                s.error = step_err;
                                s.observation = step_obs;
                                s.elapsed = Some(now_ms().saturating_sub(step_start));
                            }
                        }
                        Ok(fb)
                    };
                    if !self.cancel.load(Ordering::Relaxed) {
                        {
                            let mut st = self.app.state.lock().unwrap();
                            if !self.cancel.load(Ordering::Acquire) {
                                st.phase = "thinking".into();
                            }
                        }
                        if self.gsh.client.is_connected() {
                            self.gsh.client.set_fx_session(true, true);
                        }
                        self.app.publish_now();
                    }
                    result
                }

                fn previous_exchange(&self) -> Option<Value> {
                    let st = self.app.state.lock().unwrap();
                    let prev = st.turns.iter().rev().nth(1)?;
                    let updates: Vec<_> = prev.steers.iter()
                        .filter(|s| s.kind.is_none())
                        .map(|s| &s.text).collect();
                    Some(json!({
                        "user": prev.prompt, "updates": updates,
                        "reply": prev.final_reply, "displayedCards": prev.displayed_cards
                    }))
                }

                fn displayed_cards(&self) -> Vec<Value> {
                    self.app.state.lock().unwrap().turns.last()
                        .map(|t| t.displayed_cards.clone()).unwrap_or_default()
                }

                fn current_controls(&self) -> Option<Value> {
                    self.gsh.current_controls.lock().unwrap().clone()
                }

                fn step_summaries(&self) -> Vec<TurnStepSummary> {
                    let st = self.app.state.lock().unwrap();
                    st.turns
                        .last()
                        .map(|t| {
                            t.steps
                                .iter()
                                .map(|s| TurnStepSummary {
                                    label: if s.unverified {
                                        format!("{}（输入已派发，效果未核实）", s.label)
                                    } else { s.label.clone() },
                                    ok: s.ok.unwrap_or(false),
                                    error: s.error.clone(),
                                    observation: s.observation.clone(),
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                }
            }

            let mut sink = AssistantSink {
                app: self,
                gsh: &gsh,
                engine: &engine,
                cancel: &cancel,
                drew_card: &drew_card,
                failures: FailureHistory::default(),
                control,
                start_ms,
            };

            let out = engine.run_turn(
                TurnRequest {
                    prompt,
                    instructions,
                    audio_wav,
                    fast,
                    hive,
                    start_ms,
                },
                &cancel,
                &mut sink,
            );
            if cancel.load(Ordering::Acquire) || out.as_ref().map_or(true, |o| o.runtime.error.is_some()) {
                if let Err(e) = gsh.client.release_input() {
                    // A failed turn can leave a gesture held, just like a user stop.
                    self.release();
                    return Err(format!("release_input: {}",e.code));
                }
            }
            let out = out?;

            let final_reply_for_card = {
                let mut st = self.state.lock().unwrap();
                let prev = st.usage.clone().unwrap_or_else(|| {
                    json!({
                        "inputTokens": 0,
                        "cachedInputTokens": 0,
                        "outputTokens": 0,
                        "reasoningOutputTokens": 0,
                        "totalTokens": 0
                    })
                });
                st.usage = Some(json!({
                    "inputTokens": prev["inputTokens"].as_u64().unwrap_or(0) + out.usage.input_tokens,
                    "cachedInputTokens": prev["cachedInputTokens"].as_u64().unwrap_or(0) + out.usage.cached_tokens,
                    "outputTokens": prev["outputTokens"].as_u64().unwrap_or(0) + out.usage.output_tokens,
                    "reasoningOutputTokens": prev["reasoningOutputTokens"].as_u64().unwrap_or(0) + out.usage.reasoning_tokens,
                    "totalTokens": prev["totalTokens"].as_u64().unwrap_or(0) + out.usage.total_tokens,
                }));
                let user_stopped = st.user_stopped;
                let mut reply_card: Option<String> = None;
                if let Some(t) = st.turns.last_mut() {
                    t.requests = Some(out.requests);
                    if !cancel.load(Ordering::Relaxed) && t.error.is_none() && !out.final_reply.trim().is_empty() {
                        t.final_reply = Some(out.final_reply);
                    }
                    if cancel.load(Ordering::Relaxed) && user_stopped {
                        t.stopped = true;
                    } else if cancel.load(Ordering::Relaxed) {
                        if t.error.is_none() {
                            t.error = Some("连接已断开".into());
                        }
                    } else if t.final_reply.is_none() && t.displayed_cards.is_empty() && t.error.is_none() {
                        t.error = Some("模型未给出最终答复。请先核对已有操作，再继续追问。".into());
                    } else if is_voice
                        && animations
                        && !drew_card.load(Ordering::Relaxed)
                        && t.error.is_none()
                    {
                        reply_card = t.final_reply.clone().filter(|s| !s.is_empty());
                    }
                }
                reply_card
            };
            // Skydive-style voice HUD mirroring: when the user spoke by voice while a window
            // is connected, show the reply or follow-up question directly on top of that window.
            if let Some(ans_text) = final_reply_for_card {
                if gsh.client.is_connected() && !cancel.load(Ordering::Relaxed) {
                    let looks_question = looks_like_question(&ans_text);
                    let card = if looks_question {
                        json!({
                            "marks": [{
                                "type": "question",
                                "title": "GSH 提问 · 请语音回答",
                                "label": ans_text,
                                "position": "top",
                                "voiceHint": true
                            }],
                            "replace": false,
                            "ttlMs": 20000
                        })
                    } else {
                        json!({
                            "marks": [{
                                "type": "reply",
                                "title": "GSH 语音回复",
                                "label": ans_text,
                                "position": "top",
                                "color": "blue"
                            }],
                            "replace": false,
                            "ttlMs": 14000
                        })
                    };
                    let (card_out, card_err) = execute_tool_call(
                        &gsh.client,
                        &gsh.tools,
                        "annotate",
                        card,
                        &AtomicBool::new(false),
                    );
                    if !card_err && card_out.data["annotated"].as_bool() == Some(true) {
                        self.state.lock().unwrap().annotated = true;
                    }
                }
            }
            Ok(())
        })();

        if let Err(err) = outcome {
            let user_stopped = {
                let mut st = self.state.lock().unwrap();
                let us = st.user_stopped;
                if let Some(t) = st.turns.last_mut() {
                    if cancel.load(Ordering::Relaxed) && us {
                        t.stopped = true;
                    } else {
                        t.error = Some(err);
                    }
                }
                us
            };
            if !(cancel.load(Ordering::Relaxed) && user_stopped) {
                self.release();
            }
        }

        {
            let mut st = self.state.lock().unwrap();
            if let Some(t) = st.turns.last_mut() {
                t.generating = None;
                t.elapsed = Some(now_ms().saturating_sub(start_ms));
            }
            *self.cancel.lock().unwrap() = None;
            st.phase = "idle".into();
        }
        if let Some(g) = self.gsh.lock().unwrap().clone() {
            if g.client.is_connected() {
                g.client.set_fx_session(false, false);
            }
        }
        self.publish_now();
    }

    pub fn clear_annotations(self: &Arc<Self>) {
        let Some(gsh) = self.gsh.lock().unwrap().clone() else {
            return;
        };
        let this = Arc::clone(self);
        thread::spawn(move || {
            let (_out, is_error) = execute_tool_call(
                &gsh.client,
                &gsh.tools,
                "annotate",
                json!({ "clear": true }),
                &AtomicBool::new(false),
            );
            if !is_error {
                this.state.lock().unwrap().annotated = false;
                this.publish_now();
            }
        });
    }

    pub fn stop(&self) {
        let vc = self.voice_cancel.lock().unwrap().take();
        if let Some(vc) = vc {
            vc.store(true, Ordering::SeqCst);
            let mut st = self.state.lock().unwrap();
            if st.voice_status.take().is_some() {
                if let Some(lab) = st.voice_lab.as_mut().filter(|v| v["phase"] == "running") {
                    lab["phase"] = json!("cancelled");
                }
                drop(st);
                self.publish_now();
            }
        }
        {
            let mut st = self.state.lock().unwrap();
            let Some(cancel) = self.cancel.lock().unwrap().clone() else { return };
            if cancel.swap(true, Ordering::SeqCst) { return; }
            st.user_stopped = true;
            st.phase = "stopping".into();
        }
        self.publish_now();
        let eng = self.engine.lock().unwrap().clone();
        if let Some(eng) = eng {
            eng.interrupt();
        }
    }

    pub fn release(&self) {
        let (gsh, eng) = {
            let mut st = self.state.lock().unwrap();
            st.runtime = None;
            st.warm_ms = None;
            st.warm_error = None;
            st.live_stream = None;
            st.capabilities = None;
            st.annotated = false;
            st.warming = false;
            (self.gsh.lock().unwrap().take(), self.engine.lock().unwrap().take())
        };
        if let Some(g) = gsh {
            let _ = g.client.close();
        }
        if let Some(e) = eng {
            e.close();
        }
    }

    pub fn reset(self: &Arc<Self>) -> Result<(), String> {
        {
            let mut st = self.state.lock().unwrap();
            if st.phase != "idle" {
                return Err("请先停止当前任务".into());
            }
            st.phase = "closing".into();
        }
        self.publish_now();
        self.stop();
        if let Some(stream) = self.voice_stream.lock().unwrap().take() {
            stream.cancel();
        }
        self.release();
        {
            let mut st = self.state.lock().unwrap();
            let models = self.paths.discover_models();
            let model = st.model.clone();
            let control = st.control;
            let fast = st.fast;
            let live = st.live;
            let stream = st.stream;
            let hive = st.hive;
            let animations = st.animations;
            *st = AssistantState::new(models);
            if st.models.contains(&model) {
                st.model = model;
            }
            st.control = control;
            st.fast = fast;
            st.live = live;
            st.stream = stream;
            st.hive = hive;
            st.animations = animations;
        }
        self.publish_now();
        Ok(())
    }

    pub fn close(&self) {
        self.stop();
        if let Some(stream) = self.voice_stream.lock().unwrap().take() {
            stream.cancel();
        }
        let _tg = self.turn_lock.lock().unwrap();
        self.release();
    }
}
