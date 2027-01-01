//! Host-independent GSH client shared by `gsh-mcp` and `GSH-Local` in-process embedding.
//! Exposes 4 unified surfaces: `vision` (observe/connect), `screen` (pixel/key/scroll/drag),
//! `annotate` (click-through visual overlay), and `control` (accessibility controls).
use crate::{
    chromium::{page_history, page_point, ChromiumSession, DomReadyCallback},
    context::{match_outcome, validate_context, ContextJournal},
    job::JobGroup,
    native::{
        catalog, helper_path, match_windows, parse_f64_2, parse_f64_4, source_for,
        window_at, CapturedFrame, NativeChannel, SampleOutput, SourceChoice, SourceSpec, TailState,
    },
    program::{execute_program, ActionOutcome, IoCaps, ProgramIo, ProgramStepError},
    screen::{
        compile_annotations, point_to_source, screen_steps, CoreError,
        FrameMeta, ScreenPlan,
    },
};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    env,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod actions;
mod video;
pub use video::{VideoFeed, VideoSample};
mod worker;
pub use actions::uncertain_dispatch;
pub use worker::{WorkerSession, WorkerSubmission, WorkerWatch};

fn any_op(args: &Map<String, Value>, matches: impl Fn(&str) -> bool) -> bool {
    args.get("op").and_then(Value::as_str).is_some_and(&matches)
        || args.get("actions").and_then(Value::as_array).is_some_and(|events|
            events.iter().any(|e| e["op"].as_str().is_some_and(&matches)))
}

pub fn sends_input(tool: &str, args: &Map<String, Value>) -> bool {
    match tool {
        "screen" => any_op(args, |op| !matches!(op, "state" | "wait")),
        "control" => any_op(args, |op| matches!(op, "press" | "check" | "set" | "reveal" | "center")),
        _ => false,
    }
}

fn screen_actions(args: Map<String, Value>) -> Result<Value, CoreError> {
    let input = action_list(args, &["via", "waitMs"])?;
    for (index, event) in input["actions"].as_array().unwrap().iter().enumerate() {
        actions::check_fields(event, index)?;
    }
    Ok(input)
}

#[test]
fn relative_motion_preserves_the_requested_delta_and_rejects_tracking() {
    let delta = json!({"op":"moveBy","dx":-17,"dy":31});
    assert_eq!(normalize_call("screen", &delta).unwrap()["actions"], json!([delta]));
    assert!(normalize_call("screen", &json!({"op":"look","x":500,"y":500})).is_err());
    assert!(normalize_call("screen", &json!({"op":"moveBy","dx":1,"dy":2,"trackMs":500})).is_err());
}

// Normalize only the envelope. Single and batched events use the same compiler.
fn action_list(mut args: Map<String, Value>, options: &[&str]) -> Result<Value, CoreError> {
    let mut out = Map::new();
    for key in options {
        if let Some(v) = args.remove(*key) { out.insert((*key).into(), v); }
    }
    let events = match args.remove("actions") {
        Some(_) if !args.is_empty() => return Err(CoreError::new("mixed_screen_actions")),
        Some(Value::Array(a)) if !a.is_empty() && a.len() <= 256 => a,
        None if args.contains_key("op") => vec![Value::Object(args)],
        _ => return Err(CoreError::new("action_required")),
    };
    out.insert("actions".into(), Value::Array(events));
    Ok(Value::Object(out))
}

const WINDOWS: bool = cfg!(windows);

/// Keep ordinary `_blank` links in the same background tab on disposable profiles.
const SAME_TAB_LINKS: &str = r#"(() => {
  const update = a => {
    if (a instanceof HTMLAnchorElement && a.target.toLowerCase() === '_blank' &&
        !a.hasAttribute('download') && ['http:', 'https:'].includes(a.protocol)) a.target = '_self'
  }
  new MutationObserver(records => {
    for (const r of records) {
      if (r.type === 'attributes') update(r.target)
      else for (const node of r.addedNodes) {
        if (node.nodeType !== 1) continue
        update(node)
        for (const link of node.querySelectorAll('a[target]')) update(link)
      }
    }
  }).observe(document,{subtree:true,childList:true,attributes:true,attributeFilter:['target','href']})
})()"#;

static UUID_SEQ: AtomicU64 = AtomicU64::new(1);
static CONN_SEQ: AtomicU64 = AtomicU64::new(1);

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn new_uuid() -> String {
    let seq = UUID_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id() as u64;
    let stack_hint = (&seq as *const u64) as usize as u64;
    let hi = splitmix64((nanos as u64) ^ (pid << 32) ^ seq.wrapping_mul(0x517c_c1b7_2722_0a95));
    let lo = splitmix64(((nanos >> 64) as u64) ^ stack_hint ^ seq.rotate_left(17));
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&hi.to_be_bytes());
    b[8..].copy_from_slice(&lo.to_be_bytes());
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn is_safe_positive_int(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return (1..=9_007_199_254_740_991).contains(&n).then_some(n);
    }
    if let Some(n) = v.as_i64() {
        return (1..=9_007_199_254_740_991).contains(&n).then_some(n as u64);
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&f) {
            return Some(f as u64);
        }
    }
    None
}

fn num_json(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v >= i64::MIN as f64 && v <= i64::MAX as f64 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

fn f64_2_json(a: [f64; 2]) -> Value {
    json!([num_json(a[0]), num_json(a[1])])
}

fn f64_4_json(a: [f64; 4]) -> Value {
    json!([num_json(a[0]), num_json(a[1]), num_json(a[2]), num_json(a[3])])
}

fn cancelled(a: &AtomicBool, b: Option<&AtomicBool>) -> bool {
    a.load(Ordering::Relaxed) || b.is_some_and(|x| x.load(Ordering::Relaxed))
}

fn sleep_until_cancel(ms: u64, a: &AtomicBool, b: Option<&AtomicBool>) -> Result<(), CoreError> {
    if cancelled(a, b) {
        return Err(CoreError::new("aborted"));
    }
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        if cancelled(a, b) {
            return Err(CoreError::new("aborted"));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(());
        }
        let step = (deadline - now).min(Duration::from_millis(20));
        thread::sleep(step);
    }
}

fn is_valid_ipv4(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u8>().is_ok())
}

fn is_local_bare_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host == "[::1]"
        || (host.starts_with("127.") && is_valid_ipv4(host))
}

fn is_domain_bare_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let tld = labels[labels.len() - 1];
    let valid_tld = (tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
        || (tld.len() > 4
            && tld[..4].eq_ignore_ascii_case("xn--")
            && tld[4..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    if !valid_tld {
        return false;
    }
    labels[..labels.len() - 1]
        .iter()
        .all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

fn split_bare_authority(raw: &str) -> (&str, Option<&str>, &str) {
    let end = raw.find(['/', '?', '#']).unwrap_or(raw.len());
    let (auth, rest) = raw.split_at(end);
    if auth.starts_with('[') {
        if let Some(close) = auth.find(']') {
            let host = &auth[..=close];
            let after = &auth[close + 1..];
            if let Some(port) = after.strip_prefix(':') {
                return (host, Some(port), rest);
            }
            if after.is_empty() {
                return (host, None, rest);
            }
        }
        return (auth, None, rest);
    }
    if let Some(colon) = auth.rfind(':') {
        return (&auth[..colon], Some(&auth[colon + 1..]), rest);
    }
    (auth, None, rest)
}

fn has_scheme_prefix(raw: &str) -> bool {
    if let Some(pos) = raw.find("://") {
        let s = &raw[..pos];
        let mut bytes = s.bytes();
        if let Some(first) = bytes.next() {
            return first.is_ascii_alphabetic()
                && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        }
    }
    false
}

fn has_blocked_non_http_scheme(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    [
        "javascript:",
        "data:",
        "file:",
        "about:",
        "chrome:",
        "mailto:",
        "vbscript:",
        "blob:",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
}

fn parse_and_normalize_http_url(raw: &str) -> Result<String, CoreError> {
    let Some(pos) = raw.find("://") else {
        return Err(CoreError::new("http_url_required"));
    };
    let scheme = raw[..pos].to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(CoreError::new("http_url_required"));
    }
    let after_scheme = &raw[pos + 3..];
    let end = after_scheme.find(['/', '?', '#']).unwrap_or(after_scheme.len());
    let (authority, rest) = after_scheme.split_at(end);
    if authority.is_empty() || authority.contains('@') {
        return Err(CoreError::new("http_url_required"));
    }
    let (host_raw, port_opt) = if authority.starts_with('[') {
        let Some(close) = authority.find(']') else {
            return Err(CoreError::new("http_url_required"));
        };
        let h = &authority[..=close];
        let inner = &authority[1..close];
        if inner.is_empty()
            || !inner
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return Err(CoreError::new("http_url_required"));
        }
        let trailing = &authority[close + 1..];
        if trailing.is_empty() {
            (h, None)
        } else if let Some(p) = trailing.strip_prefix(':') {
            (h, Some(p))
        } else {
            return Err(CoreError::new("http_url_required"));
        }
    } else if let Some(colon) = authority.rfind(':') {
        let h = &authority[..colon];
        let p = &authority[colon + 1..];
        if h.contains(':') {
            return Err(CoreError::new("http_url_required"));
        }
        (h, Some(p))
    } else {
        (authority, None)
    };

    if host_raw.is_empty() {
        return Err(CoreError::new("http_url_required"));
    }
    let host_lower = host_raw.to_ascii_lowercase();
    if !host_lower.starts_with('[')
        && !host_lower
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(CoreError::new("http_url_required"));
    }

    let port_norm: Option<u16> = match port_opt {
        None | Some("") => None,
        Some(p) => {
            if !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(CoreError::new("http_url_required"));
            }
            let num: u16 = p.parse().map_err(|_| CoreError::new("http_url_required"))?;
            let is_default = (scheme == "http" && num == 80) || (scheme == "https" && num == 443);
            if is_default { None } else { Some(num) }
        }
    };

    let path_and_rest = if rest.is_empty() {
        "/".to_string()
    } else if rest.starts_with('/') {
        rest.to_string()
    } else {
        format!("/{rest}")
    };

    match port_norm {
        Some(p) => Ok(format!("{scheme}://{host_lower}:{p}{path_and_rest}")),
        None => Ok(format!("{scheme}://{host_lower}{path_and_rest}")),
    }
}

pub fn browser_url(args: &Value) -> Result<String, CoreError> {
    if !WINDOWS {
        return Err(CoreError::new("windows_required"));
    }
    let Some(obj) = args.as_object() else {
        return Err(CoreError::new("http_url_required"));
    };
    if let Some(field) = obj.keys()
        .find(|k| !matches!(k.as_str(), "action" | "url" | "ms" | "fresh" | "document"))
    {
        return Err(CoreError::with_hint("choose_one_source", format!(
            "Unexpected browser parameter {field}. Use vision with action browser and url only to open a temporary page. No page was opened."
        )));
    }
    if let Some(ms_v) = obj.get("ms") {
        if is_safe_positive_int(ms_v).is_none() {
            return Err(CoreError::new("invalid_wait"));
        }
    }
    let Some(url_str) = obj.get("url").and_then(Value::as_str) else {
        return Err(CoreError::new("http_url_required"));
    };
    let trimmed = url_str.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err(CoreError::new("http_url_required"));
    }
    let mut raw = trimmed.to_string();
    if !has_scheme_prefix(&raw) && !has_blocked_non_http_scheme(&raw) {
        let (host, port_opt, _) = split_bare_authority(&raw);
        let valid_port = port_opt.is_none_or(|p| {
            !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit())
        });
        if valid_port {
            if is_local_bare_host(host) {
                raw = format!("http://{raw}");
            } else if is_domain_bare_host(host) {
                raw = format!("https://{raw}");
            }
        }
    }
    parse_and_normalize_http_url(&raw)
}

pub fn source_rect_to_image_units(rect: [f64; 4], frame: &FrameMeta) -> Option<[i64; 4]> {
    let [vl, vt, vw, vh] = frame.pixels;
    if vw <= 0.0 || vh <= 0.0 {
        return None;
    }
    let (iw, ih) = (1000, 1000);
    let l = rect[0].max(vl);
    let t = rect[1].max(vt);
    let r = (rect[0] + rect[2]).min(vl + vw);
    let d = (rect[1] + rect[3]).min(vt + vh);
    if r <= l || d <= t {
        return None;
    }
    let iw_f = iw as f64;
    let ih_f = ih as f64;
    let x0 = (((l - vl) / vw) * iw_f)
        .floor()
        .clamp(0.0, (iw as i64 - 1).max(0) as f64) as i64;
    let y0 = (((t - vt) / vh) * ih_f)
        .floor()
        .clamp(0.0, (ih as i64 - 1).max(0) as f64) as i64;
    let x1 = ((((r - vl) / vw) * iw_f).ceil() as i64)
        .max(x0 + 1)
        .min(iw as i64);
    let y1 = ((((d - vt) / vh) * ih_f).ceil() as i64)
        .max(y0 + 1)
        .min(ih as i64);
    Some([x0, y0, x1 - x0, y1 - y0])
}

fn known_role(raw: &str) -> Option<&'static str> {
    let lower = raw.to_ascii_lowercase();
    let stripped = lower.strip_prefix("ax").unwrap_or(&lower);
    let clean: String = stripped
        .chars()
        .filter(|&c| c != ' ' && c != '_' && c != '-')
        .collect();
    match clean.as_str() {
        "button" => Some("AXButton"),
        "link" => Some("AXLink"),
        "checkbox" => Some("AXCheckBox"),
        "radiobutton" => Some("AXRadioButton"),
        "textfield" => Some("AXTextField"),
        "combobox" => Some("AXComboBox"),
        "tab" => Some("AXTab"),
        "menuitem" => Some("AXMenuItem"),
        "statictext" => Some("AXStaticText"),
        "cell" => Some("AXCell"),
        "columnheader" => Some("AXColumnHeader"),
        "row" => Some("AXRow"),
        "slider" => Some("AXSlider"),
        "document" => Some("AXDocument"),
        "scrollbar" => Some("AXScrollBar"),
        "image" => Some("AXImage"),
        _ => None,
    }
}

fn normalize_role_obj(obj: &mut Map<String, Value>) {
    if let Some(r) = obj.get("role").and_then(Value::as_str) {
        if let Some(canon) = known_role(r) {
            if canon != r {
                obj.insert("role".into(), json!(canon));
            }
        }
    }
}

pub fn normalize_call(tool: &str, args: &Value) -> Result<Value, CoreError> {
    let mut obj = args.as_object().cloned().unwrap_or_default();
    normalize_role_obj(&mut obj);
    if let Some(w) = obj.get_mut("within").and_then(Value::as_object_mut) {
        normalize_role_obj(w);
    }
    if let Some(steps) = obj.get_mut("actions").and_then(Value::as_array_mut) {
        for s in steps.iter_mut() {
            if let Some(so) = s.as_object_mut() {
                normalize_role_obj(so);
                if let Some(w) = so.get_mut("within").and_then(Value::as_object_mut) {
                    normalize_role_obj(w);
                }
            }
        }
    }
    if let Some(f) = obj.get_mut("filter").and_then(Value::as_object_mut) {
        normalize_role_obj(f);
    }
    if let Some(until) = obj.get_mut("until").and_then(Value::as_array_mut) {
        for u in until.iter_mut() {
            if let Some(uo) = u.as_object_mut() {
                normalize_role_obj(uo);
            }
        }
    }

    if tool == "vision" {
        let action = obj
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if action != "read" && ["mode", "within", "role", "contains", "limit"].iter().any(|k| obj.contains_key(*k)) {
            return Err(CoreError::new("read_fields_only"));
        }
        if action == "browser" && obj.contains_key("full") {
            obj.remove("full");
        }
        if matches!(action.as_str(), "browser" | "wait" | "elements")
            && obj.contains_key("timeoutMs")
            && !obj.contains_key("until")
            && !obj.contains_key("ms")
        {
            if let Some(t) = obj.remove("timeoutMs") {
                obj.insert("ms".into(), t);
            }
        }
        let fb = obj
            .get("feedback")
            .and_then(Value::as_str)
            .map(str::to_string);
        if fb.as_deref() == Some("context") && action == "elements" && obj.contains_key("query") {
            return Err(CoreError::new("invalid_feedback"));
        }
        if action == "elements" && fb.as_deref() == Some("context") {
            obj.remove("feedback");
            obj.insert("action".into(), json!("context"));
            return Ok(Value::Object(obj));
        }
        if action == "elements" && fb.as_deref() == Some("controls") {
            if !obj.contains_key("filter") {
                obj.insert("filter".into(), json!({}));
            }
            return Ok(Value::Object(obj));
        }
        if (action == "context" && fb.as_deref() == Some("context"))
            || (matches!(action.as_str(), "view" | "wait") && fb.as_deref() == Some("image"))
        {
            obj.remove("feedback");
            return Ok(Value::Object(obj));
        }
        return Ok(Value::Object(obj));
    }

    if tool == "control" {
        return action_list(obj, &[]);
    }
    if tool == "screen" {
        return screen_actions(obj);
    }

    Ok(Value::Object(obj))
}

fn union_rect(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let l = a[0].min(b[0]);
    let t = a[1].min(b[1]);
    let r = (a[0] + a[2]).max(b[0] + b[2]);
    let d = (a[1] + a[3]).max(b[1] + b[3]);
    [l, t, r - l, d - t]
}

fn merge_change_rects(events: Option<&Vec<Value>>) -> Option<[f64; 4]> {
    let mut out: Option<[f64; 4]> = None;
    for e in events? {
        if let Some(p) = parse_f64_4(&e["pixels"]) {
            out = Some(match out {
                Some(cur) => union_rect(cur, p),
                None => p,
            });
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct CallOutput {
    pub data: Value,
    pub png: Option<Vec<u8>>,
    pub overview: Option<Vec<u8>>,
}

impl CallOutput {
    fn from_value(data: Value) -> Self {
        Self {
            data,
            png: None,
            overview: None,
        }
    }

    fn merge_json(&mut self, extra: Value) {
        if let (Some(dst), Some(src)) = (self.data.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
    }

    fn merge_output(&mut self, other: CallOutput) {
        self.merge_json(other.data);
        if other.png.is_some() {
            self.png = other.png;
        }
        if other.overview.is_some() {
            self.overview = other.overview;
        }
    }
}

#[derive(Debug, Clone)]
pub struct LiveFrame {
    pub source: String,
    pub version: u64,
    pub image_id: String,
    pub size: Option<[f64; 2]>,
    pub pixels: Option<[f64; 4]>,
    pub image_size: Option<[u32; 2]>,
    pub change_rect: Option<[i64; 4]>,
    pub png: Vec<u8>,
    pub timestamp: u64,
}

pub type LiveFrameCallback = Arc<dyn Fn(LiveFrame) + Send + Sync>;

pub struct ClientConfig {
    pub allow_display: bool,
    pub allow_audio: bool,
    pub allow_downloads: bool,
    pub same_tab: bool,
    pub page_input: bool,
    pub isolated: bool,
    pub action_animations: bool,
    pub helper_home: Option<PathBuf>,
    pub on_live_frame: Option<LiveFrameCallback>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            allow_display: false,
            allow_audio: false,
            allow_downloads: true,
            same_tab: false,
            page_input: WINDOWS,
            isolated: false,
            action_animations: WINDOWS,
            helper_home: None,
            on_live_frame: None,
        }
    }
}

struct PageSession {
    session_id: String,
    target_id: String,
    navigating: Arc<Mutex<Option<String>>>,
    dom_ready: Arc<AtomicBool>,
}

struct Connection {
    id: u64,
    observations: Option<video::Observations>,
    video_rgb: bool,
    video_delta: bool,
    sync: Arc<(Mutex<SyncState>, Condvar)>,
    channel: Arc<NativeChannel>,
    session: String,
    token: String,
    client: String,
    source: SourceSpec,
    desktop: bool,
    background_only: bool,
    system_input: bool,
    control: AtomicBool,
    needs_view: AtomicBool,
    document: AtomicBool,
    context_document: AtomicBool,
    isolated: AtomicBool,
    abort: Arc<AtomicBool>,
    tail: Mutex<TailState>,
    last_size: Mutex<Option<[f64; 2]>>,
    last_fx_point: Mutex<Option<[f64; 2]>>,
    // UIA issues independent refs for document and window reads. Retain only
    // their geometry for preview. Native dispatch still validates the live ref.
    fx_bounds: Mutex<[HashMap<String, [f64; 4]>; 2]>,
    journal: Mutex<ContextJournal>,
    browser: Mutex<Option<Arc<ChromiumSession>>>,
    page_session: Mutex<Option<Arc<PageSession>>>,
    input: Mutex<actions::State>,
}

impl Connection {
    fn stop_flow(&self, id: &str) {
        // Cleanup must reach the original session even after the user steers.
        let _ = self.channel.call_with_stops_timeout(
            json!({"op":"flow-stop","session":self.session,"action_id":id,"client":self.client}),
            &AtomicBool::new(false), &[], Duration::from_secs(2),
        );
    }

    fn read(&self, mut params: Value, cancel: &AtomicBool) -> Result<Value, CoreError> {
        if cancelled(cancel, Some(&self.abort)) {
            return Err(CoreError::new("aborted"));
        }
        if let Some(obj) = params.as_object_mut() {
            obj.insert("session".into(), json!(self.session));
        }
        let scan = WINDOWS && params["op"] == "ax";
        let document = params["document"] == true;
        let (input_stop, steering) = {
            let st = self.sync.0.lock().unwrap();
            (Arc::clone(&st.input_stop), st.steering.clone())
        };
        let mut stops: Vec<&AtomicBool> = vec![self.abort.as_ref(), input_stop.as_ref()];
        if let Some(flag) = steering.as_deref() {
            stops.push(flag);
        }
        let result = self.channel.call_with_stops(params, cancel, &stops)?.json;
        if scan {
            let bounds = result["items"].as_array().into_iter().flatten()
                .filter_map(|item| Some((item["ref"].as_str()?.to_owned(), parse_f64_4(&item["bounds"])?)))
                .collect();
            self.fx_bounds.lock().unwrap()[usize::from(document)] = bounds;
        }
        Ok(result)
    }

    fn close(&self) -> Result<(), CoreError> {
        self.abort.store(true, Ordering::SeqCst);
        // Give an admitted action a short window to observe the stop flag and
        // release any physical input before tearing down its transport.
        actions::cleanup_bounded(self, Duration::from_secs(2));
        self.channel.close();
        {
            self.tail.lock().unwrap().live = false;
            self.tail.lock().unwrap().raw = None;
        }
        let browser = self.browser.lock().unwrap().take();
        if let Some(b) = browser {
            return b.close();
        }
        Ok(())
    }
}

#[derive(Default)]
struct SyncState {
    // Input admission and retirement share this lock. Never hold it for an
    // RPC. The already admitted event owns its completion and receipt.
    steering: Option<Arc<AtomicBool>>,
    retiring: bool,
    progress: Option<Value>,
    worker: Option<worker::ActiveWorker>,
    receipt_only: bool,
    busy: bool,
    stream_sampling: bool,
    input_stop: Arc<AtomicBool>,
}

struct BusyGuard<'a>(&'a (Mutex<SyncState>, Condvar));
impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        let (mu, cv) = self.0;
        let mut st = mu.lock().unwrap();
        st.busy = false;
        st.receipt_only = false;
        st.retiring = false;
        st.progress = None;
        // A release request raises this flag to interrupt an in-flight action.
        // Clear it at the action boundary so a bounded release timeout cannot
        // poison the next independent call.
        st.input_stop.store(false, Ordering::SeqCst);
        cv.notify_all();
    }
}

struct StreamSamplingGuard<'a>(&'a (Mutex<SyncState>, Condvar));
impl Drop for StreamSamplingGuard<'_> {
    fn drop(&mut self) {
        let (mu, cv) = self.0;
        mu.lock().unwrap().stream_sampling = false;
        cv.notify_all();
    }
}

struct FirstFeedbackOpts {
    opportunistic: bool,
    filter: Option<Value>,
    context: Option<Value>,
    include_image: bool,
    document: Option<bool>,
}

struct ObserveOpts {
    settle_max_ms: u64,
    exact_wait_ms: u64,
    quiet_ms: u64,
    action_ms: u64,
}

impl Default for ObserveOpts {
    fn default() -> Self {
        Self {
            settle_max_ms: 0,
            exact_wait_ms: 0,
            quiet_ms: 85,
            action_ms: 0,
        }
    }
}

struct BrowserPrepared {
    source: SourceSpec,
    browser: Arc<ChromiumSession>,
    target_id: String,
    url: String,
    same_tab: bool,
    navigating: Arc<Mutex<Option<String>>>,
    dom_ready: Arc<AtomicBool>,
}

pub struct GshClient {
    config: ClientConfig,
    control_feedback: bool,
    video_observations: bool,
    video: std::sync::OnceLock<VideoFeed>,
    action_animations: AtomicBool,
    helper: PathBuf,
    job: Option<JobGroup>,
    sync: Arc<(Mutex<SyncState>, Condvar)>,
    current: Arc<Mutex<Option<Arc<Connection>>>>,
}

impl GshClient {
    pub fn new(mut config: ClientConfig) -> Self {
        config.same_tab = config.same_tab || config.page_input;
        let anim = WINDOWS && config.action_animations;
        let helper = helper_path(config.helper_home.as_deref());
        let job = JobGroup::new().ok();
        Self {
            config,
            control_feedback: false,
            video_observations: false,
            video: std::sync::OnceLock::new(),
            action_animations: AtomicBool::new(anim),
            helper,
            job,
            sync: Arc::new((
                Mutex::new(SyncState::default()),
                Condvar::new(),
            )),
            current: Arc::new(Mutex::new(None)),
        }
    }

    pub fn with_steering(self, pending: Arc<AtomicBool>) -> Self {
        self.sync.0.lock().unwrap().steering = Some(pending);
        self
    }

    /// Include controls with the initial image and after semantic actions or
    /// point clicks. Existing feedback options take precedence.
    pub fn with_control_feedback(mut self) -> Self {
        self.control_feedback = true;
        self
    }

    /// Opt into RGB delivery for subsequent connections. The original live
    /// frame callback remains the fallback for older or unavailable helpers.
    pub fn enable_video(&self, feed: VideoFeed) -> bool {
        WINDOWS && self.config.on_live_frame.is_some() && self.video.set(feed).is_ok()
    }

    pub fn set_action_animations(&self, enabled: bool) {
        self.action_animations.store(WINDOWS && enabled, Ordering::Relaxed);
    }

    pub fn action_animations(&self) -> bool {
        self.action_animations.load(Ordering::Relaxed)
    }

    pub fn is_connected(&self) -> bool {
        self.current.lock().unwrap().is_some()
    }

    /// Use with enable_video for an embedded consumer that reads RGB receipts.
    pub fn with_video_observations(mut self) -> Self {
        self.video_observations = true;
        self
    }

    pub fn video_observation(&self, id: &str) -> Option<Arc<VideoSample>> {
        self.current_conn()?.observations.as_ref()?.get(id)
    }

    /// Fire-and-forget overlay animation / HUD banner on the connected window.
    pub fn play_fx(&self, fx: Value) {
        if !self.action_animations() {
            return;
        }
        if let Some(c) = self.current_conn() {
            emit_fx(&c, true, fx);
        }
    }

    /// Keep the Cobalt takeover border and virtual pointer persistently alive during a turn,
    /// and smoothly fade them out once the assistant finishes.
    pub fn set_fx_session(&self, active: bool, thinking: bool) {
        if !self.action_animations() {
            return;
        }
        if let Some(c) = self.current_conn() {
            emit_fx(
                &c,
                true,
                json!({ "kind": "session", "active": active, "thinking": thinking }),
            );
        }
    }

    /// End a held gesture on user interruption between calls. This uses the
    /// original route, including when the window has since lost foreground.
    pub fn release_input(&self) -> Result<bool, CoreError> {
        {
            let st = self.sync.0.lock().unwrap();
            if st.busy {
                // Only the busy call can lower its stop flag. Acquiring the
                // held-state lock doesn't mean a legacy action has finished.
                st.input_stop.store(true, Ordering::SeqCst);
            }
        }
        match self.current_conn() {
            Some(c) => actions::release_held_bounded(&c, Duration::from_secs(2)),
            None => Ok(false),
        }
    }

    pub fn close(&self) -> Option<String> {
        let prev = self.current.lock().unwrap().take();
        if let Some(c) = prev {
            if c.close().is_err() {
                return Some("temporary_profile_cleanup_failed".into());
            }
        }
        None
    }

    pub fn call(&self, tool: &str, args: Value, cancel: &AtomicBool) -> Result<CallOutput, CoreError> {
        self.call_with_worker(tool, args, cancel, None)
    }

    pub(crate) fn call_with_worker(&self, tool: &str, args: Value, cancel: &AtomicBool,
        submission: Option<&WorkerSubmission>) -> Result<CallOutput, CoreError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(CoreError::new("aborted"));
        }
        {
            let (mu, cv) = &*self.sync;
            let mut st = mu.lock().unwrap();
            while st.stream_sampling {
                if cancel.load(Ordering::Relaxed) {
                    return Err(CoreError::new("aborted"));
                }
                let (next, _) = cv.wait_timeout(st, Duration::from_millis(20)).unwrap();
                st = next;
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(CoreError::new("aborted"));
            }
            if st.busy {
                return Err(CoreError::new("busy"));
            }
            st.admit(submission)?;
            st.busy = true;
        }
        let _guard = BusyGuard(&self.sync);
        // Admission consumes the sequence. While busy, no other caller can
        // install a new connection. Reject before sampling, releasing, or
        // attributing a receipt to a different window.
        if submission.is_some_and(|s| !s.matches_source(self.current_conn().as_deref())) {
            return Ok(CallOutput::from_value(json!({
                "ok": false, "sent": false, "error": "stale_connection"
            })));
        }
        let input = submission.filter(|_| args.as_object().is_some_and(|a| sends_input(tool, a)));
        if let Some(expected) = input.and_then(WorkerSubmission::frame) {
            let c = self.current_conn().ok_or_else(|| CoreError::new("connect_first"))?;
            let motion = tool == "screen" && matches!(args["op"].as_str(), Some("move" | "moveBy"))
                && !c.input.lock().unwrap().held();
            if !matches!(tool, "screen" | "control") || args.get("actions").is_some()
                || args.get("waitMs").is_some() || args.get("feedback").is_some()
                || c.page_session.lock().unwrap().is_some()
                || !video::bind(&c, expected, motion, cancel)
            {
                return Ok(CallOutput::from_value(json!({"ok":false,"sent":false,"error":"stale_video"})));
            }
            self.sync.0.lock().unwrap().receipt_only = true;
        }
        let batch = tool == "screen";
        let mut output = self.call_inner(tool, args, cancel);
        if batch && (output.is_err() || cancel.load(Ordering::Relaxed)) {
            if let Some(c) = self.current_conn() {
                let cleanup = actions::release_held(&c);
                if let Ok(ref mut reply) = output {
                    if reply.data["ok"] == true {
                        reply.merge_json(json!({"ok":false,"error":"aborted"}));
                    }
                    match cleanup {
                        Ok(true) => reply.merge_json(json!({"released":true,"buttons":[],"heldKeys":[]})),
                        Err(e) => reply.data["releaseError"] = json!(e.code),
                        Ok(false) => {}
                    }
                }
            }
        }
        if let Some(ticket) = input {
            self.record_input(ticket, &output);
        }
        output
    }

    fn current_conn(&self) -> Option<Arc<Connection>> {
        self.current.lock().unwrap().clone()
    }

    #[cfg(windows)]
    fn resolve_windows_application(app: &str) -> Result<PathBuf, CoreError> {
        let name = app.trim();
        let name = name.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(name);
        if name.trim().is_empty() {
            return Err(CoreError::new("app_required"));
        }
        let missing = || CoreError::new("app_not_found");
        let lower = name.to_lowercase();
        let shortcut = lower.ends_with(".lnk") || lower.ends_with(".url");
        let binary = lower.ends_with(".exe") || lower.ends_with(".com");
        // An explicit path is a single target. Never reuse its basename to
        // select a different installed application when the path is missing.
        if name.contains(['\\', '/', ':']) {
            let path = Path::new(name);
            if !(shortcut || binary) || !path.is_file() {
                return Err(missing());
            }
            return std::path::absolute(path).map_err(|_| missing());
        }
        if name.contains(['*', '?', '"']) {
            return Err(missing());
        }

        if !shortcut {
            let key = lower.strip_suffix(".exe").unwrap_or(&lower);
            let system = match key {
                "notepad" => Some("notepad.exe"),
                "calc" | "calculator" => Some("calc.exe"),
                "mspaint" | "paint" => Some("mspaint.exe"),
                _ => None,
            };
            if let (Some(root), Some(file)) = (env::var_os("SystemRoot"), system) {
                let path = PathBuf::from(root).join("System32").join(file);
                if path.is_file() { return Ok(path); }
            }
            let browser = match key {
                "chrome" | "google chrome" | "googlechrome" => Some(r"Google\Chrome\Application\chrome.exe"),
                "edge" | "msedge" | "microsoft edge" | "microsoftedge" => Some(r"Microsoft\Edge\Application\msedge.exe"),
                "chrome canary" | "google chrome canary" => Some(r"Google\Chrome SxS\Application\chrome.exe"),
                _ => None,
            };
            if let Some(relative) = browser {
                let user = env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(r"AppData\Local"));
                for root in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"].into_iter()
                    .filter_map(env::var_os).map(PathBuf::from).chain(user)
                {
                    let path = root.join(relative);
                    if path.is_file() { return Ok(path); }
                }
            }
        }

        let executable = if binary || shortcut { name.to_owned() } else { format!("{name}.exe") };
        let apps = env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join(r"Microsoft\WindowsApps"));
        let path = env::var_os("PATH").unwrap_or_default();
        for dir in env::split_paths(&path).chain(apps).filter(|dir| dir.is_absolute()) {
            let file = dir.join(&executable);
            if file.is_file() { return Ok(file); }
        }
        if binary { return Err(missing()); }

        // A friendly name must identify exactly one shortcut. Directory
        // enumeration order, punctuation and substrings are not identity.
        let key = lower.strip_suffix(".lnk").or_else(|| lower.strip_suffix(".url")).unwrap_or(&lower);
        let mut found: Option<PathBuf> = None;
        for (base, relative, max_depth) in [
            ("USERPROFILE", "Desktop", 0), ("PUBLIC", "Desktop", 0),
            ("APPDATA", r"Microsoft\Windows\Start Menu\Programs", 8),
            ("ProgramData", r"Microsoft\Windows\Start Menu\Programs", 8),
        ] {
            let Some(root) = env::var_os(base) else { continue };
            let root = PathBuf::from(root).join(relative);
            let mut pending = vec![(root, 0u8)];
            while let Some((dir, depth)) = pending.pop() {
                if depth > max_depth { continue; }
                let Ok(entries) = fs::read_dir(dir) else { continue };
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Ok(kind) = entry.file_type() else { continue };
                    if kind.is_dir() {
                        pending.push((path, depth + 1));
                    } else if kind.is_file()
                        && path.extension().is_some_and(|v| v.eq_ignore_ascii_case("lnk") || v.eq_ignore_ascii_case("url"))
                        && (!shortcut || path.file_name().and_then(|v| v.to_str()).is_some_and(|v| v.to_lowercase() == lower))
                        && path.file_stem().and_then(|v| v.to_str()).is_some_and(|v| v.to_lowercase() == key)
                    {
                        if let Some(previous) = found.as_ref() {
                            // Installed apps often put the same shortcut in both locations.
                            if previous.extension() == path.extension()
                                && entry.metadata().is_ok_and(|m| m.len() <= 65536)
                                && fs::metadata(previous).is_ok_and(|m| m.len() <= 65536)
                                && fs::read(previous).is_ok_and(|a| fs::read(&path).is_ok_and(|b| a == b))
                            { continue; }
                            return Err(CoreError::new("ambiguous_app"));
                        }
                        found = Some(path);
                    }
                }
            }
        }
        found.ok_or_else(missing)
    }

    fn launch_application(&self, args: &Value, cancel: &AtomicBool) -> Result<CallOutput, CoreError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(CoreError::new("aborted"));
        }
        let app = args
            .get("app")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| CoreError::new("app_required"))?;
        let argv: Vec<&str> = match args.get("args") {
            None => Vec::new(),
            Some(Value::Array(values)) => values
                .iter()
                .map(|value| value.as_str().ok_or_else(|| CoreError::new("invalid_launch_args")))
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(CoreError::new("invalid_launch_args")),
        };

        #[cfg(any(windows, target_os = "macos"))]
        let spawn = |command: &mut std::process::Command| {
            if cancel.load(Ordering::Acquire) {
                return Err(CoreError::new("aborted"));
            }
            self.sync.0.lock().unwrap().check_input()?;
            command.spawn().map_err(|_| CoreError::new("launch_failed"))
        };
        #[cfg(windows)]
        let (pid, platform, executable) = {
            let executable = Self::resolve_windows_application(app)?;
            let executable_name = executable.to_string_lossy().into_owned();
            let shortcut = executable
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case("lnk") || value.eq_ignore_ascii_case("url"));
            let mut command = if shortcut {
                if !argv.is_empty() { return Err(CoreError::new("invalid_launch_args")); }
                let mut command = std::process::Command::new("explorer.exe");
                command.arg(&executable);
                command
            } else {
                std::process::Command::new(&executable)
            };
            command.args(argv);
            command
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let child = spawn(&mut command)?;
            (child.id(), "windows", executable_name)
        };
        #[cfg(target_os = "macos")]
        let (pid, platform, executable) = {
            let mut command = std::process::Command::new("/usr/bin/open");
            command.arg("-a").arg(app);
            if !argv.is_empty() {
                command.arg("--args").args(argv);
            }
            command
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let child = spawn(&mut command)?;
            (child.id(), "macos", app.to_owned())
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (app, argv);
            return Err(CoreError::new("windows_required"));
        }

        #[cfg(any(windows, target_os = "macos"))]
        Ok(CallOutput::from_value(json!({
            "ok": true,
            "result": "launched",
            "app": app,
            "executable": executable,
            "pid": pid,
            "platform": platform,
            "hint": "Call vision windows, then connect to the new window before using screen or control. If no matching window appears, report that blocker."
        })))
    }

    fn call_inner(
        &self,
        tool: &str,
        mut args: Value,
        cancel: &AtomicBool,
    ) -> Result<CallOutput, CoreError> {
        if tool == "vision" && args["action"] == "launch" {
            return self.launch_application(&args, cancel);
        }
        if tool == "annotate" {
            let c = self.current_conn().ok_or_else(|| CoreError::new("connect_first"))?;
            if !WINDOWS {
                return Err(CoreError::new("windows_required"));
            }
            let frame_meta = c.tail.lock().unwrap().raw.as_ref().map(CapturedFrame::meta);
            let mut payload = compile_annotations(&args, frame_meta.as_ref())?;
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("op".into(), json!("annotate"));
            }
            let reply = c.read(payload, cancel)?;
            return Ok(CallOutput::from_value(reply));
        }

        let explicit_wait = tool == "screen" && args.get("waitMs").is_some();
        let mut screen_plan = None;
        let mut actions = None;
        let mut clicked = false;
        if tool == "screen" {
            let c = self.current_conn().ok_or_else(|| CoreError::new("connect_first"))?;
            let input = normalize_call("screen", &args)?;
            clicked = input["actions"].as_array().is_some_and(|steps|
                steps.iter().any(|s|s["op"]=="click" && s["x"].is_number() && s["y"].is_number()));

            let has_page = c.page_session.lock().unwrap().is_some();
            let frame_meta = c.tail.lock().unwrap().raw.as_ref().map(CapturedFrame::meta);
            let frame = frame_meta.as_ref();
            let direct = matches!(input["via"].as_str(), Some("ax"))
                || (input.get("via").is_none() && !has_page
                    && (c.desktop || c.isolated.load(Ordering::Relaxed) || c.background_only));
            if direct {
                let plan = screen_steps(&input, frame)?;
                screen_plan = Some(plan);
            } else {
                actions = Some(actions::compile(&input, frame, has_page)?);
            }
            args = json!({});
        } else {
            args = normalize_call(tool, &args)?;
        }

        let mut input_obj = args.as_object().cloned().unwrap_or_default();
        let mode = input_obj.remove("feedback");
        let filter = input_obj.remove("filter");
        let until = input_obj.remove("until");
        let timeout_ms = input_obj.remove("timeoutMs");
        let since = input_obj.remove("since");
        let snapshot = input_obj.remove("snapshot");
        let raw = input_obj.remove("raw");
        let offset = input_obj.remove("offset");

        let action_str = input_obj
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let live = tool == "vision" && action_str == "context";
        let recall = tool == "vision" && action_str == "recall";
        let feedback_val = match mode {
            Some(m) => Some(m),
            None if action_str == "elements" => Some(json!("both")),
            None if !live && !recall && (until.is_some() || since.is_some()) => {
                Some(json!("context"))
            }
            None => None,
        };
        let feedback_str = feedback_val.as_ref().and_then(Value::as_str);
        let compact = feedback_str == Some("context") || live;

        let mut opts_map = Map::new();
        if let Some(ref v) = filter {
            opts_map.insert("filter".into(), v.clone());
        }
        if let Some(ref v) = until {
            opts_map.insert("until".into(), v.clone());
        }
        if let Some(ref v) = timeout_ms {
            opts_map.insert("timeoutMs".into(), v.clone());
        }
        if let Some(ref v) = since {
            opts_map.insert("since".into(), v.clone());
        }
        if let Some(ref v) = snapshot {
            opts_map.insert("snapshot".into(), v.clone());
        }
        if let Some(ref v) = raw {
            opts_map.insert("raw".into(), v.clone());
        }
        if let Some(ref v) = offset {
            opts_map.insert("offset".into(), v.clone());
        }
        if let Some(v) = input_obj.get("document") {
            opts_map.insert("document".into(), v.clone());
        }
        let options = Value::Object(opts_map);

        if compact || recall {
            validate_context(&options, recall)?;
        } else if until.is_some()
            || timeout_ms.is_some()
            || since.is_some()
            || snapshot.is_some()
            || raw.is_some()
            || offset.is_some()
        {
            return Err(CoreError::new("context_required"));
        }

        let finding = tool == "vision" && action_str == "elements" && input_obj.contains_key("query");
        if finding && compact {
            return Err(CoreError::new("invalid_feedback"));
        }
        let listing = tool == "vision" && action_str == "elements";
        if finding && input_obj.get("query").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty()) {
            return Err(CoreError::new("query_required"));
        }
        if !finding && input_obj.contains_key("query") {
            return Err(CoreError::new("find_action_required"));
        }
        let looking = tool == "vision" && matches!(action_str.as_str(), "view" | "wait");
        let connection = tool == "vision" && matches!(action_str.as_str(), "browser" | "connect");
        let action = tool == "screen" || tool == "control";

        if let Some(doc_v) = input_obj.get("document") {
            if !WINDOWS
                || (!listing && !compact && !looking && !action && !connection)
                || !doc_v.is_boolean()
            {
                return Err(CoreError::new("document_requires_elements"));
            }
        }
        if compact {
            input_obj.remove("document");
        }
        if let Some(ref fb_v) = feedback_val {
            let valid_str = fb_v
                .as_str()
                .is_some_and(|s| matches!(s, "image" | "controls" | "both" | "context"));
            if !(connection || action || listing || live || looking) || !valid_str {
                return Err(CoreError::new("invalid_feedback"));
            }
        }
        if let Some(ref s_val) = since {
            if connection {
                return Err(CoreError::new("since_requires_current_source"));
            }
            let c = self.current_conn().ok_or_else(|| CoreError::new("connect_first"))?;
            let sid = s_val.as_str().unwrap_or("");
            c.journal.lock().unwrap().ensure_exists(sid)?;
        }
        if let Some(ref f_val) = filter {
            if !listing
                && !compact
                && !recall
                && !matches!(feedback_str, Some("controls" | "both"))
            {
                return Err(CoreError::new("controls_feedback_required"));
            }
            validate_filter(f_val)?;
        }

        let input = Value::Object(input_obj);

        if live || listing || recall || (looking && feedback_val.is_some()) {
            let c = self.current_conn().ok_or_else(|| CoreError::new("connect_first"))?;
            if recall {
                let rec = c.journal.lock().unwrap().recall(&options)?;
                return Ok(CallOutput::from_value(rec));
            }
            let mut result = if looking {
                self.dispatch_op(tool, input.clone(), cancel, None, matches!(feedback_str, Some("image" | "both")))?
            } else {
                CallOutput::from_value(json!({}))
            };
            let with_controls = matches!(feedback_str, Some("both" | "controls"));
            if compact {
                let mut ctx_opts = options.clone();
                if let Some(co) = ctx_opts.as_object_mut() {
                    co.insert("withControls".into(), json!(with_controls));
                }
                let merged = context_feedback(&c, &ctx_opts, cancel, result.data, None)?;
                result.data = merged;
            }
            if listing {
                let mut lookup = input.clone();
                if lookup.get("document").is_none() && c.document.load(Ordering::Relaxed) {
                    lookup["document"] = json!(true);
                }
                let scan = elements_conn(&c, &lookup, cancel)?;
                result.data = if finding {
                    find_labels(&scan, input["query"].as_str().unwrap_or(""), filter.as_ref())
                } else if let Some(ref f) = filter {
                    controls_conn(&c, Some(f), cancel, Some(&scan))?
                } else {
                    scan
                };
            } else if with_controls && !compact {
                let document = options.get("document").and_then(Value::as_bool);
                match supplemental_controls(&c, filter.as_ref(), document, cancel, None, feedback_str == Some("both")) {
                    Ok(ctrl) => result.merge_json(ctrl),
                    Err(e) if result.png.is_some() => result.merge_json(json!({ "controlsError": e.code })),
                    Err(e) => return Err(e),
                }
            }
            if !looking && matches!(feedback_str, Some("image" | "both")) {
                let shot = sample_conn(&c, cancel, true)?;
                result.merge_output(shot);
            }
            add_image_bounds(&mut result, &c);
            if listing || live || compact || with_controls {
                if let Some(meta) = page_metadata(&c, cancel) {
                    result.merge_json(meta);
                }
            }
            return Ok(result);
        }

        // Keep the image contract independent of the caller. Semantic adapters
        // are requested explicitly, including by the embedded local model.
        let implicit_controls = self.control_feedback && feedback_val.is_none();
        let first_controls = if connection && (implicit_controls || compact || matches!(feedback_str, Some("controls" | "both"))) {
            Some(FirstFeedbackOpts {
                opportunistic: implicit_controls && !compact,
                filter: filter.clone(),
                context: if compact { Some(options.clone()) } else { None },
                include_image: implicit_controls || feedback_str == Some("both"),
                document: options.get("document").and_then(Value::as_bool),
            })
        } else {
            None
        };

        let (mut result, raw_change) = if let Some(batch) = actions {
            let c = self.current_conn().ok_or_else(|| CoreError::new("connect_first"))?;
            let was_background = foreground(&c, cancel) == Some(false);
            let (mut result, change) = actions::run(&c, batch, self.action_animations(), cancel)?;
            if was_background && result.data["sent"] == true && foreground(&c, cancel) == Some(true) {
                result.data["foregroundChanged"] = json!(true);
            }
            (result, change)
        } else if let Some(plan) = screen_plan {
            let c = self.current_conn().ok_or_else(|| CoreError::new("connect_first"))?;
            if c.input.lock().unwrap().held() {
                return Err(CoreError::with_hint("input_route_held", "Finish held input with actions up, keyUp or releaseAll before changing input routes."));
            }
            let (output, change) = run_screen(&c, &plan, self.action_animations(), cancel);
            (output, change)
        } else {
            (self.dispatch_op(tool, input, cancel, first_controls, true)?, None)
        };

        let c_opt = self.current_conn();
        let connected_ok = result.data.get("connected").and_then(Value::as_bool) == Some(true);
        if !action && !(connection && connected_ok) {
            return Ok(result);
        }
        let Some(c) = c_opt else {
            result.merge_json(json!({ "viewError": "disconnected" }));
            return Ok(result);
        };
        if connection {
            add_image_bounds(&mut result, &c);
            if compact || matches!(feedback_str, Some("both" | "controls")) {
                if let Some(meta) = page_metadata(&c, cancel) {
                    result.merge_json(meta);
                }
            }
            return Ok(result);
        }
        // Automatic waits follow a real main-frame navigation. A caller's
        // explicit waitMs remains authoritative, including waitMs:0.
        if self.sync.0.lock().unwrap().receipt_only {
            c.needs_view.store(true, Ordering::Relaxed);
            return Ok(result);
        }
        if !explicit_wait && result.data["ok"] == true && !cancel.load(Ordering::Relaxed) {
            if let Err(e) = wait_for_page_paint(&c, cancel) {
                result.merge_json(json!({ "viewError": e.code }));
                return Ok(result);
            }
        }
        {
            c.needs_view.store(true, Ordering::Relaxed);
            let shot = if feedback_val.is_none() {
                video::observation(&c, cancel)
            } else {
                sample_conn(&c, cancel, true)
            };
            match shot {
                Ok(shot) => {
                    let frame_meta = c.tail.lock().unwrap().raw.as_ref().map(CapturedFrame::meta);
                    let change_rect = raw_change
                        .and_then(|rc| frame_meta.as_ref().and_then(|fm| source_rect_to_image_units(rc, fm)));
                    result.merge_output(shot);
                    if implicit_controls && (tool == "control" || clicked)
                        && (result.png.is_some() || result.data["video"] == true) && !cancel.load(Ordering::Relaxed)
                    {
                        // Keep the original action outcome intact even if a
                        // transient accessibility provider fails after input.
                        if let Ok(ctrl) = controls_conn(&c, None, cancel, None) {
                            if let Some(items) = ctrl["items"].as_array() {
                                result.data["items"] = json!(items);
                                result.data["controlsComplete"] = json!(ctrl["complete"] == true && ctrl["omitted"] == 0);
                            }
                        }
                    }
                    project_image_bounds(&mut result, frame_meta.as_ref());
                    if let Some(cr) = change_rect {
                        result.merge_json(json!({ "changeRect": cr }));
                    }
                }
                Err(e) => {
                    result.merge_json(json!({ "viewError": e.code }));
                }
            }
        }
        Ok(result)
    }

    fn dispatch_op(
        &self,
        tool: &str,
        args: Value,
        cancel: &AtomicBool,
        first_controls: Option<FirstFeedbackOpts>,
        include_image: bool,
    ) -> Result<CallOutput, CoreError> {
        let op = if tool == "vision" {
            args["action"].as_str().unwrap_or("")
        } else {
            tool
        };
        if op == "audio" && !self.config.allow_audio {
            return Err(CoreError::new("audio_disabled"));
        }
        let c_opt = self.current_conn();

        if op == "disconnect" {
            let mut out = json!({ "connected": false });
            if let Some(err) = self.close() {
                out["cleanupError"] = json!(err);
            }
            return Ok(CallOutput::from_value(out));
        }

        if op == "browser" {
            if let Some(ref c) = c_opt {
                let fresh = args.get("fresh").and_then(Value::as_bool).unwrap_or(false);
                let ps = c.page_session.lock().unwrap().clone();
                if let (Some(page), false) = (ps, fresh) {
                    let url = browser_url(&args)?;
                    actions::cleanup(c);
                    check_page(c, cancel, None)?;
                    if let Some(host) = short_url_host(&url) {
                        emit_fx(c, self.action_animations(), json!({ "kind": "banner", "text": format!("跳转网页 · {host}") }));
                    }
                    c.needs_view.store(true, Ordering::Relaxed);
                    let ms = args.get("ms").and_then(is_safe_positive_int);
                    let detected = visit_page(c, &page, &url, ms, cancel)?;
                    c.tail.lock().unwrap().set_crop(None, false)?;
                    check_page(c, cancel, None)?;
                    let mut frame = first_feedback(c, first_controls.as_ref(), cancel, None)?;
                    frame.merge_json(json!({
                        "connected": true,
                        "temporary": true,
                        "reused": true,
                        "contentDetected": detected,
                        "inputRoutes": actions::routes(c),
                        "handInput": "page",
                        "source": c.source.label,
                        "pid": c.source.pid,
                        "window": c.source.window,
                        "backgroundOnly": c.background_only,
                    }));
                    return Ok(frame);
                }
            }
            let prep = self.prepare_browser(&args, cancel)?;
            let pid = prep.source.pid;
            let win = prep.source.window;
            let ms = args.get("ms").and_then(is_safe_positive_int).unwrap_or(5000);
            let browser_ref = Arc::clone(&prep.browser);
            match self.connect_source(
                prep.source.clone(),
                cancel,
                Some(prep),
                ms,
                first_controls.as_ref(),
            ) {
                Ok(mut out) => {
                    out.merge_json(json!({
                        "pid": pid,
                        "window": win,
                        "temporary": true,
                    }));
                    Ok(out)
                }
                Err(e) => {
                    let _ = browser_ref.close();
                    Err(e)
                }
            }
        } else if op == "windows" {
            let data = if let Some(ref c) = c_opt {
                if c.desktop {
                    c.read(json!({ "op": "windows", "catalog": true }), cancel)?
                } else {
                    catalog(&self.helper, None, cancel)?
                }
            } else {
                catalog(&self.helper, None, cancel)?
            };
            let list = data["windows"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            let matched = match_windows(list, &args)?;
            let mut out = data;
            if let Some(o) = out.as_object_mut() {
                o.insert("windows".into(), Value::Array(matched));
            }
            Ok(CallOutput::from_value(out))
        } else if op == "connect" {
            let display = args.get("display").and_then(Value::as_str);
            if display.is_some() && !self.config.allow_display {
                return Err(CoreError::new("display_consent_required"));
            }
            let app = args.get("app").and_then(Value::as_str);
            let pid = args.get("pid").and_then(Value::as_u64);
            let window = args.get("window").and_then(Value::as_u64);
            if app.is_none() && pid.is_none() && window.is_none() && display.is_none() {
                return Err(CoreError::new("source_required"));
            }
            let data = catalog(&self.helper, window, cancel)?;
            let source = match source_for(&data, &args)? {
                SourceChoice::One(s) => s,
                SourceChoice::Multiple(matches) => {
                    return Ok(CallOutput::from_value(json!({
                        "error": "multiple_windows",
                        "windows": matches,
                    })));
                }
            };
            if let Some(ref c) = c_opt {
                if c.source.spec == source.spec {
                    let mut fb = first_feedback(c, first_controls.as_ref(), cancel, None)?;
                    fb.merge_json(json!({
                        "connected": true,
                        "inputRoutes": actions::routes(c),
                        "source": source.label,
                    }));
                    if WINDOWS {
                        fb.merge_json(json!({ "backgroundOnly": c.background_only }));
                    }
                    return Ok(fb);
                }
            }
            self.connect_source(source, cancel, None, 5000, first_controls.as_ref())
        } else if op == "status" {
            let Some(c) = c_opt else {
                return Ok(CallOutput::from_value(json!({ "connected": false })));
            };
            let info = c.read(json!({ "op": "status" }), cancel)?;
            let tail_st = c.tail.lock().unwrap().status_json();
            let mut out = Map::new();
            out.insert("connected".into(), json!(true));
            out.insert("source".into(), json!(c.source.label));
            out.insert("inputRoutes".into(), actions::routes(&c));
            out.insert("control".into(), info.get("controls").filter(|v| v.is_boolean()).cloned().unwrap_or_else(|| json!(c.control.load(Ordering::Relaxed))));
            if let Some(v) = info.get("suspended") {
                out.insert("suspended".into(), v.clone());
            }
            if WINDOWS {
                out.insert("backgroundOnly".into(), json!(c.background_only));
                if info["hiddenCenterCursor"] == true {
                    out.insert("hiddenCenterCursor".into(), json!(true));
                }
                if let Some(v) = info.get("foreground") {
                    out.insert("foreground".into(), v.clone());
                }
            }
            if let Some(v) = info.get("size") {
                out.insert("size".into(), v.clone());
            }
            if let Some(v) = info.get("captureEpoch") {
                out.insert("captureEpoch".into(), v.clone());
            }
            if let Some(v) = info.get("vision") {
                out.insert("vision".into(), v.clone());
            }
            if let Some(to) = tail_st.as_object() {
                for (k, v) in to {
                    out.insert(k.clone(), v.clone());
                }
            }
            Ok(CallOutput::from_value(Value::Object(out)))
        } else {
            let c = c_opt.ok_or_else(|| CoreError::new("connect_first"))?;
            match op {
                "elements" => Ok(CallOutput::from_value(elements_conn(&c, &args, cancel)?)),
                "receipt" => {
                    let action_id = args.get("actionID").cloned().unwrap_or(Value::Null);
                    let mut r = c.read(json!({ "op": "receipt", "action_id": action_id }), cancel)?;
                    let frame = c.tail.lock().unwrap().raw.as_ref().map(CapturedFrame::meta);
                    actions::project_position(&mut r, frame.as_ref());
                    Ok(CallOutput::from_value(r))
                }
                "audio" => {
                    if !WINDOWS {
                        return Err(CoreError::new("windows_required"));
                    }
                    let mut q = Map::new();
                    q.insert("op".into(), json!("audio"));
                    if let Some(v) = args.get("enable") {
                        q.insert("enable".into(), v.clone());
                    }
                    if let Some(v) = args.get("audioSince") {
                        q.insert("since".into(), v.clone());
                    }
                    Ok(CallOutput::from_value(c.read(Value::Object(q), cancel)?))
                }
                "control" if tool == "vision" => {
                    if !c.desktop {
                        return Err(CoreError::new("display_required"));
                    }
                    let mut target_window = args.get("window").and_then(Value::as_u64);
                    let has_x = args.get("x").is_some();
                    let has_y = args.get("y").is_some();
                    if has_x || has_y {
                        if target_window.is_some() {
                            return Err(CoreError::new("choose_point_or_window"));
                        }
                        if !has_x || !has_y {
                            return Err(CoreError::new("point_required"));
                        }
                        let x = args["x"].as_i64().unwrap_or(-1);
                        let y = args["y"].as_i64().unwrap_or(-1);
                        let frame = c.tail.lock().unwrap().raw.as_ref().map(CapturedFrame::meta);
                        let p = point_to_source(x, y, frame.as_ref())?;
                        let wins = c.read(json!({ "op": "windows" }), cancel)?;
                        target_window = Some(window_at(&wins, p.0, p.1)?);
                    }
                    let mut req = Map::new();
                    req.insert("op".into(), json!("request"));
                    req.insert("client".into(), json!(c.client));
                    req.insert("scope".into(), json!("background"));
                    if let Some(w) = target_window {
                        req.insert("window".into(), json!(w));
                    }
                    let r = c.read(Value::Object(req), cancel)?;
                    if r["granted"].as_bool() != Some(true) {
                        return Err(CoreError::new("control_required"));
                    }
                    c.control.store(true, Ordering::Relaxed);
                    *c.journal.lock().unwrap() = ContextJournal::new();
                    c.tail.lock().unwrap().set_crop(None, false)?;
                    let mut shot = sample_conn(&c, cancel, true)?;
                    let mut meta = Map::new();
                    if let Some(w) = r.get("window") {
                        meta.insert("window".into(), w.clone());
                    }
                    if let Some(at) = r.get("autoTarget") {
                        meta.insert("autoTarget".into(), at.clone());
                    }
                    shot.merge_json(Value::Object(meta));
                    Ok(shot)
                }
                "view" => {
                    {
                        let mut tail = c.tail.lock().unwrap();
                        if let Some(lv) = args.get("level").and_then(Value::as_u64) {
                            tail.set_level(lv as u8)?;
                        }
                        if let Some(rv) = args.get("rect") {
                            let rect = parse_f64_4(rv)
                                .ok_or_else(|| CoreError::new("invalid_crop"))?;
                            let ov = args
                                .get("overview")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            tail.set_crop(Some(rect.map(|n| n / 1000.)), ov)?;
                        }
                        if args.get("full").and_then(Value::as_bool) == Some(true) {
                            tail.set_crop(None, false)?;
                        }
                    }
                    if !include_image {
                        c.needs_view.store(true, Ordering::Relaxed);
                        return Ok(CallOutput::from_value(json!({})));
                    }
                    let changed_only = args
                        .get("changedOnly")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let refresh = c.needs_view.load(Ordering::Relaxed) || !changed_only;
                    sample_conn(&c, cancel, refresh)
                }
                "wait" => {
                    let ev = wait_conn(&c, &args, cancel, None, false)?;
                    let mut out = CallOutput::from_value(ev.clone());
                    if !include_image && ev["event"] == "change" {
                        c.needs_view.store(true, Ordering::Relaxed);
                    }
                    if include_image && ev["event"].as_str() == Some("change") {
                        let shot = sample_conn(&c, cancel, true)?;
                        out.merge_output(shot);
                    }
                    Ok(out)
                }
                "read" => {
                    let mut step = args;
                    step.as_object_mut().unwrap().remove("action");
                    step["op"] = json!("read");
                    step["as"] = json!("result");
                    Ok(CallOutput::from_value(run_program(&c, &json!({"actions":[step]}), false, cancel)?))
                }
                "control" => Ok(CallOutput::from_value(run_program(
                    &c,
                    &args,
                    self.action_animations(),
                    cancel,
                )?)),
                _ => Err(CoreError::new("invalid_action")),
            }
        }
    }

    fn prepare_browser(&self, args: &Value, cancel: &AtomicBool) -> Result<BrowserPrepared, CoreError> {
        let url = browser_url(args)?;
        let navigating: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let dom_ready = Arc::new(AtomicBool::new(false));
        let nav_cb = Arc::clone(&navigating);
        let ready_cb = Arc::clone(&dom_ready);
        let on_ready: DomReadyCallback = Arc::new(move |sid: &str| {
            let cur = nav_cb.lock().unwrap().clone();
            if cur.as_deref() == Some(sid) {
                ready_cb.store(true, Ordering::SeqCst);
            }
        });
        let browser = ChromiumSession::start(true, Some(on_ready), self.job.as_ref())?;
        let res = (|| -> Result<BrowserPrepared, CoreError> {
            if cancel.load(Ordering::Relaxed) {
                return Err(CoreError::new("aborted"));
            }
            if browser.pid == 0 {
                return Err(CoreError::new("browser_unavailable"));
            }
            if !self.config.allow_downloads {
                browser.call(
                    "Browser.setDownloadBehavior",
                    json!({ "behavior": "deny" }),
                    None,
                    Some(cancel),
                )?;
            }
            let same_tab = self.config.same_tab;
            let target = browser.call(
                "Target.createTarget",
                json!({
                    "url": if same_tab { "about:blank" } else { url.as_str() },
                    "newWindow": true,
                    "background": true,
                    "focus": false,
                    "width": 1100,
                    "height": 800,
                }),
                None,
                Some(cancel),
            )?;
            let target_id = target["targetId"]
                .as_str()
                .unwrap_or("")
                .to_string();

            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if browser.is_closed() {
                    return Err(CoreError::new("browser_closed"));
                }
                let data = catalog(&self.helper, None, cancel)?;
                let list = data["windows"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                let matched = match_windows(list, &json!({ "pid": browser.pid }))?;
                if matched.len() > 1 {
                    return Err(CoreError::new("multiple_browser_windows"));
                }
                if matched.len() == 1 {
                    let win = matched[0]["window"].as_u64();
                    let source = match source_for(&data, &json!({ "pid": browser.pid, "window": win })) {
                        Ok(SourceChoice::One(s)) => s,
                        _ => return Err(CoreError::new("browser_window_timeout")),
                    };
                    return Ok(BrowserPrepared {
                        source,
                        browser: Arc::clone(&browser),
                        target_id,
                        url,
                        same_tab,
                        navigating,
                        dom_ready,
                    });
                }
                if Instant::now() >= deadline {
                    return Err(CoreError::new("browser_window_timeout"));
                }
                sleep_until_cancel(100, cancel, None)?;
            }
        })();
        if res.is_err() {
            let _ = browser.close();
        }
        res
    }

    fn open_connection(
        &self,
        source: SourceSpec,
        cancel: &AtomicBool,
        background: bool,
    ) -> Result<Arc<Connection>, CoreError> {
        let token = new_uuid();
        let spec = if background {
            format!("background-{}", source.spec)
        } else {
            source.spec.clone()
        };
        let conn_id = CONN_SEQ.fetch_add(1, Ordering::Relaxed);
        let cur_weak = Arc::clone(&self.current);
        let on_exit: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let to_close = {
                let mut g = cur_weak.lock().unwrap();
                if g.as_ref().is_some_and(|c| c.id == conn_id) {
                    g.take()
                } else {
                    None
                }
            };
            if let Some(c) = to_close {
                let _ = c.close();
            }
        });

        let channel = NativeChannel::launch_with_audio(
            &self.helper,
            &token,
            &spec,
            cancel,
            Some(on_exit),
            self.job.as_ref(),
            self.config.allow_audio,
        )?;

        let init_res = (|| -> Result<Arc<Connection>, CoreError> {
            let st = channel.call(json!({ "op": "status" }), cancel)?.json;
            let session = st["session"].as_str().unwrap_or("").to_string();
            let active = st["active"].as_bool() == Some(true);
            let desktop = st["desktop"].as_bool() == Some(true);
            let has_pair = st["features"]
                .as_array()
                .is_some_and(|f| f.iter().any(|x| x.as_str() == Some("pair.v1")));
            if !active || session.is_empty() || !has_pair || desktop != source.display.is_some() {
                return Err(CoreError::new("source_mismatch"));
            }

            let pair = channel
                .call(
                    json!({ "op": "visual-pair", "session": session, "token": token, "label": "GSH local tools" }),
                    cancel,
                )?
                .json;
            if pair["granted"].as_bool() != Some(true)
                || (!desktop && pair["window"].as_u64() != source.window)
            {
                return Err(CoreError::new("pair_mismatch"));
            }

            let check = channel
                .call(
                    json!({ "op": "visual-check", "session": session, "token": token }),
                    cancel,
                )?
                .json;
            let client = check["client"].as_str().unwrap_or("").to_string();
            let automatic = cfg!(target_os = "macos") && !desktop && !background
                && st["features"].as_array().is_some_and(|v| v.iter().any(|s| s == "system-input.v1"));
            let scope = if automatic { "automatic" } else { "background" };
            let control_reply = if !client.is_empty() {
                Some(
                    channel
                        .call(
                            json!({ "op": "request", "session": session, "client": client, "scope": scope }),
                            cancel,
                        )?
                        .json,
                )
            } else {
                None
            };
            let granted = control_reply
                .as_ref()
                .is_some_and(|r| r["granted"].as_bool() == Some(true));
            let background_only = WINDOWS && !desktop && background && self.config.isolated;

            let init_size = parse_f64_2(&st["size"]);
            Ok(Arc::new(Connection {
                id: conn_id,
                video_rgb: video::supported(&st),
                video_delta: st["features"].as_array().is_some_and(|v|v.iter().any(|s|s=="video-rgb-golden.v1")),
                observations: self.video.get().filter(|_| self.video_observations && video::supported(&st))
                    .cloned().map(video::Observations::new),
                sync: self.sync.clone(),
                channel: Arc::clone(&channel),
                session,
                token,
                client,
                source,
                desktop,
                background_only,
                system_input: WINDOWS || (automatic && control_reply.as_ref().is_some_and(|r| r["scope"] == "automatic")),
                control: AtomicBool::new(granted),
                needs_view: AtomicBool::new(false),
                document: AtomicBool::new(false),
                context_document: AtomicBool::new(false),
                isolated: AtomicBool::new(false),
                abort: Arc::new(AtomicBool::new(false)),
                tail: Mutex::new(TailState::default()),
                last_size: Mutex::new(init_size),
                last_fx_point: Mutex::new(None),
                fx_bounds: Mutex::default(),
                journal: Mutex::new(ContextJournal::new()),
                browser: Mutex::new(None),
                page_session: Mutex::new(None),
                input: Mutex::default(),
            }))
        })();

        if init_res.is_err() {
            channel.close();
        }
        init_res
    }

    fn connect_source(
        &self,
        source: SourceSpec,
        cancel: &AtomicBool,
        browser_prep: Option<BrowserPrepared>,
        ms: u64,
        first_controls: Option<&FirstFeedbackOpts>,
    ) -> Result<CallOutput, CoreError> {
        let is_browser = browser_prep.is_some();
        let next = self.open_connection(source.clone(), cancel, is_browser)?;
        let res = (|| -> Result<CallOutput, CoreError> {
            let mut content_detected = false;
            let mut scan: Option<Value> = None;
            let mut browser_arc: Option<Arc<ChromiumSession>> = None;

            let is_browser_url = browser_prep.as_ref().map(|p| p.url.clone());
            if let Some(prep) = browser_prep {
                browser_arc = Some(Arc::clone(&prep.browser));
                *next.browser.lock().unwrap() = Some(Arc::clone(&prep.browser));
                if prep.same_tab {
                    if next.background_only {
                        check_background(&next, cancel)?;
                    }
                    let attached = prep.browser.call(
                        "Target.attachToTarget",
                        json!({ "targetId": prep.target_id, "flatten": true }),
                        None,
                        Some(cancel),
                    )?;
                    let sid = attached["sessionId"].as_str().unwrap_or("").to_string();
                    prep.browser.call("Page.enable", json!({}), Some(&sid), Some(cancel))?;
                    prep.browser.track_page(&sid, cancel);
                    prep.browser.call(
                        "Page.addScriptToEvaluateOnNewDocument",
                        json!({ "worldName": "GSH single window", "source": SAME_TAB_LINKS }),
                        Some(&sid),
                        Some(cancel),
                    )?;
                    let ps = Arc::new(PageSession {
                        session_id: sid,
                        target_id: prep.target_id,
                        navigating: prep.navigating,
                        dom_ready: prep.dom_ready,
                    });
                    content_detected = visit_page(&next, &ps, &prep.url, Some(ms), cancel)?;
                    if self.config.page_input {
                        *next.page_session.lock().unwrap() = Some(ps);
                    }
                    if next.background_only {
                        check_background(&next, cancel)?;
                    }
                }

                let deadline = Instant::now() + Duration::from_millis(ms);
                // The controlled browser receives page input. Mixing browser
                // chrome and document refs here makes the address bar look
                // like an editable field on the webpage.
                let document = WINDOWS && self.config.same_tab;
                next.document.store(document, Ordering::Relaxed);
                // Image-only clients do not need control enumeration or a
                // successful accessibility tree to see a rendered webpage.
                let require_controls = first_controls.is_some_and(|o| !o.opportunistic);
                if !require_controls && !prep.same_tab {
                    sleep_until_cancel(80, cancel, Some(&next.abort))?;
                }
                while require_controls {
                    match next.read(json!({ "op": "ax", "document":document }), cancel) {
                        Ok(s) => {
                            if cancel.load(Ordering::Relaxed) {
                                return Err(CoreError::new("aborted"));
                            }
                            if page_has_content(&s) {
                                content_detected = true;
                                scan = Some(s);
                                break;
                            }
                            scan = Some(s);
                        }
                        // Chromium may expose its window before the new page's
                        // accessibility root exists. Keep the original deadline.
                        Err(e) if document && e.code == "document_unavailable" => {}
                        Err(_) => {
                            if cancel.load(Ordering::Relaxed) {
                                return Err(CoreError::new("aborted"));
                            }
                            break;
                        }
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                    sleep_until_cancel(120, cancel, Some(&next.abort))?;
                }
            }

            let prev_same_pid_browser = {
                let cur = self.current_conn();
                cur.as_ref().is_some_and(|c| {
                    c.browser.lock().unwrap().is_some() && c.source.pid == source.pid
                })
            };
            next.context_document
                .store(WINDOWS && (is_browser || prev_same_pid_browser), Ordering::Relaxed);

            let mut frame = first_feedback(&next, first_controls, cancel, scan.as_ref())?;
            // The WGC surface can advance while the initial PNG is being encoded.
            // Recheck once without forcing another readback for a static frame.
            if WINDOWS && is_browser && first_controls.is_none() {
                let latest = sample_conn(&next, cancel, false)?;
                if latest.png.is_some() {
                    frame = latest;
                }
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(CoreError::new("aborted"));
            }
            if (first_controls.is_none() && frame.png.is_none()) || next.channel.is_closed() {
                return Err(CoreError::new("first_frame_timeout"));
            }

            // Hand off browser ownership if reconnecting to the same browser PID.
            let prev = self.current.lock().unwrap().take();
            if let Some(ref p) = prev {
                actions::cleanup(p);
                if browser_arc.is_none() && p.source.pid == source.pid {
                    if let Some(b) = p.browser.lock().unwrap().take() {
                        browser_arc = Some(b);
                    }
                }
            }
            if let Some(p) = prev {
                let _ = p.close();
            }

            *next.browser.lock().unwrap() = browser_arc.clone();
            next.document.store(
                WINDOWS && browser_arc.is_some() && self.config.same_tab,
                Ordering::Relaxed,
            );
            next.isolated.store(
                browser_arc.is_some() && self.config.isolated,
                Ordering::Relaxed,
            );
            *self.current.lock().unwrap() = Some(Arc::clone(&next));

            self.start_live_stream(Arc::clone(&next));
            if self.action_animations() {
                emit_fx(&next, true, json!({ "kind": "session", "active": true, "thinking": false }));
            }
            if let Some(ref url) = is_browser_url {
                if let Some(host) = short_url_host(url) {
                    emit_fx(
                        &next,
                        self.action_animations(),
                        json!({ "kind": "banner", "text": format!("打开网页 · {host}") }),
                    );
                }
            }

            let has_page = next.page_session.lock().unwrap().is_some();
            let mut meta = Map::new();
            meta.insert("connected".into(), json!(true));
            meta.insert("source".into(), json!(source.label));
            meta.insert("inputRoutes".into(), actions::routes(&next));
            if !next.desktop {
                let default = if has_page { "page" } else if next.system_input && !next.background_only {
                    "foregroundSystemOrWindow"
                } else { "window" };
                meta.insert("defaultInputRoute".into(), json!(default));
            }
            meta.insert(
                "control".into(),
                json!(if next.control.load(Ordering::Relaxed) {
                    "background"
                } else {
                    "unavailable"
                }),
            );
            if is_browser {
                meta.insert("contentDetected".into(), json!(content_detected));
            }
            if has_page {
                meta.insert("handInput".into(), json!("page"));
            }
            if WINDOWS {
                meta.insert("backgroundOnly".into(), json!(next.background_only));
            }
            frame.merge_json(Value::Object(meta));
            Ok(frame)
        })();

        if res.is_err() {
            // Do not close browser here — caller owns browser cleanup on failure.
            let _ = next.browser.lock().unwrap().take();
            let _ = next.close();
        }
        res
    }

    fn start_live_stream(&self, c: Arc<Connection>) {
        let Some(emit) = self.config.on_live_frame.clone() else {
            return;
        };
        let current = Arc::clone(&self.current);
        let sync = Arc::clone(&self.sync);
        let video = self.video.get().cloned();
        if let Some(obs) = &c.observations { obs.start(); }
        thread::spawn(move || {
            let is_current = || {
                current
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|x| x.id == c.id)
            };
            let is_busy = || sync.0.lock().unwrap().busy;
            let mut subscription: Option<String> = None;
            let mut subscribed_rect: Option<[f64; 4]> = None;
            let mut cursor: u64 = 0;
            let mut renew_at = Instant::now();
            let mut last_pushed_version = c.tail.lock().unwrap().raw.as_ref()
                .map(|r| r.version).unwrap_or(0);
            let mut last_pushed_at: Option<Instant> = None;
            let cancel = Arc::clone(&c.abort);
            let mut switching = video.is_some();
            let mut baseline = None;
            if let Some(feed) = video {
                if c.video_rgb {
                    if video::pump(&c, &feed, &is_current) { return; }
                    if cancel.load(Ordering::Relaxed) || !is_current() { return; }
                }
                if let Some(obs) = &c.observations { obs.stop(); }
                (feed.fallback)(c.id);
            }

            while !cancel.load(Ordering::Relaxed) && is_current() {
                let want_rect = c.tail.lock().unwrap().rect;
                if subscription.is_none()
                    || Instant::now() >= renew_at
                    || want_rect != subscribed_rect
                {
                    let old = subscription.take();
                    let mut req = json!({
                        "op": "subscribe",
                        "policy": "events",
                        "minDelta": 12,
                        "hz": 10,
                        "ttl": 120,
                    });
                    if let Some(r) = want_rect {
                        req["rect"] = json!(r);
                    }
                    if let Ok(r) = c.read(req, &cancel) {
                        subscription = r["subscription"].as_str().map(str::to_string);
                        if switching && subscription.is_some() {
                            // A repaint between video failure and subscribe is
                            // already in the baseline. It may be the last one.
                            baseline = r["baseline"].as_u64().filter(|&v| v > last_pushed_version);
                            switching = false;
                        }
                        cursor = 0;
                        renew_at = Instant::now() + Duration::from_secs(100);
                        subscribed_rect = want_rect;
                    }
                    if let Some(old_sub) = old {
                        let _ = c.read(json!({ "op": "unsubscribe", "subscription": old_sub }), &AtomicBool::new(false));
                    }
                    if subscription.is_none() {
                        if sleep_until_cancel(400, &cancel, None).is_err() {
                            break;
                        }
                        continue;
                    }
                }
                let sub_id = subscription.clone().unwrap();
                if baseline.is_some() && is_busy() {
                    let _ = sleep_until_cancel(25, &cancel, None);
                    continue;
                }
                let batch = c.read(
                    json!({ "op": "next", "subscription": sub_id, "since": cursor,
                        "waitMs": if baseline.is_some() { 0 } else { 2000 } }),
                    &cancel,
                );
                if cancel.load(Ordering::Relaxed) || !is_current() {
                    break;
                }
                let Ok(batch) = batch else {
                    if let Some(old_sub) = subscription.take() {
                        let _ = c.read(json!({ "op": "unsubscribe", "subscription": old_sub }), &AtomicBool::new(false));
                    }
                    if sleep_until_cancel(250, &cancel, None).is_err() {
                        break;
                    }
                    continue;
                };
                let next_cursor = batch["cursor"].as_u64().unwrap_or(cursor);
                if next_cursor == cursor && baseline.is_none() {
                    continue;
                }
                cursor = next_cursor;
                let mut change_box = merge_change_rects(batch["events"].as_array());
                let mut latest_version = batch["events"]
                    .as_array()
                    .and_then(|a| a.last())
                    .and_then(|e| e["version"].as_u64())
                    .or(baseline)
                    .unwrap_or(0);

                // Coalesce burst repaints (e.g. scrolling/animation) with a short quiet window.
                let settle_until = Instant::now() + Duration::from_millis(360);
                while baseline.is_none() && Instant::now() < settle_until && !cancel.load(Ordering::Relaxed) && is_current() {
                    let Ok(more) = c.read(
                        json!({ "op": "next", "subscription": sub_id, "since": cursor, "waitMs": 120 }),
                        &cancel,
                    ) else {
                        break;
                    };
                    let mc = more["cursor"].as_u64().unwrap_or(cursor);
                    if mc == cursor {
                        break;
                    }
                    cursor = mc;
                    if let Some(nb) = merge_change_rects(more["events"].as_array()) {
                        change_box = Some(match change_box {
                            Some(cb) => union_rect(cb, nb),
                            None => nb,
                        });
                    }
                    if let Some(v) = more["events"]
                        .as_array()
                        .and_then(|a| a.last())
                        .and_then(|e| e["version"].as_u64())
                    {
                        latest_version = v;
                    }
                }
                if cancel.load(Ordering::Relaxed) || !is_current() || is_busy() {
                    continue;
                }
                if let Some(prev_at) = last_pushed_at {
                    let elapsed = prev_at.elapsed().as_millis() as u64;
                    if elapsed < 550
                        && sleep_until_cancel(550 - elapsed, &cancel, None).is_err()
                    {
                        break;
                    }
                }
                if cancel.load(Ordering::Relaxed) || !is_current() || is_busy() {
                    continue;
                }
                let catch_up = baseline.take();
                let observed_version = c
                    .tail
                    .lock()
                    .unwrap()
                    .raw
                    .as_ref()
                    .map(|r| r.version)
                    .unwrap_or(0);
                if latest_version > 0
                    && ((last_pushed_version > 0 && latest_version <= last_pushed_version)
                        || (observed_version > 0 && latest_version <= observed_version))
                {
                    continue;
                }
                // Skip tiny 1-8px blinking carets unless a meaningful region changed.
                if let Some(cb) = change_box {
                    if cb[2] * cb[3] < 64.0 {
                        continue;
                    }
                }
                // Atomically acquire stream_sampling only if not busy.
                {
                    let mut st = sync.0.lock().unwrap();
                    if st.busy || cancel.load(Ordering::Relaxed) || !is_current() {
                        baseline = catch_up;
                        continue;
                    }
                    st.stream_sampling = true;
                }
                // Share the ordinary screen sampler so the next action sees
                // exactly the image ID, crop and capture epoch sent to the model.
                let sampling = StreamSamplingGuard(&sync);
                let (meta, png) = {
                    let mut tail = c.tail.lock().unwrap();
                    let Ok(shot) = tail.sample(&c.channel, &c.session, false, &cancel) else {
                        continue;
                    };
                    let (Some(png), Some(raw)) = (shot.png, tail.raw.as_ref()) else {
                        continue;
                    };
                    last_pushed_version = raw.version;
                    (raw.meta(), png)
                };
                if cancel.load(Ordering::Relaxed) || !is_current() {
                    continue;
                }
                c.needs_view.store(false, Ordering::Relaxed);
                last_pushed_at = Some(Instant::now());
                let change_rect = change_box.and_then(|cb| source_rect_to_image_units(cb, &meta));
                // A consumer may itself make a tool call from its callback.
                drop(sampling);
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                emit(LiveFrame {
                    source: c.source.label.clone(),
                    version: last_pushed_version,
                    image_id: meta.image_id,
                    size: Some(meta.size),
                    pixels: Some(meta.pixels),
                    image_size: Some(meta.image_size),
                    change_rect,
                    png,
                    timestamp: ts,
                });
            }

            if let Some(sub_id) = subscription {
                if !cancel.load(Ordering::Relaxed) {
                    let _ = c.read(json!({ "op": "unsubscribe", "subscription": sub_id }), &AtomicBool::new(false));
                }
            }
        });
    }
}

impl Drop for GshClient {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn sample_conn(c: &Connection, cancel: &AtomicBool, refresh: bool) -> Result<CallOutput, CoreError> {
    let out: SampleOutput = c
        .tail
        .lock()
        .unwrap()
        .sample(&c.channel, &c.session, refresh, cancel)?;
    if out.png.is_none() {
        let mut m = Map::new();
        if let Some(id) = out.image_id {
            m.insert("imageID".into(), json!(id));
        }
        if out.unchanged {
            m.insert("unchanged".into(), json!(true));
        }
        return Ok(CallOutput::from_value(Value::Object(m)));
    }
    c.needs_view.store(false, Ordering::Relaxed);
    let mut m = Map::new();
    if out.hidden_center_cursor {
        m.insert("hiddenCenterCursor".into(), json!(true));
    }
    if let Some(id) = out.image_id {
        m.insert("imageID".into(), json!(id));
    }
    if let Some(s) = out.size {
        m.insert("size".into(), f64_2_json(s));
    }
    if let Some(p) = out.pixels {
        m.insert("pixels".into(), f64_4_json(p));
    }
    if let Some(is) = out.image_size {
        m.insert("imageSize".into(), json!(is));
    }
    if let Some(same_id) = out.identical_to {
        m.insert("identicalTo".into(), json!(same_id));
    }
    Ok(CallOutput {
        data: Value::Object(m),
        png: out.png,
        overview: out.overview,
    })
}

fn validate_filter(f: &Value) -> Result<(), CoreError> {
    let Some(obj) = f.as_object() else {
        return Err(CoreError::new("invalid_filter"));
    };
    if obj
        .keys()
        .any(|k| !matches!(k.as_str(), "role" | "contains" | "limit"))
    {
        return Err(CoreError::new("invalid_filter"));
    }
    for k in ["role", "contains"] {
        if let Some(v) = obj.get(k) {
            if v.as_str().is_none_or(str::is_empty) {
                return Err(CoreError::new("invalid_filter"));
            }
        }
    }
    if let Some(l) = obj.get("limit") {
        if is_safe_positive_int(l).is_none() {
            return Err(CoreError::new("invalid_filter"));
        }
    }
    Ok(())
}

fn page_has_content(scan: &Value) -> bool {
    let Some(items) = scan["items"].as_array() else {
        return false;
    };
    let Some(doc_idx) = items
        .iter()
        .position(|i| i["role"].as_str() == Some("AXDocument"))
    else {
        return false;
    };
    let doc_top = items[doc_idx]["bounds"][1].as_f64().unwrap_or(0.0);
    items[doc_idx + 1..].iter().any(|i| {
        i["name"].as_str().is_some_and(|n| !n.is_empty())
            && i["bounds"][1].as_f64().is_some_and(|y| y >= doc_top)
            && matches!(
                i["role"].as_str(),
                Some("AXLink" | "AXStaticText" | "AXTextField" | "AXComboBox" | "AXImage")
            )
    })
}

fn visit_page(
    c: &Connection,
    page: &PageSession,
    url: &str,
    ms: Option<u64>,
    cancel: &AtomicBool,
) -> Result<bool, CoreError> {
    if cancelled(cancel, Some(&c.abort)) {
        return Err(CoreError::new("aborted"));
    }
    let browser = c
        .browser
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| CoreError::new("browser_closed"))?;
    page.dom_ready.store(false, Ordering::SeqCst);
    *page.navigating.lock().unwrap() = Some(page.session_id.clone());
    let nav = browser
        .call(
            "Page.navigate",
            json!({ "url": url }),
            Some(&page.session_id),
            Some(cancel),
        )
        .map_err(|e| {
            if e.code == "timeout" {
                CoreError::new("browser_navigation_timeout")
            } else {
                e
            }
        })?;
    if let Some(err_text) = nav["errorText"].as_str().filter(|s| !s.is_empty()) {
        return Err(CoreError::new(format!("browser_navigation_failed {err_text}")));
    }
    let deadline = Instant::now() + Duration::from_millis(ms.unwrap_or(5000));
    while !page.dom_ready.load(Ordering::SeqCst)
        && !browser.is_closed()
        && Instant::now() < deadline
    {
        sleep_until_cancel(40, cancel, Some(&c.abort))?;
    }
    wait_for_page_paint(c, cancel)?;
    Ok(page.dom_ready.load(Ordering::SeqCst))
}

fn wait_for_page_paint(c: &Connection, cancel: &AtomicBool) -> Result<(), CoreError> {
    let Some(browser) = c.browser.lock().unwrap().clone() else { return Ok(()) };
    let deadline = Instant::now() + Duration::from_millis(1800);
    while browser.waiting_for_paint() && !browser.is_closed() && Instant::now() < deadline {
        sleep_until_cancel(12, cancel, Some(&c.abort))?;
    }
    Ok(())
}

fn check_background(c: &Connection, cancel: &AtomicBool) -> Result<(), CoreError> {
    let status = c.read(json!({ "op": "status" }), cancel)?;
    if status["foreground"] != false {
        return Err(CoreError::new("target_foreground"));
    }
    Ok(())
}

fn check_page(c: &Connection, cancel: &AtomicBool, epoch: Option<u64>) -> Result<(), CoreError> {
    let browser = c
        .browser
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| CoreError::new("browser_closed"))?;
    let page = c
        .page_session
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| CoreError::new("page_changed"))?;
    let (input_stop, steering) = {
        let st = c.sync.0.lock().unwrap();
        (Arc::clone(&st.input_stop), st.steering.clone())
    };
    let mut stops: Vec<&AtomicBool> = vec![c.abort.as_ref(), input_stop.as_ref()];
    if let Some(flag) = steering.as_deref() {
        stops.push(flag);
    }
    let targets = browser.call_with_stops(
        "Target.getTargets",
        json!({}),
        None,
        Some(cancel),
        &stops,
    )?;
    let pages: Vec<&Value> = targets["targetInfos"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|t| t["type"].as_str() == Some("page"))
                .collect()
        })
        .unwrap_or_default();
    if pages.len() != 1 || pages[0]["targetId"].as_str() != Some(page.target_id.as_str()) {
        return Err(CoreError::new("page_changed"));
    }
    let st = c.read(json!({ "op": "status" }), cancel)?;
    if c.background_only && st["foreground"].as_bool() != Some(false) {
        return Err(CoreError::new("target_foreground"));
    }
    if st["suspended"].as_bool() == Some(true) {
        return Err(CoreError::new("suspended"));
    }
    if let Some(expected) = epoch {
        if st["captureEpoch"].as_u64() != Some(expected) {
            return Err(CoreError::new("refresh_view_first"));
        }
    }
    if cancelled(cancel, Some(&c.abort)) {
        return Err(CoreError::new("aborted"));
    }
    Ok(())
}

// Top-level CSS scroll positions only. A repaint may be an animation, or
// a nested panel may scroll while the top-level document stays in place.
fn document_scroll(before: &Value, after: &Value) -> Option<Value> {
    let from = before["cssVisualViewport"]["pageY"].as_f64()?;
    let viewport = &after["cssVisualViewport"];
    let to = viewport["pageY"].as_f64()?;
    let height = viewport["clientHeight"].as_f64()?;
    if height <= 0.0 || before["cssVisualViewport"]["clientHeight"].as_f64()? != height {
        return None;
    }
    let mut measured = json!({
        "movedY": (to - from).round() as i64,
        "pageY": to.round() as i64,
        "viewportHeight": height.round() as i64,
    });
    if let Some(total) = after["cssContentSize"]["height"].as_f64() {
        measured["remainingY"] = json!((total - height - to).max(0.0).round() as i64);
    }
    Some(measured)
}

#[test]
fn document_scroll_uses_observed_offsets_even_when_the_page_hits_an_edge() {
    let page = |y: i64| json!({
        "cssVisualViewport": {"pageY":y,"clientHeight":600},
        "cssContentSize":{"height":1100},
    });
    assert_eq!(document_scroll(&page(410), &page(500)).unwrap(),
        json!({"movedY":90, "pageY":500, "viewportHeight":600, "remainingY":0}));
    assert_eq!(document_scroll(&page(500), &page(500)).unwrap()["movedY"], 0);
    assert_eq!(document_scroll(&page(500), &page(40)).unwrap()["movedY"], -460);
    assert!(document_scroll(&page(0), &json!({})).is_none());
}

// Report the actual inclusive range of valid normalized page coordinates.
fn page_point_range(frame: &FrameMeta, bounds: [f64; 4]) -> Option<[i64; 4]> {
    let mut range = [0; 4];
    for axis in 0..2 {
        let first = |edge: f64| -> Option<i64> {
            let (mut lo, mut hi) = (0, 1001i64);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let (x, y) = if axis == 0 { (mid, 0) } else { (0, mid) };
                let (sx, sy) = crate::screen::point_to_source(x, y, Some(frame)).ok()?;
                if [sx, sy][axis] * frame.size[axis] < edge {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            Some(lo)
        };
        range[axis] = first(bounds[axis])?;
        range[axis + 2] = first(bounds[axis] + bounds[axis + 2])? - 1;
        if range[axis] > range[axis + 2] {
            return None;
        }
    }
    Some(range)
}

#[test]
fn page_pixels_respect_crop_scale_and_exclusive_edge() {
    let frame = FrameMeta {
        image_id: "f".into(), size: [1200., 900.],
        pixels: [100., 40., 1000., 800.], image_size: [500, 400],
    };
    assert_eq!(page_point_range(&frame, [0., 80., 901., 800.]), Some([0, 50, 800, 1000]));
    assert_eq!(page_point_range(&frame, [0., 0., 100., 40.]), None);
}

fn drag_flow(c: &Connection, step: &Value, cancel: &AtomicBool) -> Result<Value, CoreError> {
    let mut ax = step["x"].as_f64().unwrap_or(0.0);
    let mut ay = step["y"].as_f64().unwrap_or(0.0);
    let mut bx = step["toX"].as_f64().unwrap_or(0.0);
    let mut by = step["toY"].as_f64().unwrap_or(0.0);
    let duration_ms = step["durationMs"].as_u64().unwrap_or(420);
    let mut window_val: Option<Value> = None;

    if c.desktop {
        let status = c.read(json!({ "op": "hand-status", "client": c.client }), cancel)?;
        let wins_reply = c.read(json!({ "op": "windows" }), cancel)?;
        let disp = parse_f64_4(&wins_reply["display"])
            .ok_or_else(|| CoreError::new("drag_target_missing"))?;
        let to_global = |px: f64, py: f64| (disp[0] + px * disp[2], disp[1] + py * disp[3]);
        let to_local = |(gx, gy): (f64, f64), b: [f64; 4]| ((gx - b[0]) / b[2], (gy - b[1]) / b[3]);
        let inside = |(lx, ly): (f64, f64)| (0.0..1.0).contains(&lx) && (0.0..1.0).contains(&ly);
        let ga = to_global(ax, ay);
        let gb = to_global(bx, by);
        let auto_target = status["autoTarget"].as_bool() == Some(true);
        let st_win = status.get("window");
        let target = wins_reply["windows"]
            .as_array()
            .and_then(|list| {
                list.iter().find(|w| {
                    let allowed = auto_target || (st_win.is_some() && w.get("window") == st_win);
                    allowed
                        && parse_f64_4(&w["bounds"])
                            .is_some_and(|b| b[2] > 0.0 && b[3] > 0.0 && inside(to_local(ga, b)))
                })
            })
            .ok_or_else(|| CoreError::new("drag_target_missing"))?;
        let tb = parse_f64_4(&target["bounds"]).unwrap();
        let la = to_local(ga, tb);
        let lb = to_local(gb, tb);
        if !inside(lb) {
            return Err(CoreError::new("drag_outside_window"));
        }
        window_val = target.get("window").cloned();
        ax = la.0;
        ay = la.1;
        bx = lb.0;
        by = lb.1;
    }

    let mut out = json!({
        "op": "flow",
        "steps": [
            { "op": "down", "x": ax, "y": ay },
            { "op": "move", "x": bx, "y": by, "ms": duration_ms },
            { "op": "up" }
        ]
    });
    if let Some(w) = window_val {
        out["window"] = w;
    }
    Ok(out)
}

// Posted window messages may take effect after a native receipt. Sample
// around the whole operation without turning observation failures into errors.
fn foreground(c: &Connection, cancel: &AtomicBool) -> Option<bool> {
    if !WINDOWS || c.desktop { return None; }
    c.read(json!({"op":"hand-status","client":c.client}), cancel)
        .ok().and_then(|v| v["foreground"].as_bool())
}

fn observe_dispatch<F>(
    c: &Connection,
    cancel: &AtomicBool,
    dispatch: F,
    opts: ObserveOpts,
) -> Result<(Value, &'static str, Option<[f64; 4]>), CoreError>
where
    F: FnOnce() -> Result<Value, CoreError>,
{
    if c.sync.0.lock().unwrap().receipt_only {
        return dispatch().map(|r| (r, "deferred", None));
    }
    let rect = c.tail.lock().unwrap().rect;
    let ttl = (((opts.action_ms + opts.settle_max_ms.max(opts.exact_wait_ms)) as f64 / 1000.0)
        .ceil() as u64
        + 6)
    .min(30);
    let mut sub_req = json!({ "op": "subscribe", "policy": "events", "ttl": ttl });
    if let Some(r) = rect {
        sub_req["rect"] = json!(r);
    }
    let subscription = match c.read(sub_req, cancel) {
        Ok(r) => r["subscription"].as_str().map(str::to_string),
        Err(_) => {
            if cancelled(cancel, Some(&c.abort)) {
                return Err(CoreError::new("aborted"));
            }
            None
        }
    };

    let mut dispatched = None;
    let res = (|| -> Result<(Value, &'static str, Option<[f64; 4]>), CoreError> {
        dispatched = Some(dispatch()?);
        let mut observation = "unavailable";
        let mut change_pixels: Option<[f64; 4]> = None;

        if let Some(ref sub) = subscription {
            let start = Instant::now();
            if opts.exact_wait_ms > 0 {
                let deadline = start + Duration::from_millis(opts.exact_wait_ms);
                let mut cursor: u64 = 0;
                while Instant::now() < deadline {
                    let left = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .max(1) as u64;
                    let batch = c
                        .read(
                            json!({ "op": "next", "subscription": sub, "since": cursor, "waitMs": left }),
                            cancel,
                        )
                        .ok();
                    if cancelled(cancel, Some(&c.abort)) {
                        return Err(CoreError::new("aborted"));
                    }
                    let Some(nc) = batch.as_ref().and_then(|b| b["cursor"].as_u64()) else {
                        if cursor == 0 {
                            observation = "unavailable";
                        }
                        let rem = deadline
                            .saturating_duration_since(Instant::now())
                            .as_millis() as u64;
                        if rem > 0 {
                            sleep_until_cancel(rem, cancel, Some(&c.abort))?;
                        }
                        break;
                    };
                    // A successful empty poll is evidence of a quiet interval.
                    // It says nothing about whether the application handled the input.
                    if nc == 0 {
                        observation = "pixels_unchanged";
                    }
                    if nc > cursor {
                        cursor = nc;
                        observation = "pixels_changed";
                        if let Some(nr) = merge_change_rects(batch.as_ref().and_then(|b| b["events"].as_array())) {
                            change_pixels = Some(match change_pixels {
                                Some(cp) => union_rect(cp, nr),
                                None => nr,
                            });
                        }
                    }
                }
            } else {
                let first_budget = if opts.settle_max_ms > 0 {
                    opts.settle_max_ms
                } else {
                    180
                };
                let batch = c
                    .read(
                        json!({ "op": "next", "subscription": sub, "since": 0, "waitMs": first_budget }),
                        cancel,
                    )
                    .ok();
                if cancelled(cancel, Some(&c.abort)) {
                    return Err(CoreError::new("aborted"));
                }
                let first_cursor = batch.as_ref().and_then(|b| b["cursor"].as_u64());
                observation = match first_cursor {
                    None => "unavailable",
                    Some(0) => "pixels_unchanged",
                    Some(_) => "pixels_changed",
                };
                if let Some(ref b) = batch {
                    change_pixels = merge_change_rects(b["events"].as_array());
                }
                if let Some(mut cursor) = first_cursor.filter(|&n| n > 0 && opts.settle_max_ms > 0) {
                    let max_end = start + Duration::from_millis(opts.settle_max_ms + 120);
                    let base_end = (start + Duration::from_millis(opts.settle_max_ms))
                        .max(Instant::now() + Duration::from_millis(opts.quiet_ms));
                    let deadline = max_end.min(base_end);
                    while Instant::now() + Duration::from_millis(10) < deadline {
                        let rem = deadline
                            .saturating_duration_since(Instant::now())
                            .as_millis() as u64;
                        let slice = opts.quiet_ms.min(rem.max(10));
                        let more = c
                            .read(
                                json!({ "op": "next", "subscription": sub, "since": cursor, "waitMs": slice }),
                                cancel,
                            )
                            .ok();
                        if cancelled(cancel, Some(&c.abort)) {
                            return Err(CoreError::new("aborted"));
                        }
                        let Some(more) = more else { break };
                        let nc = more["cursor"].as_u64().unwrap_or(cursor);
                        if nc == cursor {
                            break;
                        }
                        cursor = nc;
                        if let Some(nr) = merge_change_rects(more["events"].as_array()) {
                            change_pixels = Some(match change_pixels {
                                Some(cp) => union_rect(cp, nr),
                                None => nr,
                            });
                        }
                    }
                }
            }
        } else if opts.exact_wait_ms > 0 {
            sleep_until_cancel(opts.exact_wait_ms, cancel, Some(&c.abort))?;
        }
        Ok((dispatched.take().unwrap(), observation, change_pixels))
    })();

    if let Some(sub) = subscription {
        let _ = c.read(
            json!({ "op": "unsubscribe", "subscription": sub }),
            &AtomicBool::new(false),
        );
    }
    match dispatched {
        Some(response) => Ok((response, "aborted", None)),
        None => res,
    }
}

fn short_url_host(url: &str) -> Option<String> {
    let (_, after) = url.split_once("://")?;
    let auth = after.split(['/', '?', '#']).next()?;
    if auth.is_empty() {
        None
    } else {
        Some(auth.chars().take(36).collect())
    }
}

// Keep browser identity factual when a screenshot alone is ambiguous. This is
// observation metadata only and never chooses an action or a target.
fn page_metadata(c: &Connection, cancel: &AtomicBool) -> Option<Value> {
    let browser = c.browser.lock().unwrap().clone()?;
    let page = c.page_session.lock().unwrap().clone()?;
    let response = browser
        .call(
            "Runtime.evaluate",
            json!({
                "expression": "({title: document.title, url: location.href})",
                "returnByValue": true,
            }),
            Some(&page.session_id),
            Some(cancel),
        )
        .ok()?;
    let value = response["result"]["value"].as_object()?;
    let mut out = Map::new();
    if let Some(title) = value.get("title").and_then(Value::as_str) {
        out.insert("pageTitle".into(), json!(title));
    }
    if let Some(url) = value.get("url").and_then(Value::as_str) {
        out.insert("pageUrl".into(), json!(url));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn human_key_badge(key: &str) -> String {
    match key.trim().to_ascii_lowercase().as_str() {
        "enter" | "return" => "Enter".into(),
        "browserback" | "back" | "alt+left" => "← 返回上一页".into(),
        "browserforward" | "forward" | "alt+right" => "→ 前进".into(),
        "escape" | "esc" => "Esc".into(),
        "tab" => "Tab".into(),
        "backspace" => "Backspace".into(),
        "delete" => "Delete".into(),
        "space" => "Space".into(),
        "up" | "arrowup" => "↑ 上".into(),
        "down" | "arrowdown" => "↓ 下".into(),
        "left" | "arrowleft" => "← 左".into(),
        "right" | "arrowright" => "→ 右".into(),
        "pageup" => "PageUp".into(),
        "pagedown" => "PageDown".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "ctrl+a" | "cmd+a" => "Ctrl + A".into(),
        "ctrl+c" | "cmd+c" => "Ctrl + C".into(),
        "ctrl+v" | "cmd+v" => "Ctrl + V".into(),
        s if s.len() == 1 || (s.starts_with("key") && s.len() == 4)
            || (s.starts_with("digit") && s.len() == 6) => "•".into(),
        other => other.chars().take(24).collect(),
    }
}

fn emit_fx(c: &Connection, enabled: bool, mut fx: Value) {
    if !WINDOWS || !enabled || c.channel.is_closed() {
        return;
    }
    if let Some(obj) = fx.as_object_mut() {
        obj.insert("op".into(), json!("action-fx"));
    }
    let _ = c.read(fx, &AtomicBool::new(false));
}

/// Approach the target before dispatch. Only the input receipt triggers an impact.
fn glide_to_target(
    c: &Connection,
    animations: bool,
    target: [f64; 2],
    rect: Option<[f64; 4]>,
    label: Option<&str>,
    cancel: &AtomicBool,
) -> Result<(), CoreError> {
    if !animations || !WINDOWS {
        return Ok(());
    }
    let prev = {
        let mut g = c.last_fx_point.lock().unwrap();
        let p = *g;
        *g = Some(target);
        p
    };
    let dist = match prev {
        Some([px, py]) => (target[0] - px).hypot(target[1] - py),
        None => 0.24,
    };
    if dist < 0.014 {
        return Ok(());
    }
    let move_ms = (90.0 + dist * 140.0).clamp(90.0, 170.0).round() as u64;
    let mut fx = json!({
        "kind": "move",
        "x": target[0],
        "y": target[1],
        "moveMs": move_ms,
    });
    if let Some(r) = rect {
        fx["rect"] = json!(r);
    }
    if let Some(lbl) = label {
        if !lbl.is_empty() {
            fx["label"] = json!(lbl);
        }
    }
    emit_fx(c, true, fx);
    sleep_until_cancel(move_ms, cancel, Some(&c.abort))
}

fn item_bounds_norm(c: &Connection, item: &Value) -> Option<[f64; 4]> {
    let b = parse_f64_4(&item["bounds"])?;
    if b[2] <= 0.0 || b[3] <= 0.0 {
        return None;
    }
    let size = c
        .tail
        .lock()
        .unwrap()
        .raw
        .as_ref()
        .map(|r| r.size)
        .or_else(|| *c.last_size.lock().unwrap())?;
    if size[0] <= 0.0 || size[1] <= 0.0 {
        return None;
    }
    let x = (b[0] / size[0]).clamp(0.0, 0.996);
    let y = (b[1] / size[1]).clamp(0.0, 0.996);
    let w = (b[2] / size[0]).clamp(0.004, 1.0 - x);
    let h = (b[3] / size[1]).clamp(0.004, 1.0 - y);
    Some([x, y, w, h])
}

type ScreenRunOk = (CallOutput, Option<[f64; 4]>);
type ScreenRunErr = (CoreError, usize, Option<String>);

fn run_screen(
    c: &Connection,
    plan: &ScreenPlan,
    animations: bool,
    cancel: &AtomicBool,
) -> (CallOutput, Option<[f64; 4]>) {
    let mut receipts = Vec::new();
    let was_background = foreground(c, cancel) == Some(false);
    let res = (|| -> Result<ScreenRunOk, ScreenRunErr> {
        let current = c
            .read(json!({ "op": "visual-check", "token": c.token }), cancel)
            .map_err(|e| (e, 0, None))?;
        if current["granted"].as_bool() != Some(true) || !c.control.load(Ordering::Relaxed) {
            return Err((CoreError::new("control_required"), 0, None));
        }
        if current["suspended"].as_bool() == Some(true) {
            return Err((CoreError::new("suspended"), 0, None));
        }
        let steps = &plan.steps;
        let epoch = current["captureEpoch"].as_u64().unwrap_or(0);
        let last_action_idx = steps.iter().rposition(|s| s["op"].as_str() != Some("wait"));
        let trailing_wait_idx = if steps.len() >= 2
            && steps.last().and_then(|s| s["op"].as_str()) == Some("wait")
            && last_action_idx == Some(steps.len() - 2)
        {
            Some(steps.len() - 1)
        } else {
            None
        };

        let mut done = 0usize;
        let mut click_via: Option<String> = None;
        let mut observation: Option<&'static str> = None;
        let mut change_pixels: Option<[f64; 4]> = None;
        let mut raw_result: Option<String> = None;
        let mut last_pt: Option<(f64, f64)> = None;

        for (idx, step) in steps.iter().enumerate() {
            if cancelled(cancel, Some(&c.abort)) {
                return Err((CoreError::new("aborted"), done, None));
            }
            let sop = step["op"].as_str().unwrap_or("");
            if sop == "wait" {
                if trailing_wait_idx == Some(idx) {
                    done += 1;
                    continue;
                }
                let ms = step["ms"].as_u64().unwrap_or(0);
                sleep_until_cancel(ms, cancel, Some(&c.abort)).map_err(|e| (e, done, None))?;
                done += 1;
                continue;
            }

            if let (Some(sx), Some(sy)) = (step["x"].as_f64(), step["y"].as_f64()) {
                last_pt = Some((sx, sy));
            }
            // Cursor movement is preparation. The visible impact is emitted only
            // after the corresponding input request has been accepted below.
            let mut pending_fx: Option<Value> = None;
            let mut drag_end: Option<[f64; 2]> = None;
            if animations {
                match sop {
                    "click" => {
                        if let Some((sx, sy)) = last_pt {
                            let label = if let Some(px) = plan.last_click_point {
                                format!("点击 ({}, {})", px[0], px[1])
                            } else {
                                "点击".into()
                            };
                            glide_to_target(c, true, [sx, sy], None, None, cancel)
                                .map_err(|e| (e, done, None))?;
                            pending_fx = Some(json!({ "kind": "click", "x": sx, "y": sy, "label": label }));
                        }
                    }
                    "scroll" => {
                        let (sx, sy) = last_pt.unwrap_or((0.5, 0.5));
                        let native_delta = step["delta"].as_f64().unwrap_or(-300.0);
                        let dy = -native_delta; // positive = scroll down
                        let label = if dy >= 0.0 { "向下翻页" } else { "向上翻页" };
                        glide_to_target(c, true, [sx, sy], None, None, cancel)
                            .map_err(|e| (e, done, None))?;
                        pending_fx = Some(json!({ "kind": "scroll", "x": sx, "y": sy, "delta": dy, "label": label }));
                    }
                    "drag" => {
                        if let (Some(ax), Some(ay), Some(bx), Some(by)) = (
                            step["x"].as_f64(),
                            step["y"].as_f64(),
                            step["toX"].as_f64(),
                            step["toY"].as_f64(),
                        ) {
                            let dur = step["durationMs"].as_u64().unwrap_or(420);
                            glide_to_target(c, true, [ax, ay], None, Some("拖动"), cancel)
                                .map_err(|e| (e, done, None))?;
                            drag_end = Some([bx, by]);
                            pending_fx = Some(json!({ "kind": "drag", "x": ax, "y": ay, "toX": bx, "toY": by, "moveMs": dur, "label": "拖动" }));
                        }
                    }
                    "type" => {
                        let txt = step["text"].as_str().unwrap_or("");
                        let mut fx = json!({ "kind": "type", "charCount": txt.chars().count() });
                        if let Some((sx, sy)) = last_pt {
                            glide_to_target(c, true, [sx, sy], None, None, cancel)
                                .map_err(|e| (e, done, None))?;
                            fx["x"] = json!(sx);
                            fx["y"] = json!(sy);
                        }
                        pending_fx = Some(fx);
                    }
                    "key" => {
                        let k = step["key"].as_str().unwrap_or("");
                        let next_is_type = steps
                            .get(idx + 1)
                            .and_then(|s| s["op"].as_str())
                            == Some("type");
                        if !(k.eq_ignore_ascii_case("ctrl+a") && next_is_type) {
                            let mut fx = json!({ "kind": "key", "key": human_key_badge(k) });
                            if let Some((sx, sy)) = last_pt {
                                fx["x"] = json!(sx);
                                fx["y"] = json!(sy);
                            }
                            pending_fx = Some(fx);
                        }
                    }
                    _ => {}
                }
            }

            let action_id = new_uuid();
            let dispatch = || -> Result<Value, CoreError> {
                let mut q = if sop == "drag" {
                    drag_flow(c, step, cancel)?
                } else {
                    let mut m = step.as_object().cloned().unwrap_or_default();
                    if c.desktop && m.get("x").is_some_and(|v| !v.is_null()) {
                        m.insert("desktop".into(), json!(true));
                    }
                    Value::Object(m)
                };
                if let Some(qo) = q.as_object_mut() {
                    qo.insert("client".into(), json!(c.client));
                    qo.insert("captureEpoch".into(), json!(epoch));
                    qo.insert("action_id".into(), json!(action_id));
                }
                let qop = q["op"].as_str().unwrap_or("").to_string();
                let step_via = step.get("via").and_then(Value::as_str);
                if c.isolated.load(Ordering::Relaxed)
                    && (matches!(qop.as_str(), "flow" | "drag") || (qop == "click" && q["via"].as_str() == Some("mouse")))
                {
                    return Err(CoreError::new("background_input_only"));
                }
                let r = {
                    if cfg!(target_os = "macos") && qop == "click" && step_via.is_none() {
                        q["via"] = json!("window");
                    }
                    if WINDOWS && qop == "click" && step_via.is_none() {
                        q["via"] = json!("background");
                    }
                    if c.background_only {
                        q["backgroundOnly"] = json!(true);
                    }
                    if c.isolated.load(Ordering::Relaxed) {
                        q["noMouseFallback"] = json!(true);
                    }
                    c.admit_input()?;
                    let res = c.read(q, cancel);
                    if qop == "flow" && res.as_ref().is_err_and(|e| e.code == "aborted") {
                        c.stop_flow(&action_id);
                    }
                    res?
                };
                let result_str = r["result"].as_str().unwrap_or("unknown");
                if result_str != "dispatched" && result_str != "verified" {
                    return Err(CoreError::new(result_str));
                }
                // Do not wait for page settling or an explicit waitMs to finish.
                if let Some(fx) = pending_fx {
                    if let Some(end) = drag_end {
                        *c.last_fx_point.lock().unwrap() = Some(end);
                    }
                    emit_fx(c, true, fx);
                }
                Ok(r)
            };

            let r = if last_action_idx == Some(idx) {
                if let Some(tw_idx) = trailing_wait_idx {
                    let tw = &steps[tw_idx];
                    let action_ms = if sop == "drag" {
                        step["durationMs"].as_u64().unwrap_or(420)
                    } else {
                        0
                    };
                    let tw_ms = tw["ms"].as_u64().unwrap_or(0);
                    let adaptive = tw["adaptive"].as_bool() == Some(true);
                    let opts = if adaptive {
                        ObserveOpts {
                            settle_max_ms: tw_ms,
                            action_ms,
                            ..Default::default()
                        }
                    } else {
                        ObserveOpts {
                            exact_wait_ms: tw_ms,
                            action_ms,
                            ..Default::default()
                        }
                    };
                    let (resp, obs, cp) = observe_dispatch(c, cancel, dispatch, opts)
                        .map_err(|e| (e, done, Some(action_id.clone())))?;
                    observation = Some(obs);
                    change_pixels = cp;
                    resp
                } else {
                    dispatch().map_err(|e| (e, done, Some(action_id.clone())))?
                }
            } else {
                dispatch().map_err(|e| (e, done, Some(action_id.clone())))?
            };

            if sop == "click" {
                click_via = r["via"].as_str().map(str::to_string);
            }
            raw_result = r["result"].as_str().map(str::to_string);
            done += 1;
            let mut receipt = json!({ "step":idx+1, "op": sop, "result": r["result"], "sent": true });
            if let Some(via) = r.get("via") { receipt["via"] = via.clone(); }
            receipt["actionID"] = json!(action_id);
            if r["foregroundChanged"] == true { receipt["foregroundChanged"] = json!(true); }
            receipts.push(receipt);
            if observation == Some("aborted") || cancelled(cancel, Some(&c.abort)) {
                return Err((CoreError::new("aborted"), done, Some(action_id.clone())));
            }
        }

        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("done".into(), json!(plan.action_count));
        out.insert("sent".into(), json!(!receipts.is_empty()));
        if last_action_idx.is_some() {
            // A caret blink, hover or animation can change pixels without
            // accepting the user's input. Report the backend's own receipt.
            out.insert("result".into(), json!(raw_result.as_deref().unwrap_or("dispatched")));
        }
        if let Some(last) = receipts.last() {
            if let Some(id) = last.get("actionID") { out.insert("actionID".into(), id.clone()); }
            if let Some(via) = last.get("via") { out.insert("via".into(), via.clone()); }
            out.insert("receipts".into(), json!(receipts));
        }
        if let Some(via) = click_via {
            out.insert("clickVia".into(), json!(via));
        }
        if let Some(px) = plan.last_click_point {
            out.insert("lastClickPoint".into(), json!(px));
        }
        if let Some(obs) = observation {
            out.insert("observation".into(), json!(obs));
        }
        Ok((CallOutput::from_value(Value::Object(out)), change_pixels))
    })();

    let changed = receipts.iter().any(|r| r["foregroundChanged"] == true)
        || (!receipts.is_empty() && was_background && foreground(c, cancel) == Some(true));
    match res {
        Ok((mut output, pixels)) => {
            if changed { output.data["foregroundChanged"] = json!(true); }
            (output, pixels)
        }
        Err((e, done, action_id)) => {
            let mut m = Map::new();
            m.insert("ok".into(), json!(false));
            m.insert("error".into(), json!(e.code));
            if let Some(hint) = e.hint {
                m.insert("hint".into(), json!(hint));
            }
            m.insert("done".into(), json!(done));
            if changed { m.insert("foregroundChanged".into(), json!(true)); }
            let interrupted = matches!(e.code.as_str(), "user_steered" | "handover");
            let action_id = action_id.filter(|_| !interrupted);
            if done == 0 && (interrupted || matches!(e.code.as_str(),
                "background_input_only" | "double_click_unsupported"
                | "control_required" | "suspended" | "refresh_view_first"
            )) {
                m.insert("sent".into(), json!(false));
            }
            if let Some(partial) = receipts.last() {
                if action_id.is_none() || partial["actionID"] == json!(action_id) {
                    if let Some(id) = partial.get("actionID") { m.insert("actionID".into(), id.clone()); }
                    m.insert("result".into(), partial["result"].clone());
                    m.insert("sent".into(), json!(true));
                }
                m.insert("partial".into(), partial.clone());
            }
            if receipts.len() > 1 { m.insert("receipts".into(), Value::Array(receipts)); }
            if let Some(aid) = action_id {
                m.insert("actionID".into(), json!(aid));
            }
            (CallOutput::from_value(Value::Object(m)), None)
        }
    }
}

fn wait_conn(
    c: &Connection,
    args: &Value,
    cancel: &AtomicBool,
    mut on_change: Option<&mut dyn FnMut() -> Result<bool, CoreError>>,
    rescan: bool,
) -> Result<Value, CoreError> {
    let ms = match args.get("ms") {
        None => 3000,
        Some(v) => is_safe_positive_int(v).ok_or_else(|| CoreError::new("invalid_wait"))?,
    };
    let until = Instant::now() + Duration::from_millis(ms);
    let rect = args
        .get("region")
        .and_then(parse_f64_4)
        .map(|r| json!(r.map(|n| n / 1000.)))
        .or_else(|| c.tail.lock().unwrap().rect.map(|r| json!(r)));
    let min_delta = args.get("minDelta").and_then(Value::as_u64).unwrap_or(1);
    let subscribe = || -> Result<String, CoreError> {
        let ttl = ((ms as f64 / 1000.0).ceil() as u64 + 2).min(300);
        let mut req = json!({
            "op": "subscribe",
            "ttl": ttl,
            "policy": "events",
            "minDelta": min_delta,
            "hz": 12,
        });
        if let Some(ref r) = rect {
            req["rect"] = r.clone();
        }
        let r = c.read(req, cancel)?;
        r["subscription"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| CoreError::new("source_unavailable"))
    };
    let mut subscription = subscribe()?;
    let mut renew = Instant::now() + Duration::from_secs(290);
    let mut cursor: u64 = 0;

    let res = (|| -> Result<Value, CoreError> {
        if let Some(ref mut cb) = on_change {
            if cb()? {
                return Ok(json!({ "event": "trigger" }));
            }
        }
        while Instant::now() < until {
            if Instant::now() >= renew {
                let old = subscription.clone();
                subscription = subscribe()?;
                renew = Instant::now() + Duration::from_secs(290);
                cursor = 0;
                let _ = c.read(
                    json!({ "op": "unsubscribe", "subscription": old }),
                    &AtomicBool::new(false),
                );
            }
            let rem = until
                .saturating_duration_since(Instant::now())
                .as_millis()
                .max(1) as u64;
            let wait_ms = rem.min(if rescan { 600 } else { 2500 });
            let batch = c.read(
                json!({ "op": "next", "subscription": subscription, "since": cursor, "waitMs": wait_ms }),
                cancel,
            )?;
            if batch["gap"].as_bool() == Some(true) && !rescan {
                return Err(CoreError::new("gap"));
            }
            let nc = batch["cursor"].as_u64().unwrap_or(cursor);
            if nc == cursor && !rescan {
                continue;
            }
            cursor = nc;
            match on_change {
                None => return Ok(json!({ "event": "change", "cursor": cursor })),
                Some(ref mut cb) => {
                    if cb()? {
                        return Ok(json!({ "event": "trigger", "cursor": cursor }));
                    }
                }
            }
        }
        Ok(json!({ "event": "timeout" }))
    })();

    let _ = c.read(
        json!({ "op": "unsubscribe", "subscription": subscription }),
        &AtomicBool::new(false),
    );
    res
}

fn control_action(
    c: &Connection,
    op: &str,
    target: Option<&Value>,
    text: Option<&str>,
    pending_fx: Option<Value>,
    cancel: &AtomicBool,
) -> Result<Value, CoreError> {
    let Some(t) = target else {
        return Err(CoreError::new("ref_required"));
    };
    if op == "set" && text.is_none() {
        return Err(CoreError::new("text_required"));
    }
    let action_id = new_uuid();
    let mut req = Map::new();
    req.insert("op".into(), json!(op));
    if op == "reveal" {
        if let Some(r) = t.get("role") {
            req.insert("role".into(), r.clone());
        }
        if let Some(n) = t.get("name") {
            req.insert("name".into(), n.clone());
        }
    } else {
        if t.as_str().is_none_or(str::is_empty) {
            return Err(CoreError::new("ref_required"));
        }
        req.insert("ref".into(), t.clone());
    }
    if let Some(txt) = text {
        req.insert("text".into(), json!(txt));
    }
    req.insert("action_id".into(), json!(action_id));
    req.insert("client".into(), json!(c.client));
    if c.background_only {
        req.insert("backgroundOnly".into(), json!(true));
    }

    let was_background = foreground(c, cancel) == Some(false);
    match observe_dispatch(
        c,
        cancel,
        || {
            c.admit_input()?;
            let r = c.read(Value::Object(req), cancel)?;
            let rs = r["result"].as_str().unwrap_or("unknown");
            if rs != "verified" && rs != "dispatched" {
                return Err(CoreError::new(rs));
            }
            if let Some(fx) = pending_fx {
                emit_fx(c, true, fx);
            }
            Ok(r)
        },
        ObserveOpts { settle_max_ms: 320, ..Default::default() },
    ) {
        Ok((resp, obs, _)) => {
            let mut receipt = json!({
                "ok": true,
                "result": resp["result"],
                "actionID": action_id,
                "observation": obs,
            });
            for key in ["via", "valueMatched", "foregroundChanged"] {
                if let Some(value) = resp.get(key) {
                    receipt[key] = value.clone();
                }
            }
            if was_background && foreground(c, cancel) == Some(true) {
                receipt["foregroundChanged"] = json!(true);
            }
            if op == "set" && receipt["valueMatched"] == false {
                receipt["ok"] = json!(false);
                receipt["error"] = json!("value_mismatch");
                receipt["sent"] = json!(true);
            } else if obs == "aborted" || cancelled(cancel, Some(&c.abort)) {
                receipt["ok"] = json!(false);
                receipt["error"] = json!("aborted");
                receipt["sent"] = json!(true);
            }
            Ok(receipt)
        }
        Err(e) if matches!(e.code.as_str(), "handover" | "user_steered") =>
            Ok(json!({"ok":false,"sent":false,"error":e.code})),
        Err(e) => Ok(json!({
            "ok": false,
            "error": e.code,
            "actionID": action_id,
        })),
    }
}

struct ConnProgramIo<'a> {
    conn: &'a Connection,
    animations: bool,
}

impl ConnProgramIo<'_> {
    fn act(
        &self,
        op: &str,
        item: &Value,
        text: Option<&str>,
        cancel: &AtomicBool,
    ) -> Result<ActionOutcome, ProgramStepError> {
        if item["enabled"] == false && matches!(op, "press" | "set") {
            return Err(ProgramStepError::code("element_disabled"));
        }
        let target = if op == "reveal" {
            Some(item)
        } else {
            let has_ref = item["ref"].as_str().is_some_and(|s| !s.is_empty());
            if !has_ref {
                let code = if item["enabled"].as_bool() == Some(false) {
                    "element_disabled"
                } else {
                    "element_not_actionable"
                };
                return Err(ProgramStepError::code(code));
            }
            item.get("ref")
        };
        let pending_fx = self.prepare_fx(op, item, text, cancel)?;
        let r = control_action(self.conn, op, target, text, pending_fx, cancel)
            .map_err(|e| ProgramStepError::code(e.code))?;
        if r["ok"].as_bool() != Some(true) {
            return Err(ProgramStepError {
                code: r["error"].as_str().unwrap_or("unknown").to_string(),
                matches: None,
                partial: Some(r),
            });
        }
        Ok(ActionOutcome {
            action_id: r["actionID"].as_str().map(str::to_string),
            raw: r,
        })
    }

    fn prepare_fx(
        &self, op: &str, item: &Value, text: Option<&str>, cancel: &AtomicBool,
    ) -> Result<Option<Value>, ProgramStepError> {
        let mut pending_fx: Option<Value> = None;
        if self.animations {
            let name = if op == "set" || matches!(item["role"].as_str(), Some("AXTextField" | "AXTextArea" | "AXSecureTextField")) {
                ""
            } else {
                item["name"].as_str().unwrap_or("").trim()
            };
            let short_name: String = name.chars().take(24).collect();
            let norm_rect = item_bounds_norm(self.conn, item);
            match op {
                "press" => {
                    let is_chk = item["role"].as_str() == Some("AXCheckBox");
                    let verb = if is_chk { "勾选" } else { "点击" };
                    let label = if short_name.is_empty() {
                        verb.to_string()
                    } else {
                        format!("{verb} · {short_name}")
                    };
                    if let Some(r) = norm_rect {
                        // The overlay animates approach and impact together on
                        // the receipt. Do not sleep on the control input path.
                        pending_fx = Some(json!({ "kind": if is_chk { "check" } else { "click" }, "rect": r, "label": label }));
                    } else {
                        pending_fx = Some(json!({ "kind": "banner", "text": label }));
                    }
                }
                "set" => {
                    let mut fx = json!({ "kind": "type", "charCount": text.unwrap_or("").chars().count() });
                    if let Some(r) = norm_rect {
                        let center = [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5];
                        glide_to_target(self.conn, true, center, Some(r), None, cancel)
                            .map_err(|e| ProgramStepError::code(e.code))?;
                        fx["rect"] = json!(r);
                    }
                    pending_fx = Some(fx);
                }
                "reveal" | "center" => {
                    let label = if short_name.is_empty() {
                        "定位控件".to_string()
                    } else {
                        format!("定位 · {short_name}")
                    };
                    pending_fx = Some(json!({ "kind": "banner", "text": label }));
                }
                _ => {}
            }
        }
        Ok(pending_fx)
    }
}

impl ProgramIo for ConnProgramIo<'_> {
    fn caps(&self) -> IoCaps {
        IoCaps {
            checkbox: WINDOWS,
            editable_combo: WINDOWS,
            set: true,
            reveal: WINDOWS,
            center: WINDOWS,
        }
    }

    fn begin_step(
        &mut self,
        step: usize,
        op: &str,
        more: bool,
        _cancel: &AtomicBool,
    ) -> Result<(), ProgramStepError> {
        self.conn
            .begin_progress(step, op, more)
            .map_err(|e| ProgramStepError::code(e.code))
    }

    fn finish_step(
        &mut self,
        step: usize,
        result: Option<&Value>,
    ) -> Result<(), ProgramStepError> {
        self.conn.complete_progress(step, result);
        Ok(())
    }

    fn elements(&mut self, cancel: &AtomicBool) -> Result<Vec<Value>, ProgramStepError> {
        let scan = if self.conn.document.load(Ordering::Relaxed) {
            elements_conn(self.conn, &json!({ "document": true }), cancel)
        } else {
            self.conn.read(json!({ "op": "ax" }), cancel)
        }
        .map_err(|e| ProgramStepError::code(e.code))?;
        if scan["complete"].as_bool() != Some(true) {
            return Err(ProgramStepError::code("incomplete_ax"));
        }
        Ok(scan["items"].as_array().cloned().unwrap_or_default())
    }

    fn press(&mut self, item: &Value, cancel: &AtomicBool) -> Result<ActionOutcome, ProgramStepError> {
        self.act("press", item, None, cancel)
    }

    fn set(
        &mut self,
        item: &Value,
        text: &str,
        cancel: &AtomicBool,
    ) -> Result<ActionOutcome, ProgramStepError> {
        self.act("set", item, Some(text), cancel)
    }

    fn reveal(&mut self, step: &Value, cancel: &AtomicBool) -> Result<ActionOutcome, ProgramStepError> {
        self.act("reveal", step, None, cancel)
    }

    fn center(&mut self, item: &Value, cancel: &AtomicBool) -> Result<ActionOutcome, ProgramStepError> {
        self.act("center", item, None, cancel)
    }
}

fn run_program(
    c: &Connection,
    args: &Value,
    animations: bool,
    cancel: &AtomicBool,
) -> Result<Value, CoreError> {
    let mut io = ConnProgramIo { conn: c, animations };
    Ok(execute_program(args, &mut io, cancel))
}

fn elements_conn(c: &Connection, args: &Value, cancel: &AtomicBool) -> Result<Value, CoreError> {
    if !WINDOWS || args.get("document").and_then(Value::as_bool) != Some(true) {
        return c.read(json!({ "op": "ax" }), cancel);
    }
    let ms = match args.get("ms") {
        None => 2500,
        Some(v) => is_safe_positive_int(v).ok_or_else(|| CoreError::new("invalid_wait"))?,
    };
    let until = Instant::now() + Duration::from_millis(ms);
    loop {
        match c.read(json!({ "op": "ax", "document": true }), cancel) {
            Ok(v) => return Ok(v),
            Err(e) => {
                if e.code != "document_unavailable" || Instant::now() >= until {
                    return Err(e);
                }
                sleep_until_cancel(85, cancel, Some(&c.abort))?;
            }
        }
    }
}

// A read-only search never relaxes the selectors used to send input.
fn find_labels(scan: &Value, query: &str, filter: Option<&Value>) -> Value {
    let query = query.trim().to_lowercase();
    let role = filter.and_then(|v| v["role"].as_str());
    let contains = filter.and_then(|v| v["contains"].as_str());
    let limit = filter.and_then(|v| v["limit"].as_u64()).unwrap_or(24) as usize;
    let mut matched = 0usize;
    let mut items = Vec::new();
    for item in scan["items"].as_array().into_iter().flatten() {
        let Some(name) = item["name"].as_str() else { continue };
        if role.is_some_and(|r| item["role"] != r)
            || contains.is_some_and(|s| !name.contains(s))
            || !name.to_lowercase().contains(&query) { continue; }
        matched += 1;
        if items.len() < limit {
            let mut row = Map::new();
            for k in ["role", "name", "ref", "bounds", "enabled", "pressable", "checked", "selected"] {
                if let Some(v) = item.get(k).filter(|v| !v.is_null()) { row.insert(k.into(), v.clone()); }
            }
            items.push(row);
        }
    }
    json!({ "scope": "visible", "complete": scan["complete"], "matched": matched,
        "omitted": matched - items.len(), "items": items })
}

fn add_image_bounds(out: &mut CallOutput, c: &Connection) {
    let frame = c.tail.lock().unwrap().raw.as_ref().map(CapturedFrame::meta);
    project_image_bounds(out, frame.as_ref());
}

fn project_image_bounds(out: &mut CallOutput, frame: Option<&FrameMeta>) {
    let frame = frame.filter(|frame| (out.png.is_some() || out.data["video"] == true) && out.data["imageID"] == frame.image_id);
    for field in ["matches", "candidates", "items"] {
        let Some(rows) = out.data.get_mut(field).and_then(Value::as_array_mut) else { continue };
        for row in rows {
            if let Some(obj) = row.as_object_mut() { obj.remove("imageBounds"); }
            let Some(frame) = frame else { continue };
            if let Some(rect) = parse_f64_4(&row["bounds"]).and_then(|r| source_rect_to_image_units(r, frame)) {
                row["imageBounds"] = json!(rect);
            }
        }
    }
}

#[test]
fn controls_only_project_onto_the_matching_png() {
    let frame = FrameMeta {
        image_id: "new".into(), size: [1000., 600.],
        pixels: [100., 50., 400., 200.], image_size: [200, 100],
    };
    let mut out = CallOutput::from_value(json!({
        "imageID":"new", "items":[{"bounds":[140,70,120,60]}, {"bounds":[10,10,5,5],"imageBounds":[1,2,3,4]}],
    }));
    out.png = Some(vec![1]);
    project_image_bounds(&mut out, Some(&frame));
    assert_eq!(out.data["items"][0]["imageBounds"], json!([100,100,300,300]));
    assert!(out.data["items"][1].get("imageBounds").is_none());
    out.data["imageID"] = json!("old");
    project_image_bounds(&mut out, Some(&frame));
    assert!(out.data["items"][0].get("imageBounds").is_none());
    out.data["imageID"] = json!("new");
    out.png = None;
    project_image_bounds(&mut out, Some(&frame));
    assert!(out.data["items"][0].get("imageBounds").is_none());
}

// A single UIA scan supplies both refs and supplemental labels. Doing a
// second scan can invalidate refs or mix two pages during navigation.
fn supplemental_controls(
    c: &Connection, filter: Option<&Value>, document: Option<bool>,
    cancel: &AtomicBool, first: Option<&Value>, with_image: bool,
) -> Result<Value, CoreError> {
    let default = c.document.load(Ordering::Relaxed);
    let document = document.unwrap_or(default);
    let owned;
    let scan = match first.filter(|_| document == default) {
        Some(scan) => scan,
        None => {
            owned = elements_conn(c, &json!({ "document": document }), cancel)?;
            &owned
        }
    };
    let mut ctrl = controls_conn(c, filter, cancel, Some(scan))?;
    if with_image && filter.is_none() {
        let mut labels = Vec::new();
        let mut budget = 1500usize;
        for item in scan["items"].as_array().into_iter().flatten() {
            let Some(label) = item["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) else { continue };
            if item["role"] == "AXDocument" || ctrl["items"].as_array().into_iter().flatten()
                .any(|control| control["name"].as_str() == Some(label)) {
                continue;
            }
            let mut chars = label.chars();
            let mut line: String = chars.by_ref().take(budget.min(240)).collect();
            budget -= line.chars().count();
            if chars.next().is_some() { line.push('…'); }
            labels.push(line);
            if budget == 0 || labels.len() == 40 { break; }
        }
        if !labels.is_empty() { ctrl["visibleText"] = json!(labels); }
    }
    Ok(ctrl)
}

fn controls_conn(
    c: &Connection,
    filter: Option<&Value>,
    cancel: &AtomicBool,
    scan: Option<&Value>,
) -> Result<Value, CoreError> {
    let owned_scan;
    let scan = match scan {
        Some(s) => s,
        None => {
            owned_scan = elements_conn(c, &json!({ "document": c.document.load(Ordering::Relaxed) }), cancel)?;
            &owned_scan
        }
    };
    let role = filter.and_then(|f| f.get("role")).and_then(Value::as_str);
    let contains = filter.and_then(|f| f.get("contains")).and_then(Value::as_str);
    let limit = filter
        .and_then(|f| f.get("limit"))
        .and_then(Value::as_u64)
        .unwrap_or(24) as usize;

    let empty = Vec::new();
    let items = scan["items"].as_array().unwrap_or(&empty);
    let matches: Vec<&Value> = items
        .iter()
        .filter(|x| {
            let xr = x["role"].as_str().unwrap_or("");
            let xn = x["name"].as_str();
            let has_ref = x["ref"].as_str().is_some_and(|s| !s.is_empty());
            role.is_none_or(|r| xr == r)
                && contains.is_none_or(|sub| xn.is_some_and(|n| n.contains(sub)))
                && (role.is_some()
                    || contains.is_some()
                    || xr == "AXDocument"
                    || (has_ref && xr != "AXRow"))
        })
        .collect();

    let compact: Vec<Value> = matches
        .iter()
        .take(limit)
        .map(|x| {
            let mut m = Map::new();
            for k in ["role", "name", "ref", "bounds", "pressable", "checked", "selected"] {
                if let Some(v) = x.get(k) {
                    if !v.is_null() {
                        m.insert(k.into(), v.clone());
                    }
                }
            }
            if x.get("enabled").and_then(Value::as_bool) == Some(false) {
                m.insert("enabled".into(), json!(false));
            }
            Value::Object(m)
        })
        .collect();

    let mut out = Map::new();
    out.insert("items".into(), Value::Array(compact.clone()));
    out.insert("complete".into(), scan["complete"].clone());
    if let Some(kr) = scan.get("keyboardReady") {
        if !kr.is_null() {
            out.insert("keyboardReady".into(), kr.clone());
        }
    }
    out.insert("matched".into(), json!(matches.len()));
    out.insert("omitted".into(), json!(matches.len() - compact.len()));
    Ok(Value::Object(out))
}

fn context_feedback(
    c: &Connection,
    args: &Value,
    cancel: &AtomicBool,
    mut receipt: Value,
    first: Option<&Value>,
) -> Result<Value, CoreError> {
    let document = args
        .get("document")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| c.context_document.load(Ordering::Relaxed));
    let read_scan = || -> Result<Value, CoreError> {
        if !document {
            return elements_conn(c, &json!({}), cancel);
        }
        match c.read(json!({ "op": "ax", "document": true }), cancel) {
            Ok(v) => Ok(v),
            Err(e) if e.code == "document_unavailable" => Ok(json!({ "items": [], "complete": false })),
            Err(e) => Err(e),
        }
    };

    let receipt_failed = receipt.get("ok").and_then(Value::as_bool) == Some(false)
        || receipt
            .get("error")
            .is_some_and(|v| !v.is_null() && v.as_bool() != Some(false) && v.as_str() != Some(""));
    let until = args.get("until").and_then(Value::as_array);
    let mut scan = json!({ "items": [], "complete": false });
    let mut matched: Option<Value> = None;

    if let Some(u_list) = until {
        if !receipt_failed {
            let timeout = args.get("timeoutMs").and_then(Value::as_u64).unwrap_or(10000);
            let mut cb = || -> Result<bool, CoreError> {
                scan = read_scan()?;
                let empty = Vec::new();
                let items = scan["items"].as_array().unwrap_or(&empty);
                matched = match_outcome(items, u_list);
                Ok(matched.is_some())
            };
            let _ = wait_conn(c, &json!({ "ms": timeout }), cancel, Some(&mut cb), true)?;
        } else {
            scan = if !document {
                if let Some(f) = first {
                    f.clone()
                } else {
                    read_scan()?
                }
            } else {
                read_scan()?
            };
        }
    } else {
        scan = if !document {
            if let Some(f) = first {
                f.clone()
            } else {
                read_scan()?
            }
        } else {
            read_scan()?
        };
    }

    let outcome = until.map(|_| {
        if let Some(m) = matched {
            m
        } else if receipt_failed {
            json!({ "skipped": true })
        } else {
            json!({ "timeout": true })
        }
    });

    let mut cap_opts = args.as_object().cloned().unwrap_or_default();
    cap_opts.insert("document".into(), json!(document));
    let observations = receipt.get("observations").cloned();
    let context = c.journal.lock().unwrap().capture(
        &scan,
        &Value::Object(cap_opts),
        observations.as_ref(),
        outcome.as_ref(),
    )?;

    let stored_obs = context.get("observationsStored").is_some();
    if let Some(ro) = receipt.as_object_mut() {
        ro.insert("context".into(), context);
        if stored_obs {
            ro.remove("observations");
        }
    }
    if args.get("withControls").and_then(Value::as_bool) == Some(true) {
        let ctrl = controls_conn(c, args.get("filter"), cancel, Some(&scan))?;
        if let (Some(dst), Some(src)) = (receipt.as_object_mut(), ctrl.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
    }
    Ok(receipt)
}

fn first_feedback(
    c: &Connection,
    options: Option<&FirstFeedbackOpts>,
    cancel: &AtomicBool,
    scan: Option<&Value>,
) -> Result<CallOutput, CoreError> {
    let Some(opts) = options else {
        return sample_conn(c, cancel, true);
    };
    c.needs_view.store(true, Ordering::Relaxed);
    let data = if let Some(ref ctx) = opts.context {
        context_feedback(c, ctx, cancel, json!({}), scan)?
    } else {
        match supplemental_controls(c, opts.filter.as_ref(), opts.document, cancel, scan, opts.include_image) {
            // Initial navigation and same-tab navigation can both race the
            // accessibility tree. A captured frame still gives useful evidence.
            Err(e) if opts.include_image && e.code != "aborted" => {
                json!({ "controlsError": e.code })
            }
            other => other?,
        }
    };
    if opts.include_image {
        let mut shot = if opts.opportunistic { video::observation(c, cancel)? }
            else { sample_conn(c, cancel, true)? };
        shot.merge_json(data);
        Ok(shot)
    } else {
        Ok(CallOutput::from_value(data))
    }
}

#[cfg(all(test, windows))]
mod launch_resolution_tests {
    use super::*;

    #[test]
    fn chrome_alias_uses_the_standard_install_path() {
        let Some(program_files) = env::var_os("ProgramFiles") else { return };
        let expected = PathBuf::from(program_files)
            .join("Google\\Chrome\\Application\\chrome.exe");
        if !expected.is_file() {
            return;
        }
        assert_eq!(
            GshClient::resolve_windows_application("Chrome"),
            Ok(expected.clone())
        );
        assert_eq!(
            GshClient::resolve_windows_application("Google Chrome"),
            Ok(expected)
        );
    }

    #[test]
    fn missing_paths_and_patterns_cannot_fall_back_to_an_installed_app() {
        for path in [r".\gsh-missing-7f3c\notepad.exe", r".\gsh-missing-7f3c\Chrome.exe",
                     "note*.exe", "Chrome-site-missing-gsh-review"] {
            assert_eq!(GshClient::resolve_windows_application(path), Err(CoreError::new("app_not_found")));
        }
    }

    #[test]
    fn unknown_application_returns_a_specific_error() {
        assert_eq!(
            GshClient::resolve_windows_application("gsh-no-such-application-7f3c"),
            Err(CoreError::new("app_not_found"))
        );
    }
}
