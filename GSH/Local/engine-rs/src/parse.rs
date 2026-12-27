//! Gemma-4 canonical tool-call parser, JSON fallback, natural alias normalization,
//! schema coercion, and prompt escaping (1:1 parity with GSH/Local/live.mjs).
use serde_json::{Map, Number, Value};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedCall {
    pub name: String,
    pub args: Map<String, Value>,
}

/// Prevent untrusted observations/prompts from breaking Gemma-4 `<|...|>` delimiters.
pub fn literal(s: &str) -> String {
    s.replace("<|", "＜|").replace("|>", "|＞")
}

/// Close an interrupted Gemma-4 `<|channel>thought` or `<|tool_call>` block cleanly.
pub fn close_open_tag(open_tag: &str) -> &'static str {
    match open_tag {
        "think" => "\n<channel|>\n",
        "call" => "<tool_call|>\n",
        _ => "",
    }
}

struct Cursor<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Cursor<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.i += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.rest().starts_with("<|\"|>") {
            self.i += 5;
            let Some(rel) = self.rest().find("<|\"|>") else {
                return Err("Unterminated Gemma string literal.".into());
            };
            let val = self.rest()[..rel].to_string();
            self.i += rel + 5;
            return Ok(val);
        }
        if self.peek() == Some('"') {
            self.i += 1;
            let mut out = String::new();
            while let Some(ch) = self.peek() {
                if ch == '\\' {
                    self.i += 1;
                    let Some(esc) = self.peek() else {
                        return Err("Unterminated quoted string.".into());
                    };
                    self.i += esc.len_utf8();
                    if esc == 'u' {
                        let rest = self.rest();
                        if rest.len() >= 4 && rest.as_bytes()[..4].iter().all(|b| b.is_ascii_hexdigit()) {
                            let hex = &rest[..4];
                            if let Ok(code) = u16::from_str_radix(hex, 16) {
                                self.i += 4;
                                // Handle UTF-16 surrogate pair if followed by \uXXXX.
                                if (0xD800..=0xDBFF).contains(&code)
                                    && self.rest().starts_with("\\u")
                                    && self.rest().len() >= 6
                                    && self.rest().as_bytes()[2..6].iter().all(|b| b.is_ascii_hexdigit())
                                {
                                    if let Ok(low) = u16::from_str_radix(&self.rest()[2..6], 16) {
                                        if (0xDC00..=0xDFFF).contains(&low) {
                                            let cp = 0x10000
                                                + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                            if let Some(c) = char::from_u32(cp) {
                                                self.i += 6;
                                                out.push(c);
                                                continue;
                                            }
                                        }
                                    }
                                }
                                if let Some(c) = char::from_u32(code as u32) {
                                    out.push(c);
                                    continue;
                                }
                            }
                        }
                    }
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '\'' => out.push('\''),
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                    continue;
                }
                if ch == '"' {
                    self.i += 1;
                    return Ok(out);
                }
                out.push(ch);
                self.i += ch.len_utf8();
            }
            return Err("Unterminated quoted string.".into());
        }
        Err("Expected string.".into())
    }

    fn parse_value(&mut self) -> Result<Value, String> {
        self.skip_ws();
        if self.i >= self.s.len() {
            return Err("Unexpected end of arguments.".into());
        }
        if self.rest().starts_with("<|\"|>") || self.peek() == Some('"') {
            return Ok(Value::String(self.parse_string()?));
        }
        if self.peek() == Some('{') {
            return Ok(Value::Object(self.parse_object()?));
        }
        if self.peek() == Some('[') {
            return Ok(Value::Array(self.parse_array()?));
        }
        let start = self.i;
        while let Some(c) = self.peek() {
            if c == ',' || c == '}' || c == ']' || c.is_whitespace() {
                break;
            }
            self.i += c.len_utf8();
        }
        let tok = &self.s[start..self.i];
        match tok {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            "null" => Ok(Value::Null),
            "" => Err("Invalid token in Gemma call.".into()),
            _ => {
                if let Some(num) = parse_js_number(tok) {
                    Ok(Value::Number(num))
                } else {
                    Ok(Value::String(tok.to_string()))
                }
            }
        }
    }

    fn parse_array(&mut self) -> Result<Vec<Value>, String> {
        self.i += 1; // '['
        let mut arr = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.i += 1;
            return Ok(arr);
        }
        loop {
            arr.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.i += 1;
                    self.skip_ws();
                    if self.peek() == Some(']') {
                        self.i += 1;
                        return Ok(arr);
                    }
                }
                Some(']') => {
                    self.i += 1;
                    return Ok(arr);
                }
                _ => return Err("Expected , or ] in array.".into()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<Map<String, Value>, String> {
        self.i += 1; // '{'
        let mut obj = Map::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.i += 1;
            return Ok(obj);
        }
        loop {
            self.skip_ws();
            let key = if self.rest().starts_with("<|\"|>") || self.peek() == Some('"') {
                self.parse_string()?
            } else {
                let start = self.i;
                while let Some(c) = self.peek() {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-' {
                        self.i += c.len_utf8();
                    } else {
                        break;
                    }
                }
                self.s[start..self.i].to_string()
            };
            if key.is_empty() {
                return Err("Expected argument key.".into());
            }
            self.skip_ws();
            if self.peek() != Some(':') {
                return Err(format!("Expected : after key {key}"));
            }
            self.i += 1;
            let val = self.parse_value()?;
            obj.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.i += 1;
                    self.skip_ws();
                    if self.peek() == Some('}') {
                        self.i += 1;
                        return Ok(obj);
                    }
                }
                Some('}') => {
                    self.i += 1;
                    return Ok(obj);
                }
                _ => return Err("Expected , or } in object.".into()),
            }
        }
    }
}

fn is_numeric_literal(tok: &str) -> bool {
    let bytes = tok.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == int_start {
        return false;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return false;
        }
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == bytes.len()
}

fn parse_js_number(tok: &str) -> Option<Number> {
    if !is_numeric_literal(tok) {
        return None;
    }
    let clean = tok.strip_prefix('+').unwrap_or(tok);
    if !clean.contains('.') && !clean.contains('e') && !clean.contains('E') {
        if let Ok(iv) = clean.parse::<i64>() {
            return Some(Number::from(iv));
        }
    }
    let fv: f64 = clean.parse().ok()?;
    if !fv.is_finite() {
        return None;
    }
    if fv.fract() == 0.0 && fv >= (i64::MIN as f64) && fv <= (i64::MAX as f64) {
        Some(Number::from(fv as i64))
    } else {
        Number::from_f64(fv)
    }
}

/// Parse Gemma-4 canonical `call:NAME{k:<|"|>v<|"|>,n:1,arr:[...]}` or bare `call:NAME`.
pub fn parse_gemma_call(body: &str) -> Result<Option<ParsedCall>, String> {
    let s = body.trim();
    let Some(rest) = s.strip_prefix("call:") else {
        return Ok(None);
    };
    let name_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'.' || *b == b'-')
        .count();
    if name_len == 0 {
        return Ok(None);
    }
    let name = rest[..name_len].to_string();
    let after_name = &rest[name_len..];
    let after_ws = after_name.trim_start();
    if after_ws.is_empty() {
        return Ok(Some(ParsedCall { name, args: Map::new() }));
    }
    if !after_ws.starts_with('{') {
        return Ok(None);
    }
    let mut cur = Cursor { s: after_ws, i: 0 };
    let args = cur.parse_object()?;
    cur.skip_ws();
    if cur.i != cur.s.len() {
        return Err("Trailing tokens in Gemma tool call.".into());
    }
    Ok(Some(ParsedCall { name, args }))
}

struct ResolvedTool {
    tool: String,
    field: Option<&'static str>,
    op: Option<String>,
}

fn schema_enum(schema: &Value, field: &str) -> Vec<String> {
    schema["properties"][field]["enum"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_tool(name: &str, tools: &HashMap<String, Value>) -> Result<ResolvedTool, String> {
    if tools.contains_key(name) {
        return Ok(ResolvedTool {
            tool: name.to_string(),
            field: None,
            op: None,
        });
    }
    let mut matches = Vec::new();
    for (tool, field) in [("vision", "action"), ("gsh", "op")] {
        if let Some(schema) = tools.get(tool) {
            for op in schema_enum(schema, field) {
                if name == op || name == format!("{tool}.{op}") {
                    matches.push(ResolvedTool {
                        tool: tool.to_string(),
                        field: Some(field),
                        op: Some(op),
                    });
                }
            }
        }
    }
    if matches.len() == 1 {
        return Ok(matches.remove(0));
    }
    let mut names: Vec<&str> = tools.keys().map(String::as_str).collect();
    names.sort_unstable();
    Err(format!("Unknown tool {name}. Available: {}", names.join(", ")))
}

fn gsh_op_alias(op: &str) -> Option<&'static str> {
    match op {
        "click" | "tap" | "push" => Some("press"),
        "type" | "fill" | "input" | "write" => Some("set"),
        "toggle" | "tick" => Some("check"),
        _ => None,
    }
}

fn coerce_int(v: &Value) -> Value {
    const MAX_SAFE_INT: f64 = 9_007_199_254_740_991.0;
    match v {
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                v.clone()
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() {
                    let r = js_math_round(f);
                    if r.abs() <= MAX_SAFE_INT {
                        return Value::Number(Number::from(r as i64));
                    }
                }
                v.clone()
            } else {
                v.clone()
            }
        }
        Value::String(s) => {
            let t = s.trim();
            if is_plain_decimal(t) {
                if let Ok(f) = t.parse::<f64>() {
                    if f.is_finite() {
                        let r = js_math_round(f);
                        if r.abs() <= MAX_SAFE_INT {
                            return Value::Number(Number::from(r as i64));
                        }
                    }
                }
            }
            v.clone()
        }
        _ => v.clone(),
    }
}

/// Match JS `Math.round` (ties toward +infinity) for parity with `live.mjs`.
fn js_math_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn is_plain_decimal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return false;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let fstart = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == fstart {
            return false;
        }
    }
    i == b.len()
}

/// Parse a model tool call (Gemma-4 canonical or JSON fallback), apply alias normalization,
/// and coerce scalar/array fields against the MCP JSON schema.
pub fn parse_call(body: &str, tools: &HashMap<String, Value>) -> Result<ParsedCall, String> {
    let trimmed = body.trim_start();
    let (raw_name, mut args) = if trimmed.starts_with("call:") {
        match parse_gemma_call(trimmed)? {
            Some(c) => (c.name, c.args),
            None => return Err("Expected call:NAME{...} or JSON tool call.".into()),
        }
    } else if trimmed.starts_with('{') {
        let o: Value = serde_json::from_str(trimmed).map_err(|e| e.to_string())?;
        // Flat JSON calls can use "tool" alongside a control's own "name".
        let field = if o.get("tool").is_some() { "tool" } else { "name" };
        let name = o[field].as_str().ok_or("Missing tool name in JSON call.")?.to_owned();
        let mut fields = o.as_object().unwrap().clone();
        fields.remove(field);
        let raw_args = if let Some(v) = fields.remove("arguments").or_else(|| fields.remove("args")) {
            if !fields.is_empty() {
                return Err("Put all parameters inside arguments.".into());
            }
            v
        } else {
            Value::Object(fields)
        };
        let args_val = if let Value::String(s) = raw_args {
            serde_json::from_str::<Value>(&s).map_err(|e| e.to_string())?
        } else {
            raw_args
        };
        let Value::Object(map) = args_val else {
            return Err("Expected an argument object.".into());
        };
        (name, map)
    } else {
        return Err("Expected call:NAME{...} or JSON tool call.".into());
    };

    let mut target = resolve_tool(&raw_name, tools)?;

    if let (Some(field), Some(op)) = (target.field, target.op.as_ref()) {
        if let Some(schema) = tools.get(&target.tool) {
            let valid_ops = schema_enum(schema, field);
            if let Some(existing) = args.get(field).and_then(Value::as_str) {
                if existing != op && valid_ops.iter().any(|v| v == existing) {
                    return Err("Conflicting operation names".into());
                }
            }
        }
        args.insert(field.to_string(), Value::String(op.clone()));
    }

    let key = match target.tool.as_str() {
        "vision" => Some("action"),
        "gsh" => Some("op"),
        _ => None,
    };
    if let Some(k) = key {
        if let Some(val_str) = args.get(k).and_then(Value::as_str).map(str::to_owned) {
            let valid = tools
                .get(&target.tool)
                .map(|s| schema_enum(s, k))
                .unwrap_or_default();
            if tools.contains_key(&val_str) && !valid.iter().any(|v| v == &val_str) {
                target = ResolvedTool {
                    tool: val_str,
                    field: None,
                    op: None,
                };
                args.remove(k);
            }
        }
    }

    if target.tool == "gsh" && !args.contains_key("op") {
        if let Some(act) = args.get("action").and_then(Value::as_str).map(str::to_owned) {
            let valid_ops = tools
                .get("gsh")
                .map(|s| schema_enum(s, "op"))
                .unwrap_or_default();
            if valid_ops.iter().any(|v| v == &act) || gsh_op_alias(&act).is_some() {
                args.insert("op".into(), Value::String(act));
                args.remove("action");
            }
        }
    } else if target.tool == "vision" {
        if !args.contains_key("action") {
            if let Some(op) = args.get("op").and_then(Value::as_str).map(str::to_owned) {
                let valid_actions = tools
                    .get("vision")
                    .map(|s| schema_enum(s, "action"))
                    .unwrap_or_default();
                if valid_actions.iter().any(|v| v == &op) {
                    args.insert("action".into(), Value::String(op));
                    args.remove("op");
                }
            }
        }
        if args.contains_key("url") {
            let act = args
                .get("action")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if act.is_empty()
                || matches!(
                    act.as_str(),
                    "open" | "navigate" | "visit" | "goto" | "browse" | "load" | "web" | "connect"
                )
            {
                args.insert("action".into(), Value::String("browser".into()));
            } else if act != "browser" {
                args.remove("url");
            }
        }
    }

    if target.tool == "gsh" {
        if !args.contains_key("op") && args.contains_key("checked") {
            args.insert("op".into(), Value::String("check".into()));
        }
        if let Some(op) = args.get("op").and_then(Value::as_str) {
            if let Some(mapped) = gsh_op_alias(op) {
                args.insert("op".into(), Value::String(mapped.to_string()));
            }
        }
        if args.get("op").and_then(Value::as_str) == Some("set") && !args.contains_key("text") {
            if let Some(val) = args.remove("value") {
                args.insert("text".into(), val);
            }
        }
        let gsh_op = args.get("op").and_then(Value::as_str).unwrap_or("").to_string();
        if !["name", "contains", "ref"].iter().any(|k| args.contains_key(*k)) {
            for alias in ["target", "element", "label"] {
                if let Some(v) = args.get(alias).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    let field = if v.starts_with('@') { "ref" } else { "name" };
                    args.insert(field.into(), v.into());
                    break;
                }
            }
        }
        if gsh_op != "set" {
            if let Some(txt) = args.remove("text") {
                if !args.contains_key("name") && !args.contains_key("contains") && !args.contains_key("ref") {
                    if let Some(s) = txt.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        args.insert("name".into(), Value::String(s.to_string()));
                    }
                }
            }
        }
        if gsh_op != "read" {
            args.remove("mode");
            args.remove("limit");
            args.remove("within");
        }
        if let Some(ref_str) = args.get("ref").and_then(Value::as_str).map(str::trim).map(str::to_owned) {
            let looks_like_ref = (ref_str.starts_with('@') && ref_str.len() >= 2)
                || (ref_str.starts_with('e')
                    && ref_str.len() >= 2
                    && ref_str[1..].bytes().all(|b| b.is_ascii_digit()));
            let supports_direct_ref = matches!(gsh_op.as_str(), "press" | "set" | "center");
            if supports_direct_ref && looks_like_ref {
                args.remove("name");
                args.remove("contains");
                args.remove("role");
            } else if looks_like_ref && !args.contains_key("name") && !args.contains_key("contains") {
                return Err(format!("Use name for {gsh_op}; ref supports press, set or center."));
            } else {
                args.remove("ref");
                if !args.contains_key("name") && !args.contains_key("contains") && !ref_str.is_empty() && !looks_like_ref {
                    args.insert("name".into(), Value::String(ref_str));
                }
            }
        }
        if args.contains_key("name") && args.contains_key("contains") {
            args.remove("contains");
        }
        if gsh_op == "check" {
            if !args.contains_key("name") {
                if let Some(c) = args.remove("contains") {
                    args.insert("name".into(), c);
                }
            }
            if !args.contains_key("ref")
                && !args.contains_key("role")
                && (args.contains_key("name") || args.contains_key("contains"))
            {
                args.insert("role".into(), Value::String("AXCheckBox".into()));
            }
            if !args.contains_key("checked") {
                args.insert("checked".into(), Value::Bool(true));
            }
        }
        if gsh_op == "read" {
            if !args.contains_key("contains") {
                if let Some(n) = args.remove("name") {
                    args.insert("contains".into(), n);
                }
            } else {
                args.remove("name");
            }
            if !args.contains_key("mode") {
                args.insert("mode".into(), Value::String("text".into()));
            }
            if !args.contains_key("as") {
                args.insert("as".into(), Value::String("text".into()));
            }
        }
        for extra in ["target", "element", "label", "description", "reason"] {
            args.remove(extra);
        }
    } else if target.tool == "screen" {
        args.retain(|_, v| !v.is_null());
        for (target_key, aliases) in [
            ("x", &["fromX", "from_x", "startX", "start_x", "x1"][..]),
            ("y", &["fromY", "from_y", "startY", "start_y", "y1"][..]),
            ("toX", &["to_x", "endX", "end_x", "x2"][..]),
            ("toY", &["to_y", "endY", "end_y", "y2"][..]),
            ("durationMs", &["duration_ms", "duration"][..]),
        ] {
            if !args.contains_key(target_key) {
                for alias in aliases {
                    if let Some(v) = args.remove(*alias) {
                        args.insert(target_key.into(), v);
                        break;
                    }
                }
            }
            for alias in aliases {
                args.remove(*alias);
            }
        }
        // The model sometimes emits the outer wait spelling inside an
        // event list. Only a standalone wait has an unambiguous meaning.
        if let Some(events) = args.get_mut("actions").and_then(Value::as_array_mut) {
            for event in events {
                if let Some(obj) = event.as_object_mut().filter(|o| o.len() == 1) {
                    if let Some(ms) = obj.remove("waitMs") {
                        obj.insert("op".into(), Value::String("wait".into()));
                        obj.insert("ms".into(), ms);
                    }
                }
            }
        }
        let mut action = String::new();
        for field in ["action", "op", "type"] {
            if let Some(v) = args.remove(field) {
                let op = v.as_str().ok_or("Expected a screen action name.")?
                    .trim().to_ascii_lowercase().replace(['_', '-', ' '], "");
                if !action.is_empty() && action != op {
                    return Err("Conflicting screen actions.".into());
                }
                action = op;
            }
        }
        let point = args.contains_key("x") && args.contains_key("y");
        let drag = args.contains_key("toX") && args.contains_key("toY");
        if action == "wait" {
            // vision and gsh use ms, while screen uses waitMs.
            for alias in ["ms", "wait_ms", "durationMs"] {
                if let Some(v) = args.remove(alias) {
                    if args.get("waitMs").is_some_and(|old| coerce_int(old) != coerce_int(&v)) {
                        return Err("Conflicting wait durations. Use waitMs in milliseconds.".into());
                    }
                    args.insert("waitMs".into(), v);
                }
            }
            if !args.contains_key("waitMs") {
                return Err("For screen wait specify waitMs in milliseconds. Use {} for an immediate screenshot.".into());
            }
        }
        // A page key and a wheel delta have different units.
        let page_key = |s: &str| match s.trim().to_ascii_lowercase().replace(['_', '-', ' '], "").as_str() {
            "pagedown" | "pgdn" => Some("pagedown"),
            "pageup" | "pgup" => Some("pageup"),
            _ => None,
        };
        if let Some(key) = args.get("key").and_then(Value::as_str).and_then(page_key) {
            args.insert("key".into(), key.into());
        }
        if let Some(key) = page_key(&action) {
            if point || args.get("key").is_some_and(|k| k != key) {
                return Err("Use key:pageup or key:pagedown without click coordinates.".into());
            }
            args.insert("key".into(), key.into());
            action = "key".into();
        }
        if args.remove("button").is_some_and(|v| v != "left" || !point)
            || args.remove("dx").is_some_and(|v| coerce_int(&v) != 0)
        {
            return Err("Use x,y for a left click or dy for vertical scrolling.".into());
        }
        let mut direction = match action.as_str() {
            "scrollup" => Some("up"),
            "scrolldown" => Some("down"),
            _ => None,
        };
        let mut amount = args.remove("dy");
        for field in ["direction", "scroll_direction", "scroll_up", "scrollUp", "scroll_down", "scrollDown",
                      "scroll", "deltaY", "delta_y", "scrollY", "scroll_y", "delta", "distance", "pixels",
                      "scroll_amount", "amount"] {
            let Some(v) = args.remove(field) else { continue };
            let mut magnitude = true;
            let dir = match field {
                "scroll_up" | "scrollUp" => Some("up"),
                "scroll_down" | "scrollDown" => Some("down"),
                "direction" | "scroll_direction" | "scroll" => {
                    match v.as_str().unwrap_or("").trim().to_ascii_lowercase().as_str() {
                        "up" => { magnitude = false; Some("up") }
                        "down" => { magnitude = false; Some("down") }
                        _ if field == "scroll" => None,
                        _ => return Err("Use up or down for vertical scrolling.".into()),
                    }
                }
                _ => None,
            };
            if let Some(dir) = dir {
                if direction.replace(dir).is_some_and(|old| old != dir) {
                    return Err("Conflicting scroll directions.".into());
                }
                if v == true { magnitude = false; }
            }
            if magnitude {
                let value = coerce_int(&v);
                if amount.as_ref().is_some_and(|old| coerce_int(old) != value) {
                    return Err("Conflicting scroll distances.".into());
                }
                amount = Some(value);
            }
        }
        if amount.is_some() || direction.is_some() {
            let n = coerce_int(&amount.unwrap_or(500.into())).as_i64()
                .filter(|n| *n != 0 && *n != i64::MIN)
                .ok_or("Use a nonzero integer dy for scrolling.")?;
            let dy = match direction {
                Some("up") => -n.abs(),
                Some("down") => n.abs(),
                _ => n,
            };
            args.insert("dy".into(), dy.into());
        }
        if args.remove("drag").is_some_and(|v| v != false) && !drag {
            return Err("Drag requires x,y,toX,toY.".into());
        }
        let explicit_click = matches!(action.as_str(), "click" | "leftclick" | "tap");
        if let Some(k) = args.get("key").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()) {
            // In a bare click, "left" names the mouse button. After typing it moves the caret.
            if matches!(k.as_str(), "click" | "press" | "tap" | "mouse")
                || ((explicit_click || point) && k == "left" && !args.contains_key("text"))
            {
                if !point { return Err("Click requires x,y.".into()); }
                args.remove("key");
            }
        }
        let has_input = ["x", "y", "toX", "toY", "dy", "text", "key"].iter().any(|k| args.contains_key(*k));
        let valid = match action.as_str() {
            "" => true,
            _ if explicit_click => point && !drag && !args.contains_key("dy"),
            "drag" => point && drag,
            "scroll" | "scrollup" | "scrolldown" | "wheel" => args.contains_key("dy"),
            "type" | "input" | "write" | "text" => args.contains_key("text"),
            "press" | "keypress" | "key" | "hotkey" => args.contains_key("key"),
            "wait" if has_input => return Err("For a wait alone use waitMs only. For a delay after input omit action:wait.".into()),
            "wait" => true,
            "view" | "capture" | "screenshot" | "observe" => !has_input,
            _ => false,
        };
        if !valid {
            return Err(format!("Invalid screen action {action}. Use {{}} for a screenshot, x,y to click, x,y,toX,toY to drag, dy to scroll, text to type or key to press."));
        }
        for extra in ["reason", "description"] {
            args.remove(extra);
        }
        if let Some(f) = args.get("filter") {
            let empty_filter = f.as_object().is_some_and(Map::is_empty) || f.is_null();
            if empty_filter {
                args.remove("filter");
            } else if !args.contains_key("feedback") {
                args.insert("feedback".into(), Value::String("both".into()));
            }
        }
    } else if target.tool == "annotate" {
        if args.get("clear").and_then(Value::as_bool) == Some(true)
            && args
                .get("marks")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
        {
            args.retain(|k, _| k == "clear");
        }
        if !args.contains_key("marks") && args.get("clear").and_then(Value::as_bool) != Some(true) {
            let has_mark_field = ["type", "kind", "label", "text", "message", "content", "question", "reply", "options", "choices"]
                .iter()
                .any(|k| args.contains_key(*k));
            if has_mark_field {
                let mut m = Map::new();
                for k in [
                    "type", "kind", "x", "y", "width", "height", "w", "h", "toX", "toY", "radius",
                    "title", "label", "text", "message", "content", "body", "question", "reply", "answer",
                    "options", "choices", "buttons", "position", "pos", "voiceHint", "badge", "color", "fill",
                ] {
                    if let Some(v) = args.remove(k) {
                        m.insert(k.into(), v);
                    }
                }
                if !m.contains_key("type") && !m.contains_key("kind") {
                    if m.contains_key("question") || m.contains_key("options") || m.contains_key("choices") {
                        m.insert("type".into(), Value::String("question".into()));
                    } else if m.contains_key("reply") || m.contains_key("answer") || m.contains_key("message") {
                        m.insert("type".into(), Value::String("reply".into()));
                    }
                }
                args.insert("marks".into(), Value::Array(vec![Value::Object(m)]));
            }
        }
        if let Some(marks) = args.get_mut("marks") {
            if marks.is_object() {
                let single = marks.clone();
                *marks = Value::Array(vec![single]);
            }
            if let Some(arr) = marks.as_array_mut() {
                for item in arr.iter_mut() {
                    let Some(obj) = item.as_object_mut() else {
                        continue;
                    };
                    if !obj.contains_key("type") {
                        if let Some(k) = obj.remove("kind") {
                            obj.insert("type".into(), k);
                        }
                    } else {
                        obj.remove("kind");
                    }
                    if let Some(t) = obj.get("type").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()) {
                        let mapped = match t.as_str() {
                            "ask" | "prompt" | "confirm" => Some("question"),
                            "card" | "answer" | "message" | "toast" => Some("reply"),
                            "rect" | "highlight" => Some("box"),
                            "ring" => Some("circle"),
                            "step" => Some("pin"),
                            "dot" | "cursor" => Some("pulse"),
                            _ => None,
                        };
                        if let Some(m) = mapped {
                            obj.insert("type".into(), Value::String(m.into()));
                        }
                    }
                    if !obj.contains_key("label") && !obj.contains_key("text") {
                        for alias in ["message", "content", "body", "question", "reply", "answer"] {
                            if let Some(v) = obj.remove(alias) {
                                obj.insert("label".into(), v);
                                break;
                            }
                        }
                    }
                    for alias in ["message", "content", "body", "question", "reply", "answer", "reason"] {
                        obj.remove(alias);
                    }
                    if !obj.contains_key("options") {
                        for alias in ["choices", "buttons"] {
                            if let Some(v) = obj.remove(alias) {
                                obj.insert("options".into(), v);
                                break;
                            }
                        }
                    }
                    obj.remove("choices");
                    obj.remove("buttons");
                    if let Some(opt) = obj.get_mut("options") {
                        if let Some(s) = opt.as_str() {
                            *opt = Value::Array(vec![Value::String(s.to_string())]);
                        }
                    }
                    if !obj.contains_key("position") {
                        if let Some(p) = obj.remove("pos") {
                            obj.insert("position".into(), p);
                        }
                    }
                    obj.remove("pos");
                    if !obj.contains_key("width") {
                        if let Some(w) = obj.remove("w") {
                            obj.insert("width".into(), w);
                        }
                    }
                    obj.remove("w");
                    if !obj.contains_key("height") {
                        if let Some(h) = obj.remove("h") {
                            obj.insert("height".into(), h);
                        }
                    }
                    obj.remove("h");
                    let is_card = matches!(
                        obj.get("type").and_then(Value::as_str),
                        Some("reply" | "question")
                    );
                    if !is_card {
                        obj.remove("options");
                        obj.remove("position");
                        obj.remove("voiceHint");
                    } else if obj
                        .get("options")
                        .and_then(Value::as_array)
                        .is_some_and(Vec::is_empty)
                    {
                        obj.remove("options");
                    }
                    obj.retain(|_, v| !v.is_null());
                }
            }
        }
        args.remove("reason");
    }

    args.retain(|_, v| !v.is_null());

    if let Some(schema) = tools.get(&target.tool) {
        let props = &schema["properties"];
        let keys: Vec<String> = args.keys().cloned().collect();
        for k in keys {
            let prop = &props[&k];
            let ptype = prop["type"].as_str();
            if ptype == Some("integer") {
                if let Some(val) = args.get(&k) {
                    let coerced = coerce_int(val);
                    args.insert(k.clone(), coerced);
                }
            } else if ptype == Some("boolean") {
                if let Some(val) = args.get(&k) {
                    if let Some(s) = val.as_str() {
                        let lower = s.trim().to_ascii_lowercase();
                        if matches!(lower.as_str(), "true" | "1" | "yes") {
                            args.insert(k.clone(), Value::Bool(true));
                        } else if matches!(lower.as_str(), "false" | "0" | "no") {
                            args.insert(k.clone(), Value::Bool(false));
                        } else if target.tool == "vision" && k == "document" && !lower.is_empty() {
                            args.insert(k.clone(), Value::Bool(true));
                        }
                    } else if let Some(n) = val.as_i64() {
                        if n == 0 || n == 1 {
                            args.insert(k.clone(), Value::Bool(n == 1));
                        }
                    }
                }
            } else if ptype == Some("array") {
                if let Some(val) = args.get(&k) {
                    if val.is_object() {
                        let wrapped = Value::Array(vec![val.clone()]);
                        args.insert(k.clone(), wrapped);
                    }
                }
                if let Some(item_props) = prop["items"]["properties"].as_object() {
                    if let Some(Value::Array(items)) = args.get_mut(&k) {
                        for item in items.iter_mut() {
                            if let Value::Object(obj) = item {
                                let ikeys: Vec<String> = obj.keys().cloned().collect();
                                for ik in ikeys {
                                    if item_props
                                        .get(&ik)
                                        .and_then(|p| p["type"].as_str())
                                        == Some("integer")
                                    {
                                        if let Some(iv) = obj.get(&ik) {
                                            let c = coerce_int(iv);
                                            obj.insert(ik, c);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Catch incomplete targets where the model can still repair the call.
    // Guessing here could type into a different window or control.
    let named = |key: &str| args.get(key).and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    match target.tool.as_str() {
        "vision" if args.get("action").is_some_and(|v| v == "connect")
            && !named("app") && !named("display") && !args.contains_key("pid")
            && !args.contains_key("window") => {
            return Err("connect needs app, window or pid. Use view to inspect the current window.".into());
        }
        "gsh" if matches!(args.get("op").and_then(Value::as_str), Some("press" | "set"))
            && !named("name") && !named("contains") && !named("ref") => {
            return Err("Missing target. Supply a current control ref or unique name from vision elements. For focused text input use screen with text.".into());
        }
        "screen" if (args.contains_key("toX") || args.contains_key("toY"))
            && (args.contains_key("text") || args.contains_key("key")) => {
            return Err("toX and toY end a drag. To type at a point use x, y and text. An optional key runs after text.".into());
        }
        _ => {}
    }

    Ok(ParsedCall {
        name: target.tool,
        args,
    })
}
