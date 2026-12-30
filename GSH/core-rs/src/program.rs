//! Accessibility control program runner (press, set, check, reveal, center, wait, read,
//! stability window, unique matching, and cell-row grouping — 1:1 parity with program.mjs).
use crate::screen::CoreError;
use serde_json::{json, Map, Value};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub struct IoCaps {
    pub checkbox: bool,
    pub editable_combo: bool,
    pub set: bool,
    pub reveal: bool,
    pub center: bool,
}

impl Default for IoCaps {
    fn default() -> Self {
        Self {
            checkbox: cfg!(windows),
            editable_combo: cfg!(windows),
            set: true,
            reveal: cfg!(windows),
            center: cfg!(windows),
        }
    }
}

pub struct ActionOutcome {
    pub action_id: Option<String>,
    pub raw: Value,
}

pub struct ProgramStepError {
    pub code: String,
    pub matches: Option<Vec<Value>>,
    pub partial: Option<Value>,
}

impl ProgramStepError {
    pub fn code(c: impl Into<String>) -> Self {
        Self {
            code: c.into(),
            matches: None,
            partial: None,
        }
    }
}

impl From<CoreError> for ProgramStepError {
    fn from(e: CoreError) -> Self {
        Self::code(e.code)
    }
}

pub trait ProgramIo {
    fn caps(&self) -> IoCaps;
    fn begin_step(
        &mut self,
        _step: usize,
        _op: &str,
        _more: bool,
        _cancel: &AtomicBool,
    ) -> Result<(), ProgramStepError> {
        Ok(())
    }
    fn finish_step(
        &mut self,
        _step: usize,
        _result: Option<&Value>,
    ) -> Result<(), ProgramStepError> {
        Ok(())
    }
    fn elements(&mut self, cancel: &AtomicBool) -> Result<Vec<Value>, ProgramStepError>;
    fn press(&mut self, item: &Value, cancel: &AtomicBool) -> Result<ActionOutcome, ProgramStepError>;
    fn set(
        &mut self,
        item: &Value,
        text: &str,
        cancel: &AtomicBool,
    ) -> Result<ActionOutcome, ProgramStepError>;
    fn reveal(
        &mut self,
        step: &Value,
        cancel: &AtomicBool,
    ) -> Result<ActionOutcome, ProgramStepError>;
    fn center(&mut self, item: &Value, cancel: &AtomicBool) -> Result<ActionOutcome, ProgramStepError>;
}

fn bounds_of(v: &Value) -> Option<[f64; 4]> {
    let a = v["bounds"].as_array()?;
    if a.len() != 4 {
        return None;
    }
    Some([
        a[0].as_f64()?,
        a[1].as_f64()?,
        a[2].as_f64()?,
        a[3].as_f64()?,
    ])
}

pub fn enclosed(item: &Value, parent: &Value) -> bool {
    if std::ptr::eq(item, parent) {
        return false;
    }
    let (Some([x, y, w, h]), Some([l, t, width, height])) = (bounds_of(item), bounds_of(parent))
    else {
        return false;
    };
    w > 0.0 && h > 0.0 && x >= l && y >= t && x + w <= l + width && y + h <= t + height
}

pub fn visible_rows(items: &[Value]) -> Vec<Vec<String>> {
    struct Line {
        center: f64,
        height: f64,
        cells: Vec<(f64, String)>,
    }
    let mut lines: Vec<Line> = Vec::new();
    for item in items {
        let role = item["role"].as_str().unwrap_or("");
        if role != "AXCell" && role != "AXColumnHeader" {
            continue;
        }
        let Some(name) = item["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some([x, y, width, height]) = bounds_of(item) else {
            continue;
        };
        if !(width > 0.0 && height > 0.0) {
            continue;
        }
        let center = y + height / 2.0;
        if let Some(row) = lines
            .iter_mut()
            .find(|r| (r.center - center).abs() < r.height.min(height) / 3.0)
        {
            row.cells.push((x, name.to_string()));
        } else {
            lines.push(Line {
                center,
                height,
                cells: vec![(x, name.to_string())],
            });
        }
    }
    lines.sort_by(|a, b| a.center.total_cmp(&b.center));
    lines
        .into_iter()
        .map(|mut r| {
            r.cells.sort_by(|a, b| a.0.total_cmp(&b.0));
            r.cells.into_iter().map(|(_, v)| v).collect()
        })
        .collect()
}

fn read_visible(items: &[Value], step: &Value) -> Result<Option<Value>, ProgramStepError> {
    let scoped: Vec<Value>;
    let slice: &[Value] = if let Some(q) = step.get("within").filter(|v| v.is_object()) {
        let q_role = q["role"].as_str().unwrap_or("");
        let q_name = q.get("name").and_then(Value::as_str);
        let q_contains = q.get("contains").and_then(Value::as_str);
        let parents: Vec<&Value> = items
            .iter()
            .filter(|e| {
                e["role"].as_str() == Some(q_role)
                    && if let Some(want) = q_name {
                        e["name"].as_str() == Some(want)
                    } else if let Some(sub) = q_contains {
                        e["name"].as_str().is_some_and(|n| n.contains(sub))
                    } else {
                        false
                    }
            })
            .collect();
        if parents.len() > 1 {
            return Err(ProgramStepError::code("ambiguous_container"));
        }
        let Some(parent) = parents.first() else {
            return Ok(None);
        };
        scoped = items
            .iter()
            .filter(|i| enclosed(i, parent))
            .cloned()
            .collect();
        &scoped
    } else {
        items
    };

    let contains = step.get("contains").and_then(Value::as_str);
    let rows_mode = step["mode"].as_str() == Some("rows");
    let limit = step["limit"].as_u64().map(|n| n as usize).unwrap_or(16);
    let as_key = step["as"].as_str().unwrap_or("");

    if rows_mode {
        let values: Vec<Value> = visible_rows(slice)
            .into_iter()
            .filter(|row| contains.is_none_or(|c| row.iter().any(|cell| cell.contains(c))))
            .map(Value::from)
            .collect();
        if values.is_empty() {
            return Ok(None);
        }
        let omitted = values.len().saturating_sub(limit);
        let take: Vec<Value> = values.into_iter().take(limit).collect();
        return Ok(Some(json!({ "as": as_key, "rows": take, "omitted": omitted })));
    }

    let want_role = step.get("role").and_then(Value::as_str);
    let values: Vec<Value> = slice
        .iter()
        .filter(|e| {
            e["name"].as_str().is_some_and(|n| !n.trim().is_empty())
                && want_role.is_none_or(|r| e["role"].as_str() == Some(r))
                && contains.is_none_or(|c| e["name"].as_str().is_some_and(|n| n.contains(c)))
        })
        .map(|e| json!({ "role": e["role"], "name": e["name"] }))
        .collect();
    if values.is_empty() {
        return Ok(None);
    }
    let omitted = values.len().saturating_sub(limit);
    let take: Vec<Value> = values.into_iter().take(limit).collect();
    Ok(Some(json!({ "as": as_key, "items": take, "omitted": omitted })))
}

fn nonempty(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn exact_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
}

fn validate_read(s: &Value) -> Result<(), ProgramStepError> {
    let Some(obj) = s.as_object() else {
        return Err(ProgramStepError::code("invalid_read"));
    };
    if obj.keys().any(|k| {
        !matches!(
            k.as_str(),
            "op" | "as" | "mode" | "contains" | "role" | "within" | "limit" | "ms"
        )
    }) {
        return Err(ProgramStepError::code("invalid_read"));
    }
    let mode = obj.get("mode").and_then(Value::as_str).unwrap_or("text");
    if !nonempty(obj.get("as"))
        || (mode != "text" && mode != "rows")
        || (obj.contains_key("role") && (mode == "rows" || !nonempty(obj.get("role"))))
        || (obj.contains_key("contains") && !nonempty(obj.get("contains")))
        || (obj.contains_key("limit") && exact_i64(&obj["limit"]).is_none_or(|n| n < 1))
        || (obj.contains_key("ms") && exact_i64(&obj["ms"]).is_none_or(|n| n < 0))
    {
        return Err(ProgramStepError::code("invalid_read"));
    }
    if let Some(q) = obj.get("within") {
        let Some(qo) = q.as_object() else {
            return Err(ProgramStepError::code("invalid_container"));
        };
        if !nonempty(qo.get("role"))
            || qo
                .keys()
                .any(|k| !matches!(k.as_str(), "role" | "name" | "contains"))
        {
            return Err(ProgramStepError::code("invalid_container"));
        }
        let has_name = qo.contains_key("name");
        let has_contains = qo.contains_key("contains");
        if (has_name && (has_contains || !nonempty(qo.get("name"))))
            || (!has_name && !nonempty(qo.get("contains")))
        {
            return Err(ProgramStepError::code("invalid_container"));
        }
    }
    Ok(())
}

fn selector(x: &Value) -> Result<(), ProgramStepError> {
    let ok_name = x["name"].as_str().is_some_and(|s| !s.is_empty());
    let ok_role = x["role"].as_str().is_some_and(|s| !s.is_empty());
    if !ok_name || !ok_role {
        return Err(ProgramStepError::code("role_and_name_required"));
    }
    Ok(())
}

fn writable(role: &str, caps: IoCaps) -> bool {
    role == "AXTextField" || (caps.editable_combo && role == "AXComboBox")
}

pub fn validate_steps(steps: &[Value], caps: IoCaps) -> Result<(), ProgramStepError> {
    if steps.is_empty() {
        return Err(ProgramStepError::code("steps_required"));
    }
    for step in steps {
        let Some(obj) = step.as_object() else {
            return Err(ProgramStepError::code("unknown_step"));
        };
        let op = obj.get("op").and_then(Value::as_str).unwrap_or("");
        if op == "read" {
            validate_read(step)?;
            continue;
        }
        if obj.contains_key("ref") {
            if !matches!(op, "press" | "set" | "center") || !nonempty(obj.get("ref"))
                || obj.keys().any(|k| !matches!(k.as_str(), "op" | "ref" | "text")) {
                return Err(ProgramStepError::code("choose_ref_or_name"));
            }
            if op == "set" && (!caps.set || !step["text"].is_string()) {
                return Err(ProgramStepError::code("text_field_required"));
            }
            if op != "set" && obj.contains_key("text") {
                return Err(ProgramStepError::code("invalid_step_fields"));
            }
            if op == "center" && !caps.center {
                return Err(ProgramStepError::code("center_unavailable"));
            }
            continue;
        }
        if obj.contains_key("mode") || obj.contains_key("within") || obj.contains_key("limit") {
            return Err(ProgramStepError::code("read_fields_only"));
        }
        if !matches!(op, "press" | "set" | "check" | "reveal" | "center" | "wait") {
            return Err(ProgramStepError::code("unknown_step"));
        }
        if obj.contains_key("as") && (op != "wait" || !nonempty(obj.get("as"))) {
            return Err(ProgramStepError::code("invalid_capture"));
        }
        if obj.contains_key("text") && op != "set" {
            return Err(ProgramStepError::code("invalid_step_fields"));
        }
        let has_contains = obj.contains_key("contains");
        let has_role = obj.contains_key("role");
        let role = obj.get("role").and_then(Value::as_str).unwrap_or("");
        if has_contains {
            if !matches!(op, "wait" | "press" | "set" | "check")
                || !nonempty(obj.get("contains"))
                || obj.contains_key("name")
                || ((op == "wait" || has_role) && !nonempty(obj.get("role")))
            {
                return Err(ProgramStepError::code("invalid_contains"));
            }
        } else if matches!(op, "press" | "set" | "check") && !has_role {
            if !nonempty(obj.get("name")) {
                return Err(ProgramStepError::code("name_required"));
            }
        } else {
            selector(step)?;
        }
        if op == "reveal" && !caps.reveal {
            return Err(ProgramStepError::code("reveal_unavailable"));
        }
        if op == "center" && !caps.center {
            return Err(ProgramStepError::code("center_unavailable"));
        }
        if let Some(sel) = obj.get("selected") {
            if op != "wait"
                || !matches!(role, "AXRow" | "AXRadioButton" | "AXTab")
                || !sel.is_boolean()
            {
                return Err(ProgramStepError::code("invalid_selection"));
            }
        }
        if op == "set" {
            if !caps.set {
                return Err(ProgramStepError::code("set_unavailable"));
            }
            let input_ok = !has_role || writable(role, caps);
            if !input_ok || obj.get("text").and_then(Value::as_str).is_none() {
                return Err(ProgramStepError::code("text_field_required"));
            }
        }
        if op == "check" || obj.contains_key("checked") {
            if !caps.checkbox {
                return Err(ProgramStepError::code("check_unavailable"));
            }
            if !matches!(op, "check" | "wait")
                || ((op != "check" || has_role) && role != "AXCheckBox")
                || obj.get("checked").and_then(Value::as_bool).is_none()
            {
                return Err(ProgramStepError::code("checkbox_state_required"));
            }
        }
        if let Some(ms) = obj.get("ms") {
            if exact_i64(ms).is_none_or(|n| n < 0) {
                return Err(ProgramStepError::code("invalid_wait"));
            }
        }
        if let Some(st) = obj.get("stableMs") {
            let max_ms = obj.get("ms").and_then(exact_i64).unwrap_or(3000);
            if !matches!(op, "wait" | "check" | "set" | "press")
                || exact_i64(st).is_none_or(|n| n < 0 || n > max_ms)
            {
                return Err(ProgramStepError::code("invalid_stability"));
            }
        }
    }
    Ok(())
}

fn is_icon_or_blank(c: char) -> bool {
    c.is_whitespace()
        || c == '\u{200b}'
        || ('\u{e000}'..='\u{f8ff}').contains(&c)
        || ('\u{f0000}'..='\u{ffffd}').contains(&c)
        || ('\u{100000}'..='\u{10fffd}').contains(&c)
}

/// Strip leading/trailing UIA icon-font glyphs and collapse whitespace.
fn clean_label(s: &str) -> String {
    let trimmed = s.trim_matches(is_icon_or_blank);
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_ws = false;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

pub fn unique_match<'a>(
    items: &'a [Value],
    query: &Value,
    caps: IoCaps,
) -> Result<Option<&'a Value>, ProgramStepError> {
    let op = query["op"].as_str().unwrap_or("");
    let input = op == "press" || op == "set";
    // A check operation targets only checkboxes, even if a button has
    // the same label. Ambiguous matches must still be rejected.
    let want_role = query.get("role").and_then(Value::as_str)
        .or_else(|| (op == "check").then_some("AXCheckBox"));
    let want_contains = query.get("contains").and_then(Value::as_str);
    let want_name = query.get("name").and_then(Value::as_str);

    let candidates: Vec<&Value> = items
        .iter()
        .filter(|x| {
            let role = x["role"].as_str().unwrap_or("");
            let has_ref = x["ref"].as_str().is_some_and(|s| !s.is_empty());
            if let Some(wr) = want_role {
                role == wr
            } else if op == "set" {
                writable(role, caps) && has_ref
            } else {
                has_ref && (op != "press" || x["pressable"] != false)
            }
        })
        .collect();

    let mut found: Vec<&Value> = candidates
        .iter()
        .copied()
        .filter(|x| {
            if let Some(sub) = want_contains {
                x["name"].as_str().is_some_and(|n| n.contains(sub))
            } else {
                x["name"].as_str() == want_name
            }
        })
        .collect();

    if input && found.is_empty() {
        if let Some(wn) = want_name {
            let wanted = clean_label(wn);
            if !wanted.is_empty() {
                found = candidates
                    .iter()
                    .copied()
                    .filter(|x| {
                        x["name"]
                            .as_str()
                            .is_some_and(|n| clean_label(n) == wanted)
                    })
                    .collect();
            }
        }
    }

    if found.len() > 1 {
        let matches = Some(found.iter().map(|m| control_summary(m)).collect());
        return Err(ProgramStepError {
            code: "ambiguous_element".into(),
            matches,
            partial: None,
        });
    }
    Ok(found.into_iter().next())
}

fn control_summary(item: &Value) -> Value {
    let mut summary = Map::new();
    for key in ["role", "name", "ref", "bounds", "enabled", "pressable", "checked", "selected"] {
        if let Some(value) = item.get(key).filter(|v| !v.is_null()) {
            summary.insert(key.into(), value.clone());
        }
    }
    Value::Object(summary)
}

// Only offer another role for the same visible label. Never dispatch a suggestion.
fn same_label_refs(items: &[Value], matched: &[Value], step: &Value, caps: IoCaps) -> Vec<Value> {
    if !matches!(step["op"].as_str(), Some("press" | "set")) {
        return Vec::new();
    }
    let labels: std::collections::HashSet<_> = matched.iter()
        .filter(|m| m["ref"].as_str().is_none_or(str::is_empty))
        .filter_map(|m| m["name"].as_str().map(clean_label))
        .filter(|s| !s.is_empty())
        .collect();
    if labels.is_empty() {
        return Vec::new();
    }
    items.iter()
        .filter(|item| item["ref"].as_str().is_some_and(|s| !s.is_empty()) && item["role"] != step["role"])
        .filter(|item| step["op"] != "press" || item["pressable"] != false)
        .filter(|item| step["op"] != "set" || writable(item["role"].as_str().unwrap_or(""), caps))
        .filter(|item| item["name"].as_str().is_some_and(|n| labels.contains(&clean_label(n))))
        .map(control_summary)
        .collect()
}

// Suggestions come from the final scan and never participate in dispatch.
fn nearby_controls(items: &[Value], step: &Value, caps: IoCaps) -> Vec<Value> {
    let set = step["op"] == "set";
    if !set && step["op"] != "press" {
        return Vec::new();
    }
    let wanted = step["name"].as_str().or_else(|| step["contains"].as_str()).unwrap_or("");
    let wanted = clean_label(wanted).to_lowercase();
    let mut choices = Vec::new();
    for item in items {
        let role = item["role"].as_str().unwrap_or("");
        if item["ref"].as_str().is_none_or(str::is_empty)
            || (!set && item["pressable"] == false)
            || (set && !writable(role, caps))
            || step["role"].as_str().is_some_and(|r| r != role)
        {
            continue;
        }
        let name = clean_label(item["name"].as_str().unwrap_or("")).to_lowercase();
        let similar = !name.is_empty() && !wanted.is_empty()
            && (name.contains(&wanted) || wanted.contains(&name));
        if set || similar {
            choices.push((!similar, item));
        }
    }
    choices.sort_by_key(|(fallback, _)| *fallback);
    choices.into_iter().take(5).map(|(_, item)| control_summary(item)).collect()
}

fn satisfies(item: &Value, step: &Value) -> bool {
    if let Some(want) = step.get("checked").and_then(Value::as_bool) {
        if item.get("checked").and_then(Value::as_bool) != Some(want) {
            return false;
        }
    }
    if let Some(want) = step.get("selected").and_then(Value::as_bool) {
        if item.get("selected").and_then(Value::as_bool) != Some(want) {
            return false;
        }
    }
    true
}

struct Stability {
    ms: u64,
    prev_key: Option<String>,
    since: Option<Instant>,
}

impl Stability {
    fn new(ms: u64) -> Self {
        Self {
            ms,
            prev_key: None,
            since: None,
        }
    }

    fn check(&mut self, item: Option<&Value>) -> bool {
        if self.ms == 0 {
            return true;
        }
        let Some(it) = item else {
            self.prev_key = None;
            self.since = None;
            return false;
        };
        let key = json!([
            it["role"],
            it["name"],
            it["bounds"],
            it["enabled"],
            it["checked"],
            it["selected"]
        ])
        .to_string();
        let now = Instant::now();
        if self.prev_key.as_deref() != Some(key.as_str()) {
            self.prev_key = Some(key);
            self.since = Some(now);
        }
        self.since
            .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(self.ms))
    }
}

fn sleep_cancel(ms: u64, cancel: &AtomicBool) -> Result<(), ProgramStepError> {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if cancel.load(Ordering::Relaxed) {
            return Err(ProgramStepError::code("aborted"));
        }
        let rem = end.saturating_duration_since(Instant::now());
        thread::sleep(rem.min(Duration::from_millis(20)));
    }
    Ok(())
}

pub fn execute_program(
    args: &Value,
    io: &mut dyn ProgramIo,
    cancel: &AtomicBool,
) -> Value {
    let Some(steps) = args["actions"].as_array().filter(|a| !a.is_empty()) else {
        return json!({ "ok": false, "error": "actions_required" });
    };
    let caps = io.caps();
    for (index, step) in steps.iter().enumerate() {
        if let Err(e) = validate_steps(std::slice::from_ref(step), caps) {
            return json!({ "ok": false, "done": 0, "skipped": 0, "step": index + 1, "sent": false, "error": e.code });
        }
    }

    let mut done = 0usize;
    let mut skipped = 0usize;
    let mut observations: Vec<Value> = Vec::new();
    let mut last_action_id: Option<String> = None;
    let mut single_receipt = None;
    let mut receipts = Vec::new();
    let mut foreground_changed = false;
    let mut pending_partial: Option<Value> = None;
    let mut candidates = Vec::new();

    let run_res: Result<(), ProgramStepError> = (|| {
        for (step_index, step) in steps.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err(ProgramStepError::code("aborted"));
            }
            let more = step_index + 1 < steps.len();
            io.begin_step(
                step_index + 1,
                step["op"].as_str().unwrap_or(""),
                more,
                cancel,
            )?;
            candidates.clear();
            let sop = step["op"].as_str().unwrap_or("");
            if sop == "read" {
                let ms = step["ms"].as_u64().unwrap_or(0);
                let until = Instant::now() + Duration::from_millis(ms);
                loop {
                    let items = io.elements(cancel)?;
                    if cancel.load(Ordering::Relaxed) {
                        return Err(ProgramStepError::code("aborted"));
                    }
                    if let Some(found) = read_visible(&items, step)? {
                        observations.push(found);
                        break;
                    }
                    if Instant::now() >= until {
                        return Err(ProgramStepError::code(if ms > 0 {
                            "element_timeout"
                        } else {
                            "element_missing"
                        }));
                    }
                    let rem = until.saturating_duration_since(Instant::now()).as_millis() as u64;
                    sleep_cancel(rem.min(80), cancel)?;
                }
            } else {
                let ms = step["ms"].as_u64().unwrap_or(3000);
                let stable_ms = step["stableMs"].as_u64().unwrap_or_else(|| {
                    if sop == "check" {
                        (ms / 4).min(240)
                    } else {
                        0
                    }
                });
                let mut settled = Stability::new(stable_ms);
                let waiting = sop == "wait" || step.get("ms").is_some() || stable_ms > 0;
                let until = Instant::now() + Duration::from_millis(ms);
                let mut matched: Option<Value>;
                let mut dispatched = false;
                let mut pending_out: Option<ActionOutcome> = None;

                loop {
                    if let Some(id) = step.get("ref") {
                        matched = Some(json!({"ref":id}));
                        break;
                    }
                    let items = io.elements(cancel)?;
                    let cur = if sop == "wait" && step.get("contains").is_some() {
                        let role = step["role"].as_str().unwrap_or("");
                        let sub = step["contains"].as_str().unwrap_or("");
                        items
                            .iter()
                            .find(|x| {
                                x["role"].as_str() == Some(role)
                                    && x["name"].as_str().is_some_and(|n| n.contains(sub))
                                    && satisfies(x, step)
                            })
                            .cloned()
                    } else {
                        unique_match(&items, step, caps).inspect_err(|err| {
                            if let Some(matches) = &err.matches {
                                candidates = same_label_refs(&items, matches, step, caps);
                            }
                        })?.cloned()
                    };
                    if cancel.load(Ordering::Relaxed) {
                        return Err(ProgramStepError::code("aborted"));
                    }
                    let ready = settled.check(cur.as_ref());
                    matched = cur;
                    if matched.is_none() && (!waiting || Instant::now() >= until) {
                        candidates = nearby_controls(&items, step, caps);
                    }
                    if sop == "reveal" && matched.is_none() && !dispatched {
                        let r = io.reveal(step, cancel)?;
                        pending_partial = Some(r.raw.clone());
                        pending_out = Some(r);
                        dispatched = true;
                    } else if ready && sop == "check" && matched.is_some() && !dispatched {
                        let m = matched.as_ref().unwrap();
                        let Some(cur_checked) = m.get("checked").and_then(Value::as_bool)
                        else {
                            return Err(ProgramStepError::code("unknown_checkbox_state"));
                        };
                        if cur_checked == step["checked"].as_bool().unwrap_or(false) {
                            break;
                        }
                        if stable_ms > 0 && Instant::now() >= until {
                            return Err(ProgramStepError::code("element_timeout"));
                        }
                        let r = io.press(m, cancel)?;
                        pending_partial = Some(r.raw.clone());
                        pending_out = Some(r);
                        dispatched = true;
                    } else if (ready && matched.as_ref().is_some_and(|m| satisfies(m, step)))
                        || (!waiting && !dispatched)
                    {
                        if let Some(m) = matched.as_ref().filter(|m| m["ref"].as_str().is_none_or(str::is_empty)) {
                            candidates = same_label_refs(&items, std::slice::from_ref(m), step, caps);
                        }
                        break;
                    }
                    if Instant::now() >= until {
                        return Err(ProgramStepError::code("element_timeout"));
                    }
                    let rem = until.saturating_duration_since(Instant::now()).as_millis() as u64;
                    sleep_cancel(rem.min(80), cancel)?;
                }
                if cancel.load(Ordering::Relaxed) {
                    return Err(ProgramStepError::code("aborted"));
                }
                let Some(m) = matched else {
                    return Err(ProgramStepError::code("element_missing"));
                };
                if let Some(as_key) = step["as"].as_str() {
                    let mut obs = Map::new();
                    obs.insert("as".into(), json!(as_key));
                    obs.insert("role".into(), m["role"].clone());
                    obs.insert("name".into(), m["name"].clone());
                    if let Some(c) = m.get("checked").filter(|v| !v.is_null()) {
                        obs.insert("checked".into(), c.clone());
                    }
                    if let Some(s) = m.get("selected").filter(|v| !v.is_null()) {
                        obs.insert("selected".into(), s.clone());
                    }
                    observations.push(Value::Object(obs));
                }
                if (sop == "check" || sop == "reveal") && !dispatched {
                    skipped += 1;
                    let mut receipt = json!({"step":step_index+1, "op":sop, "result":"skipped"});
                    if sop == "check" {
                        receipt["checked"] = m["checked"].clone();
                        if steps.len() == 1 {
                            single_receipt = Some(json!({"checked":m["checked"]}));
                        }
                    }
                    receipts.push(receipt);
                    io.finish_step(step_index + 1, None)?;
                    continue;
                }
                if sop == "check" {
                    // The loop has re-read the checkbox after dispatch. Keep the
                    // observed state separate from the press transport result.
                    if let Some(p) = pending_out.as_mut() {
                        p.raw["checked"] = m["checked"].clone();
                    }
                } else if sop == "press" {
                    pending_out = Some(io.press(&m, cancel)?);
                } else if sop == "center" {
                    pending_out = Some(io.center(&m, cancel)?);
                } else if sop == "set" {
                    let txt = step["text"].as_str().unwrap_or("");
                    let mut outcome = io.set(&m, txt, cancel)?;
                    if outcome.raw["valueMatched"] == false {
                        outcome.raw["actionID"] = json!(outcome.action_id);
                        outcome.raw["sent"] = json!(true);
                        outcome.raw["ok"] = json!(false);
                        outcome.raw["error"] = json!("value_mismatch");
                        return Err(ProgramStepError {
                            code: "value_mismatch".into(), matches: None, partial: Some(outcome.raw),
                        });
                    }
                    pending_out = Some(outcome);
                }
                if let Some(p) = pending_out.as_ref() {
                    foreground_changed |= p.raw["foregroundChanged"] == true;
                    if p.action_id.is_some() {
                        last_action_id = p.action_id.clone();
                    }
                    if steps.len() == 1 {
                        single_receipt = Some(p.raw.clone());
                    } else {
                        let mut receipt = json!({"step":step_index+1, "op":sop, "actionID":p.action_id});
                        for key in ["result", "via", "observation", "valueMatched", "checked", "foregroundChanged"] {
                            if let Some(value) = p.raw.get(key) { receipt[key] = value.clone(); }
                        }
                        receipts.push(receipt);
                    }
                }
                io.finish_step(
                    step_index + 1,
                    pending_out.as_ref().map(|p| &p.raw),
                )?;
                pending_partial = None;
            }
            done += 1;
        }
        Ok(())
    })();

    match run_res {
        Ok(()) => {
            let mut out = json!({ "ok": true, "done": done, "skipped": skipped });
            if foreground_changed { out["foregroundChanged"] = json!(true); }
            if !receipts.is_empty() { out["receipts"] = Value::Array(receipts); }
            // An action receipt describes one dispatch, never a batch.
            if let Some(receipt) = single_receipt {
                for key in ["result", "observation", "via", "documentScroll", "valueMatched", "checked"] {
                    if let Some(value) = receipt.get(key) {
                        out[key] = value.clone();
                    }
                }
                if let Some(id) = last_action_id {
                    out["actionID"] = json!(id);
                }
            }
            if !observations.is_empty() {
                out["observations"] = Value::Array(observations);
            }
            out
        }
        Err(e) => {
            let failed_index = (done + skipped) % steps.len();
            let mut out = json!({
                "ok": false,
                "done": done,
                "skipped": skipped,
                "step": failed_index + 1,
                "error": e.code,
            });
            if e.code == "element_timeout" {
                let failed = &steps[failed_index];
                let wait_ms = failed["ms"].as_u64().unwrap_or(3000);
                let stable_ms = failed["stableMs"].as_u64().unwrap_or_else(|| {
                    if failed["op"].as_str() == Some("check") {
                        (wait_ms / 4).min(240)
                    } else {
                        0
                    }
                });
                out["waitMs"] = json!(wait_ms);
                out["stableMs"] = json!(stable_ms);
            }
            if let Some(matches) = e.matches {
                out["matches"] = Value::Array(matches);
            }
            if !candidates.is_empty() && matches!(e.code.as_str(), "ambiguous_element" | "element_missing" | "element_timeout" | "element_not_actionable") {
                out["candidates"] = Value::Array(candidates);
            }
            if !observations.is_empty() {
                out["observations"] = Value::Array(observations);
            }
            if !receipts.is_empty() { out["receipts"] = Value::Array(receipts); }
            if let Some(aid) = last_action_id {
                out["lastActionID"] = json!(aid);
            }
            if let Some(part) = e.partial.or(pending_partial) {
                if part["sent"] == true || part["result"] == "dispatched" || part["result"] == "verified" {
                    for key in ["actionID", "result", "via", "observation", "valueMatched", "foregroundChanged"] {
                        if let Some(value) = part.get(key) { out[key] = value.clone(); }
                    }
                    out["sent"] = json!(true);
                    if let Some(id) = part.get("actionID") { out["lastActionID"] = id.clone(); }
                }
                out["partial"] = part;
            }
            if foreground_changed { out["foregroundChanged"] = json!(true); }
            out
        }
    }
}
