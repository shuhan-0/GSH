//! Explicit event batches. Only the selected backend may perform input.
use super::*;

pub(super) struct Batch {
    via: String,
    automatic: bool,
    steps: Vec<Vec<Value>>,
    last_click: Option<(usize, [i64; 2])>,
    wait: Option<u64>,
    pub(super) look_epoch: Option<u64>,
}

// Native pointer state uses full-source fractions. Report it on the same
// grid as the action, including positions outside a cropped viewport.
pub(super) fn project_position(receipt: &mut Value, frame: Option<&FrameMeta>) {
    let Some([x, y]) = parse_f64_2(&receipt["position"]) else { return };
    let [l, t, w, h] = frame.map(crate::screen::viewport).unwrap_or([0., 0., 1., 1.]);
    receipt["position"] = json!([((x-l)*1000./w).round() as i64, ((y-t)*1000./h).round() as i64]);
}

fn number(v: &Value) -> Result<i64, CoreError> {
    v.as_f64()
        .filter(|x| x.fract() == 0. && x.abs() <= i32::MAX as f64)
        .map(|x| x as i64)
        .ok_or_else(|| CoreError::new("invalid_input_number"))
}
fn time(v: Option<&Value>) -> Result<u64, CoreError> {
    let n = v.map(number).transpose()?.unwrap_or(0);
    u64::try_from(n).map_err(|_| CoreError::new("invalid_wait"))
}

fn canonical(key: &Value) -> Result<String, CoreError> {
    let s = key.as_str().ok_or_else(|| CoreError::new("invalid_key"))?;
    let lower = s.to_ascii_lowercase();
    let k = match lower.as_str() {
        "cmd" | "command" | "win" | "meta" => "MetaLeft",
        "ctrl" | "control" => "ControlLeft",
        "shift" => "ShiftLeft",
        "alt" | "option" => "AltLeft",
        "esc" => "Escape",
        "return" => "Enter",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "del" => "Delete",
        " " => "Space",
        ";" => "Semicolon",
        "=" => "Equal",
        "," => "Comma",
        "-" => "Minus",
        "." => "Period",
        "/" => "Slash",
        "`" => "Backquote",
        "[" => "BracketLeft",
        "\\" => "Backslash",
        "]" => "BracketRight",
        "'" => "Quote",
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic() => {
            return Ok(format!("Key{}", k.to_ascii_uppercase()))
        }
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() => return Ok(format!("Digit{k}")),
        k if k.starts_with("scan:0x") || k.starts_with("vk:0x") => {
            let raw = k.split_once("0x").unwrap().1;
            let value = u16::from_str_radix(raw, 16)
                .ok()
                .filter(|n| {
                    if k.starts_with("vk") {
                        (8..=254).contains(n)
                    } else {
                        (1..=255).contains(n) || (0xE001..=0xE0FF).contains(n)
                    }
                })
                .ok_or_else(|| CoreError::new("unsupported_key"))?;
            return Ok(format!("{}:0x{value:02X}", k.split_once(':').unwrap().0));
        }
        _ => {
            if let Some(code) = NAMED.iter().find(|(name, _)| name.eq_ignore_ascii_case(s)) {
                return Ok(code.0.into());
            }
            if let Some(n) = lower
                .strip_prefix('f')
                .and_then(|v| v.parse::<u8>().ok())
                .filter(|n| (1..=24).contains(n))
            {
                return Ok(format!("F{n}"));
            }
            if let Some(c) = lower
                .strip_prefix("key")
                .filter(|k| k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic())
            {
                return Ok(format!("Key{}", c.to_ascii_uppercase()));
            }
            for prefix in ["Digit", "Numpad"] {
                if let Some(d) = lower
                    .strip_prefix(&prefix.to_ascii_lowercase())
                    .filter(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_digit())
                {
                    return Ok(format!("{prefix}{d}"));
                }
            }
            return Err(CoreError::new("unsupported_key"));
        }
    };
    Ok(k.into())
}

const NAMED: &[(&str, u32)] = &[
    ("Backspace", 8),
    ("Tab", 9),
    ("Enter", 13),
    ("ShiftLeft", 16),
    ("ShiftRight", 16),
    ("ControlLeft", 17),
    ("ControlRight", 17),
    ("AltLeft", 18),
    ("AltRight", 18),
    ("Pause", 19),
    ("CapsLock", 20),
    ("Escape", 27),
    ("Space", 32),
    ("PageUp", 33),
    ("PageDown", 34),
    ("End", 35),
    ("Home", 36),
    ("ArrowLeft", 37),
    ("ArrowUp", 38),
    ("ArrowRight", 39),
    ("ArrowDown", 40),
    ("PrintScreen", 44),
    ("Insert", 45),
    ("Delete", 46),
    ("MetaLeft", 91),
    ("MetaRight", 92),
    ("ContextMenu", 93),
    ("NumpadMultiply", 106),
    ("NumpadAdd", 107),
    ("NumpadSubtract", 109),
    ("NumpadDecimal", 110),
    ("NumpadDivide", 111),
    ("NumpadEnter", 13),
    ("NumLock", 144),
    ("ScrollLock", 145),
    ("Semicolon", 186),
    ("Equal", 187),
    ("Comma", 188),
    ("Minus", 189),
    ("Period", 190),
    ("Slash", 191),
    ("Backquote", 192),
    ("BracketLeft", 219),
    ("Backslash", 220),
    ("BracketRight", 221),
    ("Quote", 222),
    ("IntlBackslash", 226),
    ("BrowserBack", 166),
    ("BrowserForward", 167),
    ("AudioVolumeMute", 173),
    ("AudioVolumeDown", 174),
    ("AudioVolumeUp", 175),
    ("MediaTrackNext", 176),
    ("MediaTrackPrevious", 177),
    ("MediaStop", 178),
    ("MediaPlayPause", 179),
];

pub(super) fn check_fields(action: &Value, index: usize) -> Result<(), CoreError> {
    let Some(action_obj) = action.as_object() else {
        return Err(CoreError::new("invalid_action"));
    };
    let op = action["op"].as_str().unwrap_or("");
    let allowed: &[&str] = match op {
        "move" => &["x", "y", "durationMs"],
        "look" if WINDOWS => &["x", "y", "trackMs"],
        "moveBy" => &["dx", "dy", "durationMs"],
        "scroll" => &["x", "y", "dx", "dy"],
        "drag" => &["x", "y", "toX", "toY", "durationMs", "button"],
        "down" | "up" => &["x", "y", "button"],
        "click" => &["x", "y", "button", "count"],
        "key" | "keyDown" | "keyUp" => &["key"],
        "type" => &["text"],
        "wait" => &["ms"],
        "chord" => &["keys"],
        "state" | "releaseAll" => &[],
        _ => return Err(CoreError::new("invalid_input_op")),
    };
    if let Some(field) = action_obj
        .keys()
        .find(|k| k.as_str() != "op" && !allowed.contains(&k.as_str()))
    {
        let mut hint = format!(
            "No events sent. actions[{}] {op} does not accept {field}. Allowed fields: op",
            index
        );
        for key in allowed { hint.push_str(", "); hint.push_str(key); }
        return Err(CoreError::with_hint("invalid_action_fields", hint));
    }
    Ok(())
}

pub(super) fn compile(
    input: &Value,
    frame: Option<&FrameMeta>,
    page: bool,
) -> Result<Batch, CoreError> {
    let Some(input_obj) = input.as_object() else {
        return Err(CoreError::new("invalid_actions"));
    };
    if input_obj
        .keys()
        .any(|k| !matches!(k.as_str(), "actions" | "via" | "waitMs"))
    {
        return Err(CoreError::new("mixed_screen_actions"));
    }
    let via = match input.get("via") {
        None => {
            if page {
                "page"
            } else {
                "window"
            }
        }
        Some(v) => v.as_str().ok_or_else(|| CoreError::new("invalid_via"))?,
    };
    if !matches!(via, "page" | "window" | "mouse" | "system") || (via == "page" && !page) {
        return Err(CoreError::new("invalid_via"));
    }
    if via == "system" && !cfg!(any(windows, target_os = "macos")) {
        return Err(CoreError::new("system_input_unsupported"));
    }
    let mut batch = Batch {
        via: via.into(),
        automatic: input.get("via").is_none(),
        steps: vec![],
        last_click: None,
        wait: input.get("waitMs").map(|v| time(Some(v))).transpose()?,
        look_epoch: None,
    };
    let actions = input["actions"]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 256)
        .ok_or_else(|| CoreError::new("invalid_actions"))?;
    for action in actions {
        let op = action["op"].as_str().unwrap_or("");
        let mut group = vec![];
        if action.get("x").is_some() != action.get("y").is_some() {
            return Err(CoreError::new("point_required"));
        }
        if op != "move" && (action.get("x").is_some() || op == "drag") {
            let (x,y) = point_to_source(number(&action["x"])?, number(&action["y"])?, frame)?;
            if op == "click" {
                batch.last_click = Some((batch.steps.len(), [number(&action["x"])?, number(&action["y"])?]));
            }
            group.push(json!({"op":"move","x":x,"y":y}));
        }
        let mut event = json!({"op":op});
        match op {
            "move" => {
                let (x, y) = point_to_source(number(&action["x"])?, number(&action["y"])?, frame)?;
                event["x"] = json!(x);
                event["y"] = json!(y);
            }
            "moveBy" | "scroll" => {
                if action.get("dx").is_none() && action.get("dy").is_none() {
                    return Err(CoreError::new("delta_required"));
                }
                for k in ["dx", "dy"] {
                    let delta = action.get(k).map(number).transpose()?.unwrap_or(0);
                    if WINDOWS && via != "page" && op == "scroll" && delta.unsigned_abs() > 32767 {
                        return Err(CoreError::new("invalid_scroll"));
                    }
                    event[k] = json!(delta);
                }
            }
            "down" | "up" | "click" | "drag" => {
                let button = match action.get("button") {
                    None => 1,
                    Some(v) => match v.as_str() {
                        Some("left") => 1,
                        Some("middle") => 2,
                        Some("right") => 3,
                        Some("back") => 4,
                        Some("forward") => 5,
                        _ => number(v).map_err(|_| CoreError::new("unsupported_button"))?,
                    },
                };
                if button <= 0 {
                    return Err(CoreError::new("unsupported_button"));
                }
                if op == "drag" {
                    let (x,y) = point_to_source(number(&action["toX"])?, number(&action["toY"])?, frame)?;
                    let duration = if action.get("durationMs").is_some() { time(action.get("durationMs"))? } else {420};
                    if cfg!(target_os = "macos") && duration > 15000 {
                        return Err(CoreError::new("invalid_duration"));
                    }

                    group.push(json!({"op":"down","button":button}));
                    group.push(json!({"op":"move","x":x,"y":y,"durationMs":duration}));
                    group.push(json!({"op":"up","button":button}));
                    batch.steps.push(group);
                    continue;
                }
                event["button"] = json!(button);
                if let Some(count) = action.get("count") {
                    let count = number(count)?;
                    if !(1..=2).contains(&count) {
                        return Err(CoreError::new("invalid_click_count"));
                    }
                    event["count"] = json!(count);
                }
            }
            "key" | "keyDown" | "keyUp" => event["key"] = json!(canonical(&action["key"])?),
            "type" => {
                event["op"] = json!("text");
                event["text"] = json!(action["text"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::new("text_required"))?)
            }
            "wait" => event["ms"] = json!(time(Some(&action["ms"]))?),
            "chord" => {
                let keys = action["keys"]
                    .as_array()
                    .filter(|a| !a.is_empty())
                    .ok_or_else(|| CoreError::new("keys_required"))?;
                let keys = keys.iter().map(canonical).collect::<Result<Vec<_>, _>>()?;
                let events = keys
                    .iter()
                    .map(|k| json!({"op":"keyDown","key":k}))
                    .chain(keys.iter().rev().map(|k| json!({"op":"keyUp","key":k})))
                    .collect();
                batch.steps.push(events);
                continue;
            }
            _ => {}
        }
        if action.get("durationMs").is_some() {
            let ms = time(action.get("durationMs"))?;
            if cfg!(target_os = "macos") && ms > 15000 {
                return Err(CoreError::new("invalid_duration"));
            }
            event["durationMs"] = json!(ms)
        }
        group.push(event);
        batch.steps.push(group);
    }
    Ok(batch)
}

#[derive(Default, Clone)]
pub(super) struct State {
    route: String,
    keys: Vec<String>,
    buttons: Vec<u64>,
    pos: Option<[f64; 2]>,
    css: Option<(f64, f64)>,
    epoch: u64,
}
impl State {
    pub(super) fn held(&self) -> bool {
        !self.keys.is_empty() || !self.buttons.is_empty()
    }
    pub(super) fn snapshot(&self) -> Value {
        json!({"via":self.route,"position":self.pos,"heldKeys":self.keys,"buttons":self.buttons,
            "captureEpoch":self.epoch})
    }
    fn sync(&mut self, r: &Value) {
        self.keys = r["heldKeys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        self.buttons = r["buttons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect();
        self.pos = parse_f64_2(&r["position"]);
    }
    fn report(&self) -> Value {
        json!({"result":"dispatched","via":"page","position":self.pos,"heldKeys":self.keys,"buttons":self.buttons,
            "supportedButtons":[1,2,3,4,5],"relativeMotion":"windowPixels","modifierState":"page","physicalCodes":true,"scanCodes":false,"virtualKeys":false})
    }
    fn advance(&mut self, event: &Value, supported: &Value) -> Result<(), CoreError> {
        let op = event["op"].as_str().unwrap();
        match op {
            "move" => self.pos = Some([event["x"].as_f64().unwrap(), event["y"].as_f64().unwrap()]),
            "moveBy" => self.pos = Some(self.pos.unwrap_or([0.5, 0.5])),
            "click" | "up" | "down" | "scroll" => {
                if self.pos.is_none() && self.route != "system" {
                    return Err(CoreError::new("position_required"));
                }
                if op == "scroll" {
                    return Ok(());
                }
                let b = event["button"].as_u64().unwrap();
                if supported["supportedButtons"]
                    .as_array()
                    .is_some_and(|buttons| !buttons.contains(&json!(b)))
                {
                    return Err(CoreError::new("unsupported_button"));
                }
                let held = self.buttons.contains(&b);
                if op == "up" {
                    if !held {
                        return Err(CoreError::new("button_not_held"));
                    }
                    self.buttons.retain(|n| *n != b);
                } else if held {
                    return Err(CoreError::new("button_held"));
                } else if op == "down" {
                    self.buttons.push(b)
                }
            }
            "key" | "keyDown" | "keyUp" => {
                let key = event["key"].as_str().unwrap();
                if supported["supportedKeys"]
                    .as_array()
                    .is_some_and(|keys| !keys.contains(&json!(key)))
                    || self.route == "page" && key.contains(':')
                {
                    return Err(CoreError::new("unsupported_key"));
                }
                let held = self.keys.iter().any(|k| k == key);
                if op == "keyUp" {
                    if !held {
                        return Err(CoreError::new("key_not_held"));
                    }
                    self.keys.retain(|k| k != key);
                } else if held {
                    return Err(CoreError::new("key_held"));
                } else if op == "keyDown" {
                    self.keys.push(key.into())
                }
            }
            "releaseAll" => {
                self.keys.clear();
                self.buttons.clear()
            }
            _ => {}
        }
        Ok(())
    }
}

struct Geometry {
    size: [f64; 2],
    bounds: [f64; 4],
    metrics: Value,
}
impl Geometry {
    fn read(c: &Connection, cancel: &AtomicBool) -> Result<Self, CoreError> {
        let scan = elements_conn(c, &json!({"document":true}), cancel)?;
        let bounds = scan["items"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["role"] == "AXDocument")
            .and_then(|i| parse_f64_4(&i["bounds"]))
            .ok_or_else(|| CoreError::new("document_unavailable"))?;
        let metrics = cdp(c, "Page.getLayoutMetrics", json!({}), Some(cancel))?;
        let size = parse_f64_2(&c.read(json!({"op":"status"}), cancel)?["size"])
            .ok_or_else(|| CoreError::new("invalid_page_geometry"))?;
        Ok(Self { size, bounds, metrics })
    }
    fn point(&self, p: [f64; 2]) -> Result<(f64, f64), CoreError> {
        page_point(p[0], p[1], self.size, Some(self.bounds), Some(&self.metrics))
    }
    fn target(&self, prev: Option<[f64; 2]>, e: &Value) -> Result<[f64; 2], CoreError> {
        let p = if e["op"] == "moveBy" {
            let start = prev.unwrap_or([0.5, 0.5]);
            [
                start[0] + e["dx"].as_f64().unwrap() / self.size[0],
                start[1] + e["dy"].as_f64().unwrap() / self.size[1],
            ]
        } else {
            [e["x"].as_f64().unwrap(), e["y"].as_f64().unwrap()]
        };
        self.point(p)?;
        Ok(p)
    }
}

fn cdp(
    c: &Connection,
    method: &str,
    v: Value,
    cancel: Option<&AtomicBool>,
) -> Result<Value, CoreError> {
    cdp_mode(c, method, v, cancel, false)
}

fn cdp_mode(
    c: &Connection,
    method: &str,
    v: Value,
    cancel: Option<&AtomicBool>,
    recovery: bool,
) -> Result<Value, CoreError> {
    cdp_mode_until(c, method, v, cancel, recovery, None)
}

fn cdp_mode_until(
    c: &Connection,
    method: &str,
    v: Value,
    cancel: Option<&AtomicBool>,
    recovery: bool,
    deadline: Option<Instant>,
) -> Result<Value, CoreError> {
    let b = c
        .browser
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| CoreError::new("browser_closed"))?;
    let p = c
        .page_session
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| CoreError::new("page_changed"))?;
    let call = |stops: &[&AtomicBool]| -> Result<Value, CoreError> {
        if let Some(deadline) = deadline {
            let timeout = deadline.saturating_duration_since(Instant::now());
            if timeout.is_zero() {
                return Err(CoreError::new("timeout"));
            }
            b.call_with_stops_timeout(
                method,
                v.clone(),
                Some(&p.session_id),
                cancel,
                stops,
                timeout,
            )
        } else {
            b.call_with_stops(method, v.clone(), Some(&p.session_id), cancel, stops)
        }
    };
    if recovery {
        return call(&[]);
    }
    let (input_stop, steering) = {
        let st = c.sync.0.lock().unwrap();
        (Arc::clone(&st.input_stop), st.steering.clone())
    };
    let mut stops: Vec<&AtomicBool> = vec![c.abort.as_ref(), input_stop.as_ref()];
    if let Some(flag) = steering.as_deref() {
        stops.push(flag);
    }
    call(&stops)
}
fn button(n: u64) -> (&'static str, u32) {
    match n {
        1 => ("left", 1),
        2 => ("middle", 4),
        3 => ("right", 2),
        4 => ("back", 8),
        5 => ("forward", 16),
        _ => ("none", 0),
    }
}
fn modifiers(keys: &[String]) -> u32 {
    keys.iter().fold(0, |bits, k| {
        bits | match k.as_str() {
            "AltLeft" | "AltRight" => 1,
            "ControlLeft" | "ControlRight" => 2,
            "MetaLeft" | "MetaRight" => 4,
            "ShiftLeft" | "ShiftRight" => 8,
            _ => 0,
        }
    })
}

fn key_event(code: &str, down: bool, mods: u32) -> Value {
    let shift = mods & 8 != 0;
    let mut key = code.to_owned();
    let mut location = 0;
    let vk = if let Some(k) = code.strip_prefix("Key") {
        key = if shift {
            k.to_string()
        } else {
            k.to_ascii_lowercase()
        };
        k.as_bytes()[0] as u32
    } else if let Some(k) = code.strip_prefix("Digit") {
        let d = k.as_bytes()[0];
        key = if shift {
            (b")!@#$%^&*("[(d - b'0') as usize] as char).to_string()
        } else {
            k.into()
        };
        d as u32
    } else if let Some(d) = code
        .strip_prefix("Numpad")
        .and_then(|s| s.parse::<u32>().ok())
    {
        key = d.to_string();
        location = 3;
        96 + d
    } else if let Some(f) = code.strip_prefix('F').and_then(|s| s.parse::<u32>().ok()) {
        111 + f
    } else {
        let vk = NAMED.iter().find(|v| v.0 == code).unwrap().1;
        if matches!(vk, 16..=18 | 91 | 92) {
            location = if code.ends_with("Right") { 2 } else { 1 };
            key = code
                .trim_end_matches("Left")
                .trim_end_matches("Right")
                .into()
        }
        if code.starts_with("Numpad") {
            location = 3
        }
        let symbol = match code {
            "Space" => "  ",
            "Minus" => "-_",
            "Equal" => "=+",
            "Comma" => ",<",
            "Period" => ".>",
            "Slash" => "/?",
            "Quote" => "'\"",
            "Backquote" => "`~",
            "Semicolon" => ";:",
            "BracketLeft" => "[{",
            "BracketRight" => "]}",
            "Backslash" | "IntlBackslash" => "\\|",
            "NumpadAdd" => "++",
            "NumpadSubtract" => "--",
            "NumpadMultiply" => "**",
            "NumpadDecimal" => "..",
            "NumpadDivide" => "//",
            "NumpadEnter" => {
                key = "Enter".into();
                ""
            }
            _ => "",
        };
        if !symbol.is_empty() {
            key = (symbol.as_bytes()[shift as usize] as char).to_string()
        }
        vk
    };
    let text = if !down || mods & 7 != 0 {
        None
    } else if key == "Enter" {
        Some("\r")
    } else if key.len() == 1 {
        Some(key.as_str())
    } else {
        None
    };
    let mut event = json!({"type":if !down{"keyUp"}else if text.is_some(){"keyDown"}else{"rawKeyDown"},
        "code":code,"key":key,"windowsVirtualKeyCode":vk,"modifiers":mods,"location":location,"isKeypad":location==3});
    if let Some(text) = text {
        event["text"] = json!(text);
        event["unmodifiedText"] = json!(text);
    }
    if down && mods == 2 && code == "KeyA" {
        event["commands"] = json!(["selectAll"])
    }
    event
}
impl State {
    fn mouse(&self, kind: &str, b: u64, count: u64) -> Result<Value, CoreError> {
        let (x, y) = self
            .css
            .ok_or_else(|| CoreError::new("position_required"))?;
        Ok(
            json!({"type":kind,"x":x,"y":y,"button":button(b).0,"buttons":self.buttons.iter().fold(0,|m,b|m|button(*b).1),
            "clickCount":count,"modifiers":modifiers(&self.keys)}),
        )
    }
    // Register a press before the write. A lost reply still requires cleanup.
    fn toggle(
        &mut self,
        c: &Connection,
        e: &Value,
        down: bool,
        count: u64,
        cancel: &AtomicBool,
        recovery: bool,
        deadline: Option<Instant>,
    ) -> Result<(), CoreError> {
        let mut next = self.clone();
        let (method, payload) = if let Some(b) = e["button"].as_u64() {
            if down {
                next.buttons.push(b)
            } else {
                next.buttons.retain(|x| *x != b)
            }
            (
                "Input.dispatchMouseEvent",
                next.mouse(
                    if down {
                        "mousePressed"
                    } else {
                        "mouseReleased"
                    },
                    b,
                    count,
                )?,
            )
        } else {
            let key = e["key"].as_str().unwrap();
            if down {
                next.keys.push(key.into())
            } else {
                next.keys.retain(|k| k != key)
            }
            (
                "Input.dispatchKeyEvent",
                key_event(key, down, modifiers(&next.keys)),
            )
        };
        if down {
            *self = next.clone()
        }
        cdp_mode_until(c, method, payload, down.then_some(cancel), recovery, deadline)?;
        *self = next;
        Ok(())
    }
    fn release_page(&mut self, c: &Connection, deadline: Instant) -> Result<(), CoreError> {
        // Cleanup must still release page input after Connection::close has
        // raised its abort flag. The release itself is the recovery action.
        let never = AtomicBool::new(false);
        let mut error = None;
        for b in self.buttons.clone().into_iter().rev() {
            if let Err(e) = self.toggle(c, &json!({"button":b}), false, 1, &never, true, Some(deadline)) {
                error = Some(e)
            }
        }
        for key in self.keys.clone().into_iter().rev() {
            if let Err(e) = self.toggle(c, &json!({"key":key}), false, 1, &never, true, Some(deadline)) {
                error = Some(e)
            }
        }
        error.map_or(Ok(()), Err)
    }
    fn page(
        &mut self,
        c: &Connection,
        e: &Value,
        geo: Option<&Geometry>,
        cancel: &AtomicBool,
    ) -> Result<Value, CoreError> {
        let op = e["op"].as_str().unwrap();
        if matches!(op, "click" | "down" | "scroll") {
            // The same window pixel may map to a different CSS pixel after zoom.
            let point = self
                .pos
                .ok_or_else(|| CoreError::new("position_required"))?;
            self.css = Some(
                geo.ok_or_else(|| CoreError::new("document_unavailable"))?
                    .point(point)?,
            );
        }
        match op {
            "state" => {}
            "releaseAll" => self.release_page(c, Instant::now() + Duration::from_secs(2))?,
            "move" | "moveBy" => {
                let g = geo.unwrap();
                let target = g.target(self.pos, e)?;
                let start = self
                    .pos
                    .unwrap_or(if op == "moveBy" { [0.5, 0.5] } else { target });
                let duration = e["durationMs"].as_u64().unwrap_or(0);
                let now = Instant::now();
                loop {
                    let elapsed = now.elapsed().as_millis() as u64;
                    let t = if elapsed >= duration {
                        1.
                    } else {
                        elapsed as f64 / duration as f64
                    };
                    let p = [
                        start[0] + (target[0] - start[0]) * t,
                        start[1] + (target[1] - start[1]) * t,
                    ];
                    let mut next = self.clone();
                    next.pos = Some(p);
                    next.css = Some(g.point(p)?);
                    cdp(
                        c,
                        "Input.dispatchMouseEvent",
                        next.mouse("mouseMoved", self.buttons.last().copied().unwrap_or(0), 0)?,
                        Some(cancel),
                    )?;
                    *self = next;
                    if t >= 1. {
                        break;
                    }
                    sleep_until_cancel((duration - elapsed).min(16), cancel, Some(&c.abort))?;
                }
            }
            "scroll" => {
                let mut wheel = self.mouse("mouseWheel", 0, 0)?;
                wheel["deltaX"] = e["dx"].clone();
                wheel["deltaY"] = e["dy"].clone();
                cdp(c, "Input.dispatchMouseEvent", wheel, Some(cancel))?;
            }
            "down" | "keyDown" => self.toggle(c, e, true, 1, cancel, false, None)?,
            "up" | "keyUp" => self.toggle(c, e, false, 1, cancel, false, None)?,
            "key" if matches!(e["key"].as_str(), Some("BrowserBack" | "BrowserForward")) => {
                page_history(|m, p| cdp(c, m, p, Some(cancel)), e["key"] == "BrowserForward")?;
            }
            "key" | "click" => {
                for n in 1..=e["count"].as_u64().unwrap_or(1) {
                    self.toggle(c, e, true, n, cancel, false, None)?;
                    self.toggle(c, e, false, n, cancel, false, None)?;
                }
            }
            "text" => {
                cdp(
                    c,
                    "Input.insertText",
                    json!({"text":e["text"]}),
                    Some(cancel),
                )?;
            }
            _ => return Err(CoreError::new("invalid_input_op")),
        }
        Ok(self.report())
    }
}

fn request(c: &Connection, s: &State, event: &Value, id: &str) -> Value {
    json!({"op":"input","via":s.route,"client":c.client,"action_id":id,
        "captureEpoch":s.epoch,"event":event,"session":c.session})
}

fn release(c: &Connection, s: &mut State) -> Result<(), CoreError> {
    release_with_deadline(c, s, Instant::now() + Duration::from_secs(2))
}

fn release_with_deadline(
    c: &Connection,
    s: &mut State,
    deadline: Instant,
) -> Result<(), CoreError> {
    if s.route == "page" {
        return s.release_page(c, deadline);
    }
    if s.route.is_empty() {
        return Ok(());
    }
    if c.channel.is_closed() {
        return Err(CoreError::new("source_unavailable"));
    }
    let never = AtomicBool::new(false);
    loop {
        let timeout = deadline.saturating_duration_since(Instant::now());
        if timeout.is_zero() {
            return Err(CoreError::new("timeout"));
        }
        let q = request(c, s, &json!({"op":"releaseAll"}), &new_uuid());
        match c
            .channel
            .call_with_stops_timeout(q, &never, &[], timeout)
        {
            Ok(r) => {
                if !matches!(r.json["result"].as_str(), Some("dispatched" | "verified")) {
                    return Err(CoreError::new("release_failed"));
                }
                s.sync(&r.json);
                if s.held() {
                    return Err(CoreError::new("release_failed"));
                }
                return Ok(());
            }
            Err(e) if e.code == "hand_busy" && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(15))
            }
            Err(e) if e.code == "capture_changed" && Instant::now() < deadline => {
                s.epoch = c
                    .channel
                    .call_with_stops_timeout(
                        json!({"op":"status","session":c.session}),
                        &never,
                        &[],
                        deadline.saturating_duration_since(Instant::now()),
                    )?
                    .json["captureEpoch"]
                    .as_u64()
                    .ok_or(e)?;
            }
            Err(e) => return Err(e),
        }
    }
}

pub(super) fn cleanup(c: &Connection) {
    let _ = release_held(c);
}

pub(super) fn cleanup_bounded(c: &Connection, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        match c.input.try_lock() {
            Ok(mut state) => {
                let _ = release_held_state(c, &mut state, deadline);
                return;
            }
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return,
        }
    }
}

// Native helpers may have released a held gesture on focus loss while
// the model was decoding. Distinguish a fresh state from a cached one.
pub(super) fn reconcile(c: &Connection) -> Value {
    let mut state = c.input.lock().unwrap();
    if !state.route.is_empty() && state.route != "page" {
        let q = request(c, &state, &json!({"op":"state","keys":[]}), &new_uuid());
        match c.read(q, &AtomicBool::new(false)) {
            Ok(reply) => state.sync(&reply),
            Err(err) => return json!({"error":err.code, "cached":state.snapshot()}),
        }
    }
    state.snapshot()
}

pub(super) fn release_held(c: &Connection) -> Result<bool, CoreError> {
    let mut s = c.input.lock().unwrap();
    release_held_state(c, &mut s, Instant::now() + Duration::from_secs(2))
}

pub(super) fn release_held_bounded(c: &Connection, timeout: Duration) -> Result<bool, CoreError> {
    let deadline = Instant::now() + timeout;
    loop {
        match c.input.try_lock() {
            Ok(mut state) => return release_held_state(c, &mut state, deadline),
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(CoreError::new("input_release_timeout"));
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(CoreError::new("input_state_poisoned"));
            }
        }
    }
}

fn release_held_state(c: &Connection, s: &mut State, deadline: Instant) -> Result<bool, CoreError> {
    if !s.held() {
        return Ok(false);
    }
    release_with_deadline(c, s, deadline)?;
    Ok(true)
}

pub(super) fn routes(c: &Connection) -> Value {
    let mut routes = vec![];
    if c.page_session.lock().unwrap().is_some() {
        routes.push("page")
    }
    if !c.desktop && !c.isolated.load(Ordering::Relaxed) {
        routes.push("window");
        if WINDOWS {
            routes.push("mouse");
        }
        if c.system_input && !c.background_only {
            routes.push("system")
        }
    }
    json!(routes)
}

/// Errors that may follow a native or page input whose reply was lost.
/// An explicit sent=false from preflight takes precedence.
pub fn uncertain_dispatch(code: &str) -> bool {
    code.starts_with("Input.")
        || code.ends_with(" browser_closed")
        || matches!(
            code,
            "aborted"
                | "unknown"
                | "source_unavailable"
                | "browser_closed"
                | "input_interrupted"
                | "cancelled"
                | "timeout"
                | "geometry_changed"
                | "release_failed"
                | "needs_foreground"
                | "window_changed"
                | "foreground_changed_after_dispatch"
        )
}

impl Batch {
    // Choose once before preflight. Never replay a partially sent batch
    // through a different backend, even if focus changes during dispatch.
    fn select_route(&mut self, state: &State, system_available: bool) {
        if self.automatic {
            if state.held() {
                self.via.clone_from(&state.route);
            } else if self.via != "page" && system_available {
                self.via = "system".into();
            }
        }
    }
}

pub(super) fn run(c: &Connection, batch: Batch, animations: bool, cancel: &AtomicBool)
    -> Result<(CallOutput, Option<[f64; 4]>), CoreError>
{
    // Observe completed gestures without adding delays between held events.
    let observe = batch.wait != Some(0) && batch.steps.last().and_then(|g| g.last())
        .is_some_and(|e| matches!(e["op"].as_str(), Some("click" | "scroll" | "key" | "text" | "up")));
    if !observe {
        let wait = batch.wait.unwrap_or_default();
        return Ok((dispatch(c, batch, animations, wait, cancel), None));
    }
    let opts = match batch.wait {
        Some(ms) => ObserveOpts { exact_wait_ms: ms, ..Default::default() },
        None => ObserveOpts { settle_max_ms: 320, ..Default::default() },
    };
    let (mut data, observation, change) = observe_dispatch(c, cancel,
        || Ok(dispatch(c, batch, animations, 0, cancel).data), opts)?;
    if data["sent"] == true { data["observation"] = json!(observation); }
    Ok((CallOutput::from_value(data), change))
}

fn dispatch(c: &Connection, mut batch: Batch, animations: bool, wait: u64, cancel: &AtomicBool) -> CallOutput {
    let mut state = c.input.lock().unwrap();
    let s = &mut *state;
    let mut receipts = vec![];
    let mut done = 0;
    let mut pending_id = None;
    let mut sent = false;
    let mut attempted = false;
    let mut step = 1;
    let mut scroll = None;
    let mut page_bounds = None;
    let result = (|| -> Result<(), CoreError> {
        if c.desktop {
            return Err(CoreError::new("single_window_required"));
        }
        let status = c.read(json!({"op":"visual-check","token":c.token}), cancel)?;
        if status["suspended"] == true { return Err(CoreError::new("suspended")); }
        if status["granted"] != true || !c.control.load(Ordering::Relaxed) {
            return Err(CoreError::new("control_required"));
        }
        let isolated = c.isolated.load(Ordering::Relaxed) || c.background_only;
        batch.select_route(s, c.system_input && !isolated && status["exactForeground"] == true);
        if batch.via == "system" && !c.system_input {
            return Err(CoreError::new("system_input_unsupported"));
        }
        let page = batch.via == "page";
        if isolated && !page {
            return Err(CoreError::new("background_input_only"));
        }
        if s.route != batch.via && s.held() {
            return Err(CoreError::new("input_route_held"));
        }
        let epoch = status["captureEpoch"]
            .as_u64()
            .ok_or_else(|| CoreError::new("capture_changed"))?;
        if let Some(expected) = batch.look_epoch {
            if status["exactForeground"] != true {
                return Err(CoreError::new("system_foreground_required"));
            }
            if epoch != expected {
                return Err(CoreError::new("capture_changed"));
            }
        }
        if s.route != batch.via {
            *s = State {
                route: batch.via.clone(),
                ..Default::default()
            }
        }
        if s.epoch != epoch && page {
            if s.held() {
                s.release_page(c, Instant::now() + Duration::from_secs(2))?
            }
            s.pos = None;
            s.css = None;
        }
        s.epoch = epoch;
        let events = || batch.steps.iter().flatten();
        let supported = if page {
            s.report()
        } else {
            let mut probe = json!({"op":"state"});
            if WINDOWS {
                probe["keys"] = json!(events().filter_map(|e| e.get("key")).collect::<Vec<_>>())
            }
            let r = c.read(request(c, s, &probe, &new_uuid()), cancel)?;
            s.sync(&r);
            r
        };
        if batch.look_epoch.is_some() {
            if s.held() {
                return Err(CoreError::new("input_route_held"));
            }
            // The cursor may have been unlocked during image matching.
            // The native system route also checks focus for each packet.
            let current = c.read(json!({"op":"status"}), cancel)?;
            if current["hiddenCenterCursor"] != true {
                return Err(CoreError::new("center_cursor_not_detected"));
            }
        }
        // Resolve an unpositioned wheel only after syncing the actual route.
        // Keep the move and wheel in one logical step and expose both receipts.
        if s.pos.is_none() && s.route != "system" {
            if let Some(group) = batch.steps.iter_mut().find(|g| g.iter().any(|e|
                matches!(e["op"].as_str(), Some("move" | "moveBy" | "scroll")))) {
                if group[0]["op"] == "scroll" {
                    let tail = c.tail.lock().unwrap();
                    let frame = tail.raw.as_ref().ok_or_else(|| CoreError::new("refresh_view_first"))?;
                    let [x,y,w,h] = crate::screen::viewport(&frame.meta());
                    group.insert(0,json!({"op":"move","x":x+w*0.5,"y":y+h*0.5}));
                }
            }
        }
        let events = || batch.steps.iter().flatten();
        let moves = events().any(|e| {
            matches!(
                e["op"].as_str(),
                Some("move" | "moveBy" | "down" | "click" | "scroll")
            )
        });
        let geometry = if page && moves {
            Some(Geometry::read(c, cancel)?)
        } else {
            None
        };
        page_bounds = geometry.as_ref().map(|g| g.bounds);
        let relative_size = if matches!(batch.via.as_str(), "window" | "mouse")
            && events().any(|e| e["op"] == "moveBy") {
            let info = c.read(json!({"op":"status"}), cancel)?;
            Some(
                parse_f64_2(&info["size"])
                    .filter(|size| size[0] > 0. && size[1] > 0.)
                    .ok_or_else(|| CoreError::new("capture_changed"))?,
            )
        } else {
            None
        };
        let mut future = s.clone();
        for (i, group) in batch.steps.iter().enumerate() {
            step = i + 1;
            for e in group {
                let prior = future.pos;
                future.advance(e, &supported)?;
                if let Some(size) = relative_size.filter(|_| e["op"] == "moveBy") {
                    let p = prior.unwrap_or([0.5, 0.5]);
                    let end = [
                        p[0] + e["dx"].as_f64().unwrap() / size[0],
                        p[1] + e["dy"].as_f64().unwrap() / size[1],
                    ];
                    if (!WINDOWS || future.buttons.is_empty())
                        && end.iter().any(|v| !(0.0..1.0).contains(v))
                    {
                        return Err(CoreError::new("outside_window"));
                    }
                    future.pos = Some(end)
                }
                if let Some(g) = geometry.as_ref() {
                    if matches!(e["op"].as_str(), Some("move" | "moveBy")) {
                        future.pos = Some(g.target(prior, e)?)
                    } else if matches!(e["op"].as_str(), Some("click" | "down" | "scroll")) {
                        g.point(future.pos.unwrap())?;
                    }
                }
            }
        }
        step = 1;
        for (i, group) in batch.steps.iter().enumerate() {
            step = i + 1;
            let point = group.first().filter(|e| e["op"] == "move" && group.len() > 1)
                .map(|e| [e["x"].as_f64().unwrap(), e["y"].as_f64().unwrap()]);
            let system_pointer = WINDOWS && s.route == "system";
            // A system pointer may be captured by the application. Never
            // simulate a flight to an absolute target or add movement packets.
            // A Windows click receipt already animates the approach and impact.
            // Drags still need the pre-positioning before button-down.
            let click = WINDOWS && group.get(1).is_some_and(|e| e["op"] == "click");
            if let Some(p) = point.filter(|_| animations && !click && !s.held() && !system_pointer) {
                glide_to_target(c, true, p, None, None, cancel)?;
            }
            for (event_index, e) in group.iter().enumerate() {
                if cancelled(cancel, Some(&c.abort)) {
                    return Err(CoreError::new("aborted"));
                }
                let op = e["op"].as_str().unwrap();
                let more = event_index + 1 < group.len() || i + 1 < batch.steps.len();
                if op == "wait" {
                    c.begin_event(step, op, more, s, receipts.last())?;
                    c.wait_input(e["ms"].as_u64().unwrap(), cancel)?;
                    receipts.push(json!({"step":step,"op":op,"result":"completed"}));
                    continue;
                }
                let actual = !matches!(op, "state" | "releaseAll");
                if page && actual && !matches!(op, "keyUp" | "up") {
                    check_page(c, cancel, Some(epoch))?;
                }
                c.begin_event(step, op, more, s, receipts.last())?;
                let releasing = op == "releaseAll" && s.held();
                attempted = actual || releasing;
                let mut receipt = if page {
                    s.page(c, e, geometry.as_ref(), cancel)?
                } else {
                    let id = new_uuid();
                    let mut q = request(c, s, e, &id);
                    if WINDOWS && batch.automatic && batch.via == "window" && matches!(op, "click" | "scroll") {
                        q["autoPointer"] = json!(true);
                    }
                    pending_id = Some(id.clone());
                    let mut r = c.read(q, cancel)?;
                    if !matches!(r["result"].as_str(), Some("dispatched" | "verified")) {
                        return Err(CoreError::new(r["result"].as_str().unwrap_or("unknown")));
                    }
                    s.sync(&r);
                    r["actionID"] = json!(id);
                    pending_id = None;
                    r
                };
                attempted = false;
                sent |= actual || (op == "releaseAll" && releasing);
                if animations && WINDOWS {
                    let fx = match op {
                        "click" => Some(json!({"kind":"click"})),
                        "scroll" => Some(json!({"kind":"scroll","delta":e["dy"]})),
                        "key" => Some(json!({"kind":"key","key":human_key_badge(e["key"].as_str().unwrap())})),
                        "text" => Some(json!({"kind":"type","charCount":e["text"].as_str().unwrap().chars().count()})),
                        "down" if group.len() == 4 && group[2]["op"] == "move" =>
                            Some(json!({"kind":"drag","toX":group[2]["x"],"toY":group[2]["y"],"moveMs":group[2]["durationMs"]})),
                        _ => None,
                    };
                    if let Some(mut fx) = fx {
                        if system_pointer { fx["systemPointer"] = json!(true); }
                        if let Some([x,y]) = s.pos {
                            fx["x"] = json!(x);
                            fx["y"] = json!(y);
                        }
                        emit_fx(c, true, fx);
                    }
                }
                receipt["op"] = json!(if op == "text" { "type" } else { op });
                receipt["step"] = json!(step);
                receipts.push(receipt);
            }
            done += 1;
        }
        let wheel = page && events().any(|e| e["op"] == "scroll");
        let delay = if wheel && batch.wait.is_none() { 100 } else { wait };
        if delay > 0 {
            c.wait_input(delay, cancel)?;
        }
        if wheel {
            // The receipt measures the document, not a nested scrolling panel.
            if let (Some(g), Ok(after)) = (geometry, cdp(c, "Page.getLayoutMetrics", json!({}), Some(cancel))) {
                scroll = document_scroll(&g.metrics, &after);
            }
        }
        Ok(())
    })();
    c.sync.0.lock().unwrap().progress = None;
    let mut out = json!({"ok":result.is_ok(),"via":batch.via,"done":done,"sent":sent});
    let frame = c.tail.lock().unwrap().raw.as_ref().map(CapturedFrame::meta);
    for receipt in &mut receipts { project_position(receipt, frame.as_ref()); }
    if let Some((_, pixel)) = batch.last_click.filter(|(index, _)| *index < done) {
        out["lastClickPoint"] = json!(pixel);
    }
    if let Some(measurement) = scroll { out["documentScroll"] = measurement; }
    if let Some(last) = receipts
        .iter()
        .rev()
        .find(|r| r.get("via").is_some())
        .or_else(|| receipts.last())
    {
        for k in [
            "result",
            "actionID",
            "clickVia",
            "scrollVia",
            "position",
            "buttons",
            "heldKeys",
            "supportedButtons",
            "supportedKeys",
            "relativeMotion",
            "modifierState",
            "physicalCodes",
            "scanCodes",
            "virtualKeys",
        ] {
            if let Some(v) = last.get(k) {
                out[k] = v.clone();
            }
        }
    }
    if let Err(err) = result {
        if err.code == "outside_webpage" {
            let range = c.tail.lock().unwrap().raw.as_ref()
                .and_then(|view| page_bounds.and_then(|bounds| page_point_range(&view.meta(), bounds)));
            if let Some([l,t,r,b]) = range {
                out["hint"] = json!(format!("Webpage coordinates (0..1000): x={l}..{r}, y={t}..{b}."));
            }
        }
        out["error"] = json!(err.code);
        out["step"] = json!(step);
        // A native event can emit several packets (text, drag, double click).
        if let Some(ref id) = pending_id {
            out["actionID"] = json!(id);
            if err.code == "aborted" {
                c.stop_flow(id);
            }
        }
        if attempted && (pending_id.is_some() || uncertain_dispatch(&err.code)) {
            out["sent"] = if sent || err.code == "foreground_changed_after_dispatch" {
                json!(true)
            } else {
                Value::Null
            };
            out["hint"] = if err.code == "system_foreground_required" {
                json!("System input requires the connected window in the foreground. Input may be incomplete. Recheck vision status and the current frame before retrying.")
            } else {
                json!("Input may be incomplete. Check the target before repeating any action.")
            };
        }
        // A handover transfers the same connection and its held gesture.
        // A user interruption, cancellation or delivery error still releases.
        if err.code == "handover" {
            out["inherited"] = json!(s.held());
            out["nextStep"] = json!(step);
        } else if attempted || s.held() {
            match release(c, s) {
                Ok(()) => {
                    out["released"] = json!(true);
                    out["buttons"] = json!(s.buttons);
                    out["heldKeys"] = json!(s.keys);
                }
                Err(e) => out["releaseError"] = json!(e.code),
            }
        }
        if let Some(last) = receipts.last() {
            out["partial"] = last.clone()
        }
    }
    out["receipts"] = Value::Array(receipts);
    CallOutput::from_value(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cdp_reply_failure_does_not_imply_unsent_input() {
        for code in [
            "timeout",
            "Input.dispatchMouseEvent browser_closed",
            "Input.dispatchKeyEvent session closed",
            "Input.insertText protocol error",
        ] {
            assert!(uncertain_dispatch(code));
        }
        assert!(!uncertain_dispatch("position_required"));
    }
    #[test]
    fn route_selection_preserves_explicit_routes_and_held_gestures() {
        let select = |via: Option<&str>, page, system_available, state: &State| {
            let mut input = json!({"actions":[{"op":"state"}]});
            if let Some(v) = via { input["via"] = json!(v); }
            let mut batch = compile(&input, None, page).unwrap();
            batch.select_route(state, system_available);
            batch.via
        };
        let mut state = State::default();
        assert_eq!(select(None,false,true,&state),"system");
        assert_eq!(select(None,false,false,&state),"window");
        assert_eq!(select(None,true,true,&state),"page");
        assert_eq!(select(Some("window"),false,true,&state),"window");
        state.route = "window".into();
        state.buttons.push(1);
        assert_eq!(select(None,false,true,&state),"window");
        state.route = "system".into();
        assert_eq!(select(None,false,false,&state),"system");
    }

    #[test]
    fn action_positions_and_physical_deltas_are_distinct() {
        let frame = FrameMeta {
            image_id: "id".into(),
            size: [800., 600.],
            pixels: [100., 50., 400., 300.],
            image_size: [200, 150],
        };
        let args = json!({"actions":[{"op":"move","x":50,"y":20},{"op":"moveBy","dx":-63,"dy":29},{"op":"click","button":"right"}]});
        let b = compile(&args, Some(&frame), true).unwrap();
        assert_eq!(b.via, "page");
        assert_eq!(b.steps[0][0]["x"], 0.15);
        assert!((b.steps[0][0]["y"].as_f64().unwrap() - 56. / 600.).abs() < 1e-12);
        assert_eq!(b.steps[1][0], json!({"op":"moveBy","dx":-63,"dy":29}));
        assert_eq!(b.steps[2][0]["button"], 3);
        assert_eq!(
            compile(&args, None, false).err().unwrap().code,
            "refresh_view_first"
        );
        let rel = compile(
            &json!({"actions":[{"op":"moveBy","dx":-10},{"op":"releaseAll"}]}),
            None,
            false,
        )
        .unwrap();
        assert_eq!(rel.via, "window");
    }
    #[test]
    fn invalid_tail_rejects_the_batch_before_dispatch() {
        for key in [
            "scan:0x100",
            "scan:0xE000",
            "vk:0x07",
            "vk:0xff",
            "F25",
            "Key??",
        ] {
            let args = json!({"actions":[{"op":"click"},{"op":"key","key":key}]});
            assert_eq!(
                compile(&args, None, false).err().unwrap().code,
                "unsupported_key"
            );
        }
        for key in [
            "scan:0xFF",
            "scan:0xE01D",
            "vk:0x08",
            "vk:0xfe",
            "Digit0",
            "F24",
            "Numpad9",
        ] {
            canonical(&json!(key)).unwrap();
        }
        let bad = json!({"actions":[{"op":"click"},{"op":"key","key":"A","button":2}]});
        assert_eq!(
            normalize_call("screen", &bad).unwrap_err().code,
            "invalid_action_fields"
        );
        assert!(compile(
            &json!({"text":"oops","actions":[{"op":"click"}]}),
            None,
            false
        )
        .is_err());
    }
    #[test]
    fn many_physical_keys_release_in_reverse_order() {
        let keys = (1..=24).map(|i| format!("F{i}")).collect::<Vec<_>>();
        let b = compile(&json!({"actions":[{"op":"chord","keys":keys}]}), None, true).unwrap();
        let mut s = State {
            route: "page".into(),
            ..Default::default()
        };
        let caps = s.report();
        assert_eq!(b.steps[0].len(), 48);
        for (i, e) in b.steps[0].iter().enumerate() {
            s.advance(e, &caps).unwrap();
            if i == 23 {
                assert_eq!(s.keys, keys)
            }
            if i == 24 {
                assert_eq!(e["key"], "F24")
            }
        }
        assert!(!s.held());
    }
    #[test]
    fn page_modifiers_buttons_and_caps_reflect_held_state() {
        let mut s = State {
            route: "page".into(),
            ..Default::default()
        };
        let caps = s.report();
        assert_eq!(
            s.advance(&json!({"op":"down","button":1}), &caps)
                .unwrap_err()
                .code,
            "position_required"
        );
        s.pos = Some([0.4, 0.5]);
        s.css = Some((10., 20.));
        for b in [1, 3, 5] {
            s.advance(&json!({"op":"down","button":b}), &caps).unwrap();
        }
        for k in ["ControlLeft", "ShiftRight"] {
            s.advance(&json!({"op":"keyDown","key":k}), &caps).unwrap();
        }
        let motion = s.mouse("mouseMoved", 5, 0).unwrap();
        assert_eq!(motion["buttons"], 19);
        assert_eq!(motion["modifiers"], 10);
        assert_eq!(key_event("KeyA", true, 0)["text"], "a");
        assert_eq!(key_event("KeyA", true, 8)["text"], "A");
        assert!(key_event("KeyA", false, 8).get("text").is_none());
        assert!(key_event("KeyA", true, 2).get("text").is_none());
        assert_eq!(key_event("Numpad1", true, 0)["location"], 3);
        assert_eq!(key_event("ShiftRight", true, 8)["location"], 2);
        assert_eq!(
            s.advance(&json!({"op":"click","button":6}), &caps)
                .unwrap_err()
                .code,
            "unsupported_button"
        );
        s.advance(&json!({"op":"releaseAll"}), &caps).unwrap();
        assert!(!s.held());
    }
}
