//! Host-independent GSH client shared by `gsh-mcp` and `GSH-Local` in-process embedding.
//! Exposes 4 unified surfaces: `vision` (observe/connect), `screen` (pixel/key/scroll/drag),
//! `annotate` (click-through visual overlay), and `gsh` (accessibility controls).
use crate::{
    chromium::{page_input, page_point, ChromiumSession, DomReadyCallback},
    context::{match_outcome, validate_context, ContextJournal},
    job::JobGroup,
    native::{
        catalog, helper_path, match_windows, parse_f64_2, parse_f64_4, parse_u32_2, source_for,
        window_at, CapturedFrame, NativeChannel, SampleOutput, SourceChoice, SourceSpec, TailState,
    },
    program::{execute_program, ActionOutcome, IoCaps, ProgramIo, ProgramStepError},
    screen::{
        annotations_need_frame, compile_annotations, pixel_to_source, screen_steps, CoreError,
        FrameMeta, ScreenPlan,
    },
};
use serde_json::{json, Map, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const WINDOWS: bool = cfg!(windows);
const LEVEL_EDGE: [u32; 4] = [0, 512, 1024, 1536];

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
    if obj
        .keys()
        .any(|k| !matches!(k.as_str(), "action" | "url" | "ms" | "fresh" | "document"))
    {
        return Err(CoreError::new("choose_one_source"));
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

pub fn source_rect_to_image_pixels(rect: [f64; 4], frame: &FrameMeta) -> Option<[i64; 4]> {
    let [vl, vt, vw, vh] = frame.pixels;
    if vw <= 0.0 || vh <= 0.0 {
        return None;
    }
    let [iw, ih] = frame.image_size;
    if iw == 0 || ih == 0 {
        return None;
    }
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
    if let Some(steps) = obj.get_mut("steps").and_then(Value::as_array_mut) {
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
        if action == "elements" && fb.as_deref() == Some("context") {
            obj.remove("feedback");
            obj.insert("action".into(), json!("context"));
            return Ok(Value::Object(obj));
        }
        if action == "elements" && fb.as_deref() == Some("controls") {
            obj.remove("feedback");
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

    if tool == "gsh" && obj.get("op").and_then(Value::as_str) != Some("run") {
        let op = obj
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let direct_ref = matches!(op.as_str(), "press" | "set" | "center") && obj.contains_key("ref");
        if direct_ref {
            if obj.contains_key("name")
                || obj.contains_key("contains")
                || obj.contains_key("role")
                || obj.contains_key("steps")
            {
                return Err(CoreError::new("choose_ref_or_name"));
            }
            return Ok(Value::Object(obj));
        }
        if obj.contains_key("ref") {
            return Err(CoreError::new("choose_ref_or_name"));
        }
        if obj.contains_key("steps") {
            return Err(CoreError::new("invalid_steps"));
        }
        if matches!(op.as_str(), "press" | "set") {
            let has_name = obj
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let has_contains = obj
                .get("contains")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if !has_name && !has_contains {
                return Err(CoreError::new("name_required"));
            }
            if obj.contains_key("name") && obj.contains_key("contains") {
                return Err(CoreError::new("invalid_contains"));
            }
        }
        let mut step = Map::new();
        step.insert("op".into(), json!(op));
        for k in [
            "role", "name", "contains", "text", "checked", "selected", "mode", "limit", "within",
            "as", "ms", "stableMs",
        ] {
            if let Some(v) = obj.remove(k) {
                step.insert(k.into(), v);
            }
        }
        obj.insert("op".into(), json!("run"));
        obj.insert("steps".into(), Value::Array(vec![Value::Object(step)]));
        return Ok(Value::Object(obj));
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
    channel: Arc<NativeChannel>,
    session: String,
    token: String,
    client: String,
    source: SourceSpec,
    desktop: bool,
    background_only: bool,
    control: AtomicBool,
    needs_view: AtomicBool,
    document: AtomicBool,
    context_document: AtomicBool,
    isolated: AtomicBool,
    abort: Arc<AtomicBool>,
    tail: Mutex<TailState>,
    last_size: Mutex<Option<[f64; 2]>>,
    last_fx_point: Mutex<Option<[f64; 2]>>,
    journal: Mutex<ContextJournal>,
    browser: Mutex<Option<Arc<ChromiumSession>>>,
    page_session: Mutex<Option<Arc<PageSession>>>,
}

impl Connection {
    fn read(&self, mut params: Value, cancel: &AtomicBool) -> Result<Value, CoreError> {
        if cancelled(cancel, Some(&self.abort)) {
            return Err(CoreError::new("aborted"));
        }
        if let Some(obj) = params.as_object_mut() {
            obj.insert("session".into(), json!(self.session));
        }
        self.channel.call(params, cancel).map(|r| r.json)
    }

    fn read_binary(&self, mut params: Value, cancel: &AtomicBool) -> Result<(Value, Option<Vec<u8>>), CoreError> {
        if cancelled(cancel, Some(&self.abort)) {
            return Err(CoreError::new("aborted"));
        }
        if let Some(obj) = params.as_object_mut() {
            obj.insert("session".into(), json!(self.session));
        }
        self.channel.call(params, cancel).map(|r| (r.json, r.png))
    }

    fn close(&self) -> Result<(), CoreError> {
        self.abort.store(true, Ordering::SeqCst);
        {
            self.tail.lock().unwrap().live = false;
            self.tail.lock().unwrap().raw = None;
        }
        self.channel.close();
        let browser = self.browser.lock().unwrap().take();
        if let Some(b) = browser {
            return b.close();
        }
        Ok(())
    }
}

struct SyncState {
    busy: bool,
    stream_sampling: bool,
}

struct BusyGuard<'a>(&'a (Mutex<SyncState>, Condvar));
impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        let (mu, cv) = self.0;
        mu.lock().unwrap().busy = false;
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
    filter: Option<Value>,
    context: Option<Value>,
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
            action_animations: AtomicBool::new(anim),
            helper,
            job,
            sync: Arc::new((
                Mutex::new(SyncState {
                    busy: false,
                    stream_sampling: false,
                }),
                Condvar::new(),
            )),
            current: Arc::new(Mutex::new(None)),
        }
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
            st.busy = true;
        }
        let _guard = BusyGuard(&self.sync);
        self.call_inner(tool, args, cancel)
    }

    fn current_conn(&self) -> Option<Arc<Connection>> {
        self.current.lock().unwrap().clone()
    }

    fn call_inner(
        &self,
        mut tool: &str,
        mut args: Value,
        cancel: &AtomicBool,
    ) -> Result<CallOutput, CoreError> {
        if tool == "annotate" {
            let c = self.current_conn().ok_or_else(|| CoreError::new("connect_first"))?;
            if !WINDOWS {
                return Err(CoreError::new("windows_required"));
            }
            let has_marks = args
                .get("marks")
                .and_then(Value::as_array)
                .is_some_and(|m| !m.is_empty());
            let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
            let frame_meta = c.tail.lock().unwrap().raw.as_ref().map(CapturedFrame::meta);
            let needs_frame = (!clear || has_marks) && annotations_need_frame(&args);
            if needs_frame {
                let raw_epoch = c.tail.lock().unwrap().raw.as_ref().map(|r| r.capture_epoch);
                let cur_state = c.read(json!({ "op": "visual-check", "token": c.token }), cancel)?;
                if raw_epoch.is_none() || cur_state["captureEpoch"].as_u64() != raw_epoch {
                    return Err(CoreError::new("refresh_view_first"));
                }
            }
            let mut payload = compile_annotations(&args, frame_meta.as_ref())?;
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("op".into(), json!("annotate"));
            }
            let reply = c.read(payload, cancel)?;
            return Ok(CallOutput::from_value(reply));
        }

        let mut screen_plan: Option<ScreenPlan> = None;
        if tool == "screen" {
            let c = self.current_conn().ok_or_else(|| CoreError::new("connect_first"))?;
            let obj = args.as_object().cloned().unwrap_or_default();
            let mut fb_fields = Map::new();
            let mut act_fields = Map::new();
            for (k, v) in obj {
                if matches!(
                    k.as_str(),
                    "feedback" | "filter" | "until" | "timeoutMs" | "since" | "document"
                ) {
                    fb_fields.insert(k, v);
                } else {
                    act_fields.insert(k, v);
                }
            }
            let has_action = act_fields.keys().any(|k| k != "imageID");
            let has_page = c.page_session.lock().unwrap().is_some();
            if has_page
                && c.needs_view.load(Ordering::Relaxed)
                && !act_fields.contains_key("imageID")
                && has_action
            {
                let _ = sample_conn(&c, cancel, true)?;
            }
            let frame_meta = c.tail.lock().unwrap().raw.as_ref().map(CapturedFrame::meta);
            let needs_view = c.needs_view.load(Ordering::Relaxed);
            let stale = act_fields.get("imageID").is_some_and(|want| {
                needs_view
                    || frame_meta
                        .as_ref()
                        .is_none_or(|f| want.as_str() != Some(f.image_id.as_str()))
            });
            if stale || ((needs_view || frame_meta.is_none()) && has_action) {
                let mut fresh = self.dispatch_op("vision", json!({ "action": "view" }), cancel, None)?;
                fresh.merge_json(json!({
                    "ok": false,
                    "sent": false,
                    "error": if stale { "stale_image" } else { "refresh_view_first" },
                    "hint": "No input sent. Check this fresh screenshot before choosing an action."
                }));
                return Ok(fresh);
            }
            let plan = screen_steps(&Value::Object(act_fields), frame_meta.as_ref())?;
            if plan.view_only {
                tool = "vision";
                fb_fields.insert("action".into(), json!("view"));
                args = Value::Object(fb_fields);
            } else {
                screen_plan = Some(plan);
                args = Value::Object(fb_fields);
            }
        }

        args = normalize_call(tool, &args)?;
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

        let listing = tool == "vision" && action_str == "elements";
        let looking = tool == "vision" && matches!(action_str.as_str(), "view" | "wait");
        let connection = tool == "vision" && matches!(action_str.as_str(), "browser" | "connect");
        let action = tool == "screen" || tool == "gsh";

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
                self.dispatch_op(tool, input.clone(), cancel, None)?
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
                let scan = elements_conn(&c, &input, cancel)?;
                result.data = if let Some(ref f) = filter {
                    controls_conn(&c, Some(f), cancel, Some(&scan))?
                } else {
                    scan
                };
            } else if with_controls && !compact {
                let scan = if options.get("document").and_then(Value::as_bool) == Some(true) {
                    Some(elements_conn(&c, &json!({ "document": true }), cancel)?)
                } else {
                    None
                };
                let ctrl = controls_conn(&c, filter.as_ref(), cancel, scan.as_ref())?;
                result.merge_json(ctrl);
            }
            if !looking && matches!(feedback_str, Some("image" | "both")) {
                let shot = sample_conn(&c, cancel, true)?;
                result.merge_output(shot);
            }
            return Ok(result);
        }

        let first_controls = if connection && (compact || feedback_str == Some("controls")) {
            Some(FirstFeedbackOpts {
                filter: filter.clone(),
                context: if compact { Some(options.clone()) } else { None },
            })
        } else {
            None
        };

        let (mut result, raw_change) = if let Some(plan) = screen_plan {
            let c = self.current_conn().ok_or_else(|| CoreError::new("connect_first"))?;
            run_screen(&c, &plan, self.action_animations(), cancel)
        } else {
            (self.dispatch_op(tool, input, cancel, first_controls)?, None)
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
        if compact {
            if connection {
                return Ok(result);
            }
            c.needs_view.store(true, Ordering::Relaxed);
            match context_feedback(&c, &options, cancel, result.data.clone(), None) {
                Ok(v) => {
                    result.data = v;
                    return Ok(result);
                }
                Err(e) => {
                    result.merge_json(json!({ "contextError": e.code }));
                    return Ok(result);
                }
            }
        }
        if feedback_str == Some("controls") {
            c.needs_view.store(true, Ordering::Relaxed);
            if connection {
                return Ok(result);
            }
        } else if action {
            c.needs_view.store(true, Ordering::Relaxed);
            match sample_conn(&c, cancel, true) {
                Ok(shot) => {
                    let frame_meta = c.tail.lock().unwrap().raw.as_ref().map(CapturedFrame::meta);
                    let change_rect = raw_change
                        .and_then(|rc| frame_meta.as_ref().and_then(|fm| source_rect_to_image_pixels(rc, fm)));
                    result.merge_output(shot);
                    if let Some(cr) = change_rect {
                        result.merge_json(json!({ "changeRect": cr }));
                    }
                }
                Err(e) => {
                    result.merge_json(json!({ "viewError": e.code }));
                }
            }
        }
        if matches!(feedback_str, Some("controls" | "both")) {
            let scan_res = if options.get("document").and_then(Value::as_bool) == Some(true) {
                elements_conn(&c, &json!({ "document": true }), cancel).map(Some)
            } else {
                Ok(None)
            };
            match scan_res.and_then(|s| controls_conn(&c, filter.as_ref(), cancel, s.as_ref())) {
                Ok(ctrl) => result.merge_json(ctrl),
                Err(e) => result.merge_json(json!({ "controlsError": e.code })),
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
    ) -> Result<CallOutput, CoreError> {
        let op = if tool == "vision" {
            args["action"].as_str().unwrap_or("")
        } else {
            tool
        };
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
            out.insert("control".into(), json!(c.control.load(Ordering::Relaxed)));
            if let Some(v) = info.get("suspended") {
                out.insert("suspended".into(), v.clone());
            }
            if WINDOWS {
                out.insert("backgroundOnly".into(), json!(c.background_only));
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
                    let r = c.read(json!({ "op": "receipt", "action_id": action_id }), cancel)?;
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
                "control" => {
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
                        let p = pixel_to_source(x, y, frame.as_ref())?;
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
                            tail.set_crop(Some(rect), ov)?;
                        }
                        if args.get("full").and_then(Value::as_bool) == Some(true) {
                            tail.set_crop(None, false)?;
                        }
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
                    if ev["event"].as_str() == Some("change") {
                        let shot = sample_conn(&c, cancel, true)?;
                        out.merge_output(shot);
                    }
                    Ok(out)
                }
                "gsh" => Ok(CallOutput::from_value(run_program(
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

        let channel = NativeChannel::launch(
            &self.helper,
            &token,
            &spec,
            cancel,
            Some(on_exit),
            self.job.as_ref(),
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
            let control_reply = if !client.is_empty() {
                Some(
                    channel
                        .call(
                            json!({ "op": "request", "session": session, "client": client, "scope": "background" }),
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
            let fg_true = control_reply
                .as_ref()
                .is_some_and(|r| r["foreground"].as_bool() == Some(true));
            let background_only = WINDOWS && !desktop && (background || !fg_true);

            let init_size = parse_f64_2(&st["size"]);
            Ok(Arc::new(Connection {
                id: conn_id,
                channel: Arc::clone(&channel),
                session,
                token,
                client,
                source,
                desktop,
                background_only,
                control: AtomicBool::new(granted),
                needs_view: AtomicBool::new(false),
                document: AtomicBool::new(false),
                context_document: AtomicBool::new(false),
                isolated: AtomicBool::new(false),
                abort: Arc::new(AtomicBool::new(false)),
                tail: Mutex::new(TailState::default()),
                last_size: Mutex::new(init_size),
                last_fx_point: Mutex::new(None),
                journal: Mutex::new(ContextJournal::new()),
                browser: Mutex::new(None),
                page_session: Mutex::new(None),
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
                    let st = next.read(json!({ "op": "status" }), cancel)?;
                    if st["foreground"].as_bool() != Some(false) {
                        return Err(CoreError::new("target_foreground"));
                    }
                    let attached = prep.browser.call(
                        "Target.attachToTarget",
                        json!({ "targetId": prep.target_id, "flatten": true }),
                        None,
                        Some(cancel),
                    )?;
                    let sid = attached["sessionId"].as_str().unwrap_or("").to_string();
                    prep.browser.call("Page.enable", json!({}), Some(&sid), Some(cancel))?;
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
                    visit_page(&next, &ps, &prep.url, Some(ms), cancel)?;
                    if self.config.page_input {
                        *next.page_session.lock().unwrap() = Some(ps);
                    }
                    let st2 = next.read(json!({ "op": "status" }), cancel)?;
                    if st2["foreground"].as_bool() != Some(false) {
                        return Err(CoreError::new("target_foreground"));
                    }
                }

                let deadline = Instant::now() + Duration::from_millis(ms);
                loop {
                    match next.read(json!({ "op": "ax" }), cancel) {
                        Ok(s) => {
                            if cancel.load(Ordering::Relaxed) {
                                return Err(CoreError::new("aborted"));
                            }
                            if page_has_content(&s) {
                                content_detected = true;
                                scan = Some(s);
                                if first_controls.is_none() {
                                    sleep_until_cancel(80, cancel, Some(&next.abort))?;
                                }
                                break;
                            }
                            scan = Some(s);
                        }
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
            if cancel.load(Ordering::Relaxed) {
                return Err(CoreError::new("aborted"));
            }
            if (first_controls.is_none() && frame.png.is_none()) || next.channel.is_closed() {
                return Err(CoreError::new("first_frame_timeout"));
            }

            // Hand off browser ownership if reconnecting to the same browser PID.
            let prev = self.current.lock().unwrap().take();
            if let Some(ref p) = prev {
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
            let (mut last_pushed_version, mut last_pushed_png) = {
                let t = c.tail.lock().unwrap();
                (
                    t.raw.as_ref().map(|r| r.version).unwrap_or(0),
                    t.raw.as_ref().map(|r| r.png.clone()),
                )
            };
            let mut last_pushed_at: Option<Instant> = None;
            let cancel = Arc::clone(&c.abort);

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
                let batch = c.read(
                    json!({ "op": "next", "subscription": sub_id, "since": cursor, "waitMs": 2000 }),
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
                if next_cursor == cursor {
                    continue;
                }
                cursor = next_cursor;
                let mut change_box = merge_change_rects(batch["events"].as_array());
                let mut latest_version = batch["events"]
                    .as_array()
                    .and_then(|a| a.last())
                    .and_then(|e| e["version"].as_u64())
                    .unwrap_or(0);

                // Coalesce burst repaints (e.g. scrolling/animation) with a short quiet window.
                let settle_until = Instant::now() + Duration::from_millis(360);
                while Instant::now() < settle_until && !cancel.load(Ordering::Relaxed) && is_current() {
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
                        continue;
                    }
                    st.stream_sampling = true;
                }
                let frame_opt = {
                    let _sg = StreamSamplingGuard(&sync);
                    sample_live(&c, &cancel)
                };
                let Some(frame) = frame_opt else {
                    continue;
                };
                if cancel.load(Ordering::Relaxed) || !is_current() {
                    continue;
                }
                let same_as_tail = c
                    .tail
                    .lock()
                    .unwrap()
                    .raw
                    .as_ref()
                    .is_some_and(|r| r.png == frame.png);
                if last_pushed_png.as_deref() == Some(frame.png.as_slice()) || same_as_tail {
                    last_pushed_version = if frame.version > 0 { frame.version } else { latest_version };
                    continue;
                }
                last_pushed_version = if frame.version > 0 { frame.version } else { latest_version };
                last_pushed_png = Some(frame.png.clone());
                last_pushed_at = Some(Instant::now());

                let change_rect = change_box.and_then(|cb| {
                    let fm = FrameMeta {
                        image_id: frame.image_id.clone(),
                        size: frame.size.unwrap_or([0.0, 0.0]),
                        pixels: frame.pixels.unwrap_or([0.0, 0.0, 0.0, 0.0]),
                        image_size: frame.image_size.unwrap_or([0, 0]),
                    };
                    source_rect_to_image_pixels(cb, &fm)
                });
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                emit(LiveFrame {
                    source: c.source.label.clone(),
                    version: last_pushed_version,
                    image_id: frame.image_id,
                    size: frame.size,
                    pixels: frame.pixels,
                    image_size: frame.image_size,
                    change_rect,
                    png: frame.png,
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

struct LiveSampleRaw {
    version: u64,
    image_id: String,
    size: Option<[f64; 2]>,
    pixels: Option<[f64; 4]>,
    image_size: Option<[u32; 2]>,
    png: Vec<u8>,
}

fn sample_live(c: &Connection, cancel: &AtomicBool) -> Option<LiveSampleRaw> {
    let st = c.read(json!({ "op": "status" }), cancel).ok()?;
    if st["suspended"].as_bool() == Some(true) {
        return None;
    }
    let version = st["vision"]["version"].as_u64().filter(|&v| v > 0)?;
    let (rect, level) = {
        let t = c.tail.lock().unwrap();
        (t.rect, t.level)
    };
    let max_edge = LEVEL_EDGE.get(level as usize).copied().unwrap_or(1024);
    let mut req = json!({
        "op": "image",
        "version": version,
        "maxEdge": max_edge,
        "delivery": "binary",
    });
    if let Some(r) = rect {
        req["rect"] = json!(r);
    }
    let (fjson, png_opt) = c.read_binary(req, cancel).ok()?;
    let png = png_opt.filter(|p| !p.is_empty())?;
    if fjson["captureEpoch"].as_u64() != st["captureEpoch"].as_u64() {
        return None;
    }
    Some(LiveSampleRaw {
        version: fjson["version"].as_u64().unwrap_or(version),
        image_id: fjson["imageID"].as_str().unwrap_or("").to_string(),
        size: parse_f64_2(&fjson["size"]),
        pixels: parse_f64_4(&fjson["pixels"]),
        image_size: parse_u32_2(&fjson["imageSize"]),
        png,
    })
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
    Ok(page.dom_ready.load(Ordering::SeqCst))
}

fn check_page(c: &Connection, cancel: &AtomicBool, view: Option<&CapturedFrame>) -> Result<(), CoreError> {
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
    let targets = browser.call("Target.getTargets", json!({}), None, Some(cancel))?;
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
    if st["foreground"].as_bool() != Some(false) {
        return Err(CoreError::new("target_foreground"));
    }
    if st["suspended"].as_bool() == Some(true) {
        return Err(CoreError::new("suspended"));
    }
    if let Some(v) = view {
        if st["captureEpoch"].as_u64() != Some(v.capture_epoch) {
            return Err(CoreError::new("refresh_view_first"));
        }
    }
    if cancelled(cancel, Some(&c.abort)) {
        return Err(CoreError::new("aborted"));
    }
    Ok(())
}

fn send_page_input(
    c: &Connection,
    q: &Value,
    view: &CapturedFrame,
    cancel: &AtomicBool,
) -> Result<Value, CoreError> {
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
    let point = if q.get("x").is_some() {
        let scan = elements_conn(c, &json!({ "document": true }), cancel)?;
        let bounds = scan["items"]
            .as_array()
            .and_then(|items| items.iter().find(|i| i["role"].as_str() == Some("AXDocument")))
            .and_then(|doc| parse_f64_4(&doc["bounds"]));
        let metrics = browser.call(
            "Page.getLayoutMetrics",
            json!({}),
            Some(&page.session_id),
            Some(cancel),
        )?;
        let qx = q["x"].as_f64().unwrap_or(f64::NAN);
        let qy = q["y"].as_f64().unwrap_or(f64::NAN);
        Some(page_point(qx, qy, view.size, bounds, metrics.get("cssVisualViewport"))?)
    } else {
        None
    };
    check_page(c, cancel, Some(view))?;
    page_input(
        |method, args| browser.call(method, args, Some(&page.session_id), Some(cancel)),
        q,
        point,
    )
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

fn observe_dispatch<F>(
    c: &Connection,
    cancel: &AtomicBool,
    dispatch: F,
    opts: ObserveOpts,
) -> Result<(Value, &'static str, Option<[f64; 4]>), CoreError>
where
    F: FnOnce() -> Result<Value, CoreError>,
{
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

    let res = (|| -> Result<(Value, &'static str, Option<[f64; 4]>), CoreError> {
        let response = dispatch()?;
        let mut observation = "unavailable";
        let mut change_pixels: Option<[f64; 4]> = None;

        if let Some(ref sub) = subscription {
            let start = Instant::now();
            if opts.exact_wait_ms > 0 {
                let deadline = start + Duration::from_millis(opts.exact_wait_ms);
                let mut cursor: u64 = 0;
                observation = "timeout";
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
                    let Some(batch) = batch else {
                        if observation == "timeout" {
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
                    let nc = batch["cursor"].as_u64().unwrap_or(cursor);
                    if nc > cursor {
                        cursor = nc;
                        observation = "pixels_changed";
                        if let Some(nr) = merge_change_rects(batch["events"].as_array()) {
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
                let first_cursor = batch.as_ref().and_then(|b| b["cursor"].as_u64()).unwrap_or(0);
                observation = match batch {
                    None => "unavailable",
                    Some(_) if first_cursor > 0 => "pixels_changed",
                    Some(_) => "timeout",
                };
                if let Some(ref b) = batch {
                    change_pixels = merge_change_rects(b["events"].as_array());
                }
                if opts.settle_max_ms > 0 && first_cursor > 0 {
                    let mut cursor = first_cursor;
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
        Ok((response, observation, change_pixels))
    })();

    if let Some(sub) = subscription {
        let _ = c.read(
            json!({ "op": "unsubscribe", "subscription": sub }),
            &AtomicBool::new(false),
        );
    }
    res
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

fn human_key_badge(key: &str) -> String {
    match key.trim().to_ascii_lowercase().as_str() {
        "enter" | "return" => "Enter".into(),
        "back" | "alt+left" => "← 返回上一页".into(),
        "forward" | "alt+right" => "→ 前进".into(),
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

/// Phase 1 of continuous action FX: glide the persistent 240Hz virtual cursor smoothly from
/// its real previous resting point onto the target BEFORE dispatching the real input, so the
/// impact ripple and actual UI reaction happen at the exact millisecond the cursor lands.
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
        let view = c
            .tail
            .lock()
            .unwrap()
            .raw
            .clone()
            .ok_or_else(|| (CoreError::new("refresh_view_first"), 0, None))?;
        let epoch = current["captureEpoch"].as_u64().unwrap_or(0);
        if epoch != view.capture_epoch {
            return Err((CoreError::new("refresh_view_first"), 0, None));
        }

        let steps = &plan.steps;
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
        let mut last_pt: Option<(f64, f64)> = None;
        let has_page = c.page_session.lock().unwrap().is_some();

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
            if animations {
                match sop {
                    "click" => {
                        if let Some((sx, sy)) = last_pt {
                            let label = if let Some(px) = plan.last_click_pixel {
                                format!("点击 ({}, {})", px[0], px[1])
                            } else {
                                "点击".into()
                            };
                            glide_to_target(c, true, [sx, sy], None, Some(&label), cancel)
                                .map_err(|e| (e, done, None))?;
                            emit_fx(c, true, json!({ "kind": "click", "x": sx, "y": sy, "label": label }));
                        }
                    }
                    "scroll" => {
                        let (sx, sy) = last_pt.unwrap_or((0.5, 0.5));
                        let native_delta = step["delta"].as_f64().unwrap_or(-300.0);
                        let dy = -native_delta; // positive = scroll down
                        let label = if dy >= 0.0 { "向下翻页" } else { "向上翻页" };
                        glide_to_target(c, true, [sx, sy], None, None, cancel)
                            .map_err(|e| (e, done, None))?;
                        emit_fx(c, true, json!({ "kind": "scroll", "x": sx, "y": sy, "delta": dy, "label": label }));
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
                            *c.last_fx_point.lock().unwrap() = Some([bx, by]);
                            emit_fx(c, true, json!({ "kind": "drag", "x": ax, "y": ay, "toX": bx, "toY": by, "moveMs": dur, "label": "拖动" }));
                        }
                    }
                    "type" => {
                        let txt = step["text"].as_str().unwrap_or("");
                        let preview: String = txt.chars().take(28).collect();
                        let mut fx = json!({ "kind": "type", "text": preview });
                        if let Some((sx, sy)) = last_pt {
                            glide_to_target(c, true, [sx, sy], None, None, cancel)
                                .map_err(|e| (e, done, None))?;
                            fx["x"] = json!(sx);
                            fx["y"] = json!(sy);
                        }
                        emit_fx(c, true, fx);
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
                            emit_fx(c, true, fx);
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
                    && (qop == "flow" || (qop == "click" && q["via"].as_str() == Some("mouse")))
                {
                    return Err(CoreError::new("background_input_only"));
                }
                let r = if has_page
                    && step_via.is_none()
                    && matches!(qop.as_str(), "click" | "move" | "type" | "scroll" | "key")
                {
                    send_page_input(c, &q, &view, cancel)?
                } else {
                    if WINDOWS && qop == "click" && step_via.is_none() {
                        q["via"] = json!("background");
                    }
                    if c.background_only {
                        q["backgroundOnly"] = json!(true);
                    }
                    let res = c.read(q, cancel);
                    if qop == "flow" && res.is_err() && cancelled(cancel, Some(&c.abort)) {
                        let _ = c.read(
                            json!({ "op": "flow-stop", "action_id": action_id, "client": c.client }),
                            &AtomicBool::new(false),
                        );
                    }
                    res?
                };
                let result_str = r["result"].as_str().unwrap_or("unknown");
                if result_str != "dispatched" && result_str != "verified" {
                    return Err(CoreError::new(result_str));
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
            done += 1;
        }

        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        if last_action_idx.is_some() {
            out.insert("result".into(), json!("dispatched"));
        }
        if let Some(via) = click_via {
            out.insert("clickVia".into(), json!(via));
        }
        if let Some(px) = plan.last_click_pixel {
            out.insert("lastClickPixel".into(), json!(px));
        }
        if let Some(obs) = observation {
            out.insert("observation".into(), json!(obs));
        }
        Ok((CallOutput::from_value(Value::Object(out)), change_pixels))
    })();

    match res {
        Ok(pair) => pair,
        Err((e, done, action_id)) => {
            let mut m = Map::new();
            m.insert("ok".into(), json!(false));
            m.insert("error".into(), json!(e.code));
            m.insert("done".into(), json!(done));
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
        .cloned()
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

    match observe_dispatch(
        c,
        cancel,
        || {
            let r = c.read(Value::Object(req), cancel)?;
            let rs = r["result"].as_str().unwrap_or("unknown");
            if rs != "verified" && rs != "dispatched" {
                return Err(CoreError::new(rs));
            }
            Ok(r)
        },
        ObserveOpts::default(),
    ) {
        Ok((resp, obs, _)) => Ok(json!({
            "ok": true,
            "result": resp["result"],
            "actionID": action_id,
            "observation": obs,
        })),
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
        if self.animations {
            let name = item["name"].as_str().unwrap_or("").trim();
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
                        let center = [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5];
                        glide_to_target(self.conn, true, center, Some(r), Some(&label), cancel)
                            .map_err(|e| ProgramStepError::code(e.code))?;
                        emit_fx(
                            self.conn,
                            true,
                            json!({ "kind": if is_chk { "check" } else { "click" }, "rect": r, "label": label }),
                        );
                    } else {
                        emit_fx(self.conn, true, json!({ "kind": "banner", "text": label }));
                    }
                }
                "set" => {
                    let preview: String = text.unwrap_or("").chars().take(26).collect();
                    let label = if short_name.is_empty() {
                        "输入内容".to_string()
                    } else {
                        format!("输入 · {short_name}")
                    };
                    let mut fx = json!({ "kind": "type", "text": preview, "label": label });
                    if let Some(r) = norm_rect {
                        let center = [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5];
                        glide_to_target(self.conn, true, center, Some(r), None, cancel)
                            .map_err(|e| ProgramStepError::code(e.code))?;
                        fx["rect"] = json!(r);
                    }
                    emit_fx(self.conn, true, fx);
                }
                "reveal" | "center" => {
                    let label = if short_name.is_empty() {
                        "定位控件".to_string()
                    } else {
                        format!("定位 · {short_name}")
                    };
                    emit_fx(self.conn, true, json!({ "kind": "banner", "text": label }));
                }
                _ => {}
            }
        }
        let r = control_action(self.conn, op, target, text, cancel)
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
    let op = args["op"].as_str().unwrap_or("");
    if matches!(op, "press" | "set" | "center") {
        if args.get("ms").is_some() || args.get("stableMs").is_some() {
            return Err(CoreError::new("ref_no_wait"));
        }
        return control_action(
            c,
            op,
            args.get("ref"),
            args.get("text").and_then(Value::as_str),
            cancel,
        );
    }
    let mut io = ConnProgramIo {
        conn: c,
        animations,
    };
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
            owned_scan = c.read(json!({ "op": "ax" }), cancel)?;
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
            for k in ["role", "name", "ref", "checked", "selected"] {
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
        controls_conn(c, opts.filter.as_ref(), cancel, scan)?
    };
    Ok(CallOutput::from_value(data))
}
