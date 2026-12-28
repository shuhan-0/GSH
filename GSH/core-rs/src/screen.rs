//! Unified screenshot-pixel interaction compiler and click-through annotation compiler
//! (1:1 parity with GSH/screen.mjs).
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
    pub view_only: bool,
    pub steps: Vec<Value>,
    pub last_click_pixel: Option<[i64; 2]>,
}

pub fn make_screen_tool(page_input: bool, windows: bool) -> Value {
    let pixel = json!({ "type": "integer", "minimum": 0 });
    let mut props = Map::new();
    props.insert(
        "imageID".into(),
        json!({ "type": "string", "description": "Optional ID of the PNG used for this action. A stale ID returns a new image without input." }),
    );
    props.insert("x".into(), pixel.clone());
    props.insert("y".into(), pixel.clone());
    if windows || page_input {
        props.insert(
            "clickCount".into(),
            json!({ "type": "integer", "enum": [1, 2], "description": "Use 2 with x,y alone, without via, text or key. Native Windows supports Edit word selection and window classes with double-click support. Page input supports webpage double-clicks." }),
        );
    }
    props.insert("toX".into(), pixel.clone());
    props.insert("toY".into(), pixel.clone());
    props.insert(
        "durationMs".into(),
        json!({ "type": "integer", "minimum": 1, "description": "Drag duration in ms (default 420)." }),
    );
    props.insert(
        "dy".into(),
        json!({ "type": "integer", "description": "Vertical scroll amount. Positive scrolls DOWN, negative scrolls UP." }),
    );
    props.insert(
        "text".into(),
        json!({ "type": "string", "description": "Literal characters to insert." }),
    );
    props.insert(
        "replace".into(),
        json!({ "type": "boolean", "description": "With x, y, text: select existing text (Ctrl+A or Cmd+A) before typing." }),
    );
    props.insert(
        "key".into(),
        json!({ "type": "string", "description": "Named key (enter, tab, escape, arrows, home, end, etc.) or shortcut. Windows Edit/RichEdit: ctrl/cmd+a or z, home/end with ctrl/cmd and/or shift. Temporary page input: ctrl+a, ctrl+home/end, back/forward or alt+left/right. Use text for literal input." }),
    );
    props.insert(
        "waitMs".into(),
        json!({ "type": "integer", "minimum": 0, "description": "Override automatic wait in ms. 0 skips waiting." }),
    );
    props.insert(
        "feedback".into(),
        json!({ "type": "string", "enum": ["image", "controls", "both", "context"], "description": "Default image. context returns compact rows and can wait with until; controls returns refs; both returns PNG and refs." }),
    );
    props.insert(
        "since".into(),
        json!({ "type": "string", "description": "In context mode, diff rows against this same-window snapshot ID." }),
    );
    props.insert(
        "until".into(),
        json!({
            "type": "array",
            "minItems": 1,
            "description": "After input, wait locally for ANY matching control. Timeout does not undo input.",
            "items": {
                "type": "object",
                "additionalProperties": false,
                "required": ["role"],
                "properties": {
                    "role": { "type": "string" },
                    "name": { "type": "string" },
                    "contains": { "type": "string" },
                    "enabled": { "type": "boolean" },
                    "checked": { "type": "boolean" },
                    "selected": { "type": "boolean" }
                }
            }
        }),
    );
    props.insert("timeoutMs".into(), json!({ "type": "integer", "minimum": 1, "description": "Timeout for until (default 10000)." }));
    props.insert(
        "filter".into(),
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "role": { "type": "string" },
                "contains": { "type": "string" },
                "limit": { "type": "integer", "minimum": 1 }
            }
        }),
    );
    if windows {
        props.insert(
            "document".into(),
            json!({ "type": "boolean", "description": "Read the webpage subtree for controls/context feedback." }),
        );
    }
    let mut via = vec!["window"];
    if page_input { via.push("page"); }
    if windows || cfg!(target_os = "macos") { via.push("system"); }
    if windows { via.extend(["ax", "mouse"]); }
    props.insert("via".into(), json!({"type":"string","enum":via,
        "description":"Omit via for actions. Temporary browser uses page. Supported native windows use the real system mouse and keyboard on the exact foreground window, otherwise window events. Held input keeps its route. Legacy x,y accepts ax or mouse on Windows."}));
    props.insert("actions".into(), json!({
        "type":"array","minItems":1,"maxItems":256,
        "description":"Ordered events only. Only move takes x,y. click uses the current position and optional button/count. moveBy uses signed deltas. scroll positive right/down. op key takes key, op text takes text, chord takes keys. wait/hover use ms. Held keys/buttons persist until up, releaseAll or disconnect. state reports capabilities. Omit top-level input fields.",
        "items":{"type":"object","additionalProperties":false,"required":["op"],"properties":{
            "op":{"type":"string","enum":["move","moveBy","down","up","click","scroll","keyDown","keyUp","key","text","releaseAll","state","wait","hover","chord"]},
            "x":pixel,"y":pixel,"dx":{"type":"integer"},"dy":{"type":"integer"},
            "ms":{"type":"integer","minimum":0},"durationMs":{"type":"integer","minimum":0},
            "button":{"anyOf":[{"type":"integer","minimum":1},{"type":"string","enum":["left","middle","right","back","forward"]}]},
            "count":{"type":"integer","enum":[1,2]},
            "key":{"type":"string","description":"Physical code e.g. KeyA, ShiftLeft, Digit1, Numpad0, F12 or supported scan:0xNN/vk:0xNN."},
            "keys":{"type":"array","minItems":1,"items":{"type":"string"}},"text":{"type":"string"}
        }}
    }));
    let mut description = String::from(
        "{} refreshes the screenshot. Single click uses top-level x,y in latest PNG pixels, no op or actions. \
         In actions use op move with x,y then op click without coordinates. Drag x,y to toX,toY. \
         Scroll dy (positive down, optional x,y). x,y,text fills a field, replace:true overwrites. \
         text alone types at current focus. key runs after text. Returns PNG and imageID by default. dispatched means input sent.",
    );
    if page_input {
        description.push_str(" Temporary browser uses page events. Press a single letter, digit or named key with top-level key. Use back/forward for history.");
    }
    json!({
        "name": "screen",
        "description": description,
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": Value::Object(props),
        }
    })
}

pub fn make_annotate_tool() -> Value {
    let pixel = json!({ "type": "integer", "minimum": 0 });
    json!({
        "name": "annotate",
        "description": "Draw or clear non-activating, click-through visual annotations and Skydive-style reply/question cards on top of the connected window to communicate visually with the user (especially alongside voice input, without stealing focus). Spatial marks (box, circle, arrow, pin, callout, spotlight, pulse) use PNG pixels of the latest screenshot; reply and question cards can optionally anchor to x,y or dock cleanly at top/bottom with numbered options.",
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
                            "width": { "type": "integer", "minimum": 1, "description": "For box/spotlight: width in screenshot PNG pixels." },
                            "height": { "type": "integer", "minimum": 1, "description": "For box/spotlight: height in screenshot PNG pixels." },
                            "toX": pixel,
                            "toY": pixel,
                            "radius": { "type": "integer", "minimum": 4, "description": "For circle: radius in screenshot PNG pixels." },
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

pub fn pixel_to_source(x: i64, y: i64, frame: Option<&FrameMeta>) -> Result<(f64, f64), CoreError> {
    let f = frame.ok_or_else(|| CoreError::new("refresh_view_first"))?;
    let iw = f.image_size[0] as i64;
    let ih = f.image_size[1] as i64;
    if iw <= 0 || ih <= 0 || x < 0 || y < 0 || x >= iw || y >= ih {
        return Err(CoreError::with_hint(
            "point_outside_image",
            format!(
                "imageSize is {iw}x{ih}; pass integer x in 0..{} and y in 0..{}.",
                iw - 1,
                ih - 1
            ),
        ));
    }
    let [vl, vt, vw, vh] = viewport(f);
    Ok((
        vl + vw * ((x as f64 + 0.5) / iw as f64),
        vt + vh * ((y as f64 + 0.5) / ih as f64),
    ))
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

    let check_point = |f: &FrameMeta, x: Option<i64>, y: Option<i64>| -> Result<(i64, i64), CoreError> {
        let iw = f.image_size[0] as i64;
        let ih = f.image_size[1] as i64;
        let (Some(xv), Some(yv)) = (x, y) else {
            return Err(CoreError::with_hint(
                "point_outside_image",
                format!(
                    "imageSize is {iw}x{ih}; pass integer x in 0..{} and y in 0..{}.",
                    iw - 1,
                    ih - 1
                ),
            ));
        };
        if xv < 0 || yv < 0 || xv >= iw || yv >= ih {
            return Err(CoreError::with_hint(
                "point_outside_image",
                format!(
                    "imageSize is {iw}x{ih}; pass integer x in 0..{} and y in 0..{}.",
                    iw - 1,
                    ih - 1
                ),
            ));
        }
        Ok((xv, yv))
    };

    let map_point = |f: &FrameMeta, x: Option<i64>, y: Option<i64>| -> Result<(f64, f64), CoreError> {
        let iw = f.image_size[0] as i64;
        let ih = f.image_size[1] as i64;
        let [vl, vt, vw, vh] = viewport(f);
        let (xv, yv) = check_point(f, x, y)?;
        Ok((
            vl + vw * ((xv as f64 + 0.5) / iw as f64),
            vt + vh * ((yv as f64 + 0.5) / ih as f64),
        ))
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
        let iw = f.image_size[0] as i64;
        let ih = f.image_size[1] as i64;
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
            let (xv, yv) = check_point(f, mx, my)?;
            let x1 = iw.min(xv + w);
            let y1 = ih.min(yv + h);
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
                let r_px = m
                    .get("radius")
                    .and_then(Value::as_f64)
                    .unwrap_or_else(|| ((iw.min(ih) as f64) * 0.04).round());
                let px_scale = if f.pixels[2] > 0.0 {
                    f.pixels[2] / iw as f64
                } else {
                    1.0
                };
                let src_min = if f.size[0] > 0.0 && f.size[1] > 0.0 {
                    f.size[0].min(f.size[1])
                } else {
                    iw.min(ih) as f64
                };
                obj.insert("radius".into(), json!((r_px * px_scale) / src_min));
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

pub fn screen_steps(args: &Value, frame: Option<&FrameMeta>) -> Result<ScreenPlan, CoreError> {
    if let Some(img_id) = args.get("imageID").filter(|v| !v.is_null()) {
        if img_id.as_str() != frame.map(|f| f.image_id.as_str()) {
            return Err(CoreError::new("stale_image"));
        }
    }
    let has_x = args.get("x").is_some_and(|v| !v.is_null());
    let has_y = args.get("y").is_some_and(|v| !v.is_null());
    if has_x != has_y {
        return Err(CoreError::new("point_required"));
    }
    let has_to_x = args.get("toX").is_some_and(|v| !v.is_null());
    let has_to_y = args.get("toY").is_some_and(|v| !v.is_null());
    if has_to_x != has_to_y {
        return Err(CoreError::new("invalid_drag"));
    }
    let point = has_x;
    let drag = has_to_x;
    let has_dy = args.get("dy").is_some_and(|v| !v.is_null());
    let has_text = args.get("text").is_some_and(|v| !v.is_null());
    let has_key = args.get("key").is_some_and(|v| !v.is_null());
    let replace = args.get("replace").and_then(Value::as_bool) == Some(true);
    let has_via = args.get("via").is_some_and(|v| !v.is_null());
    let has_dur = args.get("durationMs").is_some_and(|v| !v.is_null());
    let has_wait = args.get("waitMs").is_some_and(|v| !v.is_null());
    if let Some(count) = args.get("clickCount") {
        if !matches!(exact_i64(count), Some(1 | 2)) || !point || drag || has_dy || has_via || has_key || has_text || replace {
            return Err(CoreError::new("invalid_click_count"));
        }
    }

    if drag && (!point || has_dy || has_text || has_key || replace || has_via) {
        return Err(CoreError::new("invalid_drag"));
    }
    if has_dur && (!drag || args.get("durationMs").and_then(exact_i64).is_none_or(|ms| ms <= 0)) {
        return Err(CoreError::new("invalid_drag"));
    }
    if has_via && (!point || has_dy || drag || !matches!(args["via"].as_str(), Some("ax" | "mouse"))) {
        return Err(CoreError::new("invalid_via"));
    }
    if args.get("replace").is_some_and(|v| !v.is_boolean())
        || (replace && (!point || args.get("text").and_then(Value::as_str).is_none() || has_dy))
    {
        return Err(CoreError::new("replace_requires_field_and_text"));
    }
    if has_dy {
        let dy = args.get("dy").and_then(exact_i64);
        if dy.is_none_or(|v| v == 0 || v == i64::MIN) || has_key || has_text {
            return Err(CoreError::new("invalid_scroll"));
        }
    }
    if has_text {
        let Some(t) = args.get("text").and_then(Value::as_str) else {
            return Err(CoreError::new("invalid_text"));
        };
        if !replace && t.is_empty() {
            return Err(CoreError::new("invalid_text"));
        }
    }
    if has_key {
        let Some(k) = args.get("key").and_then(Value::as_str) else {
            return Err(CoreError::new("invalid_key"));
        };
        if k.is_empty() || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+') {
            return Err(CoreError::new("invalid_key"));
        }
    }
    if !point && !drag && !has_dy && !has_text && !has_key && !has_wait {
        return Ok(ScreenPlan {
            view_only: true,
            steps: Vec::new(),
            last_click_pixel: None,
        });
    }
    let Some(f) = frame.filter(|fr| !fr.image_id.is_empty()) else {
        return Err(CoreError::new("refresh_view_first"));
    };

    let mut steps = Vec::new();
    let mut last_click_pixel = None;
    if drag {
        let x = args.get("x").and_then(exact_i64).ok_or_else(|| CoreError::new("point_outside_image"))?;
        let y = args.get("y").and_then(exact_i64).ok_or_else(|| CoreError::new("point_outside_image"))?;
        let tx = args.get("toX").and_then(exact_i64).ok_or_else(|| CoreError::new("point_outside_image"))?;
        let ty = args.get("toY").and_then(exact_i64).ok_or_else(|| CoreError::new("point_outside_image"))?;
        let (ax, ay) = pixel_to_source(x, y, Some(f))?;
        let (bx, by) = pixel_to_source(tx, ty, Some(f))?;
        let dur = args.get("durationMs").and_then(exact_i64).unwrap_or(420);
        steps.push(json!({ "op": "drag", "x": ax, "y": ay, "toX": bx, "toY": by, "durationMs": dur }));
    } else if has_dy {
        let dy = args.get("dy").and_then(exact_i64).unwrap();
        let (ax, ay) = if point {
            let x = args.get("x").and_then(exact_i64).ok_or_else(|| CoreError::new("point_outside_image"))?;
            let y = args.get("y").and_then(exact_i64).ok_or_else(|| CoreError::new("point_outside_image"))?;
            pixel_to_source(x, y, Some(f))?
        } else {
            let [vl, vt, vw, vh] = viewport(f);
            (vl + vw * 0.5, vt + vh * 0.5)
        };
        steps.push(json!({ "op": "scroll", "x": ax, "y": ay, "delta": -dy }));
    } else if point {
        let x = args.get("x").and_then(exact_i64).ok_or_else(|| CoreError::new("point_outside_image"))?;
        let y = args.get("y").and_then(exact_i64).ok_or_else(|| CoreError::new("point_outside_image"))?;
        let (px, py) = pixel_to_source(x, y, Some(f))?;
        last_click_pixel = Some([x, y]);
        let mut click = json!({ "op": "click", "x": px, "y": py });
        if let Some(count) = args.get("clickCount") {
            click["clickCount"] = count.clone();
        }
        if let Some(via) = args.get("via").and_then(Value::as_str) {
            click["via"] = json!(via);
        }
        steps.push(click);
    }

    if let Some(t) = args.get("text").and_then(Value::as_str) {
        if replace {
            steps.push(json!({ "op": "key", "key": if cfg!(target_os = "macos") { "cmd+a" } else { "ctrl+a" } }));
        }
        if !t.is_empty() {
            steps.push(json!({ "op": "type", "text": t }));
        } else {
            steps.push(json!({ "op": "key", "key": "backspace" }));
        }
    }
    if let Some(k) = args.get("key").and_then(Value::as_str) {
        steps.push(json!({ "op": "key", "key": k.to_ascii_lowercase() }));
    }

    let adaptive = !has_wait && !steps.is_empty();
    let pause = if has_wait {
        args.get("waitMs")
            .and_then(exact_i64)
            .filter(|&v| v >= 0)
            .ok_or_else(|| CoreError::new("invalid_wait"))?
    } else {
        550
    };
    if pause > 0 || steps.is_empty() {
        if adaptive {
            steps.push(json!({ "op": "wait", "ms": pause, "adaptive": true }));
        } else {
            steps.push(json!({ "op": "wait", "ms": pause }));
        }
    }

    Ok(ScreenPlan {
        view_only: false,
        steps,
        last_click_pixel,
    })
}
