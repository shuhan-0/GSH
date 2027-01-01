//! Unified normalized screenshot interaction compiler and click-through annotation compiler
//! Stateful single-window events are compiled in client/actions.rs.
use serde_json::{json, Map, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct CoreError {
    pub code: String,
    pub hint: Option<String>,
}

impl CoreError {
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            hint: None,
        }
    }

    pub fn with_hint(code: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            hint: Some(hint.into()),
        }
    }
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.code)
    }
}

impl std::error::Error for CoreError {}

#[derive(Clone, Debug)]
pub struct FrameMeta {
    pub image_id: String,
    pub size: [f64; 2],
    pub pixels: [f64; 4],
    pub image_size: [u32; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScreenPlan {
    pub action_count: usize,
    pub steps: Vec<Value>,
    pub last_click_point: Option<[i64; 2]>,
}

/// Single actions and array entries share the raw event vocabulary.
/// Closed-loop operations such as look are advertised separately.
pub(crate) fn action_tool(name: &str, description: &str, action: Value, options: Value) -> Value {
    let mut props = action.as_object().unwrap().clone();
    props.extend(options.as_object().unwrap().clone());
    props.insert("actions".into(), json!({
        "type":"array","minItems":1,"maxItems":256,
        "description":"Ordered operations instead of a single op. Stops at the first error.",
        "items":{"type":"object","properties":action,"required":["op"],"additionalProperties":false}
    }));
    json!({"name":name,"description":description,"inputSchema":{
        "type":"object","properties":props,"additionalProperties":false,
        "oneOf":[{"required":["op"]},{"required":["actions"]}]
    }})
}

pub fn make_screen_tool(page_input: bool, windows: bool) -> Value {
    let pixel = json!({"type":"integer","minimum":0,"maximum":1000});
    let mut via = vec!["window"];
    if page_input { via.push("page"); }
    if windows || cfg!(target_os = "macos") { via.push("system"); }
    if windows { via.extend(["ax", "mouse"]); }
    let mut tool = action_tool("screen",
        r#"Mouse and keyboard. Supply one op or an actions array. Click a visible target with {"op":"click","x":250,"y":750} for 25% across and 75% down. Absolute x,y are 0..1000 per axis on the current image. Only drag(x,y,toX,toY) uses a destination. To focus and type use separate actions [click, type]. At focus use {"op":"type","text":"hello"}. To submit by keyboard use {"op":"key","key":"Enter"}. chord takes keys. moveBy uses relative dx,dy in device units. scroll(dy) positive down. Optional x,y for click/down/up/scroll move first, otherwise use current position. Scroll defaults to viewport center if unset. Held input persists until released. Check the returned PNG and receipts."#,
        json!({
            "op":{"type":"string","enum":["move","moveBy","down","up","click","drag","scroll","keyDown","keyUp","key","type","releaseAll","state","wait","chord"]},
            "x":pixel,"y":pixel,
            "toX":{"type":"integer","minimum":0,"maximum":1000,"description":"Drag end only."},
            "toY":{"type":"integer","minimum":0,"maximum":1000,"description":"Drag end only."},
            "dx":{"type":"integer"},"dy":{"type":"integer"},
            "ms":{"type":"integer","minimum":0},"durationMs":{"type":"integer","minimum":0},
            "button":{"description":"Mouse button: left, middle, right, back, forward or a button number.","anyOf":[{"type":"integer","minimum":1},{"type":"string","enum":["left","middle","right","back","forward"]}]},
            "count":{"type":"integer","enum":[1,2]},
            "key":{"type":"string","description":"Enter, KeyA, ShiftLeft, F12 or supported scan:0xNN/vk:0xNN."},
            "keys":{"type":"array","minItems":1,"items":{"type":"string"}},"text":{"type":"string","description":"Only for type at the current focus."}
        }),
        json!({
            "via":{"type":"string","enum":via,"description":"Default: page for temporary browsers, system on supported foreground windows, window in background. System uses real keyboard and mouse. ax forces accessibility click; mouse forces the native window mouse route."},

            "waitMs":{"type":"integer","minimum":0,"description":"Pause after dispatch before sampling."}
        }));
    if windows {
        let props = &mut tool["inputSchema"]["properties"];
        props["op"]["enum"].as_array_mut().unwrap().push(json!("look"));
        props["trackMs"] = json!({"type":"integer","minimum":1,"maximum":3000,"description":"Only for look. Follow a distinct moving feature for this many milliseconds, including after centering. Stops on tracking loss. Never fires."});
        tool["description"] = json!(format!("{} For a fixed crosshair on a foreground window with hiddenCenterCursor, use a single op look with x,y to turn toward a distinct stationary feature. It uses real relative movement, checks the view after each move and never clicks. Check centered and the returned view before further input.", tool["description"].as_str().unwrap()));
    }
    tool
}

pub fn make_annotate_tool() -> Value {
    let pixel = json!({"type":"integer","minimum":0,"maximum":1000});
    json!({
        "name": "annotate",
        "description": "Draw or clear non-activating, click-through visual annotations and Skydive-style reply/question cards on top of the connected window to communicate visually with the user (especially alongside voice input, without stealing focus). Spatial marks (box, circle, arrow, pin, callout, spotlight, pulse) use 0..1000 per axis on the current image; reply and question cards can optionally anchor to x,y or dock cleanly at top/bottom with numbered options.",
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "clear": { "type": "boolean", "description": "Remove all current screen annotations and cards." },
                "replace": { "type": "boolean", "description": "Replace existing annotations (default true). Set false to layer more marks." },
                "ttlMs": { "type": "integer", "minimum": 0, "maximum": 300000, "description": "Auto-clear timeout in ms (default 15000; 0 keeps until cleared)." },
                "captureVisible": { "type": "boolean", "description": "Allow screen capture to see the overlay (default false)." },
                "marks": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 32,
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["type"],
                        "properties": {
                            "type": { "type": "string", "enum": ["box", "circle", "arrow", "pin", "callout", "spotlight", "pulse", "reply", "question"] },
                            "x": pixel,
                            "y": pixel,
                            "width": { "type": "integer", "minimum": 1, "description": "For box/spotlight: width in thousandths of the current image." },
                            "height": { "type": "integer", "minimum": 1, "description": "For box/spotlight: height in thousandths of the current image." },
                            "toX": pixel,
                            "toY": pixel,
                            "radius": { "type": "integer", "minimum": 4, "description": "For circle: radius in thousandths of the shorter image side." },
                            "title": { "type": "string", "description": "For reply/question cards: short header title." },
                            "label": { "type": "string", "description": "Short caption for marks, or full reply/question message text for reply/question cards." },
                            "text": { "type": "string", "description": "Alias for label." },
                            "options": {
                                "type": "array",
                                "minItems": 1,
                                "maxItems": 6,
                                "items": { "type": "string" },
                                "description": "For question/reply cards: numbered choice chips so the user can answer by voice (e.g. [\"保存草稿\", \"立即发布\"])."
                            },
                            "position": { "type": "string", "enum": ["auto", "top", "bottom"], "description": "For unanchored reply/question cards: HUD dock edge." },
                            "voiceHint": { "type": "boolean", "description": "For question cards: show voice-reply hint footer (default true)." },
                            "badge": { "type": "string", "description": "Short step number or badge, e.g. \"1\", \"2\"." },
                            "color": { "type": "string", "description": "Color preset (blue, red, green, amber, purple, cyan) or #RRGGBB." },
                            "fill": { "type": "boolean", "description": "For box: subtle tinted fill (default true)." }
                        }
                    }
                }
            }
        }
    })
}

pub fn viewport(frame: &FrameMeta) -> [f64; 4] {
    if frame.size[0] > 0.0 && frame.size[1] > 0.0 {
        [
            frame.pixels[0] / frame.size[0],
            frame.pixels[1] / frame.size[1],
            frame.pixels[2] / frame.size[0],
            frame.pixels[3] / frame.size[1],
        ]
    } else {
        [0.0, 0.0, 1.0, 1.0]
    }
}

fn exact_i64(v: &Value) -> Option<i64> {
    if let Some(i) = v.as_i64() {
        Some(i)
    } else if let Some(u) = v.as_u64() {
        i64::try_from(u).ok()
    } else if let Some(f) = v.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
            Some(f as i64)
        } else {
            None
        }
    } else {
        None
    }
}

pub fn point_to_source(x: i64, y: i64, frame: Option<&FrameMeta>) -> Result<(f64, f64), CoreError> {
    let f = frame.ok_or_else(|| CoreError::new("refresh_view_first"))?;

    if !(0..=1000).contains(&x) || !(0..=1000).contains(&y) {
        return Err(CoreError::new("point_outside_image"));
    }
    let [l, t, w, h] = viewport(f);
    // At the inclusive endpoint stay inside the final source pixel of the crop.
    let axis = |n: i64, extent: f64| {
        if n == 1000 { 1.0 - 0.5 / extent.max(1.0) } else { n as f64 / 1000.0 }
    };
    Ok((l + w * axis(x, f.pixels[2]), t + h * axis(y, f.pixels[3])))
}

pub fn annotations_need_frame(args: &Value) -> bool {
    let Some(marks) = args["marks"].as_array() else {
        return false;
    };
    marks.iter().any(|m| {
        let k = m["type"].as_str().unwrap_or("");
        if matches!(k, "reply" | "question") {
            m.get("x").is_some_and(|v| !v.is_null()) || m.get("y").is_some_and(|v| !v.is_null())
        } else {
            true
        }
    })
}

pub fn compile_annotations(args: &Value, frame: Option<&FrameMeta>) -> Result<Value, CoreError> {
    let clear = args["clear"].as_bool() == Some(true);
    let marks_arr = args["marks"].as_array();
    if clear && marks_arr.is_none_or(Vec::is_empty) {
        return Ok(json!({ "clear": true }));
    }
    let Some(marks_in) = marks_arr.filter(|a| !a.is_empty()) else {
        return Err(CoreError::new("marks_required"));
    };
    let needs_frame = annotations_need_frame(args);
    let frame_ref = if needs_frame {
        Some(frame.ok_or_else(|| CoreError::new("refresh_view_first"))?)
    } else {
        frame
    };


    let map_point = |f: &FrameMeta, x: Option<i64>, y: Option<i64>| {
        point_to_source(x.ok_or_else(|| CoreError::new("point_required"))?,
            y.ok_or_else(|| CoreError::new("point_required"))?, Some(f))
    };

    let mut compiled = Vec::with_capacity(marks_in.len());
    for m in marks_in {
        let kind = m["type"].as_str().unwrap_or("");
        let mut obj = Map::new();
        obj.insert("type".into(), json!(kind));
        if let Some(cap) = m.get("label").or_else(|| m.get("text")) {
            if !cap.is_null() {
                obj.insert("label".into(), cap.clone());
            }
        }
        for key in ["badge", "color", "fill", "title", "options", "position", "voiceHint"] {
            if let Some(v) = m.get(key) {
                if !v.is_null() {
                    obj.insert(key.into(), v.clone());
                }
            }
        }
        let has_x = m.get("x").is_some_and(|v| !v.is_null());
        let has_y = m.get("y").is_some_and(|v| !v.is_null());
        let mx = m.get("x").and_then(exact_i64);
        let my = m.get("y").and_then(exact_i64);

        if kind == "reply" || kind == "question" {
            let has_text = obj
                .get("label")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_text {
                return Err(CoreError::new("card_text_required"));
            }
            if has_x != has_y {
                return Err(CoreError::new("point_required"));
            }
            if has_x {
                let f = frame_ref.ok_or_else(|| CoreError::new("refresh_view_first"))?;
                let (px, py) = map_point(f, mx, my)?;
                obj.insert("x".into(), json!(px));
                obj.insert("y".into(), json!(py));
            }
            compiled.push(Value::Object(obj));
            continue;
        }

        let f = frame_ref.ok_or_else(|| CoreError::new("refresh_view_first"))?;
        let (iw, ih) = (1000i64, 1000i64);
        let [vl, vt, vw, vh] = viewport(f);
        if kind == "box" || kind == "spotlight" {
            let mw = m.get("width").and_then(exact_i64);
            let mh = m.get("height").and_then(exact_i64);
            let (Some(w), Some(h)) = (mw, mh) else {
                return Err(CoreError::new("invalid_mark_size"));
            };
            if w < 1 || h < 1 {
                return Err(CoreError::new("invalid_mark_size"));
            }
            let (Some(xv), Some(yv)) = (mx, my) else { return Err(CoreError::new("point_required")); };
            if !(0..1000).contains(&xv) || !(0..1000).contains(&yv) { return Err(CoreError::new("point_outside_image")); }
            let x1 = iw.min(xv.saturating_add(w));
            let y1 = ih.min(yv.saturating_add(h));
            obj.insert("x".into(), json!(vl + vw * (xv as f64 / iw as f64)));
            obj.insert("y".into(), json!(vt + vh * (yv as f64 / ih as f64)));
            obj.insert("width".into(), json!(vw * ((x1 - xv) as f64 / iw as f64)));
            obj.insert("height".into(), json!(vh * ((y1 - yv) as f64 / ih as f64)));
        } else if kind == "arrow" {
            if m.get("toX").is_none_or(Value::is_null) || m.get("toY").is_none_or(Value::is_null) {
                return Err(CoreError::new("arrow_target_required"));
            }
            let (ax, ay) = map_point(f, mx, my)?;
            let (bx, by) = map_point(
                f,
                m.get("toX").and_then(exact_i64),
                m.get("toY").and_then(exact_i64),
            )?;
            obj.insert("x".into(), json!(ax));
            obj.insert("y".into(), json!(ay));
            obj.insert("toX".into(), json!(bx));
            obj.insert("toY".into(), json!(by));
        } else {
            let (px, py) = map_point(f, mx, my)?;
            obj.insert("x".into(), json!(px));
            obj.insert("y".into(), json!(py));
            if kind == "circle" {

                let radius = m.get("radius").and_then(Value::as_f64).unwrap_or(40.);
                let scale = f.pixels[2].min(f.pixels[3]) / f.size[0].min(f.size[1]).max(1.);
                obj.insert("radius".into(), json!(radius * scale / 1000.));
            }
        }
        compiled.push(Value::Object(obj));
    }

    let mut out = Map::new();
    out.insert("marks".into(), Value::Array(compiled));
    if clear {
        out.insert("replace".into(), Value::Bool(true));
    } else if let Some(rep) = args.get("replace").and_then(Value::as_bool) {
        out.insert("replace".into(), Value::Bool(rep));
    }
    if let Some(ttl) = args.get("ttlMs").filter(|v| !v.is_null()) {
        out.insert("ttlMs".into(), ttl.clone());
    }
    if let Some(cv) = args.get("captureVisible").filter(|v| !v.is_null()) {
        out.insert("captureVisible".into(), cv.clone());
    }
    Ok(Value::Object(out))
}

/// Lowercase keys accepted by the Windows helper. Modifier support also depends on the target.
pub(crate) fn native_key_supported(key: &str) -> bool {
    (key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric())
        || matches!(
            key,
            "enter" | "return" | "space" | "tab" | "delete" | "backspace" | "escape" | "esc"
                | "home" | "end" | "left" | "arrowleft" | "right" | "arrowright"
                | "up" | "arrowup" | "down" | "arrowdown" | "pageup" | "pagedown"
                | "ctrl+a" | "cmd+a" | "ctrl+z" | "cmd+z" | "shift+home" | "shift+end"
                | "ctrl+home" | "ctrl+end" | "cmd+home" | "cmd+end"
                | "ctrl+shift+home" | "ctrl+shift+end" | "cmd+shift+home" | "cmd+shift+end"
        )
}

// Translate physical codes for native helpers with a fixed shortcut vocabulary.
fn native_key_name(code: &str) -> String {
    let name = code.to_ascii_lowercase();
    match name.as_str() {
        "controlleft" | "controlright" => "ctrl".into(),
        "shiftleft" | "shiftright" => "shift".into(),
        "metaleft" | "metaright" => "cmd".into(),
        "altleft" | "altright" => "alt".into(),
        s if s.starts_with("key") && s.len() == 4 => s[3..].into(),
        s if s.starts_with("digit") && s.len() == 6 => s[5..].into(),
        _ => name,
    }
}

/// The restricted native display/isolated route has no persistent input
/// session. Compile explicit operations against the same PNG as raw events.
pub fn screen_steps(args: &Value, frame: Option<&FrameMeta>) -> Result<ScreenPlan, CoreError> {
    let actions = args["actions"].as_array().filter(|v| !v.is_empty())
        .ok_or_else(|| CoreError::new("action_required"))?;
    let mut steps = Vec::new();
    let mut last_click_point = None;
    for a in actions {
        let op = a["op"].as_str().ok_or_else(|| CoreError::new("invalid_input_op"))?;
        let int = |key: &str| a.get(key).and_then(exact_i64).ok_or_else(|| CoreError::new("invalid_input_number"));
        let point = || point_to_source(int("x")?, int("y")?, frame);
        if args.get("via").is_some() && op != "click" {
            return Err(CoreError::new("invalid_via"));
        }
        let event = match op {
            "click" => {
                let (x,y) = point()?;
                last_click_point = Some([int("x")?,int("y")?]);
                let mut e = json!({"op":"click","x":x,"y":y});
                if let Some(v) = args.get("via") { e["via"] = v.clone(); }
                if let Some(v) = a.get("count") { e["clickCount"] = v.clone(); }
                e
            }
            "drag" => {
                let (x,y) = point()?;
                let (tx,ty) = point_to_source(int("toX")?,int("toY")?,frame)?;
                json!({"op":"drag","x":x,"y":y,"toX":tx,"toY":ty,"durationMs":a["durationMs"].as_u64().unwrap_or(420)})
            }
            "scroll" => {
                let dy = int("dy")?;
                if dy==0 || dy==i64::MIN || cfg!(windows) && dy.unsigned_abs()>32767 ||
                    a.get("dx").is_some_and(|v| v != 0) { return Err(CoreError::new("invalid_scroll")); }
                let (x,y) = if a.get("x").is_some() || a.get("y").is_some() { point()? } else {
                    let [l,t,w,h] = viewport(frame.ok_or_else(|| CoreError::new("refresh_view_first"))?);
                    (l+w/2.,t+h/2.)
                };
                json!({"op":"scroll","x":x,"y":y,"delta":-dy})
            }
            "key" | "chord" => {
                let key = if op=="key" { native_key_name(a["key"].as_str().unwrap_or("")) } else {
                    a["keys"].as_array().ok_or_else(|| CoreError::new("keys_required"))?
                        .iter().map(|k| native_key_name(k.as_str().unwrap_or(""))).collect::<Vec<_>>().join("+")
                };
                if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b==b'+')
                    || (cfg!(windows) && !native_key_supported(&key)) { return Err(CoreError::new("unsupported_key")); }
                json!({"op":"key","key":key})
            }
            "type" => json!({"op":"type","text":a["text"].as_str().filter(|s|!s.is_empty()).ok_or_else(||CoreError::new("text_required"))?}),
            "wait" => json!({"op":"wait","ms":int("ms")?}),
            _ => return Err(CoreError::new("invalid_via")),
        };
        if a.get("button").is_some_and(|b| b!="left" && b!=1) {
            return Err(CoreError::new("unsupported_button"));
        }
        steps.push(event);
    }
    if let Some(ms) = args.get("waitMs") {
        steps.push(json!({"op":"wait","ms":ms}));
    } else if steps.last().is_some_and(|e| e["op"]!="wait") {
        steps.push(json!({"op":"wait","ms":550,"adaptive":true}));
    }
    Ok(ScreenPlan { action_count: actions.len(), steps, last_click_point })
}
