use crate::{
    desktop::{self, hwnd, Source, Window},
    uia::Automation,
    Message,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    mem::size_of,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Sender},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::ScreenToClient,
    System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

mod device;

enum Command {
    Run(Work),
    Reset(Sender<()>),
}

pub struct Worker(Sender<Command>);

impl Worker {
    pub fn send(&self, job: Work) -> Result<()> {
        self.0.send(Command::Run(job)).map_err(|_| anyhow::anyhow!("input_unavailable"))
    }
    pub fn reset(&self) {
        let (tx, rx) = mpsc::channel();
        if self.0.send(Command::Reset(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_millis(500));
        }
    }
}

pub struct Work {
    pub id: u64,
    pub op: String,
    pub action: String,
    pub q: Value,
    pub target: Window,
    pub version: Option<(u64, Arc<AtomicU64>)>,
    pub stop: Arc<AtomicBool>,
    pub point: Option<POINT>,
}

pub struct Done {
    pub id: u64,
    pub action: String,
    pub op: String,
    pub result: Result<Value>,
    pub target: Window,
}

pub fn worker(tx: Sender<Message>) -> Worker {
    let (send, rx) = mpsc::channel::<Command>();
    thread::spawn(move || {
        if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
            return;
        }
        let mut hand = Hand {
            automation: Automation::new().ok(),
            keyboard: None,
        };
        let mut device = device::Device::default();
        loop {
            let command = if device.needs_tick() {
                rx.recv_timeout(Duration::from_millis(20))
            } else {
                rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            };
            device.tick();
            let job = match command {
                Ok(Command::Run(job)) => job,
                Ok(Command::Reset(ack)) => {
                    device = device::Device::default();
                    hand.keyboard = None;
                    let _ = ack.send(());
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            };
            let start = Instant::now();
            let background = !job.target.foreground();
            let result = if job.op == "input" {
                device.run(&job)
            } else if job.op != "ax" && device.held() {
                Err(anyhow::anyhow!("input_route_held"))
            } else {
                hand.run(&job)
            }
                .map(|mut v| {
                    if job.op != "ax" && background && job.target.foreground() {
                        v["foregroundChanged"] = json!(true);
                    }
                    v["timing"] = json!({"dispatchMs":start.elapsed().as_secs_f64()*1000.});
                    v
                });
            if tx
                .send(Message::Input(Done {
                    id: job.id,
                    action: job.action,
                    op: job.op,
                    result,
                    target: job.target,
                }))
                .is_err()
            {
                break;
            }
        }
    });
    Worker(send)
}

pub fn point(q: &Value, b: desktop::Bounds) -> Result<POINT> {
    let axis = |name: &str, size: i32| -> Result<i32> {
        let v = q[name].as_f64().context("point_required")?;
        ensure!((0.0..1.).contains(&v), "invalid_point");
        Ok((v * size as f64) as i32)
    };
    Ok(POINT {
        x: b[0] + axis("x", b[2])?,
        y: b[1] + axis("y", b[3])?,
    })
}

pub fn target(
    source: Source,
    pin: Option<Window>,
    last: Option<Window>,
    q: &Value,
) -> Result<(Window, Option<POINT>)> {
    let op = q["op"].as_str().context("invalid_op")?;
    let pointer = matches!(op, "click" | "move" | "scroll");
    let area = source.bounds()?;
    let p = if pointer { Some(point(q, area)?) } else { None };
    let win = if let Some(w) = pin {
        ensure!(
            q["window"].is_null() || q["window"] == w.id,
            "window_not_shared"
        );
        w
    } else if let Some(p) = p {
        let root = unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) };
        Window::from_id(root.0 as u32)?
    } else if op == "flow" && q["window"].is_u64() {
        Window::from_id(q["window"].as_u64().unwrap().try_into()?)?
    } else {
        last.context("select_window_first")?
    };
    let [l, t, w, h] = win.bounds()?;
    ensure!(!win.minimized(), "suspended");
    if source.window().is_none() {
        ensure!(
            win.on_screen() && desktop::intersects(area, [l, t, w, h]),
            "window_off_display"
        );
        if op == "flow" {
            for step in q["steps"]
                .as_array()
                .context("invalid_flow")?
                .iter()
                .filter(|step| step["x"].is_number())
            {
                let pos = point(step, [l, t, w, h])?;
                ensure!(
                    desktop::intersects(area, [pos.x, pos.y, 1, 1]),
                    "outside_display"
                );
            }
        }
    }
    if let Some(p) = p {
        ensure!(
            p.x >= l && p.x < l + w && p.y >= t && p.y < t + h,
            "outside_window"
        )
    }
    Ok((win, p))
}

fn inside(win: Window, h: HWND) -> bool {
    !h.is_invalid() && unsafe { GetAncestor(h, GA_ROOT) == hwnd(win.id) }
}
fn local(h: HWND, mut p: POINT) -> Result<POINT> {
    unsafe {
        ScreenToClient(h, &mut p).ok()?;
    }
    Ok(p)
}
fn hit(win: Window, p: POINT) -> Result<HWND> {
    let mut h = hwnd(win.id);
    for _ in 0..32 {
        let at = local(h, p)?;
        let mut r = RECT::default();
        unsafe {
            GetClientRect(h, &mut r)?;
            ensure!(
                at.x >= 0 && at.x < r.right && at.y >= 0 && at.y < r.bottom,
                "outside_client"
            );
            // A transparent container may host an opaque input surface. Traverse
            // those containers but leave transparent leaf overlays alone.
            let mut child = ChildWindowFromPointEx(h, at, CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT);
            if child == h {
                let wrapper = ChildWindowFromPointEx(h, at, CWP_SKIPINVISIBLE);
                if wrapper != h && !wrapper.is_invalid() {
                    let nested = ChildWindowFromPointEx(
                        wrapper,
                        local(wrapper, p)?,
                        CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT,
                    );
                    if nested != wrapper && !nested.is_invalid() {
                        child = nested
                    }
                }
            }
            if child.is_invalid() || child == h {
                ensure!(IsWindowEnabled(h).as_bool(), "element_disabled");
                return Ok(h);
            }
            h = child;
        }
    }
    bail!("invalid_target")
}
fn packed(p: POINT) -> Result<isize> {
    ensure!(
        i16::try_from(p.x).is_ok() && i16::try_from(p.y).is_ok(),
        "point_overflow"
    );
    Ok(((p.y as u16 as u32) << 16 | p.x as u16 as u32) as isize)
}
fn post(win: Window, h: HWND, msg: u32, w: usize, l: isize) -> Result<()> {
    ensure!(inside(win, h), "target_changed");
    unsafe {
        PostMessageW(h, msg, WPARAM(w), LPARAM(l)).map_err(|_| anyhow::anyhow!("post_failed"))
    }
}
fn edit(h: HWND) -> bool {
    let class = desktop::class(h).to_lowercase();
    class == "edit" || class.starts_with("windowsforms10.edit.")
}
pub(crate) fn send_control(h: HWND, msg: u32, w: usize, l: isize) -> Result<usize> {
    let mut answer = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            h,
            msg,
            WPARAM(w),
            LPARAM(l),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            400,
            Some(&mut answer),
        )
    };
    ensure!(sent.0 != 0, "unknown");
    Ok(answer)
}
fn rich_edit(h: HWND) -> bool {
    let class = desktop::class(h).to_ascii_lowercase();
    matches!(class.as_str(), "richedit20w" | "richedit50w" | "richeditd2dpt")
        || class.starts_with("windowsforms10.richedit")
}
fn key(win: Window, h: HWND, key: &str) -> Result<()> {
    if edit(h) || rich_edit(h) {
        let shortcut = key.strip_prefix("cmd+").map(|k| format!("ctrl+{k}"));
        let k = shortcut.as_deref().unwrap_or(key);
        match k {
            "ctrl+a" => {
                send_control(h, 0x00b1, 0, -1)?;
                return Ok(());
            }
            "ctrl+z" => {
                ensure!(send_control(h, 0x00c6, 0, 0)? != 0, "nothing_to_undo"); // EM_CANUNDO
                ensure!(send_control(h, 0x00c7, 0, 0)? != 0, "unknown"); // EM_UNDO
                return Ok(());
            }
            "home" | "end" | "ctrl+home" | "ctrl+end" | "shift+home" | "shift+end"
            | "ctrl+shift+home" | "ctrl+shift+end" => {
                // EM_GETSEL returns packed UTF-16 offsets, or -1 on overflow.
                let selection = send_control(h, 0x00b0, 0, 0)? as u32;
                ensure!(selection != u32::MAX, "selection_out_of_range");
                let start = (selection & 0xffff) as usize;
                let end = (selection >> 16) as usize;
                let home = k.ends_with("home");
                let caret = if home { start } else { end };
                let destination = if k.starts_with("ctrl+") {
                    if home {
                        0
                    } else {
                        send_control(h, WM_GETTEXTLENGTH, 0, 0)?
                    }
                } else {
                    let line = send_control(h, 0x00c9, caret, 0)?; // EM_LINEFROMCHAR
                    let first = send_control(h, 0x00bb, line, 0)?; // EM_LINEINDEX
                    ensure!(first <= i32::MAX as usize, "selection_out_of_range");
                    if home {
                        first
                    } else {
                        first + send_control(h, 0x00c1, caret, 0)?
                    }
                };
                let anchor = if k.contains("shift+") {
                    if home {
                        end
                    } else {
                        start
                    }
                } else {
                    destination
                };
                ensure!(inside(win, h), "target_changed");
                send_control(h, 0x00b1, anchor, destination as isize)?;
                return Ok(());
            }
            _ => {}
        }
    }
    ensure!(!key.contains('+'), "unsupported_modifier");
    let vk = match key {
        "enter" | "return" => 13,
        "space" => 32,
        "tab" => 9,
        "delete" => 46,
        "backspace" => 8,
        "escape" | "esc" => 27,
        "home" => 36,
        "end" => 35,
        "left" | "arrowleft" => 37,
        "up" | "arrowup" => 38,
        "right" | "arrowright" => 39,
        "down" | "arrowdown" => 40,
        "pageup" => 33,
        "pagedown" => 34,
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
            k.as_bytes()[0].to_ascii_uppercase() as u32
        }
        _ => bail!("unsupported_key"),
    };
    let scan = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
    let bits = 1 | ((scan & 255) << 16) | if scan > 255 { 1 << 24 } else { 0 };
    post(win, h, WM_KEYDOWN, vk as usize, bits as isize)?;
    post(win, h, WM_KEYUP, vk as usize, (bits | 0xc0000000) as isize).context("unknown")
}

fn focus(win: Window) -> Result<HWND> {
    let mut state = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let thread = GetWindowThreadProcessId(hwnd(win.id), None);
        ensure!(thread != 0, "target_changed");
        GetGUIThreadInfo(thread, &mut state)?;
    }
    Ok(state.hwndFocus)
}

struct Keyboard {
    win: Window,
    target: HWND,
    baseline: HWND,
    tab_pending: bool,
}

impl Keyboard {
    fn resolve(&self, current: HWND) -> Result<HWND> {
        if self.tab_pending {
            // Tab is posted asynchronously. Never send text to the previous
            // field while waiting for the application to move focus.
            ensure!(
                current != self.target && current != self.baseline,
                "keyboard_target_required"
            );
            return Ok(current);
        }
        Ok(if current == self.baseline {
            self.target
        } else {
            current
        })
    }
}

fn guard_down(q: &Value) -> Result<()> {
    ensure!(q["noMouseFallback"] != true, "background_input_only");
    Ok(())
}

struct Hand {
    automation: Option<Automation>,
    keyboard: Option<Keyboard>,
}

impl Hand {
    fn key_target(&mut self, win: Window) -> Result<HWND> {
        let current = focus(win)?;
        let h = if let Some(cache) = self.keyboard.as_ref().filter(|c| c.win == win) {
            let h = cache.resolve(current)?;
            if current != cache.baseline {
                self.keyboard = None;
            }
            h
        } else {
            current
        };
        ensure!(inside(win, h), "keyboard_target_required");
        ensure!(
            unsafe { IsWindowVisible(h).as_bool() && IsWindowEnabled(h).as_bool() },
            "keyboard_target_changed"
        );
        Ok(h)
    }

    fn run(&mut self, job: &Work) -> Result<Value> {
        let Work { op, q, stop, .. } = job;
        let win = job.target;
        let check_live = || -> Result<()> {
            ensure!(!stop.load(Ordering::Acquire), "cancelled");
            win.check()?;
            ensure!(!win.minimized(), "suspended");
            if op != "ax" && q["backgroundOnly"] == true {
                ensure!(!win.foreground(), "target_foreground");
            }
            Ok(())
        };
        let check = || -> Result<()> {
            check_live()?;
            if let Some((expected, version)) = &job.version {
                ensure!(version.load(Ordering::Acquire) == *expected, "stale_image");
            }
            Ok(())
        };
        check()?;
        let mut via = "mouse";
        match op.as_str() {
            "ax" => {
                let mut tree = self
                    .automation
                    .as_mut()
                    .context("uia_unavailable")?
                    .elements(win, q["document"] == true)?;
                // UIA SetValue does not grant keyboard focus. Advertise the
                // same target check as key dispatch, without activating it.
                tree["keyboardReady"] = json!(self.key_target(win).is_ok());
                return Ok(tree);
            }
            "center" => {
                self.automation
                    .as_ref()
                    .context("uia_unavailable")?
                    .center(win, q["ref"].as_str().context("unknown_ref")?, &check)?;
                via = "ax";
            }
            "reveal" => {
                self.automation
                    .as_ref()
                    .context("uia_unavailable")?
                    .reveal(
                        win,
                        q["role"].as_str().context("role_required")?,
                        q["name"].as_str().context("name_required")?,
                        &check,
                    )?;
                via = "ax";
            }
            "press" => {
                self.keyboard = None;
                self.automation.as_ref().context("uia_unavailable")?.press(
                    win,
                    q["ref"].as_str().context("unknown_ref")?,
                    &check,
                )?;
                via = "ax";
            }
            "set" => {
                self.keyboard = None;
                let matched = self.automation.as_ref().context("uia_unavailable")?.set(
                    win,
                    q["ref"].as_str().context("unknown_ref")?,
                    q["text"].as_str().context("text_required")?,
                    &check,
                )?;
                let mut receipt = json!({"via":"ax","result":"dispatched"});
                if let Some(matched) = matched {
                    receipt["valueMatched"] = json!(matched);
                }
                return Ok(receipt);
            }
            "click" | "move" | "scroll" => {
                let p = job.point.context("point_required")?;
                if op == "click" {
                    self.keyboard = None;
                }
                let h = hit(win, p)?;
                let at = packed(local(h, p)?)?;
                match op.as_str() {
                    "click" => {
                        let count = q.get("clickCount").map_or(Some(1), Value::as_u64);
                        ensure!(matches!(count, Some(1 | 2)), "invalid_click_count");
                        let double = count == Some(2);
                        let baseline = focus(win)?;
                        let native_edit = edit(h) || rich_edit(h);
                        if !double && !native_edit && q["via"] != "mouse" {
                            if let Some(api) = &self.automation {
                                if api.click(win, p, &check)? {
                                    return Ok(json!({"result":"dispatched","via":"ax"}));
                                }
                            }
                        }
                        check()?;
                        ensure!(hit(win, p)? == h, "target_changed");
                        if native_edit && q["via"] != "mouse" {
                            if double || rich_edit(h) || q["via"] == "ax" {
                                self.automation
                                    .as_ref()
                                    .context("uia_unavailable")?
                                    .place_caret(h, p, double, &check)?;
                                via = "ax";
                            } else {
                                ensure!(
                                    send_control(h, WM_GETTEXTLENGTH, 0, 0)? < 0xffff,
                                    "selection_out_of_range"
                                );
                                let index = send_control(h, 0x00d7, 0, at)? & 0xffff;
                                ensure!(index != 0xffff, "invalid_insertion_point");
                                check()?;
                                send_control(h, 0x00b1, index, index as isize)?;
                                via = "edit";
                            }
                        } else {
                            ensure!(q["via"] != "ax", "no_actionable_control");
                            if double {
                                ensure!(
                                    unsafe { GetClassLongW(h, GCL_STYLE) } & CS_DBLCLKS.0 != 0,
                                    "double_click_unsupported"
                                );
                            }
                            guard_down(q)?;
                            check()?;
                            post(win, h, WM_LBUTTONDOWN, 1, at)?;
                            post(win, h, WM_LBUTTONUP, 0, at).context("unknown")?;
                            if double {
                                guard_down(q).context("unknown")?;
                                post(win, h, WM_LBUTTONDBLCLK, 1, at).context("unknown")?;
                                post(win, h, WM_LBUTTONUP, 0, at).context("unknown")?;
                            }
                        }
                        self.keyboard = Some(Keyboard {
                            win,
                            target: h,
                            baseline,
                            tab_pending: false,
                        });
                    }
                    "move" => {
                        check()?;
                        post(win, h, WM_MOUSEMOVE, 0, at)?;
                    }
                    _ => {
                        let delta = q["delta"].as_i64().context("invalid_scroll")?;
                        ensure!(
                            delta != 0 && delta.unsigned_abs() <= 32767,
                            "invalid_scroll"
                        );
                        if inside(win, unsafe { WindowFromPoint(p) }) {
                            check()?;
                            post(
                                win,
                                h,
                                WM_MOUSEWHEEL,
                                (delta as u16 as usize) << 16,
                                packed(p)?,
                            )?
                        } else {
                            self.automation
                                .as_ref()
                                .context("uia_unavailable")?
                                .scroll(win, p, Some(delta), &check)?;
                            via = "ax";
                        }
                    }
                }
            }
            "key" | "type" => {
                let h = self.key_target(win)?;
                if op == "key" {
                    let name = q["key"].as_str().context("key_required")?;
                    if name == "tab" {
                        self.keyboard = Some(Keyboard {
                            win,
                            target: h,
                            baseline: focus(win)?,
                            tab_pending: true,
                        });
                    }
                    key(win, h, name)?;
                    via = "key"
                } else {
                    let text = q["text"].as_str().context("text_required")?;
                    ensure!(!text.is_empty(), "invalid_text");
                    for (n, ch) in text.encode_utf16().enumerate() {
                        if n % 32 == 0 {
                            check()?;
                            ensure!(self.key_target(win)? == h, "keyboard_target_changed");
                        }
                        let result =
                            post(win, h, WM_CHAR, if ch == 10 { 13 } else { ch as usize }, 1);
                        if n > 0 {
                            result.context("unknown")?
                        } else {
                            result?
                        }
                    }
                    via = "char";
                }
            }
            "flow" => {
                self.keyboard = None;
                let steps = q["steps"].as_array().context("invalid_flow")?;
                ensure!(
                    steps.len() == 3
                        && steps[0]["op"] == "down"
                        && steps[1]["op"] == "move"
                        && steps[2]["op"] == "up",
                    "unsupported_flow"
                );
                let b = win.bounds()?;
                let start = point(&steps[0], b)?;
                let end = point(&steps[1], b)?;
                let ms = steps[1]["ms"].as_f64().context("invalid_duration")?;
                ensure!(ms.is_finite() && ms > 0., "invalid_duration");
                let h = hit(win, start)?;
                let mut at = packed(local(h, start)?)?;
                guard_down(q)?;
                check()?;
                post(win, h, WM_LBUTTONDOWN, 1, at)?;
                let clock = Instant::now();
                let moving = (|| -> Result<()> {
                    loop {
                        check_live()?;
                        ensure!(b == win.bounds()?, "geometry_changed");
                        let t = (clock.elapsed().as_secs_f64() * 1000. / ms).min(1.);
                        let f = t * t * (3. - 2. * t);
                        let lerp = |a: i32, b: i32| a + ((b - a) as f64 * f).round() as i32;
                        at = packed(local(
                            h,
                            POINT {
                                x: lerp(start.x, end.x),
                                y: lerp(start.y, end.y),
                            },
                        )?)?;
                        post(win, h, WM_MOUSEMOVE, 1, at)?;
                        if t >= 1. {
                            return Ok(());
                        }
                        thread::sleep(Duration::from_millis(16));
                    }
                })();
                let release = post(win, h, WM_LBUTTONUP, 0, at);
                release.context("unknown")?;
                moving?;
            }
            _ => bail!("unsupported_operation"),
        }
        Ok(json!({"via":via,"result":"dispatched"}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_mouse_fallback_is_available_unless_isolated() {
        assert!(guard_down(&json!({})).is_ok());
        assert!(guard_down(&json!({"via":"mouse"})).is_ok());
        assert!(guard_down(&json!({"noMouseFallback":true})).is_err());
    }

    #[test]
    fn tab_never_reuses_previous_target_or_unrelated_baseline() {
        let mut cache = Keyboard {
            win: Window { id: 1, pid: 1 },
            target: hwnd(2),
            baseline: HWND::default(),
            tab_pending: false,
        };
        assert_eq!(cache.resolve(HWND::default()).unwrap(), hwnd(2));
        assert_eq!(cache.resolve(hwnd(3)).unwrap(), hwnd(3));
        cache.tab_pending = true;
        assert!(cache.resolve(HWND::default()).is_err());
        assert!(cache.resolve(hwnd(2)).is_err());
        cache.baseline = hwnd(4);
        assert!(cache.resolve(hwnd(4)).is_err());
        assert_eq!(cache.resolve(hwnd(3)).unwrap(), hwnd(3));
    }
}
