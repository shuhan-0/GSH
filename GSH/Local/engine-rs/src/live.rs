//! Multi-slot KV-native streaming inference engine for local GSH (1:1 parity with live.mjs).
//! Talks directly to gsh-live.exe (live-v3) over binary stdio framing:
//!   - Slot 0 (MAIN): continuous conversation + idle speculative prefill + visual tape pruning
//!   - Slot 1 (WORKER): disposable fast GSH executor forked from Slot 2 in ~0.02 ms, dropped on finish
//!   - Slot 2 (WORKER_BASE): primed clean Worker system prefix
//!   - Slot 3 (QUEEN): high-altitude thinking coordinator lazily escalated for complex multi-step tasks
use crate::{
    job::{assign_opt, JobGroup},
    parse::{close_open_tag, literal, parse_call},
};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, VecDeque},
    env,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, RwLock,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const MAX_TOOL_CALLS: usize = 24;
pub const MEDIA_IMAGE: u32 = 0;
pub const MEDIA_AUDIO_BUF: u32 = 1;

pub const SLOT_MAIN: u32 = 0;
pub const SLOT_WORKER: u32 = 1;
pub const SLOT_WORKER_BASE: u32 = 2;
pub const SLOT_QUEEN: u32 = 3;

pub const HELP_QUEEN: &str =
    "You oversee a multi-step task on the connected window. Use delegate for the next step, annotate when helpful, or reply directly once done.";

pub const HELP_WORKER: &str =
    "Complete the assigned sub-step on the connected window using your tools, then briefly report what happened.";

pub const TURN_SEP: &str = "<turn|>\n";
pub const OPEN_USER_HEADER: &str = "<|turn>user\n";

/// Format a JSON value using the exact Google Gemma 4 Canonical Chat Template rules.
pub fn format_gemma4_arg(v: &Value, escape_keys: bool) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!("<|\"|>{}<|\"|>", literal(s)),
        Value::Array(arr) => {
            let mut out = String::from("[");
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&format_gemma4_arg(item, escape_keys));
            }
            out.push(']');
            out
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable();
            let mut out = String::from("{");
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if escape_keys {
                    out.push_str(&format!("<|\"|>{}<|\"|>", literal(k)));
                } else {
                    out.push_str(k);
                }
                out.push(':');
                out.push_str(&format_gemma4_arg(&map[*k], escape_keys));
            }
            out.push('}');
            out
        }
    }
}

fn format_gemma4_parameters(props: &Map<String, Value>) -> String {
    let mut keys: Vec<&String> = props.keys().collect();
    keys.sort_unstable();
    let mut out = String::new();
    for (idx, key) in keys.iter().enumerate() {
        let Some(val) = props.get(*key).and_then(Value::as_object) else {
            continue;
        };
        if idx > 0 {
            out.push(',');
        }
        out.push_str(key);
        out.push_str(":{");
        let mut comma = false;
        let push_sep = |s: &mut String, c: &mut bool| {
            if *c {
                s.push(',');
            } else {
                *c = true;
            }
        };
        if let Some(desc) = val.get("description").and_then(Value::as_str) {
            if !desc.is_empty() {
                push_sep(&mut out, &mut comma);
                out.push_str(&format!("description:<|\"|>{}<|\"|>", literal(desc)));
            }
        }
        let ty_upper = val
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("string")
            .to_ascii_uppercase();
        if ty_upper == "STRING" {
            if let Some(en) = val.get("enum") {
                push_sep(&mut out, &mut comma);
                out.push_str("enum:");
                out.push_str(&format_gemma4_arg(en, true));
            }
        } else if ty_upper == "ARRAY" {
            if let Some(items) = val.get("items").and_then(Value::as_object) {
                push_sep(&mut out, &mut comma);
                out.push_str("items:{");
                let mut ikeys: Vec<&String> = items.keys().collect();
                ikeys.sort_unstable();
                let mut ifirst = false;
                for ik in ikeys {
                    let iv = &items[ik];
                    if iv.is_null() {
                        continue;
                    }
                    if ifirst {
                        out.push(',');
                    }
                    ifirst = true;
                    if ik == "properties" {
                        out.push_str("properties:{");
                        if let Some(ip) = iv.as_object() {
                            out.push_str(&format_gemma4_parameters(ip));
                        }
                        out.push('}');
                    } else if ik == "required" {
                        out.push_str("required:[");
                        if let Some(req) = iv.as_array() {
                            for (ri, r) in req.iter().enumerate() {
                                if ri > 0 {
                                    out.push(',');
                                }
                                if let Some(rs) = r.as_str() {
                                    out.push_str(&format!("<|\"|>{}<|\"|>", literal(rs)));
                                }
                            }
                        }
                        out.push(']');
                    } else if ik == "type" {
                        if let Some(ts) = iv.as_str() {
                            out.push_str(&format!("type:<|\"|>{}<|\"|>", ts.to_ascii_uppercase()));
                        } else {
                            out.push_str("type:");
                            out.push_str(&format_gemma4_arg(iv, true));
                        }
                    } else {
                        out.push_str(ik);
                        out.push(':');
                        out.push_str(&format_gemma4_arg(iv, true));
                    }
                }
                out.push('}');
            }
        }
        if val.get("nullable").and_then(Value::as_bool) == Some(true) {
            push_sep(&mut out, &mut comma);
            out.push_str("nullable:true");
        }
        if ty_upper == "OBJECT" {
            if let Some(sub_props) = val.get("properties").and_then(Value::as_object) {
                push_sep(&mut out, &mut comma);
                out.push_str("properties:{");
                out.push_str(&format_gemma4_parameters(sub_props));
                out.push('}');
            }
            if let Some(req) = val.get("required").and_then(Value::as_array) {
                if !req.is_empty() {
                    push_sep(&mut out, &mut comma);
                    out.push_str("required:[");
                    for (ri, r) in req.iter().enumerate() {
                        if ri > 0 {
                            out.push(',');
                        }
                        if let Some(rs) = r.as_str() {
                            out.push_str(&format!("<|\"|>{}<|\"|>", literal(rs)));
                        }
                    }
                    out.push(']');
                }
            }
        }
        push_sep(&mut out, &mut comma);
        out.push_str(&format!("type:<|\"|>{ty_upper}<|\"|>}}"));
    }
    out
}

/// Format an MCP tool definition into Google Gemma 4's native `<|tool>declaration:...<tool|>` block.
pub fn format_gemma4_declaration(tool: &Value) -> Option<String> {
    let name = tool["name"].as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let desc = tool["description"].as_str().unwrap_or("");
    let schema = tool
        .get("inputSchema")
        .or_else(|| tool.get("parameters"))
        .and_then(Value::as_object);

    let mut out = format!("<|tool>declaration:{name}{{description:<|\"|>{}<|\"|>", literal(desc));
    if let Some(params) = schema {
        out.push_str(",parameters:{");
        let mut need_comma = false;
        if let Some(props) = params.get("properties").and_then(Value::as_object) {
            if !props.is_empty() {
                out.push_str("properties:{");
                out.push_str(&format_gemma4_parameters(props));
                out.push('}');
                need_comma = true;
            }
        }
        if let Some(req) = params.get("required").and_then(Value::as_array) {
            if !req.is_empty() {
                if need_comma {
                    out.push(',');
                }
                out.push_str("required:[");
                for (i, item) in req.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if let Some(s) = item.as_str() {
                        out.push_str(&format!("<|\"|>{}<|\"|>", literal(s)));
                    }
                }
                out.push(']');
                need_comma = true;
            }
        }
        if let Some(ty) = params.get("type").and_then(Value::as_str) {
            if need_comma {
                out.push(',');
            }
            out.push_str(&format!("type:<|\"|>{}<|\"|>", ty.to_ascii_uppercase()));
        }
        out.push('}');
    }
    out.push_str("}<tool|>");
    Some(out)
}

pub fn format_gemma4_declarations(tool_defs: &[Value]) -> String {
    let mut out = String::new();
    for t in tool_defs {
        if let Some(decl) = format_gemma4_declaration(t) {
            out.push_str(&decl);
        }
    }
    out
}

fn strip_prop_descriptions(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, val) in map {
                if matches!(
                    k.as_str(),
                    "description" | "additionalProperties" | "minimum" | "maximum" | "minItems" | "maxItems"
                ) {
                    continue;
                }
                out.insert(k.clone(), strip_prop_descriptions(val));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(strip_prop_descriptions).collect()),
        other => other.clone(),
    }
}

/// Project full MCP tool schemas to concise native Gemma 4 declarations for the local 2B
/// model (cutting ~3.2k tokens of verbose schema prose down to ~550 tokens with every tool
/// capability intact).
pub fn local_tool_defs(full_defs: &[Value]) -> Vec<Value> {
    let mut out = Vec::with_capacity(full_defs.len());
    for def in full_defs {
        let name = def["name"].as_str().unwrap_or("");
        let schema = def
            .get("inputSchema")
            .or_else(|| def.get("parameters"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let Some(full_props) = schema.get("properties").and_then(Value::as_object) else {
            out.push(def.clone());
            continue;
        };
        let pick = |keys: &[&str]| -> Map<String, Value> {
            let mut m = Map::new();
            for k in keys {
                if let Some(v) = full_props.get(*k) {
                    m.insert((*k).to_string(), strip_prop_descriptions(v));
                }
            }
            m
        };
        let projected = match name {
            "vision" => json!({
                "name": "vision",
                "description": "Observe windows or open a website in a background browser. Use action \"browser\" with url to open a webpage, \"windows\" to list windows, \"connect\" with app/window/pid, \"view\" for a screenshot, \"elements\" or \"context\" to read controls/text (document:true for webpages), \"audio\" with enable, or \"disconnect\".",
                "inputSchema": {
                    "type": "object",
                    "required": ["action"],
                    "properties": Value::Object(pick(&[
                        "action", "url", "app", "window", "pid", "document", "level", "rect", "full", "filter", "ms", "enable"
                    ]))
                }
            }),
            "screen" => json!({
                "name": "screen",
                "description": "Act on screenshot PNG pixels (imageSize). Empty {} takes a screenshot. Click with x,y; scroll with dy (positive down, negative up); type with text (pass x,y to click first, replace:true to overwrite); press key with key; drag with x,y,toX,toY.",
                "inputSchema": {
                    "type": "object",
                    "properties": Value::Object(pick(&[
                        "x", "y", "toX", "toY", "dy", "text", "replace", "key", "waitMs"
                    ]))
                }
            }),
            "gsh" => json!({
                "name": "gsh",
                "description": "Operate named controls directly by name, contains, or ref: op \"press\" clicks a button/tab/link, \"set\" fills a field with text, \"check\" toggles a checkbox with checked, \"reveal\" or \"center\" scrolls to it, \"read\" reads text/rows.",
                "inputSchema": {
                    "type": "object",
                    "required": ["op"],
                    "properties": Value::Object(pick(&[
                        "op", "ref", "name", "role", "contains", "text", "checked", "mode", "as", "ms"
                    ]))
                }
            }),
            "annotate" => {
                let mut mark_props = Map::new();
                if let Some(mp) = full_props
                    .get("marks")
                    .and_then(|m| m.get("items"))
                    .and_then(|i| i.get("properties"))
                    .and_then(Value::as_object)
                {
                    for k in [
                        "type", "x", "y", "width", "height", "toX", "toY", "radius", "title",
                        "label", "options", "position", "color",
                    ] {
                        if let Some(v) = mp.get(k) {
                            mark_props.insert(k.to_string(), strip_prop_descriptions(v));
                        }
                    }
                }
                let mut props = pick(&["clear", "replace", "ttlMs"]);
                props.insert(
                    "marks".into(),
                    json!({
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["type"],
                            "properties": Value::Object(mark_props),
                        }
                    }),
                );
                json!({
                    "name": "annotate",
                    "description": "Draw click-through marks or reply/question cards on the connected window (clear:true removes). marks[].type: box, circle, arrow, pin, callout, spotlight, pulse (pixels), or reply/question (label, optional options/position).",
                    "inputSchema": {
                        "type": "object",
                        "properties": Value::Object(props)
                    }
                })
            }
            _ => def.clone(),
        };
        out.push(projected);
    }
    out
}

/// Canonical Gemma 4 `<|turn>system\n[<|think|>\n]{instructions}{tool_declarations}<turn|>\n`.
pub fn build_system_turn(instructions: &str, tool_defs: &[Value], thinking: bool) -> String {
    let mut out = String::from("<|turn>system\n");
    if thinking {
        out.push_str("<|think|>\n");
    }
    let body = instructions.trim();
    if !body.is_empty() {
        out.push_str(body);
    }
    if !tool_defs.is_empty() {
        let lean = local_tool_defs(tool_defs);
        out.push_str(&format_gemma4_declarations(&lean));
    }
    out.push_str(TURN_SEP);
    out
}

/// Format tool response fields (without closing `}<tool_response|>`) using Gemma 4's
/// canonical sorted `key:value` syntax.
pub fn format_gemma4_tool_response_fields(raw_text: &str) -> String {
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw_text) {
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort_unstable();
        let mut inner = String::new();
        for (i, k) in keys.iter().enumerate() {
            if i > 0 {
                inner.push(',');
            }
            inner.push_str(k);
            inner.push(':');
            inner.push_str(&format_gemma4_arg(&map[*k], false));
        }
        inner
    } else {
        format!("value:<|\"|>{}<|\"|>", literal(raw_text))
    }
}

pub fn assistant_start(fast: bool) -> &'static str {
    if fast {
        "<turn|>\n<|turn>model\n"
    } else {
        "<turn|>\n<|turn>model\n<|channel>thought\n"
    }
}

pub const PROFILE_KEYS: &[&str] = &["gemma4"];

pub fn model_files(profile: &str, models_dir: &Path) -> Option<Vec<PathBuf>> {
    match profile {
        "gemma4" => {
            let folder = models_dir.join("gemma-4-E2B-it-qat-q4_0-gguf");
            Some(vec![
                folder.join("gemma-4-E2B_q4_0-it.gguf"),
                folder.join("gemma-4-E2B-it-mmproj.gguf"),
            ])
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Capabilities {
    pub vision: bool,
    pub audio: bool,
    pub sr: u32,
    pub slots: u32,
    pub can_shift: bool,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            vision: true,
            audio: false,
            sr: 0,
            slots: 4,
            can_shift: true,
        }
    }
}

impl Capabilities {
    pub fn to_json(&self) -> Value {
        json!({
            "vision": self.vision,
            "audio": self.audio,
            "sr": self.sr,
            "slots": self.slots,
            "canShift": self.can_shift,
        })
    }
}

#[derive(Clone, Debug)]
pub struct MediaFrame {
    pub kind: u32,
    pub text: String,
    pub media: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct Packet {
    pub op: u32,
    pub seq: u32,
    pub arg: u32,
    pub frames: Vec<MediaFrame>,
    pub after: String,
}

#[derive(Clone, Debug, Default)]
pub struct LiveFrame {
    pub source: String,
    pub version: u64,
    pub image_id: String,
    pub image_size: Option<[u32; 2]>,
    pub change_rect: Option<Value>,
    pub timestamp_ms: u64,
    pub png: Vec<u8>,
}

impl LiveFrame {
    pub fn key(&self) -> String {
        format!("{}:{}", self.version, self.image_id)
    }

    pub fn format_meta(&self) -> String {
        let size = self
            .image_size
            .map(|[w, h]| format!("{w}x{h}"))
            .unwrap_or_else(|| "?".to_string());
        let src = if self.source.is_empty() {
            "window"
        } else {
            &self.source
        };
        let mut parts = vec![format!(
            "[实时画面 source={src} imageSize={size} imageID={}",
            self.image_id
        )];
        if let Some(ref rect) = self.change_rect {
            parts.push(format!("changeRect={rect}"));
        }
        format!("{}]\n", parts.join(" "))
    }
}

#[derive(Clone, Debug)]
pub struct SteerItem {
    pub text: String,
    pub audio_wav: Option<Vec<u8>>,
    pub at: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ToolFeedback {
    pub texts: Vec<String>,
    pub images: Vec<Vec<u8>>,
}

impl ToolFeedback {
    pub fn error(msg: &str) -> Self {
        Self {
            texts: vec![json!({ "error": msg }).to_string()],
            images: Vec::new(),
        }
    }

    pub fn last_png(&self) -> Option<&[u8]> {
        self.images.last().map(Vec::as_slice)
    }
}

/// Build the Gemma-4 `<|tool_response>` append packet.
/// Empirically verified on gemma-4-E2B: closing `}<tool_response|>` AFTER image chunks
/// prevents stray `<|"|>}<tool_call|>` tokens after tool screenshots.
pub fn observation_packet(
    seq: u32,
    result: &ToolFeedback,
    fast: bool,
    tool_name: &str,
    steers: &[SteerItem],
    close_prefix: &str,
) -> Packet {
    let raw_joined: String = result.texts.join("\n");
    let steer_text: String = steers
        .iter()
        .filter(|s| !s.text.is_empty())
        .map(|s| format!("[实时补充] {}", literal(&s.text)))
        .collect::<Vec<_>>()
        .join("\n");
    let steer_audios: Vec<&[u8]> = steers
        .iter()
        .filter_map(|s| s.audio_wav.as_deref())
        .collect();

    // Empirically verified on gemma-4-E2B: formatting response fields with Gemma 4's
    // native sorted `k:v` syntax AND closing `}<tool_response|>` AFTER any image chunks
    // guarantees trailing text logits in `live.cpp`, avoids stray `<|image|>` artifacts,
    // and lets the model freely decide whether to think (`<|channel>thought`), call another
    // tool, or reply directly without leaking thought prose into visible text.
    let tool = if tool_name.is_empty() {
        "tool"
    } else {
        tool_name
    };
    let fields = format_gemma4_tool_response_fields(&raw_joined);
    let head = format!("{close_prefix}<|tool_response>response:{tool}{{{fields}");
    let mut all_frames: Vec<MediaFrame> = result
        .images
        .iter()
        .enumerate()
        .map(|(i, png)| MediaFrame {
            kind: MEDIA_IMAGE,
            text: if i == 0 {
                if fields.is_empty() {
                    format!("{head}image:")
                } else {
                    format!("{head},image:")
                }
            } else {
                ",".to_string()
            },
            media: png.clone(),
        })
        .collect();
    let close_resp = if all_frames.is_empty() {
        format!("{head}}}<tool_response|>")
    } else {
        "}<tool_response|>".to_string()
    };

    if !steer_text.is_empty() || !steer_audios.is_empty() {
        let mut steer_prefix = format!("{close_resp}{TURN_SEP}{OPEN_USER_HEADER}");
        if !steer_text.is_empty() {
            steer_prefix.push_str(&steer_text);
            steer_prefix.push('\n');
        }
        if !steer_audios.is_empty() {
            for (i, audio) in steer_audios.iter().enumerate() {
                all_frames.push(MediaFrame {
                    kind: MEDIA_AUDIO_BUF,
                    text: if i == 0 {
                        steer_prefix.clone()
                    } else {
                        "\n".to_string()
                    },
                    media: audio.to_vec(),
                });
            }
            return Packet {
                op: 2,
                seq,
                arg: if fast { 0 } else { 1 },
                frames: all_frames,
                after: assistant_start(fast).to_string(),
            };
        }
        return Packet {
            op: 2,
            seq,
            arg: if fast { 0 } else { 1 },
            frames: all_frames,
            after: format!("{steer_prefix}{}", assistant_start(fast)),
        };
    }

    let after = if fast {
        close_resp
    } else {
        format!("{close_resp}<|channel>thought\n")
    };
    Packet {
        op: 2,
        seq,
        arg: if fast { 0 } else { 1 },
        frames: all_frames,
        after,
    }
}

#[derive(Clone, Debug, Default)]
pub struct UsageStats {
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Clone, Debug)]
pub struct DecodeMetrics {
    pub kind: String,
    pub reused_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub context: u64,
    pub position: u64,
    pub prefill_ms: f64,
    pub ms: f64,
    pub thought_tokens: u64,
    pub open_tag: String,
    pub vit_ms: f64,
    pub llm_ms: f64,
    pub call: Option<String>,
    pub slot: Option<String>,
    pub error: Option<String>,
}

impl DecodeMetrics {
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("kind".into(), json!(self.kind));
        obj.insert("reusedTokens".into(), json!(self.reused_tokens));
        obj.insert("inputTokens".into(), json!(self.input_tokens));
        obj.insert("outputTokens".into(), json!(self.output_tokens));
        obj.insert("context".into(), json!(self.context));
        obj.insert("position".into(), json!(self.position));
        obj.insert("prefillMs".into(), json!(self.prefill_ms));
        obj.insert("ms".into(), json!(self.ms));
        obj.insert("thoughtTokens".into(), json!(self.thought_tokens));
        obj.insert("openTag".into(), json!(self.open_tag));
        obj.insert("vitMs".into(), json!(self.vit_ms));
        obj.insert("llmMs".into(), json!(self.llm_ms));
        if let Some(ref s) = self.slot {
            obj.insert("slot".into(), json!(s));
        }
        if let Some(ref e) = self.error {
            obj.insert("error".into(), json!(e));
        }
        Value::Object(obj)
    }
}

#[derive(Clone, Debug)]
pub enum OpReply {
    Primed {
        context: u64,
        prefill_ms: f64,
    },
    Speculated {
        context: u64,
        prefill_ms: f64,
        vit_ms: f64,
        llm_ms: f64,
    },
    RolledBack {
        context: u64,
        ms: f64,
    },
    Forked {
        seq: u32,
        context: u64,
        ms: f64,
    },
    Dropped {
        seq: u32,
        ms: f64,
    },
    Pruned {
        seq: u32,
        removed: u64,
        freed_tokens: u64,
        context: u64,
        ms: f64,
    },
    Full {
        context: u64,
        input_tokens: u64,
    },
    Decoded(DecodeMetrics),
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, String> {
    let bytes = hex.as_bytes();
    let (chunks, rem) = bytes.as_chunks::<2>();
    if !rem.is_empty() {
        return Err("invalid hex length".into());
    }
    let mut out = Vec::with_capacity(chunks.len());
    for pair in chunks {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("invalid hex char".into()),
    }
}

pub struct DecoderProcess {
    pub capabilities: Capabilities,
    pub context_limit: u64,
    busy: AtomicBool,
    closed: AtomicBool,
    stdin: Mutex<Option<ChildStdin>>,
    stdout: Mutex<BufReader<ChildStdout>>,
    stderr_tail: Arc<Mutex<String>>,
    child: Mutex<Option<Child>>,
}

pub enum StreamEvent<'a> {
    Text(&'a str),
    First(f64),
    Stage(u64, &'a str),
}

impl DecoderProcess {
    pub fn spawn(
        live_exe: &Path,
        model: &str,
        models_dir: &Path,
        limit: u64,
        image_tokens: u64,
        job: Option<&JobGroup>,
    ) -> Result<Self, String> {
        let files = model_files(model, models_dir)
            .ok_or_else(|| format!("live mode unsupported model {model}"))?;
        if limit < 2048 || image_tokens < 1 || image_tokens > limit {
            return Err("invalid GSH_CONTEXT or GSH_IMAGE_TOKENS".into());
        }
        let device = env::var("GSH_DEVICE").unwrap_or_else(|_| "Vulkan0".into());
        let gpu_layers = env::var("GSH_GPU_LAYERS").unwrap_or_else(|_| "all".into());
        let vision_cpu = env::var("GSH_VISION_CPU").unwrap_or_else(|_| "0".into());

        let mut cmd = Command::new(live_exe);
        for f in &files {
            cmd.arg(f);
        }
        cmd.args([
            device,
            gpu_layers,
            limit.to_string(),
            image_tokens.to_string(),
            vision_cpu,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        if let Some(dir) = live_exe.parent() {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn().map_err(|e| format!("failed to spawn gsh-live: {e}"))?;
        assign_opt(job, &child);

        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "missing gsh-live stdout".to_string())?;
        let stderr = child.stderr.take();
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let log_stderr = env::var("GSH_SERVER_LOG").as_deref() == Ok("1");
        if let Some(mut err_pipe) = stderr {
            let tail = Arc::clone(&stderr_tail);
            thread::spawn(move || {
                let mut buf = [0u8; 1024];
                loop {
                    match err_pipe.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if log_stderr {
                                let _ = std::io::stderr().write_all(&buf[..n]);
                            }
                            let chunk = String::from_utf8_lossy(&buf[..n]);
                            let mut g = tail.lock().unwrap();
                            g.push_str(&chunk);
                            if g.len() > 1200 {
                                let mut cut = g.len() - 1200;
                                while cut < g.len() && !g.is_char_boundary(cut) {
                                    cut += 1;
                                }
                                g.drain(..cut);
                            }
                        }
                    }
                }
            });
        }

        let mut reader = BufReader::new(stdout);
        let mut ready_line = String::new();
        let n = reader
            .read_line(&mut ready_line)
            .map_err(|e| format!("live decoder read failed: {e}"))?;
        if n == 0 {
            let err = stderr_tail.lock().unwrap().clone();
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("live decoder stopped {err}"));
        }
        let parts: Vec<&str> = ready_line.trim().split(' ').collect();
        if parts.first().copied() != Some("READY") || parts.len() < 2 {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("unexpected live decoder line {}", ready_line.trim()));
        }
        let context_limit = parts[1].parse::<u64>().unwrap_or(limit);
        let mut caps = Capabilities::default();
        for token in parts.iter().skip(3) {
            if let Some((k, v)) = token.split_once('=') {
                match k {
                    "vision" => caps.vision = v != "0",
                    "audio" => caps.audio = v == "1",
                    "sr" => caps.sr = v.parse().unwrap_or(0),
                    "slots" => caps.slots = v.parse().unwrap_or(4),
                    "can_shift" => caps.can_shift = v != "0",
                    _ => {}
                }
            }
        }

        Ok(Self {
            capabilities: caps,
            context_limit,
            busy: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            stdin: Mutex::new(stdin),
            stdout: Mutex::new(reader),
            stderr_tail,
            child: Mutex::new(Some(child)),
        })
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    pub fn interrupt(&self) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.stdin.lock() {
            if let Some(ref mut pipe) = *guard {
                let _ = pipe.write_all(b"4 0 0 0 0\n");
                let _ = pipe.flush();
            }
        }
    }

    pub fn read_op<F>(&self, packet: &Packet, mut on_event: F) -> Result<OpReply, String>
    where
        F: FnMut(StreamEvent<'_>),
    {
        if self.closed.load(Ordering::SeqCst) {
            return Err("live decoder closed".into());
        }
        if self
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("live decoder busy".into());
        }
        struct BusyReset<'a>(&'a AtomicBool);
        impl Drop for BusyReset<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _reset = BusyReset(&self.busy);

        // Assemble full binary packet before acquiring stdin so interrupt() never blocks long.
        let after_bytes = packet.after.as_bytes();
        let mut payload = Vec::with_capacity(
            64 + after_bytes.len()
                + packet
                    .frames
                    .iter()
                    .map(|f| 32 + f.text.len() + f.media.len())
                    .sum::<usize>(),
        );
        let header = format!(
            "{} {} {} {} {}\n",
            packet.op,
            packet.seq,
            packet.arg,
            packet.frames.len(),
            after_bytes.len()
        );
        payload.extend_from_slice(header.as_bytes());
        for f in &packet.frames {
            let fhead = format!("{} {} {}\n", f.kind, f.text.len(), f.media.len());
            payload.extend_from_slice(fhead.as_bytes());
            payload.extend_from_slice(f.text.as_bytes());
            payload.extend_from_slice(&f.media);
        }
        payload.extend_from_slice(after_bytes);

        {
            let mut stdin_guard = self.stdin.lock().unwrap();
            let Some(ref mut pipe) = *stdin_guard else {
                return Err("live decoder stdin closed".into());
            };
            pipe.write_all(&payload)
                .and_then(|_| pipe.flush())
                .map_err(|e| format!("live decoder write failed: {e}"))?;
        }

        let mut reader = self.stdout.lock().unwrap();
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| format!("live decoder read failed: {e}"))?;
            if n == 0 {
                let err = self.stderr_tail.lock().unwrap().clone();
                return Err(format!("live decoder stopped {err}"));
            }
            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            let parts: Vec<&str> = trimmed.split(' ').collect();
            let kind = parts.first().copied().unwrap_or("");
            match kind {
                "TEXT" => {
                    if let Some(hex) = parts.get(1) {
                        if let Ok(bytes) = decode_hex(hex) {
                            let s = String::from_utf8_lossy(&bytes);
                            on_event(StreamEvent::Text(&s));
                        }
                    }
                }
                "STAGE" => {
                    let tokens = parts.get(1).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                    let stage = parts.get(2).copied().unwrap_or("");
                    on_event(StreamEvent::Stage(tokens, stage));
                }
                "FIRST" => {
                    let us = parts.get(1).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                    on_event(StreamEvent::First(us / 1000.0));
                }
                "PRIMED" => {
                    return Ok(OpReply::Primed {
                        context: parse_u64(&parts, 1),
                        prefill_ms: parse_f64(&parts, 2) / 1000.0,
                    });
                }
                "SPECULATED" => {
                    return Ok(OpReply::Speculated {
                        context: parse_u64(&parts, 1),
                        prefill_ms: parse_f64(&parts, 2) / 1000.0,
                        vit_ms: parse_f64(&parts, 3) / 1000.0,
                        llm_ms: parse_f64(&parts, 4) / 1000.0,
                    });
                }
                "ROLLED_BACK" => {
                    return Ok(OpReply::RolledBack {
                        context: parse_u64(&parts, 1),
                        ms: parse_f64(&parts, 2) / 1000.0,
                    });
                }
                "FORKED" => {
                    return Ok(OpReply::Forked {
                        seq: parse_u64(&parts, 1) as u32,
                        context: parse_u64(&parts, 2),
                        ms: parse_f64(&parts, 3) / 1000.0,
                    });
                }
                "DROPPED" => {
                    return Ok(OpReply::Dropped {
                        seq: parse_u64(&parts, 1) as u32,
                        ms: parse_f64(&parts, 2) / 1000.0,
                    });
                }
                "PRUNED" => {
                    return Ok(OpReply::Pruned {
                        seq: parse_u64(&parts, 1) as u32,
                        removed: parse_u64(&parts, 2),
                        freed_tokens: parse_u64(&parts, 3),
                        context: parse_u64(&parts, 4),
                        ms: parse_f64(&parts, 5) / 1000.0,
                    });
                }
                "FULL" => {
                    return Ok(OpReply::Full {
                        context: parse_u64(&parts, 1),
                        input_tokens: parse_u64(&parts, 2),
                    });
                }
                "END" | "CALL" | "STOP" | "PARTIAL" | "INVALID" | "LIMIT" => {
                    let call = parts
                        .get(12)
                        .filter(|s| !s.is_empty())
                        .and_then(|hex| decode_hex(hex).ok())
                        .map(|b| String::from_utf8_lossy(&b).into_owned());
                    let open_tag = parts
                        .get(9)
                        .filter(|s| !s.is_empty())
                        .copied()
                        .unwrap_or("none")
                        .to_string();
                    return Ok(OpReply::Decoded(DecodeMetrics {
                        kind: kind.to_string(),
                        reused_tokens: parse_u64(&parts, 1),
                        input_tokens: parse_u64(&parts, 2),
                        output_tokens: parse_u64(&parts, 3),
                        context: parse_u64(&parts, 4),
                        position: parse_u64(&parts, 5),
                        prefill_ms: parse_f64(&parts, 6) / 1000.0,
                        ms: parse_f64(&parts, 7) / 1000.0,
                        thought_tokens: parse_u64(&parts, 8),
                        open_tag,
                        vit_ms: parse_f64(&parts, 10) / 1000.0,
                        llm_ms: parse_f64(&parts, 11) / 1000.0,
                        call,
                        slot: None,
                        error: None,
                    }));
                }
                _ => {
                    return Err(format!("unexpected live decoder line {trimmed}"));
                }
            }
        }
    }

    pub fn simple_op(&self, packet: &Packet) -> Result<OpReply, String> {
        self.read_op(packet, |_| {})
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        {
            let mut guard = self.stdin.lock().unwrap();
            guard.take();
        }
        let mut child_guard = self.child.lock().unwrap();
        if let Some(mut child) = child_guard.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        }
    }
}

impl Drop for DecoderProcess {
    fn drop(&mut self) {
        self.close();
    }
}

fn parse_u64(parts: &[&str], idx: usize) -> u64 {
    parts.get(idx).and_then(|s| s.parse().ok()).unwrap_or(0)
}

fn parse_f64(parts: &[&str], idx: usize) -> f64 {
    parts.get(idx).and_then(|s| s.parse().ok()).unwrap_or(0.0)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Clone, Debug)]
struct PrimedState {
    context: u64,
    control: bool,
    fast: bool,
    system_turn: String,
}

#[derive(Clone, Debug)]
struct SpeculatedState {
    frame: LiveFrame,
    prefill_ms: f64,
}

#[derive(Clone, Debug)]
struct PendingToolClose {
    tool: String,
    note: String,
    reply: String,
    png: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Default)]
pub struct TurnRuntime {
    pub first_token_ms: Option<u64>,
    pub first_decode_ms: Option<f64>,
    pub primed_tokens: Option<u64>,
    pub speculative_hit: bool,
    pub speculative_prefill_ms: Option<f64>,
    pub escalated: bool,
    pub pruned_images: u64,
    pub pruned_tokens: u64,
    pub compactions: u64,
    pub error: Option<String>,
    pub decoding: Vec<DecodeMetrics>,
}

#[derive(Clone, Debug)]
pub struct TurnStepSummary {
    pub label: String,
    pub ok: bool,
    pub error: Option<String>,
}

pub trait TurnSink {
    fn on_text(&mut self, delta: &str);
    fn on_stage(&mut self, tokens: u64, stage: Option<&str>);
    fn on_steer_recorded(&mut self, text: &str, offset: usize, at: u64, kind: Option<&str>);
    fn on_turn_metrics(&mut self, rt: &TurnRuntime);
    fn dispatch_tool(
        &mut self,
        tool: &str,
        args: Map<String, Value>,
        offset: usize,
    ) -> Result<ToolFeedback, String>;
    fn step_summaries(&self) -> Vec<TurnStepSummary>;
}

pub struct TurnRequest {
    pub prompt: String,
    pub instructions: String,
    pub audio_wav: Option<Vec<u8>>,
    pub fast: bool,
    pub hive: bool,
    pub start_ms: u64,
}

pub struct TurnOutcome {
    pub requests: usize,
    pub text: String,
    pub usage: UsageStats,
    pub runtime: TurnRuntime,
}

pub struct LiveModel {
    pub model: String,
    pub limit: u64,
    pub tape_keep: u32,
    pub escalate_steps: usize,
    pub capabilities: Capabilities,
    tools: RwLock<HashMap<String, Value>>,
    tool_defs: RwLock<Vec<Value>>,
    decoder: Arc<DecoderProcess>,
    active_respond: AtomicBool,
    steering_queue: Mutex<VecDeque<SteerItem>>,
    spec_lock: Mutex<()>,
    state: Mutex<LiveState>,
}

#[derive(Default)]
struct LiveState {
    sequence: u64,
    open_tag: String,
    primed: Option<PrimedState>,
    worker_base_primed: bool,
    speculated: Option<SpeculatedState>,
    latest_live_frame: Option<LiveFrame>,
    last_consumed_frame_key: Option<String>,
    last_screen_png: Option<Vec<u8>>,
    pending_tool_close: Option<PendingToolClose>,
    last_system_prompt: String,
}

impl LiveModel {
    pub fn spawn(
        live_exe: &Path,
        model: &str,
        models_dir: &Path,
        job: Option<&JobGroup>,
    ) -> Result<Self, String> {
        let limit = env::var("GSH_CONTEXT")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(32768);
        let image_tokens = env::var("GSH_IMAGE_TOKENS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(560);
        let tape_keep = env::var("GSH_TAPE_KEEP")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(2);
        let escalate_steps = env::var("GSH_ESCALATE_STEPS")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(6);
        let decoder = Arc::new(DecoderProcess::spawn(
            live_exe,
            model,
            models_dir,
            limit,
            image_tokens,
            job,
        )?);
        let capabilities = decoder.capabilities.clone();
        Ok(Self {
            model: model.to_string(),
            limit,
            tape_keep,
            escalate_steps,
            capabilities,
            tools: RwLock::new(HashMap::new()),
            tool_defs: RwLock::new(Vec::new()),
            decoder,
            active_respond: AtomicBool::new(false),
            steering_queue: Mutex::new(VecDeque::new()),
            spec_lock: Mutex::new(()),
            state: Mutex::new(LiveState {
                open_tag: "none".to_string(),
                ..LiveState::default()
            }),
        })
    }

    pub fn set_tool_defs(&self, defs: &[Value]) {
        let mut map = HashMap::new();
        for t in defs {
            if let Some(name) = t["name"].as_str() {
                map.insert(name.to_string(), t["inputSchema"].clone());
            }
        }
        *self.tools.write().unwrap() = map;
        *self.tool_defs.write().unwrap() = defs.to_vec();
    }

    pub fn prime(&self, control: bool, fast: bool, instructions: &str) -> Result<f64, String> {
        let _spec = self.spec_lock.lock().unwrap();
        let defs = if control {
            self.tool_defs.read().unwrap().clone()
        } else {
            Vec::new()
        };
        let system_turn = build_system_turn(instructions, &defs, !fast);
        let pkt = Packet {
            op: 3,
            seq: SLOT_MAIN,
            arg: 0,
            frames: Vec::new(),
            after: system_turn.clone(),
        };
        let OpReply::Primed {
            context,
            prefill_ms,
        } = self.decoder.simple_op(&pkt)?
        else {
            return Err("Local prompt does not fit in the context.".into());
        };
        let mut worker_primed = false;
        if control && !defs.is_empty() && self.capabilities.slots >= 4 {
            let wpkt = Packet {
                op: 3,
                seq: SLOT_WORKER_BASE,
                arg: 0,
                frames: Vec::new(),
                after: build_system_turn(HELP_WORKER, &defs, false),
            };
            if let Ok(OpReply::Primed { .. }) = self.decoder.simple_op(&wpkt) {
                worker_primed = true;
            }
        }
        let mut st = self.state.lock().unwrap();
        st.primed = Some(PrimedState {
            context,
            control,
            fast,
            system_turn,
        });
        st.speculated = None;
        st.worker_base_primed = worker_primed;
        Ok(prefill_ms)
    }

    pub fn prune_slot_images(&self, seq: u32, keep: u32, rt: &mut TurnRuntime) -> Option<(u64, u64)> {
        if !self.capabilities.can_shift || keep < 1 || self.decoder.is_busy() {
            return None;
        }
        let pkt = Packet {
            op: 9,
            seq,
            arg: keep,
            frames: Vec::new(),
            after: String::new(),
        };
        let Ok(OpReply::Pruned {
            removed,
            freed_tokens,
            context,
            ..
        }) = self.decoder.simple_op(&pkt)
        else {
            return None;
        };
        if removed > 0 {
            if seq == SLOT_MAIN {
                self.state.lock().unwrap().sequence = context;
            }
            rt.pruned_images += removed;
            rt.pruned_tokens += freed_tokens;
            Some((removed, freed_tokens))
        } else {
            None
        }
    }

    pub fn speculate_frame(&self, frame: LiveFrame) -> Option<f64> {
        if frame.png.is_empty() {
            return None;
        }
        let _spec = self.spec_lock.try_lock().ok()?;
        let text_prefix = {
            let mut st = self.state.lock().unwrap();
            st.latest_live_frame = Some(frame.clone());
            if self.active_respond.load(Ordering::SeqCst)
                || st.sequence == 0
                || st.pending_tool_close.is_some()
                || self.decoder.is_busy()
            {
                return None;
            }
            if let Some(ref s) = st.speculated {
                if s.frame.version == frame.version && s.frame.image_id == frame.image_id {
                    return None;
                }
            }
            let closing = close_open_tag(&st.open_tag);
            st.speculated = None;
            format!(
                "{closing}{TURN_SEP}{OPEN_USER_HEADER}{}",
                literal(&frame.format_meta())
            )
        };

        let pkt = Packet {
            op: 5,
            seq: SLOT_MAIN,
            arg: 0,
            frames: vec![MediaFrame {
                kind: MEDIA_IMAGE,
                text: text_prefix,
                media: frame.png.clone(),
            }],
            after: "\n".to_string(),
        };
        match self.decoder.simple_op(&pkt) {
            Ok(OpReply::Speculated { prefill_ms, .. }) => {
                self.state.lock().unwrap().speculated = Some(SpeculatedState { frame, prefill_ms });
                Some(prefill_ms)
            }
            _ => {
                self.state.lock().unwrap().speculated = None;
                None
            }
        }
    }

    pub fn rollback_speculation(&self) {
        let _spec = self.spec_lock.lock().unwrap();
        let had = self.state.lock().unwrap().speculated.take().is_some();
        if had && !self.decoder.is_busy() {
            let pkt = Packet {
                op: 6,
                seq: SLOT_MAIN,
                arg: 0,
                frames: Vec::new(),
                after: String::new(),
            };
            let _ = self.decoder.simple_op(&pkt);
        }
    }

    pub fn clear_live_frame(&self) {
        {
            let mut st = self.state.lock().unwrap();
            st.latest_live_frame = None;
            st.last_consumed_frame_key = None;
            st.last_screen_png = None;
        }
        self.rollback_speculation();
    }

    pub fn mark_screen_observed(&self, image_id: &str) {
        let mut st = self.state.lock().unwrap();
        if let Some(ref f) = st.latest_live_frame {
            if f.image_id == image_id {
                st.last_consumed_frame_key = Some(f.key());
            }
        }
    }

    pub fn steer(&self, text: &str, audio_wav: Option<Vec<u8>>) -> bool {
        if !self.active_respond.load(Ordering::SeqCst) {
            return false;
        }
        let clean = text.trim().to_string();
        if clean.is_empty() && audio_wav.is_none() {
            return false;
        }
        self.steering_queue.lock().unwrap().push_back(SteerItem {
            text: clean,
            audio_wav,
            at: now_ms(),
        });
        self.decoder.interrupt();
        true
    }

    pub fn interrupt(&self) {
        self.decoder.interrupt();
    }

    pub fn close(&self) {
        self.decoder.close();
    }

    fn drain_steers(&self) -> Vec<SteerItem> {
        self.steering_queue.lock().unwrap().drain(..).collect()
    }

    fn has_steers(&self) -> bool {
        !self.steering_queue.lock().unwrap().is_empty()
    }

    pub fn run_turn(
        &self,
        req: TurnRequest,
        cancel: &AtomicBool,
        sink: &mut dyn TurnSink,
    ) -> Result<TurnOutcome, String> {
        if self
            .active_respond
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("concurrent_turn".into());
        }
        struct ActiveGuard<'a>(&'a AtomicBool);
        impl Drop for ActiveGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _active = ActiveGuard(&self.active_respond);

        // Wait for any in-flight idle speculation to finish cleanly.
        let _spec = self.spec_lock.lock().unwrap();
        drop(_spec);
        self.steering_queue.lock().unwrap().clear();

        let mut rt = TurnRuntime::default();
        let mut usage = UsageStats::default();
        let tools_snapshot = self.tools.read().unwrap().clone();
        let tool_defs_snapshot = self.tool_defs.read().unwrap().clone();
        let control = !tools_snapshot.is_empty();
        let system_turn = build_system_turn(
            &req.instructions,
            if control { &tool_defs_snapshot } else { &[] },
            !req.fast,
        );
        let use_native_audio = req.audio_wav.is_some() && self.capabilities.audio;

        let (mut packet, mut last_seen_png) = {
            let mut st = self.state.lock().unwrap();
            st.last_system_prompt = system_turn.clone();
            let prior = st.sequence > 0;
            let primed = st
                .primed
                .as_ref()
                .is_some_and(|p| p.control == control && p.fast == req.fast && p.system_turn == system_turn);
            if !prior && primed {
                rt.primed_tokens = st.primed.as_ref().map(|p| p.context);
            }
            let closing = if prior {
                close_open_tag(&st.open_tag)
            } else {
                ""
            };
            let (pending_closure, pending_png) = if prior {
                if let Some(p) = st.pending_tool_close.take() {
                    let tool = if p.tool.is_empty() { "tool" } else { &p.tool };
                    let reply_tail = if p.reply.trim().is_empty() {
                        String::new()
                    } else {
                        literal(p.reply.trim())
                    };
                    (
                        format!(
                            "<|tool_response>response:{tool}{{value:<|\"|>{}<|\"|>}}<tool_response|>{reply_tail}",
                            literal(&p.note)
                        ),
                        p.png,
                    )
                } else {
                    (String::new(), None)
                }
            } else {
                (String::new(), None)
            };

            let now = now_ms();
            let latest_live = st.latest_live_frame.clone();
            let latest_key = latest_live.as_ref().map(LiveFrame::key);
            let unseen_latest = latest_key.is_some() && latest_key != st.last_consumed_frame_key;
            let spec_matches_latest = st
                .speculated
                .as_ref()
                .map(|s| Some(s.frame.key()) == latest_key)
                .unwrap_or(false);
            let has_fresh_unseen_live = control
                && latest_live.as_ref().is_some_and(|f| !f.png.is_empty())
                && unseen_latest
                && !spec_matches_latest
                && latest_live
                    .as_ref()
                    .is_some_and(|f| now.saturating_sub(f.timestamp_ms) < 12_000);

            let last_png = latest_live.as_ref().map(|f| f.png.clone());

            if prior
                && st.speculated.is_some()
                && control
                && !has_fresh_unseen_live
                && pending_closure.is_empty()
            {
                let spec = st.speculated.take().unwrap();
                rt.speculative_hit = true;
                rt.speculative_prefill_ms = Some(spec.prefill_ms);
                st.last_consumed_frame_key = Some(spec.frame.key());
                let frames = if use_native_audio {
                    vec![MediaFrame {
                        kind: MEDIA_AUDIO_BUF,
                        text: String::new(),
                        media: req.audio_wav.clone().unwrap_or_default(),
                    }]
                } else {
                    Vec::new()
                };
                let prompt_part = if use_native_audio && req.prompt == "🎤 语音指令" {
                    String::new()
                } else {
                    literal(&req.prompt)
                };
                let after = format!(
                    "{}{}",
                    if use_native_audio && !prompt_part.is_empty() {
                        format!("\n{prompt_part}")
                    } else {
                        prompt_part
                    },
                    assistant_start(req.fast)
                );
                (
                    Packet {
                        op: 2,
                        seq: SLOT_MAIN,
                        arg: if req.fast { 0 } else { 1 },
                        frames,
                        after,
                    },
                    last_png,
                )
            } else {
                let had_spec = st.speculated.take().is_some();
                drop(st);
                if had_spec {
                    let _ = self.decoder.simple_op(&Packet {
                        op: 6,
                        seq: SLOT_MAIN,
                        arg: 0,
                        frames: Vec::new(),
                        after: String::new(),
                    });
                }
                let mut st = self.state.lock().unwrap();
                let prefix_block = if prior {
                    format!("{closing}{pending_closure}{TURN_SEP}")
                } else if primed {
                    String::new()
                } else {
                    system_turn.clone()
                };
                let mut frames = Vec::new();
                let mut header = format!("{prefix_block}{OPEN_USER_HEADER}");
                let attach_screen = if prior && has_fresh_unseen_live {
                    latest_live.as_ref().map(|f| {
                        st.last_consumed_frame_key = Some(f.key());
                        (literal(&f.format_meta()), f.png.clone())
                    })
                } else if prior && control {
                    let screen_png = if use_native_audio {
                        pending_png
                            .or_else(|| latest_live.as_ref().map(|f| f.png.clone()))
                            .or_else(|| st.last_screen_png.clone())
                    } else {
                        pending_png
                    };
                    screen_png
                        .filter(|b| !b.is_empty())
                        .map(|png| ("[当前画面]\n".to_string(), png))
                } else {
                    None
                };
                if use_native_audio {
                    frames.push(MediaFrame {
                        kind: MEDIA_AUDIO_BUF,
                        text: header,
                        media: req.audio_wav.clone().unwrap_or_default(),
                    });
                    header = "\n".to_string();
                }
                if let Some((meta, png)) = attach_screen {
                    frames.push(MediaFrame {
                        kind: MEDIA_IMAGE,
                        text: format!("{header}{meta}"),
                        media: png,
                    });
                    header = "\n".to_string();
                }
                let prompt_part = if use_native_audio && req.prompt == "🎤 语音指令" {
                    String::new()
                } else {
                    literal(&req.prompt)
                };
                let after_body = if prompt_part.is_empty() {
                    if frames.is_empty() {
                        header
                    } else {
                        String::new()
                    }
                } else {
                    format!("{header}{prompt_part}")
                };
                let op = if prior || primed { 2 } else { 1 };
                (
                    Packet {
                        op,
                        seq: SLOT_MAIN,
                        arg: if req.fast { 0 } else { 1 },
                        frames,
                        after: format!("{after_body}{}", assistant_start(req.fast)),
                    },
                    last_png,
                )
            }
        };

        let mut reply_text = String::new();
        let mut separate = false;
        let mut has_text = false;
        let mut calls: usize = 0;
        let mut compacted_once = false;
        let mut last_tool_name = String::new();

        loop {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let reply = self.decoder.read_op(&packet, |ev| match ev {
                StreamEvent::Text(piece) => {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if separate && piece.trim().is_empty() {
                        return;
                    }
                    if separate && has_text {
                        reply_text.push_str("\n\n");
                        sink.on_text("\n\n");
                    }
                    separate = false;
                    if !piece.trim().is_empty() {
                        has_text = true;
                    }
                    reply_text.push_str(piece);
                    sink.on_text(piece);
                }
                StreamEvent::First(ms) => {
                    if rt.first_token_ms.is_none() {
                        rt.first_token_ms = Some(now_ms().saturating_sub(req.start_ms));
                        rt.first_decode_ms = Some(ms);
                    }
                }
                StreamEvent::Stage(tokens, stage) => {
                    sink.on_stage(tokens, Some(stage));
                }
            })?;
            sink.on_stage(0, None);

            let (kind, mut metrics) = match reply {
                OpReply::Full {
                    context,
                    input_tokens,
                } => (
                    "FULL".to_string(),
                    DecodeMetrics {
                        kind: "FULL".into(),
                        reused_tokens: 0,
                        input_tokens,
                        output_tokens: 0,
                        context,
                        position: context,
                        prefill_ms: 0.0,
                        ms: 0.0,
                        thought_tokens: 0,
                        open_tag: "none".into(),
                        vit_ms: 0.0,
                        llm_ms: 0.0,
                        call: None,
                        slot: None,
                        error: None,
                    },
                ),
                OpReply::Decoded(m) => (m.kind.clone(), m),
                other => return Err(format!("unexpected op reply {other:?}")),
            };

            if (kind == "FULL" || kind == "LIMIT") && !compacted_once {
                if kind == "LIMIT" {
                    usage.input_tokens += metrics.input_tokens;
                    usage.output_tokens += metrics.output_tokens;
                    usage.reasoning_tokens += metrics.thought_tokens;
                }
                rt.decoding.push(metrics);
                compacted_once = true;
                rt.compactions += 1;
                let steps = sink.step_summaries();
                let recent: Vec<String> = steps
                    .iter()
                    .rev()
                    .take(6)
                    .rev()
                    .map(|s| {
                        let st = if s.ok {
                            "ok"
                        } else {
                            s.error.as_deref().unwrap_or("err")
                        };
                        format!("{}({st})", s.label)
                    })
                    .collect();
                let recap = if recent.is_empty() {
                    format!("[自动压缩上下文] 用户请求: {}", req.prompt)
                } else {
                    format!(
                        "[自动压缩上下文] 用户请求: {}\n已完成操作: {}",
                        req.prompt,
                        recent.join("; ")
                    )
                };
                let prefix = system_turn.clone();
                let (frames, text_body) = if let Some(ref png) = last_seen_png {
                    (
                        vec![MediaFrame {
                            kind: MEDIA_IMAGE,
                            text: format!("{prefix}{OPEN_USER_HEADER}[当前画面]\n"),
                            media: png.clone(),
                        }],
                        format!("\n{}{}", literal(&recap), assistant_start(req.fast)),
                    )
                } else {
                    (
                        Vec::new(),
                        format!(
                            "{prefix}{OPEN_USER_HEADER}{}{}",
                            literal(&recap),
                            assistant_start(req.fast)
                        ),
                    )
                };
                packet = Packet {
                    op: 1,
                    seq: SLOT_MAIN,
                    arg: if req.fast { 0 } else { 1 },
                    frames,
                    after: text_body,
                };
                {
                    let mut st = self.state.lock().unwrap();
                    st.sequence = 0;
                    st.open_tag = "none".into();
                }
                separate = true;
                sink.on_turn_metrics(&rt);
                continue;
            }
            if kind == "FULL" || kind == "LIMIT" {
                if kind == "LIMIT" {
                    let mut st = self.state.lock().unwrap();
                    st.sequence = metrics.context;
                    st.open_tag = metrics.open_tag.clone();
                    usage.input_tokens += metrics.input_tokens;
                    usage.output_tokens += metrics.output_tokens;
                    usage.reasoning_tokens += metrics.thought_tokens;
                }
                rt.decoding.push(metrics);
                rt.error = Some("当前推理上下文已满。请新建对话，已执行的操作不会重复发送。".into());
                break;
            }

            {
                let mut st = self.state.lock().unwrap();
                st.sequence = metrics.context;
                st.open_tag = metrics.open_tag.clone();
            }
            usage.input_tokens += metrics.input_tokens;
            usage.output_tokens += metrics.output_tokens;
            usage.reasoning_tokens += metrics.thought_tokens;

            // Mid-turn live steering (also catches steers arriving right at END/STOP).
            if (kind == "STOP" || kind == "END") && !cancel.load(Ordering::Relaxed) && self.has_steers() {
                rt.decoding.push(metrics);
                let steers = self.drain_steers();
                for s in &steers {
                    let label = if s.text.is_empty() {
                        "[语音插话]"
                    } else {
                        &s.text
                    };
                    sink.on_steer_recorded(label, reply_text.len(), s.at, None);
                }
                if self.tape_keep > 0 {
                    self.prune_slot_images(SLOT_MAIN, self.tape_keep, &mut rt);
                }
                let open_tag = self.state.lock().unwrap().open_tag.clone();
                let mut cur_prefix = format!("{}{TURN_SEP}{OPEN_USER_HEADER}", close_open_tag(&open_tag));
                let mut frames = Vec::new();
                {
                    let mut st = self.state.lock().unwrap();
                    let now = now_ms();
                    if control {
                        if let Some(f) = st.latest_live_frame.clone() {
                            let fk = f.key();
                            if !f.png.is_empty()
                                && st.last_consumed_frame_key.as_deref() != Some(fk.as_str())
                                && now.saturating_sub(f.timestamp_ms) < 8_000
                            {
                                st.last_consumed_frame_key = Some(fk);
                                last_seen_png = Some(f.png.clone());
                                frames.push(MediaFrame {
                                    kind: MEDIA_IMAGE,
                                    text: format!("{cur_prefix}{}", literal(&f.format_meta())),
                                    media: f.png,
                                });
                                cur_prefix = "\n".to_string();
                            }
                        }
                    }
                }
                let mut texts = Vec::new();
                for s in &steers {
                    if let Some(ref wav) = s.audio_wav {
                        if self.capabilities.audio {
                            frames.push(MediaFrame {
                                kind: MEDIA_AUDIO_BUF,
                                text: cur_prefix,
                                media: wav.clone(),
                            });
                            cur_prefix = "\n".to_string();
                        }
                    }
                    if !s.text.is_empty() {
                        texts.push(format!("[实时补充] {}", literal(&s.text)));
                    }
                }
                let combined = if texts.is_empty() {
                    "[实时语音补充] 请按刚才的语音指示调整。".to_string()
                } else {
                    texts.join("\n")
                };
                packet = Packet {
                    op: 2,
                    seq: SLOT_MAIN,
                    arg: if req.fast { 0 } else { 1 },
                    frames,
                    after: format!("{cur_prefix}{combined}{}", assistant_start(req.fast)),
                };
                separate = true;
                sink.on_turn_metrics(&rt);
                continue;
            }

            if cancel.load(Ordering::Relaxed) || kind == "END" || kind == "STOP" {
                rt.decoding.push(metrics);
                break;
            }
            if kind == "PARTIAL" {
                rt.decoding.push(metrics);
                rt.error = Some("生成在命令完成前结束，这条命令未发送。".into());
                break;
            }
            calls += 1;
            if calls > MAX_TOOL_CALLS {
                rt.decoding.push(metrics);
                rt.error = Some("本轮工具调用次数达到上限，已暂停以避免循环。".into());
                break;
            }

            let call_body = metrics.call.clone();
            let open_tag_now = metrics.open_tag.clone();
            let mut current_tool_name = "tool".to_string();
            let feedback = if kind != "CALL" {
                metrics.error = Some("invalid_call".into());
                ToolFeedback::error("Incomplete tool call. Nothing was sent.")
            } else {
                match parse_call(call_body.as_deref().unwrap_or(""), &tools_snapshot) {
                    Ok(parsed) => {
                        current_tool_name = parsed.name.clone();
                        last_tool_name = parsed.name.clone();
                        match sink.dispatch_tool(&parsed.name, parsed.args, reply_text.len()) {
                            Ok(fb) => fb,
                            Err(e) => ToolFeedback::error(&e),
                        }
                    }
                    Err(e) => {
                        metrics.error = Some("invalid_call".into());
                        ToolFeedback::error(&e)
                    }
                }
            };
            rt.decoding.push(metrics);

            if let Some(png) = feedback.last_png() {
                last_seen_png = Some(png.to_vec());
                self.state.lock().unwrap().last_screen_png = Some(png.to_vec());
            }
            if cancel.load(Ordering::Relaxed) {
                if kind == "CALL" {
                    self.state.lock().unwrap().pending_tool_close = Some(PendingToolClose {
                        tool: last_tool_name,
                        note: "{\"error\":\"interrupted\"}".into(),
                        reply: String::new(),
                        png: last_seen_png.clone(),
                    });
                }
                break;
            }

            if self.tape_keep > 0 {
                self.prune_slot_images(SLOT_MAIN, self.tape_keep, &mut rt);
            }

            // Lazy Escalation: once a complex task crosses escalate_steps and is still calling tools,
            // promote to high-altitude Thinking Queen (Slot 3) + disposable Fast Workers (Slot 1).
            if req.hive
                && control
                && self.capabilities.slots >= 4
                && calls == self.escalate_steps + 1
                && kind == "CALL"
            {
                let pre_queen_len = reply_text.len();
                let (ledger, queen_png) = self.run_queen_escalation(
                    &req.prompt,
                    last_seen_png.as_deref(),
                    cancel,
                    sink,
                    &mut reply_text,
                    &mut usage,
                    &mut rt,
                )?;
                let queen_reply: String = reply_text[pre_queen_len..].chars().take(400).collect();
                let note = if ledger.is_empty() {
                    "[蜂后已接管并直接回复]".to_string()
                } else {
                    let tail: Vec<&str> = ledger.iter().rev().take(4).rev().map(String::as_str).collect();
                    format!("[蜂后接管完成] {}", tail.join(" ; "))
                };
                self.state.lock().unwrap().pending_tool_close = Some(PendingToolClose {
                    tool: last_tool_name,
                    note,
                    reply: queen_reply,
                    png: queen_png.or(last_seen_png),
                });
                break;
            }

            let pending_steers = self.drain_steers();
            for s in &pending_steers {
                let label = if s.text.is_empty() {
                    "[语音插话]"
                } else {
                    &s.text
                };
                sink.on_steer_recorded(label, reply_text.len(), s.at, None);
            }
            let obs_close = if kind == "CALL" {
                ""
            } else {
                close_open_tag(&open_tag_now)
            };
            packet = observation_packet(
                SLOT_MAIN,
                &feedback,
                req.fast,
                &current_tool_name,
                &pending_steers,
                obs_close,
            );
            separate = true;
            sink.on_turn_metrics(&rt);
        }

        if !cancel.load(Ordering::Relaxed) && self.tape_keep > 0 {
            let seq_now = self.state.lock().unwrap().sequence;
            if seq_now > 0 {
                self.prune_slot_images(SLOT_MAIN, self.tape_keep, &mut rt);
            }
        }
        usage.total_tokens = usage.input_tokens + usage.output_tokens;
        sink.on_turn_metrics(&rt);
        let requests = rt.decoding.len();
        Ok(TurnOutcome {
            requests,
            text: reply_text,
            usage,
            runtime: rt,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn run_worker_subtask(
        &self,
        goal: &str,
        latest_png: Option<&[u8]>,
        cancel: &AtomicBool,
        sink: &mut dyn TurnSink,
        reply_offset: usize,
        usage: &mut UsageStats,
        rt: &mut TurnRuntime,
    ) -> Result<(String, Option<Vec<u8>>), String> {
        let worker_base_primed = self.state.lock().unwrap().worker_base_primed;
        if !worker_base_primed {
            let defs = self.tool_defs.read().unwrap().clone();
            let wpkt = Packet {
                op: 3,
                seq: SLOT_WORKER_BASE,
                arg: 0,
                frames: Vec::new(),
                after: build_system_turn(HELP_WORKER, &defs, false),
            };
            if let Ok(OpReply::Primed { .. }) = self.decoder.simple_op(&wpkt) {
                self.state.lock().unwrap().worker_base_primed = true;
            }
        }
        // Fork Slot 1 from primed Slot 2 in ~0.02 ms!
        let fork = self.decoder.simple_op(&Packet {
            op: 7,
            seq: SLOT_WORKER,
            arg: SLOT_WORKER_BASE,
            frames: Vec::new(),
            after: String::new(),
        })?;
        if !matches!(fork, OpReply::Forked { .. }) {
            return Err("Worker slot fork failed.".into());
        }

        struct WorkerDrop<'a>(&'a DecoderProcess);
        impl Drop for WorkerDrop<'_> {
            fn drop(&mut self) {
                let _ = self.0.simple_op(&Packet {
                    op: 8,
                    seq: SLOT_WORKER,
                    arg: 0,
                    frames: Vec::new(),
                    after: String::new(),
                });
            }
        }
        let _drop_worker = WorkerDrop(&self.decoder);

        let (frames, goal_text) = if let Some(png) = latest_png {
            (
                vec![MediaFrame {
                    kind: MEDIA_IMAGE,
                    text: format!("{OPEN_USER_HEADER}[当前画面]\n"),
                    media: png.to_vec(),
                }],
                format!("\n子任务：{}\n{}", literal(goal), assistant_start(true)),
            )
        } else {
            (
                Vec::new(),
                format!(
                    "{OPEN_USER_HEADER}子任务：{}\n{}",
                    literal(goal),
                    assistant_start(true)
                ),
            )
        };

        let mut packet = Packet {
            op: 2,
            seq: SLOT_WORKER,
            arg: 0,
            frames,
            after: goal_text,
        };
        let mut last_png = latest_png.map(|b| b.to_vec());
        let mut worker_text = String::new();
        let mut worker_steps = Vec::new();

        for _ in 0..5 {
            if cancel.load(Ordering::Relaxed) || self.has_steers() {
                break;
            }
            let reply = self.decoder.read_op(&packet, |ev| match ev {
                StreamEvent::Text(piece) => worker_text.push_str(piece),
                StreamEvent::Stage(tokens, stage) => {
                    let st = format!("worker:{stage}");
                    sink.on_stage(tokens, Some(&st));
                }
                StreamEvent::First(_) => {}
            })?;
            let mut metrics = match reply {
                OpReply::Decoded(m) => m,
                OpReply::Full { .. } => break,
                _ => break,
            };
            let kind = metrics.kind.clone();
            let call_body = metrics.call.clone();
            let open_tag = metrics.open_tag.clone();
            metrics.slot = Some("worker".into());
            if kind == "FULL" || kind == "LIMIT" {
                rt.decoding.push(metrics);
                break;
            }
            usage.input_tokens += metrics.input_tokens;
            usage.output_tokens += metrics.output_tokens;
            usage.reasoning_tokens += metrics.thought_tokens;

            if cancel.load(Ordering::Relaxed)
                || self.has_steers()
                || kind == "END"
                || kind == "STOP"
                || kind == "PARTIAL"
            {
                rt.decoding.push(metrics);
                break;
            }

            let mut tool_name = "tool".to_string();
            let feedback = if kind != "CALL" {
                metrics.error = Some("invalid_call".into());
                worker_steps.push("tool(err:Incomplete worker tool call.)".to_string());
                ToolFeedback::error("Incomplete worker tool call.")
            } else {
                let tools_guard = self.tools.read().unwrap();
                match parse_call(call_body.as_deref().unwrap_or(""), &tools_guard) {
                    Ok(parsed) => {
                        tool_name = parsed.name.clone();
                        match sink.dispatch_tool(&parsed.name, parsed.args, reply_offset) {
                            Ok(fb) => {
                                worker_steps.push(format!("{tool_name}(ok)"));
                                fb
                            }
                            Err(e) => {
                                worker_steps.push(format!("{tool_name}(err:{e})"));
                                ToolFeedback::error(&e)
                            }
                        }
                    }
                    Err(e) => {
                        metrics.error = Some("invalid_call".into());
                        worker_steps.push(format!("{tool_name}(err:{e})"));
                        ToolFeedback::error(&e)
                    }
                }
            };
            rt.decoding.push(metrics);
            if let Some(png) = feedback.last_png() {
                last_png = Some(png.to_vec());
            }
            if cancel.load(Ordering::Relaxed) || self.has_steers() {
                break;
            }
            if self.tape_keep > 0 {
                self.prune_slot_images(SLOT_WORKER, 1, rt);
            }
            let obs_close = if kind == "CALL" {
                ""
            } else {
                close_open_tag(&open_tag)
            };
            packet = observation_packet(SLOT_WORKER, &feedback, true, &tool_name, &[], obs_close);
        }

        let summary = if !worker_text.trim().is_empty() {
            worker_text.trim().to_string()
        } else if !worker_steps.is_empty() {
            format!("已执行 {}", worker_steps.join(", "))
        } else {
            "无动作".to_string()
        };
        let clipped: String = summary.chars().take(260).collect();
        Ok((clipped, last_png))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_queen_escalation(
        &self,
        prompt: &str,
        initial_png: Option<&[u8]>,
        cancel: &AtomicBool,
        sink: &mut dyn TurnSink,
        reply_text: &mut String,
        usage: &mut UsageStats,
        rt: &mut TurnRuntime,
    ) -> Result<(Vec<String>, Option<Vec<u8>>), String> {
        let queen_fast = false;
        let delegate_def = json!({
            "name": "delegate",
            "description": "Delegate a concrete next step (click, type, scroll, inspect controls, etc.) to a worker on the connected window.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "goal": { "type": "string" }
                },
                "required": ["goal"]
            }
        });
        let mut queen_defs = vec![delegate_def.clone()];
        let mut queen_tools = HashMap::new();
        queen_tools.insert("delegate".to_string(), delegate_def["inputSchema"].clone());
        if let Some(ann_def) = self
            .tool_defs
            .read()
            .unwrap()
            .iter()
            .find(|t| t["name"].as_str() == Some("annotate"))
            .cloned()
        {
            queen_tools.insert("annotate".to_string(), ann_def["inputSchema"].clone());
            queen_defs.push(ann_def);
        }

        rt.escalated = true;
        sink.on_steer_recorded(
            "蜂后接管 · 高空思考长纸带",
            reply_text.len(),
            now_ms(),
            Some("hive"),
        );
        sink.on_turn_metrics(rt);

        let done_ledger: String = sink
            .step_summaries()
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let st = if s.ok {
                    "成功".to_string()
                } else {
                    format!("失败:{}", s.error.as_deref().unwrap_or("err"))
                };
                format!("{}. {} ({st})", i + 1, s.label)
            })
            .collect::<Vec<_>>()
            .join("\n");

        let queen_init_text = format!(
            "目标：{}\n已完成：\n{}",
            literal(prompt),
            literal(&done_ledger)
        );
        let queen_sys = build_system_turn(HELP_QUEEN, &queen_defs, !queen_fast);
        let (init_frames, init_after) = if let Some(png) = initial_png {
            (
                vec![MediaFrame {
                    kind: MEDIA_IMAGE,
                    text: format!("{queen_sys}{OPEN_USER_HEADER}[当前最新画面]\n"),
                    media: png.to_vec(),
                }],
                format!("\n{queen_init_text}{}", assistant_start(queen_fast)),
            )
        } else {
            (
                Vec::new(),
                format!(
                    "{queen_sys}{OPEN_USER_HEADER}{queen_init_text}{}",
                    assistant_start(queen_fast)
                ),
            )
        };

        struct QueenDrop<'a>(&'a DecoderProcess);
        impl Drop for QueenDrop<'_> {
            fn drop(&mut self) {
                let _ = self.0.simple_op(&Packet {
                    op: 8,
                    seq: SLOT_QUEEN,
                    arg: 0,
                    frames: Vec::new(),
                    after: String::new(),
                });
            }
        }
        let _drop_queen = QueenDrop(&self.decoder);

        let mut packet = Packet {
            op: 1,
            seq: SLOT_QUEEN,
            arg: 1,
            frames: init_frames,
            after: init_after,
        };
        let mut latest_png = initial_png.map(|b| b.to_vec());
        let mut separate = true;
        let mut has_text = !reply_text.is_empty();
        let mut ledger = Vec::new();

        for _ in 0..14 {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let reply = self.decoder.read_op(&packet, |ev| match ev {
                StreamEvent::Text(piece) => {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if separate && piece.trim().is_empty() {
                        return;
                    }
                    if separate && has_text {
                        reply_text.push_str("\n\n");
                        sink.on_text("\n\n");
                    }
                    separate = false;
                    if !piece.trim().is_empty() {
                        has_text = true;
                    }
                    reply_text.push_str(piece);
                    sink.on_text(piece);
                }
                StreamEvent::Stage(tokens, stage) => {
                    let st = format!("queen:{stage}");
                    sink.on_stage(tokens, Some(&st));
                }
                StreamEvent::First(_) => {}
            })?;
            sink.on_stage(0, None);

            let mut metrics = match reply {
                OpReply::Decoded(m) => m,
                OpReply::Full { .. } => {
                    rt.error = Some("蜂后上下文已满，已暂停。".into());
                    break;
                }
                _ => break,
            };
            let kind = metrics.kind.clone();
            let call_body = metrics.call.clone();
            let open_tag = metrics.open_tag.clone();
            metrics.slot = Some("queen".into());
            if kind == "FULL" || kind == "LIMIT" {
                rt.decoding.push(metrics);
                rt.error = Some("蜂后上下文已满，已暂停。".into());
                break;
            }
            usage.input_tokens += metrics.input_tokens;
            usage.output_tokens += metrics.output_tokens;
            usage.reasoning_tokens += metrics.thought_tokens;

            if (kind == "STOP" || kind == "END") && !cancel.load(Ordering::Relaxed) && self.has_steers() {
                rt.decoding.push(metrics);
                let steers = self.drain_steers();
                for s in &steers {
                    let label = if s.text.is_empty() {
                        "[语音插话]"
                    } else {
                        &s.text
                    };
                    sink.on_steer_recorded(label, reply_text.len(), s.at, None);
                }
                if self.tape_keep > 0 {
                    self.prune_slot_images(SLOT_QUEEN, 1, rt);
                }
                let mut frames = Vec::new();
                let mut prefix = format!("{}{TURN_SEP}{OPEN_USER_HEADER}", close_open_tag(&open_tag));
                let fresh_png = self
                    .state
                    .lock()
                    .unwrap()
                    .latest_live_frame
                    .as_ref()
                    .map(|f| f.png.clone())
                    .or_else(|| latest_png.clone());
                if let Some(png) = fresh_png {
                    frames.push(MediaFrame {
                        kind: MEDIA_IMAGE,
                        text: format!("{prefix}[当前最新画面]\n"),
                        media: png,
                    });
                    prefix = "\n".to_string();
                }
                let mut texts = Vec::new();
                for s in &steers {
                    if let Some(ref wav) = s.audio_wav {
                        if self.capabilities.audio {
                            frames.push(MediaFrame {
                                kind: MEDIA_AUDIO_BUF,
                                text: prefix,
                                media: wav.clone(),
                            });
                            prefix = "\n".to_string();
                        }
                    }
                    if !s.text.is_empty() {
                        texts.push(format!("[实时补充] {}", literal(&s.text)));
                    }
                }
                let body = if texts.is_empty() {
                    "[实时语音补充]".to_string()
                } else {
                    texts.join("\n")
                };
                packet = Packet {
                    op: 2,
                    seq: SLOT_QUEEN,
                    arg: 1,
                    frames,
                    after: format!("{prefix}{body}{}", assistant_start(queen_fast)),
                };
                separate = true;
                sink.on_turn_metrics(rt);
                continue;
            }

            if cancel.load(Ordering::Relaxed) || kind == "END" || kind == "STOP" {
                rt.decoding.push(metrics);
                break;
            }
            if kind == "PARTIAL" {
                rt.decoding.push(metrics);
                rt.error = Some("蜂后决策在完成前中断。".into());
                break;
            }

            let parsed = if kind != "CALL" {
                Err("Incomplete Queen call.".to_string())
            } else {
                parse_call(call_body.as_deref().unwrap_or(""), &queen_tools)
            };
            let parsed = match parsed {
                Ok(p) => {
                    rt.decoding.push(metrics);
                    p
                }
                Err(e) => {
                    metrics.error = Some("invalid_call".into());
                    rt.decoding.push(metrics);
                    let obs_close = if kind == "CALL" {
                        ""
                    } else {
                        close_open_tag(&open_tag)
                    };
                    packet = observation_packet(
                        SLOT_QUEEN,
                        &ToolFeedback::error(&e),
                        queen_fast,
                        "tool",
                        &[],
                        obs_close,
                    );
                    separate = true;
                    continue;
                }
            };

            if parsed.name == "annotate" {
                let fb = match sink.dispatch_tool("annotate", parsed.args, reply_text.len()) {
                    Ok(fb) => fb,
                    Err(e) => ToolFeedback::error(&e),
                };
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                packet = observation_packet(SLOT_QUEEN, &fb, queen_fast, "annotate", &[], "");
                separate = true;
                continue;
            }

            let sub_goal = parsed
                .args
                .get("goal")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if sub_goal.is_empty() {
                packet = observation_packet(
                    SLOT_QUEEN,
                    &ToolFeedback::error("goal_required"),
                    queen_fast,
                    "delegate",
                    &[],
                    "",
                );
                separate = true;
                continue;
            }

            let (worker_summary, worker_png) = self.run_worker_subtask(
                &sub_goal,
                latest_png.as_deref(),
                cancel,
                sink,
                reply_text.len(),
                usage,
                rt,
            )?;
            if let Some(png) = worker_png {
                latest_png = Some(png);
            }
            ledger.push(format!("{sub_goal} -> {worker_summary}"));
            if cancel.load(Ordering::Relaxed) {
                break;
            }

            if self.tape_keep > 0 {
                self.prune_slot_images(SLOT_QUEEN, 1, rt);
            }
            let pending_steers = self.drain_steers();
            for s in &pending_steers {
                let label = if s.text.is_empty() {
                    "[语音插话]"
                } else {
                    &s.text
                };
                sink.on_steer_recorded(label, reply_text.len(), s.at, None);
            }
            let mut report_fb = ToolFeedback {
                texts: vec![json!({ "workerReport": worker_summary }).to_string()],
                images: Vec::new(),
            };
            if let Some(ref png) = latest_png {
                report_fb.images.push(png.clone());
            }
            packet = observation_packet(
                SLOT_QUEEN,
                &report_fb,
                queen_fast,
                "delegate",
                &pending_steers,
                "",
            );
            separate = true;
            sink.on_turn_metrics(rt);
        }

        Ok((ledger, latest_png))
    }
}
