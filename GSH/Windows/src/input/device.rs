//! Window messages have independent coordinates and held state. Only the
//! system path emits OS input. Releases for inputs we own remain
//! possible after focus loss, but new presses require the exact foreground HWND.
use super::*;
mod navigation;

#[derive(Clone)]
struct Key {
    name: String,
    vk: u16,
    scan: u16,
    physical: bool,
    target: HWND,
    shortcut: bool,
}
fn numbered(s: &str, prefix: &str, max: u16) -> Option<u16> {
    s.strip_prefix(prefix)?
        .parse::<u16>()
        .ok()
        .filter(|n| *n <= max)
}
fn virtual_key(s: &str) -> Result<u16> {
    let letter = s.strip_prefix("key").unwrap_or(s);
    if letter.len() == 1 && letter.as_bytes()[0].is_ascii_alphanumeric() {
        return Ok(letter.as_bytes()[0].to_ascii_uppercase() as u16);
    }
    if let Some(n) = numbered(s, "digit", 9) {
        return Ok(48 + n);
    }
    if let Some(n) = numbered(s, "numpad", 9) {
        return Ok(96 + n);
    }
    if let Some(n) = numbered(s, "f", 24).filter(|n| *n > 0) {
        return Ok(111 + n);
    }
    Ok(match s {
        "backspace" => 8,
        "tab" => 9,
        "clear" => 12,
        "enter" | "return" | "numpadenter" => 13,
        "pause" => 19,
        "capslock" => 20,
        "escape" | "esc" => 27,
        "space" => 32,
        "pageup" => 33,
        "pagedown" => 34,
        "end" => 35,
        "home" => 36,
        "left" | "arrowleft" => 37,
        "up" | "arrowup" => 38,
        "right" | "arrowright" => 39,
        "down" | "arrowdown" => 40,
        "printscreen" => 44,
        "insert" => 45,
        "delete" | "del" => 46,
        "metaleft" | "win" | "meta" => 91,
        "metaright" => 92,
        "contextmenu" => 93,
        "numpadmultiply" => 106,
        "numpadadd" => 107,
        "numpadsubtract" => 109,
        "numpaddecimal" => 110,
        "numpaddivide" => 111,
        "browserback" => 166,
        "browserforward" => 167,
        "audiovolumemute" => 173,
        "audiovolumedown" => 174,
        "audiovolumeup" => 175,
        "mediatracknext" => 176,
        "mediatrackprevious" => 177,
        "mediastop" => 178,
        "mediaplaypause" => 179,
        "numlock" => 144,
        "scrolllock" => 145,
        "shift" | "shiftleft" => 160,
        "shiftright" => 161,
        "ctrl" | "control" | "controlleft" => 162,
        "controlright" => 163,
        "alt" | "altleft" => 164,
        "altright" => 165,
        "semicolon" | ";" => 186,
        "equal" | "=" => 187,
        "comma" | "," => 188,
        "minus" | "-" => 189,
        "period" | "." => 190,
        "slash" | "/" => 191,
        "backquote" | "`" => 192,
        "bracketleft" | "[" => 219,
        "backslash" | "\\" => 220,
        "bracketright" | "]" => 221,
        "quote" | "'" => 222,
        "intlbackslash" => 226,
        _ => bail!("unsupported_key"),
    })
}
fn decode(name: &str) -> Result<Key> {
    let s = name.to_ascii_lowercase();
    let hex = |v: &str| {
        u16::from_str_radix(v, 16)
            .ok()
            .filter(|v| *v > 0)
            .context("unsupported_key")
    };
    let (vk, scan, physical) = if let Some(code) = s.strip_prefix("scan:0x") {
        let scan = hex(code)?;
        ensure!(
            matches!(scan >> 8, 0 | 0xe0) && scan & 255 != 0,
            "unsupported_key"
        );
        let vk = unsafe { MapVirtualKeyW(scan as u32, MAPVK_VSC_TO_VK_EX) } as u16;
        (vk, scan, true)
    } else {
        let raw = s.strip_prefix("vk:0x");
        let vk = if let Some(code) = raw {
            hex(code)?
        } else {
            virtual_key(&s)?
        };
        ensure!((8..=254).contains(&vk), "unsupported_key");
        let scan = if s == "numpadenter" {
            0xe01c
        } else {
            (unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC_EX) }) as u16
        };
        (vk, scan, raw.is_none() && scan != 0 && scan >> 8 != 0xe1)
    };
    Ok(Key {
        name: name.into(),
        vk,
        scan,
        physical,
        target: HWND::default(),
        shortcut: false,
    })
}
fn mouse(flags: MOUSE_EVENT_FLAGS, data: u32, dx: i32, dy: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}
fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}
fn inject(input: INPUT) -> Result<()> {
    ensure!(
        unsafe { SendInput(&[input], size_of::<INPUT>() as i32) } == 1,
        "system_input_blocked"
    );
    Ok(())
}
fn key_input(k: &Key, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if k.scan >> 8 == 0xe0 {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if k.physical {
        flags |= KEYEVENTF_SCANCODE;
    }
    keyboard(if k.physical { 0 } else { k.vk }, k.scan & 255, flags)
}
struct Button {
    number: u8,
    mask: usize,
    vk: i32,
    x: u32,
    msg: u32,
    down: MOUSE_EVENT_FLAGS,
    up: MOUSE_EVENT_FLAGS,
}
fn button(v: &Value) -> Result<Button> {
    let number = match v.as_str() {
        Some("left") => 1,
        Some("middle") => 2,
        Some("right") => 3,
        Some("back") => 4,
        Some("forward") => 5,
        _ if v.is_null() => 1,
        _ => v.as_u64().context("unsupported_button")?,
    };
    let (mask, vk, x, msg, down, up) = match number {
        1 => (
            1,
            1,
            0,
            WM_LBUTTONDOWN,
            MOUSEEVENTF_LEFTDOWN,
            MOUSEEVENTF_LEFTUP,
        ),
        2 => (
            16,
            4,
            0,
            WM_MBUTTONDOWN,
            MOUSEEVENTF_MIDDLEDOWN,
            MOUSEEVENTF_MIDDLEUP,
        ),
        3 => (
            2,
            2,
            0,
            WM_RBUTTONDOWN,
            MOUSEEVENTF_RIGHTDOWN,
            MOUSEEVENTF_RIGHTUP,
        ),
        4 => (32, 5, 1, WM_XBUTTONDOWN, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP),
        5 => (64, 6, 2, WM_XBUTTONDOWN, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP),
        _ => bail!("unsupported_button"),
    };
    Ok(Button {
        number: number as u8,
        mask,
        vk,
        x,
        msg,
        down,
        up,
    })
}
fn cursor() -> Result<POINT> {
    let mut p = POINT::default();
    unsafe {
        GetCursorPos(&mut p)?;
    }
    Ok(p)
}
fn pressed(vk: i32) -> bool {
    vk != 0 && unsafe { GetAsyncKeyState(vk) } < 0
}
fn axes(e: &Value) -> Result<(i32, i32)> {
    let axis = |k: &str| {
        e.get(k)
            .map_or(Some(0), Value::as_i64)
            .and_then(|n| i32::try_from(n).ok())
            .context("invalid_delta")
    };
    Ok((axis("dx")?, axis("dy")?))
}
fn interpolate(a: POINT, b: POINT, f: f64) -> POINT {
    let line = |x: i32, y: i32| (x as f64 + (y as f64 - x as f64) * f).round() as i32;
    POINT {
        x: line(a.x, b.x),
        y: line(a.y, b.y),
    }
}
fn relative_step(a: POINT, b: POINT) -> INPUT {
    mouse(MOUSEEVENTF_MOVE, 0, b.x - a.x, b.y - a.y)
}
fn absolute_input(p: POINT) -> Result<INPUT> {
    let axis = |x: i32, l: i32, w: i32| -> Result<i32> {
        ensure!(w > 1 && (l..l + w).contains(&x), "outside_display");
        Ok(((x - l) as f64 * 65535. / (w - 1) as f64).round() as i32)
    };
    unsafe {
        Ok(mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            0,
            axis(
                p.x,
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
            )?,
            axis(
                p.y,
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )?,
        ))
    }
}
#[derive(Default)]
pub(super) struct Device {
    win: Option<Window>,
    system: bool,
    pos: Option<POINT>,
    capture: HWND,
    hover: HWND,
    hover_since: Option<Instant>,
    keys: Vec<Key>,
    buttons: Vec<Button>,
    keyboard: Option<Keyboard>,
    selection: Option<navigation::Selection>,
    navigation_fallback: bool,
}
impl Drop for Device {
    fn drop(&mut self) {
        let _ = self.release();
        self.leave();
    }
}
impl Device {
    pub(super) fn held(&self) -> bool {
        !self.keys.is_empty() || !self.buttons.is_empty()
    }
    pub(super) fn needs_tick(&self) -> bool {
        self.hover_since.is_some() || self.held()
    }
    fn has(&self, vk: u16) -> bool {
        self.keys.iter().any(|k| k.vk == vk)
    }
    fn ctrl(&self) -> bool {
        self.has(162) || self.has(163) || self.has(17)
    }
    fn shift(&self) -> bool {
        self.has(160) || self.has(161) || self.has(16)
    }
    fn mask(&self) -> usize {
        self.buttons.iter().fold(0, |m, b| m | b.mask)
            | if self.ctrl() { 8 } else { 0 }
            | if self.shift() { 4 } else { 0 }
    }
    fn leave(&mut self) {
        if let Some(w) = self.win {
            if !self.hover.is_invalid() && w.check().is_ok() {
                let _ = post(w, self.hover, 0x02a3, 0, 0); // WM_MOUSELEAVE
            }
        }
        self.hover = HWND::default();
        self.hover_since = None;
    }
    pub(super) fn tick(&mut self) {
        let Some(w) = self.win else { return };
        if w.check().is_err()
            || w.minimized()
            || (self.system && self.held() && !w.exact_foreground())
        {
            let _ = self.release();
            self.leave();
            return;
        }
        if self
            .hover_since
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(400))
        {
            self.hover_since = None;
            if let Ok(at) = self.at(w, self.hover) {
                let _ = post(w, self.hover, 0x02a1, self.mask(), at); // WM_MOUSEHOVER
            }
        }
    }
    fn screen(&self, w: Window) -> Result<POINT> {
        if self.system {
            return cursor();
        }
        let p = self.pos.context("position_required")?;
        let [x, y, ..] = w.bounds()?;
        Ok(POINT {
            x: x + p.x,
            y: y + p.y,
        })
    }
    fn at(&self, w: Window, h: HWND) -> Result<isize> {
        packed(local(h, self.screen(w)?)?)
    }
    fn pointer(&self, w: Window) -> Result<HWND> {
        if self.system {
            ensure!(
                inside(w, unsafe { WindowFromPoint(cursor()?) }),
                "system_cursor_outside"
            );
            Ok(hwnd(w.id))
        } else if self.buttons.is_empty() {
            hit(w, self.screen(w)?)
        } else {
            ensure!(inside(w, self.capture), "target_changed");
            Ok(self.capture)
        }
    }
    fn check(&self, w: Window) -> Result<()> {
        w.check()?;
        ensure!(!w.minimized(), "suspended");
        if self.system {
            ensure!(w.exact_foreground(), "system_foreground_required");
            for vk in [160, 161, 162, 163, 164, 165, 91, 92] {
                ensure!(self.has(vk) || !pressed(vk as i32), "system_input_conflict");
            }
            for vk in [1, 2, 4, 5, 6] {
                ensure!(
                    self.buttons.iter().any(|b| b.vk == vk) || !pressed(vk),
                    "system_input_conflict"
                );
            }
        }
        Ok(())
    }
    fn move_event(
        &mut self,
        w: Window,
        event: &Value,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        let [l, t, width, height] = w.bounds()?;
        let relative = event["op"] == "moveBy";
        let (dx, dy) = axes(event)?;
        // Distribute relative units by cumulative rounded displacement, never
        // by observed cursor position (games can hide, clip or recenter it).
        let start = if self.system && relative {
            POINT::default()
        } else if self.system {
            let p = cursor()?;
            POINT {
                x: p.x - l,
                y: p.y - t,
            }
        } else {
            self.pos.unwrap_or(POINT {
                x: width / 2,
                y: height / 2,
            })
        };
        let end = if relative {
            POINT {
                x: start.x.checked_add(dx).context("point_overflow")?,
                y: start.y.checked_add(dy).context("point_overflow")?,
            }
        } else {
            point(event, [0, 0, width, height])?
        };
        if !self.system && self.buttons.is_empty() {
            ensure!(
                (0..width).contains(&end.x) && (0..height).contains(&end.y),
                "outside_window"
            );
        }
        let duration = event["durationMs"].as_u64().unwrap_or(0);
        let begin = Instant::now();
        let mut prev = start;
        loop {
            check()?;
            self.check(w)?;
            ensure!(w.bounds()? == [l, t, width, height], "geometry_changed");
            let f = if duration == 0 {
                1.0
            } else {
                (begin.elapsed().as_secs_f64() * 1000. / duration as f64).min(1.)
            };
            let p = interpolate(start, end, f);
            if self.system {
                if relative {
                    if p != prev {
                        inject(relative_step(prev, p))?;
                    }
                } else {
                    inject(absolute_input(POINT {
                        x: l + p.x,
                        y: t + p.y,
                    })?)?;
                }
            } else {
                let pos = POINT {
                    x: l.checked_add(p.x).context("point_overflow")?,
                    y: t.checked_add(p.y).context("point_overflow")?,
                };
                let h = if self.buttons.is_empty() {
                    hit(w, pos)?
                } else {
                    self.capture
                };
                let at = packed(local(h, pos)?)?;
                if self.hover != h {
                    self.leave();
                }
                post(w, h, WM_MOUSEMOVE, self.mask(), at)?;
                self.hover = h;
                self.hover_since = Some(Instant::now());
                self.pos = Some(p);
            }
            prev = p;
            if f >= 1. {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(8));
        }
    }
    fn down(&mut self, w: Window, b: Button, double: bool) -> Result<()> {
        ensure!(
            !self.buttons.iter().any(|v| v.number == b.number),
            "button_held"
        );
        let h = self.pointer(w)?;
        let baseline = focus(w)?;
        self.check(w)?;
        if self.system {
            ensure!(!pressed(b.vk), "system_input_conflict");
            inject(mouse(b.down, b.x, 0, 0))?;
        } else {
            let msg = if double && unsafe { GetClassLongW(h, GCL_STYLE) } & CS_DBLCLKS.0 != 0 {
                b.msg + 2
            } else {
                b.msg
            };
            post(
                w,
                h,
                msg,
                self.mask() | b.mask | ((b.x as usize) << 16),
                self.at(w, h)?,
            )?;
            self.keyboard = Some(Keyboard {
                win: w,
                target: h,
                baseline,
                tab_pending: false,
            });
        }
        self.capture = h;
        self.buttons.push(b);
        Ok(())
    }
    fn up(&mut self, w: Window, n: u8) -> Result<()> {
        let i = self
            .buttons
            .iter()
            .position(|b| b.number == n)
            .context("button_not_held")?;
        let b = &self.buttons[i];
        if self.system {
            inject(mouse(b.up, b.x, 0, 0))?;
        } else {
            post(
                w,
                self.capture,
                b.msg + 1,
                (self.mask() & !b.mask) | ((b.x as usize) << 16),
                self.at(w, self.capture).unwrap_or(0),
            )?;
        }
        self.buttons.remove(i);
        // Capture lasts until the last button goes up. Re-hit-test at the
        // release position and notify the newly exposed child of the pointer.
        if !self.system && self.buttons.is_empty() {
            let next = self.screen(w).and_then(|p| hit(w, p)).ok();
            if next != Some(self.capture) {
                self.leave();
                if let Some(h) = next {
                    if let Ok(at) = self.at(w, h) {
                        if post(w, h, WM_MOUSEMOVE, self.mask(), at).is_ok() {
                            self.hover = h;
                            self.hover_since = Some(Instant::now());
                        }
                    }
                }
            }
        }
        Ok(())
    }
    fn target(&mut self, w: Window) -> Result<HWND> {
        let current = focus(w)?;
        let h = if let Some(cache) = &self.keyboard {
            let h = cache.resolve(current)?;
            if current != cache.baseline {
                self.keyboard = None;
            }
            h
        } else if current.is_invalid() {
            hwnd(w.id)
        } else {
            current
        };
        ensure!(
            inside(w, h) && unsafe { IsWindowVisible(h).as_bool() && IsWindowEnabled(h).as_bool() },
            "keyboard_target_changed"
        );
        Ok(h)
    }
    fn post_key(&self, w: Window, k: &Key, up: bool) -> Result<()> {
        if self.system {
            return inject(key_input(k, up));
        }
        ensure!(k.vk != 0, "unsupported_key");
        let vk = match k.vk {
            160 | 161 => 16,
            162 | 163 => 17,
            164 | 165 => 18,
            v => v,
        };
        let alt = self.has(164) || self.has(165) || self.has(18);
        let msg = match (up, alt || vk == 18) {
            (true, true) => WM_SYSKEYUP,
            (true, false) => WM_KEYUP,
            (false, true) => WM_SYSKEYDOWN,
            _ => WM_KEYDOWN,
        };
        let bits = 1u32
            | (((k.scan & 255) as u32) << 16)
            | ((k.scan >> 8 == 0xe0) as u32) << 24
            | (alt as u32) << 29
            | if up { 0xc0000000 } else { 0 };
        post(w, k.target, msg, vk as usize, bits as isize)
    }
    fn key_down(&mut self, w: Window, mut k: Key) -> Result<()> {
        ensure!(!self.keys.iter().any(|v| v.same(&k)), "key_held");
        if self.system {
            ensure!(!pressed(k.vk as i32), "system_input_conflict");
        } else {
            k.target = self.target(w)?;
            let editable = edit(k.target) || rich_edit(k.target);
            if k.vk == 9 && editable && !self.ctrl() {
                let next = unsafe { GetNextDlgTabItem(hwnd(w.id), k.target, self.shift()) }.ok();
                if let Some(next) =
                    next.filter(|&h| h != k.target && inside(w, h) && (edit(h) || rich_edit(h)))
                {
                    // Virtual tab order avoids calling SetFocus on a background dialog.
                    self.keyboard = Some(Keyboard {
                        win: w,
                        target: next,
                        baseline: focus(w)?,
                        tab_pending: false,
                    });
                    self.selection = None;
                    k.shortcut = true;
                }
            }
            if k.vk == 9 && !k.shortcut {
                self.keyboard = Some(Keyboard {
                    win: w,
                    target: k.target,
                    baseline: focus(w)?,
                    tab_pending: true,
                });
            }
            if editable && matches!(k.vk, 35 | 36 | 37 | 39) && !self.has(164) && !self.has(165) {
                k.shortcut = self.navigate(w, k.target, k.vk)?;
                if !k.shortcut {
                    self.selection = None;
                    ensure!(self.target(w)? == k.target, "keyboard_target_changed");
                    self.navigation_fallback = true;
                }
            } else if editable && (self.ctrl() || self.shift()) {
                let shortcut = match (self.ctrl(), self.shift(), k.vk) {
                    (true, false, 65) => Some("ctrl+a"),
                    (true, false, 90) => Some("ctrl+z"),
                    _ => None,
                };
                if let Some(name) = shortcut {
                    key(w, k.target, name)?;
                    self.selection = None;
                    k.shortcut = true;
                }
            }
        }
        if !k.shortcut {
            self.post_key(w, &k, false)?;
        }
        self.keys.push(k);
        Ok(())
    }
    fn key_up(&mut self, w: Window, k: &Key) -> Result<()> {
        let i = self
            .keys
            .iter()
            .position(|v| v.same(k))
            .context("key_not_held")?;
        if !self.keys[i].shortcut {
            self.post_key(w, &self.keys[i], true)?;
        }
        self.keys.remove(i);
        Ok(())
    }
    fn release(&mut self) -> Result<()> {
        let Some(w) = self.win else { return Ok(()) };
        if !self.system && w.check().is_err() {
            self.keys.clear();
            self.buttons.clear();
            return Ok(());
        }
        for i in (0..self.buttons.len()).rev() {
            let _ = self.up(w, self.buttons[i].number);
        }
        for i in (0..self.keys.len()).rev() {
            let _ = self.key_up(w, &self.keys[i].clone());
        }
        ensure!(!self.held(), "release_failed");
        Ok(())
    }
    fn text(&mut self, w: Window, s: &str, check: &dyn Fn() -> Result<()>) -> Result<()> {
        ensure!(!s.is_empty(), "invalid_text");
        let h = if self.system {
            hwnd(w.id)
        } else {
            self.target(w)?
        };
        self.selection = None;
        let editable = !self.system && (edit(h) || rich_edit(h));
        for unit in s.encode_utf16() {
            check()?;
            self.check(w)?;
            if self.system {
                let down = keyboard(0, unit, KEYEVENTF_UNICODE);
                let up = keyboard(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
                match unsafe { SendInput(&[down, up], size_of::<INPUT>() as i32) } {
                    2 => (),
                    1 => {
                        let _ = inject(up);
                        bail!("unknown")
                    }
                    _ => bail!("system_input_blocked"),
                }
            } else {
                ensure!(self.target(w)? == h, "keyboard_target_changed");
                let ch = if unit == 10 { 13 } else { unit as usize };
                if editable {
                    // Complete edits before a subsequent synchronous EM_GETSEL.
                    send_control(h, WM_CHAR, ch, 1)?;
                } else {
                    post(w, h, WM_CHAR, ch, 1)?;
                }
            }
        }
        Ok(())
    }
    fn scroll(&self, w: Window, event: &Value) -> Result<()> {
        let (dx, dy) = axes(event)?;
        let h = self.pointer(w)?;
        let p = self.screen(w)?;
        ensure!(
            dx.unsigned_abs() <= 32767 && dy.unsigned_abs() <= 32767,
            "invalid_scroll"
        );
        for (horizontal, d) in [(true, dx), (false, dy)] {
            if d == 0 {
                continue;
            }
            let d = d as i16;
            let delta = if horizontal { d } else { -d };
            self.check(w)?;
            if self.system {
                inject(mouse(
                    if horizontal {
                        MOUSEEVENTF_HWHEEL
                    } else {
                        MOUSEEVENTF_WHEEL
                    },
                    delta as u32,
                    0,
                    0,
                ))?;
            } else {
                post(
                    w,
                    h,
                    if horizontal {
                        WM_MOUSEHWHEEL
                    } else {
                        WM_MOUSEWHEEL
                    },
                    self.mask() | ((delta as u16 as usize) << 16),
                    packed(p)?,
                )?;
            }
        }
        Ok(())
    }
    fn execute(&mut self, job: &Work, automation: Option<&Automation>) -> Result<Value> {
        let w = job.target;
        let q = &job.q;
        let event = &q["event"];
        let op = event["op"].as_str().context("invalid_input_op")?;
        let system = match q["via"].as_str() {
            Some("window" | "mouse") => false,
            Some("system") => true,
            _ => bail!("invalid_via"),
        };
        let mut click_via = None;
        let mut scroll_via = None;
        let check = || -> Result<()> {
            ensure!(!job.stop.load(Ordering::Acquire), "cancelled");
            ensure!(
                q["backgroundOnly"] != true || !w.foreground(),
                "target_foreground"
            );
            Ok(())
        };
        ensure!(self.win.is_none_or(|v| v == w), "target_changed");
        ensure!(!self.held() || self.system == system, "input_route_held");
        self.win = Some(w);
        if system != self.system {
            self.leave();
            self.system = system;
        }
        if op == "releaseAll" {
            self.release()?;
        } else {
            check()?;
            if op != "state" {
                ensure!(
                    !system || q["backgroundOnly"] != true,
                    "background_input_only"
                );
                self.check(w)?;
            }
            match op {
                "state" => {
                    for name in event["keys"].as_array().into_iter().flatten() {
                        let k = decode(name.as_str().context("unsupported_key")?)?;
                        ensure!(system || k.vk != 0, "unsupported_key");
                    }
                }
                "move" | "moveBy" => self.move_event(w, event, &check)?,
                "down" | "click" => {
                    guard_down(q)?;
                    self.selection = None;
                    let count = event["count"].as_u64().unwrap_or(1);
                    ensure!(
                        (1..=2).contains(&count) && (op == "click" || count == 1),
                        "invalid_click_count"
                    );
                    let field = if !system
                        && op == "click"
                        && button(&event["button"])?.number == 1
                        && self.buttons.is_empty()
                    {
                        Some(self.pointer(w)?).filter(|h| edit(*h) || rich_edit(*h))
                    } else {
                        None
                    };
                    // Ordinary button mouse messages can activate a background
                    // window. Use the exact hit's focus-free UIA action when
                    // available. Explicit raw routes and held gestures stay raw.
                    let invoke = !system && op == "click" && count == 1
                        && event["button"] == 1 && q["autoPointer"] == true && !self.held()
                        && field.is_none();
                    if let Some(h) = field {
                        click_via = Some("caret");
                        let baseline = focus(w)?;
                        if rich_edit(h) || count == 2 {
                            Automation::new()?.place_caret(
                                h,
                                self.screen(w)?,
                                count == 2,
                                &check,
                            )?;
                        } else {
                            ensure!(
                                send_control(h, WM_GETTEXTLENGTH, 0, 0)? < 65535,
                                "selection_out_of_range"
                            );
                            let index = send_control(h, 0x00d7, 0, self.at(w, h)?)? & 65535;
                            ensure!(index != 65535, "invalid_insertion_point");
                            check()?;
                            ensure!(inside(w, h), "target_changed");
                            send_control(h, 0x00b1, index, index as isize)?;
                        }
                        self.keyboard = Some(Keyboard {
                            win: w,
                            target: h,
                            baseline,
                            tab_pending: false,
                        });
                    } else if invoke && automation.map(|api| api.click(w, self.screen(w)?, &check))
                        .transpose()?.unwrap_or(false)
                    {
                        self.keyboard = None;
                        click_via = Some("ax");
                    } else {
                        if op == "click" { click_via = Some(if system { "system" } else { "mouse" }); }
                        for i in 0..count {
                            check()?;
                            let b = button(&event["button"])?;
                            let number = b.number;
                            self.down(w, b, i == 1)?;
                            if op == "click" {
                                self.up(w, number).context("unknown")?;
                            }
                        }
                    }
                }
                "up" => self.up(w, button(&event["button"])?.number)?,
                "scroll" => {
                    let (dx, dy) = axes(event)?;
                    let occluded = !system && q["autoPointer"] == true && dx == 0 && dy != 0
                        && !self.held() && !inside(w, unsafe { WindowFromPoint(self.screen(w)?) });
                    if occluded {
                        automation.context("uia_unavailable")?
                            .scroll(w, self.screen(w)?, Some(-i64::from(dy)), &check)?;
                        scroll_via = Some("ax");
                    } else {
                        self.scroll(w, event)?;
                        scroll_via = Some(if system { "system" } else { "mouse" });
                    }
                }
                "keyDown" | "keyUp" | "key" => {
                    let k = decode(event["key"].as_str().context("unsupported_key")?)?;
                    if op != "keyUp" {
                        self.key_down(w, k.clone())?;
                    }
                    if op != "keyDown" {
                        self.key_up(w, &k)?;
                    }
                }
                "text" => self.text(w, event["text"].as_str().context("text_required")?, &check)?,
                _ => bail!("invalid_input_op"),
            }
        }
        let position = if system && !w.exact_foreground() {
            None
        } else {
            self.screen(w)
                .ok()
                .zip(w.bounds().ok())
                .map(|(p, [l, t, b, h])| [(p.x - l) as f64 / b as f64, (p.y - t) as f64 / h as f64])
        };
        let mut output = json!({"result":"dispatched","via":q["via"],"position":position,
            "heldKeys":self.keys.iter().map(|k|&k.name).collect::<Vec<_>>(),
            "buttons":self.buttons.iter().map(|b|b.number).collect::<Vec<_>>(),
            "supportedButtons":[1,2,3,4,5],"relativeMotion":if system{"system"}else{"windowPixels"},
            "modifierState":if system{"system"}else{"messages"},"physicalCodes":true,"scanCodes":true,"virtualKeys":true});
        if let Some(via) = scroll_via { output["scrollVia"] = json!(via); }
        if let Some(via) = click_via { output["clickVia"] = json!(via); }
        Ok(output)
    }
    pub(super) fn run(&mut self, job: &Work, automation: Option<&Automation>) -> Result<Value> {
        self.navigation_fallback = false;
        let before = focus(job.target).ok();
        let mut result = self.execute(job, automation);
        if let Ok(receipt) = &mut result {
            if self.navigation_fallback {
                receipt["navigation"] = json!("keyMessage");
                if self.ctrl() || self.shift() {
                    receipt["modifiersVerified"] = json!(false);
                }
            }
            if before
                .zip(focus(job.target).ok())
                .is_some_and(|(a, b)| a != b)
            {
                receipt["focusChanged"] = json!(true);
            }
        }
        if job.stop.load(Ordering::Acquire)
            || result.as_ref().is_err_and(|e| {
                matches!(
                    e.to_string().as_str(),
                    "unknown"
                        | "system_foreground_required"
                        | "system_input_conflict"
                        | "system_input_blocked"
                        | "target_changed"
                        | "keyboard_target_changed"
                        | "geometry_changed"
                        | "suspended"
                )
            })
        {
            let _ = self.release();
        }
        result
    }
}
impl Key {
    fn same(&self, other: &Self) -> bool {
        (self.scan != 0 && self.scan == other.scan)
            || (self.vk != 0 && self.vk == other.vk && self.vk != 13)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relative_packets_preserve_signed_totals_without_absolute_flag() {
        for (x, y) in [(-360, 7), (431, -127), (-3, -2), (0, 8)] {
            let start = POINT::default();
            let end = POINT { x, y };
            let mut prev = start;
            let mut total = (0, 0);
            for n in 1..=17 {
                let p = interpolate(start, end, n as f64 / 17.);
                let packet = unsafe { relative_step(prev, p).Anonymous.mi };
                assert_eq!(packet.dwFlags, MOUSEEVENTF_MOVE);
                total.0 += packet.dx;
                total.1 += packet.dy;
                prev = p;
            }
            assert_eq!(total, (x, y));
        }
    }
    #[test]
    fn physical_keys_and_buttons_remain_distinct() {
        assert_eq!(virtual_key("f24").unwrap(), 135);
        assert_eq!(virtual_key("numpad9").unwrap(), 105);
        assert_ne!(
            virtual_key("shiftleft").unwrap(),
            virtual_key("shiftright").unwrap()
        );
        assert_eq!(button(&json!("back")).unwrap().x, 1);
        assert_eq!(button(&json!(5)).unwrap().x, 2);
        assert!(button(&json!(6)).is_err());
    }
}
