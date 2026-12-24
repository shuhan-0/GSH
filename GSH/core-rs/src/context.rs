//! Bounded per-connection AX context journal with multiset deltas, until-matching,
//! and paginated recall (1:1 parity with GSH/context.mjs).
use crate::screen::CoreError;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const ROW_BUDGET: usize = 1800;
const OBSERVATION_BUDGET: usize = 1600;
const MAX_ENTRIES: usize = 64;

static JOURNAL_SEQ: AtomicU64 = AtomicU64::new(1);

fn json_len(v: &Value) -> usize {
    serde_json::to_string(v).map(|s| s.len()).unwrap_or(0)
}

fn nonempty_str(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| !s.is_empty())
}

fn exact_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
}

pub fn validate_context(args: &Value, recall: bool) -> Result<(), CoreError> {
    let has_snapshot = args.get("snapshot").is_some_and(|v| !v.is_null());
    let has_raw = args.get("raw").is_some_and(|v| !v.is_null());
    let has_offset = args.get("offset").is_some_and(|v| !v.is_null());
    let has_since = args.get("since").is_some_and(|v| !v.is_null());
    let has_until = args.get("until").is_some_and(|v| !v.is_null());
    let has_timeout = args.get("timeoutMs").is_some_and(|v| !v.is_null());
    let has_filter = args.get("filter").is_some_and(|v| !v.is_null());

    if recall {
        let raw_ok = !has_raw || args["raw"].is_boolean();
        let raw_true = args["raw"].as_bool() == Some(true);
        let offset_ok = !has_offset || exact_i64(&args["offset"]).is_some_and(|n| n >= 0);
        if !nonempty_str(args.get("snapshot"))
            || has_since
            || has_until
            || has_timeout
            || !raw_ok
            || (raw_true && has_filter)
            || !offset_ok
        {
            return Err(CoreError::new("invalid_recall"));
        }
    } else if has_snapshot || has_raw || has_offset {
        return Err(CoreError::new("recall_required"));
    }

    if has_since && !nonempty_str(args.get("since")) {
        return Err(CoreError::new("invalid_snapshot"));
    }
    if has_timeout
        && (!has_until || exact_i64(&args["timeoutMs"]).is_none_or(|n| n < 1))
    {
        return Err(CoreError::new("invalid_timeout"));
    }
    if has_until {
        let Some(arr) = args["until"].as_array().filter(|a| !a.is_empty()) else {
            return Err(CoreError::new("invalid_until"));
        };
        for q in arr {
            let Some(obj) = q.as_object() else {
                return Err(CoreError::new("invalid_until"));
            };
            if !nonempty_str(obj.get("role")) {
                return Err(CoreError::new("invalid_until"));
            }
            let has_name = obj.contains_key("name") && !obj["name"].is_null();
            let has_contains = obj.contains_key("contains") && !obj["contains"].is_null();
            if has_name {
                if !nonempty_str(obj.get("name")) || has_contains {
                    return Err(CoreError::new("invalid_until"));
                }
            } else if !nonempty_str(obj.get("contains")) {
                return Err(CoreError::new("invalid_until"));
            }
            for (k, v) in obj {
                if !matches!(
                    k.as_str(),
                    "role" | "name" | "contains" | "enabled" | "checked" | "selected"
                ) {
                    return Err(CoreError::new("invalid_until"));
                }
                if matches!(k.as_str(), "enabled" | "checked" | "selected") && !v.is_boolean() {
                    return Err(CoreError::new("invalid_until"));
                }
            }
        }
    }
    Ok(())
}

pub fn row_of(x: &Value) -> Value {
    let role = x["role"].as_str().unwrap_or("");
    let name = x["name"].as_str().unwrap_or("");
    let mut flags = Map::new();
    for key in ["enabled", "checked", "selected"] {
        if let Some(b) = x.get(key).and_then(Value::as_bool) {
            if key != "enabled" || !b {
                flags.insert(key.into(), Value::Bool(b));
            }
        }
    }
    if flags.is_empty() {
        json!([role, name])
    } else {
        json!([role, name, Value::Object(flags)])
    }
}

/// Presence-only condition matcher. Never selects an input target.
pub fn match_outcome(items: &[Value], until: &[Value]) -> Option<Value> {
    for (index, q) in until.iter().enumerate() {
        let q_role = q["role"].as_str()?;
        let q_name = q.get("name").and_then(Value::as_str);
        let q_contains = q.get("contains").and_then(Value::as_str);
        let found = items.iter().find(|x| {
            if x["role"].as_str() != Some(q_role) {
                return false;
            }
            let x_name = x["name"].as_str();
            let text_ok = if let Some(want) = q_name {
                x_name == Some(want)
            } else if let Some(sub) = q_contains {
                x_name.is_some_and(|n| n.contains(sub))
            } else {
                false
            };
            if !text_ok {
                return false;
            }
            for k in ["enabled", "checked", "selected"] {
                if let Some(want) = q.get(k).and_then(Value::as_bool) {
                    if x.get(k).and_then(Value::as_bool) != Some(want) {
                        return false;
                    }
                }
            }
            true
        });
        if let Some(hit) = found {
            return Some(json!({ "index": index, "item": row_of(hit) }));
        }
    }
    None
}

fn select_rows(entry: &Entry, filter: Option<&Value>) -> Vec<Value> {
    let role = filter.and_then(|f| f["role"].as_str());
    let contains = filter.and_then(|f| f["contains"].as_str());
    if role.is_none() && contains.is_none() {
        return entry.visible.clone();
    }
    entry
        .rows
        .iter()
        .filter(|r| {
            let rr = r[0].as_str().unwrap_or("");
            let rn = r[1].as_str().unwrap_or("");
            role.is_none_or(|w| w == rr) && contains.is_none_or(|c| rn.contains(c))
        })
        .cloned()
        .collect()
}

fn subtract_multiset(left: &[Value], right: &[Value]) -> Vec<Value> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for x in right {
        let k = serde_json::to_string(x).unwrap_or_default();
        *counts.entry(k).or_insert(0) += 1;
    }
    let mut out = Vec::new();
    for x in left {
        let k = serde_json::to_string(x).unwrap_or_default();
        if let Some(n) = counts.get_mut(&k) {
            if *n > 0 {
                *n -= 1;
                continue;
            }
        }
        out.push(x.clone());
    }
    out
}

struct PageResult {
    items: Vec<Value>,
    omitted: usize,
    clipped: bool,
}

fn paginate(rows: &[Value], limit: usize, mut budget: usize) -> PageResult {
    let mut items = Vec::new();
    let mut clipped = false;
    for x in rows {
        if items.len() == limit {
            break;
        }
        let cost = json_len(x) + 1;
        if cost > budget {
            if items.is_empty() {
                let role = x[0].as_str().unwrap_or("");
                let name: String = x[1].as_str().unwrap_or("").chars().take(90).collect();
                let mut flags = x.get(2).and_then(Value::as_object).cloned().unwrap_or_default();
                flags.insert("clipped".into(), Value::Bool(true));
                items.push(json!([role, name, Value::Object(flags)]));
                clipped = true;
            }
            break;
        }
        items.push(x.clone());
        budget -= cost;
    }
    let omitted = rows.len() - items.len();
    PageResult {
        items,
        omitted,
        clipped,
    }
}

#[derive(Clone)]
struct Entry {
    rows: Vec<Value>,
    visible: Vec<Value>,
    scope: String,
    complete: bool,
    keyboard_ready: Option<Value>,
    observations: Option<Value>,
    outcome: Option<Value>,
}

pub struct ContextJournal {
    id: String,
    next: u64,
    order: VecDeque<String>,
    entries: HashMap<String, Entry>,
}

impl Default for ContextJournal {
    fn default() -> Self {
        Self::new()
    }
}

impl ContextJournal {
    pub fn new() -> Self {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = JOURNAL_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("{:06x}{:04x}", (ts & 0xff_ffff) as u32, (seq & 0xffff) as u16);
        Self {
            id,
            next: 0,
            order: VecDeque::new(),
            entries: HashMap::new(),
        }
    }

    pub fn ensure_exists(&self, snapshot: &str) -> Result<(), CoreError> {
        if self.entries.contains_key(snapshot) {
            Ok(())
        } else {
            Err(CoreError::new("snapshot_expired"))
        }
    }

    pub fn capture(
        &mut self,
        scan: &Value,
        options: &Value,
        observations: Option<&Value>,
        outcome: Option<&Value>,
    ) -> Result<Value, CoreError> {
        let since = options.get("since").and_then(Value::as_str);
        let base = match since {
            Some(s) => Some(
                self.entries
                    .get(s)
                    .cloned()
                    .ok_or_else(|| CoreError::new("snapshot_expired"))?,
            ),
            None => None,
        };
        let filter = options.get("filter").filter(|v| v.is_object());
        let document = options["document"].as_bool() == Some(true);

        let mut rows = Vec::new();
        let mut visible = Vec::new();
        for x in scan["items"].as_array().into_iter().flatten() {
            let has_name = x["name"].as_str().is_some_and(|s| !s.is_empty());
            let has_ref = x["ref"].as_str().is_some_and(|s| !s.is_empty());
            let role = x["role"].as_str().unwrap_or("");
            if !has_name && !has_ref && role != "AXDocument" {
                continue;
            }
            let item = row_of(x);
            rows.push(item.clone());
            if role == "AXDocument" || (has_ref && role != "AXRow") {
                visible.push(item);
            }
        }

        self.next += 1;
        let snapshot = format!("{}-{}", self.id, self.next);
        let scope = format!(
            "{document}\0{}\0{}",
            filter.and_then(|f| f["role"].as_str()).unwrap_or(""),
            filter.and_then(|f| f["contains"].as_str()).unwrap_or("")
        );
        let entry = Entry {
            rows,
            visible,
            scope: scope.clone(),
            complete: scan["complete"].as_bool() == Some(true),
            keyboard_ready: scan.get("keyboardReady").filter(|v| !v.is_null()).cloned(),
            observations: observations.cloned(),
            outcome: outcome.cloned(),
        };

        self.entries.insert(snapshot.clone(), entry.clone());
        self.order.push_back(snapshot.clone());
        while self.entries.len() > MAX_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }

        let current = select_rows(&entry, filter);
        let limit = filter
            .and_then(|f| f["limit"].as_u64())
            .map(|n| n as usize)
            .unwrap_or(16);

        let mut res = Map::new();
        res.insert("snapshot".into(), json!(snapshot));
        res.insert("complete".into(), json!(entry.complete));
        if let Some(ref kr) = entry.keyboard_ready {
            res.insert("keyboardReady".into(), kr.clone());
        }

        if let Some(base_entry) = base.filter(|b| b.scope == scope && b.complete && entry.complete) {
            let prev = select_rows(&base_entry, filter);
            let added = subtract_multiset(&current, &prev);
            let removed = subtract_multiset(&prev, &current);
            res.insert("since".into(), json!(since.unwrap()));
            if added.is_empty() && removed.is_empty() {
                if prev == current {
                    res.insert("sameRows".into(), Value::Bool(true));
                } else {
                    res.insert("reordered".into(), Value::Bool(true));
                    let p = paginate(&current, limit, ROW_BUDGET);
                    res.insert("items".into(), Value::Array(p.items));
                    if p.omitted > 0 {
                        res.insert("omitted".into(), json!(p.omitted));
                    }
                    if p.clipped {
                        res.insert("clipped".into(), Value::Bool(true));
                    }
                }
            } else {
                let a = paginate(&added, limit, ROW_BUDGET / 2);
                let b = paginate(&removed, limit, ROW_BUDGET / 2);
                res.insert("added".into(), Value::Array(a.items));
                res.insert("removed".into(), Value::Array(b.items));
                let omitted = a.omitted + b.omitted;
                if omitted > 0 {
                    res.insert("omitted".into(), json!(omitted));
                }
                if a.clipped || b.clipped {
                    res.insert("clipped".into(), Value::Bool(true));
                }
            }
        } else {
            let p = paginate(&current, limit, ROW_BUDGET);
            res.insert("items".into(), Value::Array(p.items));
            if p.omitted > 0 {
                res.insert("omitted".into(), json!(p.omitted));
            }
            if p.clipped {
                res.insert("clipped".into(), Value::Bool(true));
            }
        }

        if let Some(out) = outcome {
            if let Some(item) = out.get("item").filter(|i| json_len(i) > 480) {
                let p = paginate(std::slice::from_ref(item), 1, 480);
                res.insert(
                    "until".into(),
                    json!({ "index": out["index"], "item": p.items.into_iter().next().unwrap_or(Value::Null) }),
                );
            } else {
                res.insert("until".into(), out.clone());
            }
        }
        if let Some(obs) = observations {
            if json_len(obs) > OBSERVATION_BUDGET {
                let len = obs.as_array().map(Vec::len).unwrap_or(0);
                res.insert("observationsStored".into(), json!(len));
            }
        }
        Ok(Value::Object(res))
    }

    pub fn recall(&self, args: &Value) -> Result<Value, CoreError> {
        validate_context(args, true)?;
        let snapshot = args["snapshot"].as_str().unwrap();
        let filter = args.get("filter").filter(|v| v.is_object());
        let offset = args["offset"].as_u64().unwrap_or(0) as usize;
        let raw = args["raw"].as_bool() == Some(true);
        let e = self
            .entries
            .get(snapshot)
            .ok_or_else(|| CoreError::new("snapshot_expired"))?;

        if raw {
            let mut body_obj = Map::new();
            body_obj.insert("rows".into(), Value::Array(e.rows.clone()));
            if let Some(ref obs) = e.observations {
                body_obj.insert("observations".into(), obs.clone());
            }
            if let Some(ref out) = e.outcome {
                body_obj.insert("until".into(), out.clone());
            }
            let body = serde_json::to_string(&Value::Object(body_obj)).unwrap_or_default();
            let chars: Vec<char> = body.chars().collect();
            if offset >= chars.len() {
                return Err(CoreError::new("invalid_offset"));
            }
            let next = (offset + 3200).min(chars.len());
            let chunk: String = chars[offset..next].iter().collect();
            let mut res = json!({
                "snapshot": snapshot,
                "historical": true,
                "offset": offset,
                "chunk": chunk,
            });
            if next < chars.len() {
                res["next"] = json!(next);
            }
            return Ok(res);
        }

        let rows = select_rows(e, filter);
        if offset > 0 && offset >= rows.len() {
            return Err(CoreError::new("invalid_offset"));
        }
        let limit = filter
            .and_then(|f| f["limit"].as_u64())
            .map(|n| n as usize)
            .unwrap_or(16);
        let p = paginate(&rows[offset..], limit, ROW_BUDGET);
        let mut res = Map::new();
        res.insert("snapshot".into(), json!(snapshot));
        res.insert("historical".into(), Value::Bool(true));
        res.insert("complete".into(), json!(e.complete));
        let count = p.items.len();
        res.insert("items".into(), Value::Array(p.items));
        if p.omitted > 0 {
            res.insert("omitted".into(), json!(p.omitted));
            res.insert("next".into(), json!(offset + count));
        }
        if p.clipped {
            res.insert("clipped".into(), Value::Bool(true));
        }
        Ok(Value::Object(res))
    }
}
