//! Skydive-style on-screen communication cards & DeepSeek-Harness-style 60fps action FX overlay.
//! Pure-Rust Win32 `UpdateLayeredWindow` + GDI+ layered window:
//! - Click-through (`WS_EX_TRANSPARENT`) & non-activating (`WS_EX_NOACTIVATE`) — never steals focus
//! - Excluded from WGC capture by default (`WDA_EXCLUDEFROMCAPTURE`) — never pollutes screenshots
//! - Two independent layers:
//!   1) Persistent annotations (`marks`: box/circle/arrow/pin/callout/spotlight/pulse + Skydive `reply` & `question` cards)
//!   2) Transient 60fps action FX (`action-fx`: gliding virtual cursor with comet trail, click ripples + UIA target lock-on,
//!      directional scroll chevron waves, animated drag trajectories, typing preview bubble, keycap HUD, and status banners)
//! - Zero-churn cached DIB surface + adaptive timer (16ms while animating, 70ms static tracking, 0ms idle).
use crate::desktop::{hwnd as win_hwnd, Bounds, Source};
use anyhow::{anyhow, ensure, Result};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::VecDeque,
    f32::consts::PI,
    mem::size_of,
    ptr::null_mut,
    result::Result::Ok,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Sender, TryRecvError},
        Arc, Once,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::{
            Gdi::*,
            GdiPlus::{self, *},
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
};

const OVERLAY_CLASS: PCWSTR = w!("GSH.Overlay.v1");
const WM_UPDATE_MARKS: u32 = WM_APP + 11;
const WM_SHUTDOWN: u32 = WM_APP + 12;
const TIMER_TRACK: usize = 1;
const MAX_MARKS: usize = 32;
const MAX_FX: usize = 14;
const MAX_DIM: i32 = 16_384;
const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E200B; // PixelFormat32bppPARGB

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardPos {
    Auto,
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq)]
enum MarkKind {
    Box {
        rect: [f64; 4], // normalized [x, y, w, h]
        fill: bool,
    },
    Circle {
        point: [f64; 2], // normalized [cx, cy]
        radius: f64,     // normalized relative to min(W, H)
    },
    Arrow {
        from: [f64; 2],
        to: [f64; 2],
    },
    Pin {
        point: [f64; 2],
    },
    Callout {
        point: [f64; 2],
    },
    Spotlight {
        rect: [f64; 4],
    },
    Pulse {
        point: [f64; 2],
    },
    Reply {
        point: Option<[f64; 2]>,
        title: Option<String>,
        options: Vec<String>,
        position: CardPos,
    },
    Question {
        point: Option<[f64; 2]>,
        title: Option<String>,
        options: Vec<String>,
        position: CardPos,
        voice_hint: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct Mark {
    kind: MarkKind,
    rgb: u32,
    label: Option<String>,
    badge: Option<String>,
}

#[derive(Clone, Debug)]
struct OverlayState {
    marks: Vec<Mark>,
    applied_at: Instant,
    expires_at: Option<Instant>,
    capture_visible: bool,
}

#[derive(Clone, Debug)]
enum FxKind {
    Click {
        point: [f64; 2],
        rect: Option<[f64; 4]>,
    },
    Scroll {
        point: [f64; 2],
        down: bool,
    },
    Drag {
        from: [f64; 2],
        to: [f64; 2],
        move_ms: u64,
    },
    Type {
        point: Option<[f64; 2]>,
        rect: Option<[f64; 4]>,
        preview: String,
    },
    Key {
        key_text: String,
        point: Option<[f64; 2]>,
    },
    Banner {
        text: String,
    },
}

#[derive(Clone, Debug)]
struct FxItem {
    kind: FxKind,
    rgb: u32,
    label: Option<String>,
    started_at: Instant,
    duration_ms: u64,
}

#[derive(Clone, Debug)]
struct VirtualCursor {
    from: [f64; 2],
    to: [f64; 2],
    move_start: Instant,
    move_ms: f32,
    smoothstep: bool,
    press_at: Option<Instant>,
    last_active: Instant,
    rgb: u32,
    label: Option<String>,
    suppress_pill: bool,
    target_rect: Option<[f64; 4]>,
    trail: VecDeque<([f64; 2], Instant)>,
}

impl VirtualCursor {
    fn pos_at(&self, now: Instant) -> [f64; 2] {
        let elapsed = now.saturating_duration_since(self.move_start).as_secs_f32() * 1000.0;
        let raw_t = if self.move_ms <= 1.0 {
            1.0
        } else {
            (elapsed / self.move_ms).clamp(0.0, 1.0)
        };
        let t = if self.smoothstep {
            raw_t * raw_t * (3.0 - 2.0 * raw_t)
        } else {
            1.0 - (1.0 - raw_t).powi(3)
        };
        [
            self.from[0] + (self.to[0] - self.from[0]) * (t as f64),
            self.from[1] + (self.to[1] - self.from[1]) * (t as f64),
        ]
    }

    fn alpha_at(&self, now: Instant) -> f32 {
        let idle_ms = now.saturating_duration_since(self.last_active).as_secs_f32() * 1000.0;
        if idle_ms <= 1500.0 {
            1.0
        } else if idle_ms >= 2000.0 {
            0.0
        } else {
            1.0 - (idle_ms - 1500.0) / 500.0
        }
    }

    fn press_scale(&self, now: Instant) -> f32 {
        let Some(pa) = self.press_at else {
            return 1.0;
        };
        let ms = now.saturating_duration_since(pa).as_secs_f32() * 1000.0;
        if ms < 0.0 || ms > 240.0 {
            1.0
        } else if ms < 80.0 {
            1.0 - 0.18 * (ms / 80.0)
        } else {
            0.82 + 0.18 * ((ms - 80.0) / 160.0)
        }
    }
}

#[derive(Clone, Debug, Default)]
struct ActionFxState {
    cursor: Option<VirtualCursor>,
    effects: Vec<FxItem>,
}

impl ActionFxState {
    fn clear(&mut self) {
        self.cursor = None;
        self.effects.clear();
    }

    fn prune(&mut self, now: Instant) {
        self.effects.retain(|e| {
            now.saturating_duration_since(e.started_at).as_millis() < e.duration_ms as u128
        });
        if let Some(ref mut cur) = self.cursor {
            cur.trail
                .retain(|(_, ts)| now.saturating_duration_since(*ts).as_millis() < 260);
            if cur.alpha_at(now) <= 0.001 {
                self.cursor = None;
            }
        }
    }

    fn has_active(&self, now: Instant) -> bool {
        self.cursor.as_ref().is_some_and(|c| c.alpha_at(now) > 0.001)
            || self
                .effects
                .iter()
                .any(|e| now.saturating_duration_since(e.started_at).as_millis() < e.duration_ms as u128)
    }

    fn push_event(&mut self, ev: FxEvent, now: Instant) {
        self.prune(now);
        let move_cursor = |cursor: &mut Option<VirtualCursor>,
                           target: [f64; 2],
                           move_ms: f32,
                           smoothstep: bool,
                           press: bool,
                           rgb: u32,
                           label: Option<String>,
                           suppress_pill: bool,
                           target_rect: Option<[f64; 4]>| {
            let start_pos = match cursor.as_ref() {
                Some(c) => c.pos_at(now),
                None => [
                    (target[0] - 0.055).clamp(0.02, 0.98),
                    (target[1] + 0.055).clamp(0.02, 0.98),
                ],
            };
            // Start a fresh trail per action glide so unrelated actions never fuse into jagged beams.
            let mut trail = VecDeque::with_capacity(14);
            trail.push_back((start_pos, now));
            *cursor = Some(VirtualCursor {
                from: start_pos,
                to: target,
                move_start: now,
                move_ms,
                smoothstep,
                press_at: if press { Some(now) } else { None },
                last_active: now + Duration::from_millis(move_ms as u64),
                rgb,
                label,
                suppress_pill,
                target_rect,
                trail,
            });
        };

        match ev.kind {
            FxKind::Click { point, rect } => {
                move_cursor(
                    &mut self.cursor,
                    point,
                    200.0,
                    false,
                    true,
                    ev.rgb,
                    ev.label.clone(),
                    false,
                    rect,
                );
                self.effects.push(FxItem {
                    kind: FxKind::Click { point, rect },
                    rgb: ev.rgb,
                    label: ev.label,
                    started_at: now,
                    duration_ms: ev.duration_ms.unwrap_or(760),
                });
            }
            FxKind::Scroll { point, down } => {
                move_cursor(
                    &mut self.cursor,
                    point,
                    180.0,
                    false,
                    false,
                    ev.rgb,
                    ev.label.clone(),
                    true,
                    None,
                );
                // Replace any older scroll effect so rapid scrolls stay clean.
                self.effects.retain(|e| !matches!(e.kind, FxKind::Scroll { .. }));
                self.effects.push(FxItem {
                    kind: FxKind::Scroll { point, down },
                    rgb: ev.rgb,
                    label: ev.label,
                    started_at: now,
                    duration_ms: ev.duration_ms.unwrap_or(860),
                });
            }
            FxKind::Drag { from, to, move_ms } => {
                // Drag renders its own luminous trajectory, so keep cursor trail clean.
                self.cursor = Some(VirtualCursor {
                    from,
                    to,
                    move_start: now,
                    move_ms: (move_ms as f32).max(120.0),
                    smoothstep: true,
                    press_at: Some(now),
                    last_active: now + Duration::from_millis(move_ms + 300),
                    rgb: ev.rgb,
                    label: ev.label.clone(),
                    suppress_pill: false,
                    target_rect: None,
                    trail: VecDeque::new(),
                });
                self.effects.push(FxItem {
                    kind: FxKind::Drag { from, to, move_ms },
                    rgb: ev.rgb,
                    label: ev.label,
                    started_at: now,
                    duration_ms: ev.duration_ms.unwrap_or(move_ms + 540),
                });
            }
            FxKind::Type { point, rect, preview } => {
                let anchor = point.or_else(|| rect.map(|r| [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]));
                if let Some(pt) = anchor {
                    move_cursor(
                        &mut self.cursor,
                        pt,
                        180.0,
                        false,
                        false,
                        ev.rgb,
                        ev.label.clone(),
                        true,
                        rect,
                    );
                }
                self.effects.retain(|e| !matches!(e.kind, FxKind::Type { .. }));
                self.effects.push(FxItem {
                    kind: FxKind::Type { point, rect, preview },
                    rgb: ev.rgb,
                    label: ev.label,
                    started_at: now,
                    duration_ms: ev.duration_ms.unwrap_or(1300),
                });
            }
            FxKind::Key { key_text, point } => {
                if let Some(pt) = point {
                    move_cursor(
                        &mut self.cursor,
                        pt,
                        160.0,
                        false,
                        false,
                        ev.rgb,
                        ev.label.clone(),
                        true,
                        None,
                    );
                }
                self.effects.retain(|e| !matches!(e.kind, FxKind::Key { .. }));
                self.effects.push(FxItem {
                    kind: FxKind::Key { key_text, point },
                    rgb: ev.rgb,
                    label: ev.label,
                    started_at: now,
                    duration_ms: ev.duration_ms.unwrap_or(950),
                });
            }
            FxKind::Banner { text } => {
                self.effects.retain(|e| !matches!(e.kind, FxKind::Banner { .. }));
                self.effects.push(FxItem {
                    kind: FxKind::Banner { text },
                    rgb: ev.rgb,
                    label: ev.label,
                    started_at: now,
                    duration_ms: ev.duration_ms.unwrap_or(1700),
                });
            }
        }
        if self.effects.len() > MAX_FX {
            let drop_n = self.effects.len() - MAX_FX;
            self.effects.drain(0..drop_n);
        }
    }

    fn record_trail_sample(&mut self, now: Instant) {
        if let Some(ref mut cur) = self.cursor {
            let elapsed = now.saturating_duration_since(cur.move_start).as_secs_f32() * 1000.0;
            if elapsed <= cur.move_ms + 32.0 {
                let p = cur.pos_at(now);
                let push = cur.trail.back().is_none_or(|(last, ts)| {
                    now.saturating_duration_since(*ts).as_millis() >= 14
                        && ((p[0] - last[0]).powi(2) + (p[1] - last[1]).powi(2)) > 0.00001
                });
                if push {
                    cur.trail.push_back((p, now));
                    while cur.trail.len() > 14 {
                        cur.trail.pop_front();
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct FxEvent {
    kind: FxKind,
    rgb: u32,
    label: Option<String>,
    duration_ms: Option<u64>,
}

enum Command {
    Apply {
        marks: Vec<Mark>,
        replace: bool,
        ttl_ms: u64,
        capture_visible: bool,
    },
    ActionFx(FxEvent),
    ClearMarks,
    ClearAll,
    Shutdown,
}

fn parse_color(v: Option<&str>, default: u32) -> u32 {
    let Some(raw) = v.map(str::trim) else {
        return default;
    };
    match raw.to_ascii_lowercase().as_str() {
        "blue" => 0x3B82F6,
        "red" | "coral" => 0xEF4444,
        "green" | "emerald" => 0x10B981,
        "amber" | "orange" | "yellow" => 0xF59E0B,
        "purple" | "violet" => 0x8B5CF6,
        "cyan" | "teal" => 0x06B6D4,
        "pink" => 0xEC4899,
        "white" => 0xFFFFFF,
        s => {
            let hex = s.strip_prefix('#').unwrap_or(s);
            if hex.len() == 6 {
                u32::from_str_radix(hex, 16).unwrap_or(default)
            } else {
                default
            }
        }
    }
}

fn read_f64_pair(v: &Value, keys: (&str, &str)) -> Result<[f64; 2]> {
    let x = v[keys.0]
        .as_f64()
        .ok_or_else(|| anyhow!("invalid_mark_{}", keys.0))?;
    let y = v[keys.1]
        .as_f64()
        .ok_or_else(|| anyhow!("invalid_mark_{}", keys.1))?;
    ensure!(x.is_finite() && y.is_finite(), "invalid_mark_point");
    Ok([x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)])
}

fn read_opt_pair(v: &Value, keys: (&str, &str)) -> Result<Option<[f64; 2]>> {
    if v[keys.0].is_null() && v[keys.1].is_null() {
        return Ok(None);
    }
    read_f64_pair(v, keys).map(Some)
}

fn read_f64_rect(v: &Value) -> Result<[f64; 4]> {
    let x = v["x"].as_f64().ok_or_else(|| anyhow!("invalid_mark_x"))?;
    let y = v["y"].as_f64().ok_or_else(|| anyhow!("invalid_mark_y"))?;
    let w = v["width"]
        .as_f64()
        .or_else(|| v["w"].as_f64())
        .ok_or_else(|| anyhow!("invalid_mark_width"))?;
    let h = v["height"]
        .as_f64()
        .or_else(|| v["h"].as_f64())
        .ok_or_else(|| anyhow!("invalid_mark_height"))?;
    ensure!(
        x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0,
        "invalid_mark_rect"
    );
    let x = x.clamp(0.0, 0.998);
    let y = y.clamp(0.0, 0.998);
    Ok([x, y, w.clamp(0.002, 1.0 - x), h.clamp(0.002, 1.0 - y)])
}

fn read_opt_rect(v: &Value) -> Option<[f64; 4]> {
    if let Some(arr) = v["rect"].as_array().filter(|a| a.len() == 4) {
        let (x, y, w, h) = (
            arr[0].as_f64()?,
            arr[1].as_f64()?,
            arr[2].as_f64()?,
            arr[3].as_f64()?,
        );
        if [x, y, w, h].iter().all(|n| n.is_finite()) && w > 0.0 && h > 0.0 {
            let cx = x.clamp(0.0, 0.998);
            let cy = y.clamp(0.0, 0.998);
            return Some([cx, cy, w.clamp(0.002, 1.0 - cx), h.clamp(0.002, 1.0 - cy)]);
        }
    }
    None
}

fn parse_card_pos(v: Option<&str>) -> CardPos {
    match v.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("top") => CardPos::Top,
        Some("bottom") => CardPos::Bottom,
        _ => CardPos::Auto,
    }
}

fn parse_options(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str())
        .map(|s| s.trim().chars().take(36).collect::<String>())
        .filter(|s| !s.is_empty())
        .take(6)
        .collect()
}

fn parse_marks(value: &Value) -> Result<Vec<Mark>> {
    let arr = value
        .as_array()
        .ok_or_else(|| anyhow!("invalid_marks"))?;
    ensure!(arr.len() <= MAX_MARKS, "too_many_marks");
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let kind_str = item["type"]
            .as_str()
            .or_else(|| item["kind"].as_str())
            .unwrap_or("box")
            .to_ascii_lowercase();
        let default_rgb = match kind_str.as_str() {
            "question" | "ask" | "prompt" => 0x8B5CF6,
            "reply" | "card" | "answer" | "message" => 0x3B82F6,
            _ => 0x2563EB,
        };
        let rgb = parse_color(item["color"].as_str(), default_rgb);
        let max_len = if matches!(
            kind_str.as_str(),
            "reply" | "card" | "answer" | "message" | "question" | "ask" | "prompt"
        ) {
            360
        } else {
            120
        };
        let label = item["label"]
            .as_str()
            .or_else(|| item["text"].as_str())
            .or_else(|| item["message"].as_str())
            .map(|s| s.trim().chars().take(max_len).collect::<String>())
            .filter(|s| !s.is_empty());
        let title = item["title"]
            .as_str()
            .map(|s| s.trim().chars().take(48).collect::<String>())
            .filter(|s| !s.is_empty());
        let badge = item["badge"]
            .as_str()
            .map(|s| s.trim().chars().take(6).collect::<String>())
            .or_else(|| item["badge"].as_i64().map(|n| n.to_string()))
            .filter(|s| !s.is_empty());

        let kind = match kind_str.as_str() {
            "box" | "rect" | "highlight" => MarkKind::Box {
                rect: read_f64_rect(item)?,
                fill: item["fill"].as_bool().unwrap_or(true),
            },
            "circle" | "ring" => MarkKind::Circle {
                point: read_f64_pair(item, ("x", "y"))?,
                radius: item["radius"].as_f64().unwrap_or(0.045).clamp(0.008, 0.45),
            },
            "arrow" => MarkKind::Arrow {
                from: read_f64_pair(item, ("x", "y"))?,
                to: read_f64_pair(item, ("toX", "toY"))?,
            },
            "pin" | "step" => MarkKind::Pin {
                point: read_f64_pair(item, ("x", "y"))?,
            },
            "callout" | "label" | "text" => MarkKind::Callout {
                point: read_f64_pair(item, ("x", "y"))?,
            },
            "spotlight" | "focus" => MarkKind::Spotlight {
                rect: read_f64_rect(item)?,
            },
            "pulse" | "cursor" | "dot" => MarkKind::Pulse {
                point: read_f64_pair(item, ("x", "y"))?,
            },
            "reply" | "card" | "answer" | "message" => MarkKind::Reply {
                point: read_opt_pair(item, ("x", "y"))?,
                title,
                options: parse_options(&item["options"]),
                position: parse_card_pos(item["position"].as_str()),
            },
            "question" | "ask" | "prompt" => MarkKind::Question {
                point: read_opt_pair(item, ("x", "y"))?,
                title,
                options: parse_options(&item["options"]),
                position: parse_card_pos(item["position"].as_str()),
                voice_hint: item["voiceHint"].as_bool().unwrap_or(true),
            },
            _ => anyhow::bail!("unsupported_mark_type"),
        };

        let badge = match (&kind, badge) {
            (MarkKind::Pin { .. }, None) => Some((idx + 1).to_string()),
            (_, b) => b,
        };

        out.push(Mark {
            kind,
            rgb,
            label,
            badge,
        });
    }
    Ok(out)
}

fn parse_fx_event(q: &Value) -> Result<FxEvent> {
    let kind_str = q["kind"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    let label = q["label"]
        .as_str()
        .map(|s| s.trim().chars().take(64).collect::<String>())
        .filter(|s| !s.is_empty());
    let duration_ms = q["durationMs"].as_u64().map(|d| d.clamp(120, 6000));
    let (kind, default_rgb) = match kind_str.as_str() {
        "click" | "press" | "check" => {
            let rect = read_opt_rect(q);
            let point = read_opt_pair(q, ("x", "y"))?
                .or_else(|| rect.map(|r| [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]))
                .ok_or_else(|| anyhow!("invalid_fx_point"))?;
            let color = if kind_str == "check" { 0x10B981 } else { 0x3B82F6 };
            (FxKind::Click { point, rect }, color)
        }
        "scroll" => {
            let point = read_opt_pair(q, ("x", "y"))?.unwrap_or([0.5, 0.5]);
            let down = q["delta"].as_f64().unwrap_or(1.0) >= 0.0;
            (FxKind::Scroll { point, down }, 0x06B6D4)
        }
        "drag" => {
            let from = read_f64_pair(q, ("x", "y"))?;
            let to = read_f64_pair(q, ("toX", "toY"))?;
            let move_ms = q["moveMs"]
                .as_u64()
                .or(duration_ms)
                .unwrap_or(360)
                .clamp(120, 3000);
            (FxKind::Drag { from, to, move_ms }, 0x8B5CF6)
        }
        "type" | "set" => {
            let rect = read_opt_rect(q);
            let point = read_opt_pair(q, ("x", "y"))?;
            let preview = q["text"]
                .as_str()
                .unwrap_or("")
                .trim()
                .chars()
                .take(32)
                .collect::<String>();
            (FxKind::Type { point, rect, preview }, 0x10B981)
        }
        "key" => {
            let key_text = q["key"]
                .as_str()
                .unwrap_or("Key")
                .trim()
                .chars()
                .take(28)
                .collect::<String>();
            let point = read_opt_pair(q, ("x", "y"))?;
            (FxKind::Key { key_text, point }, 0xF59E0B)
        }
        "banner" | "status" => {
            let text = q["text"]
                .as_str()
                .or_else(|| q["label"].as_str())
                .unwrap_or("")
                .trim()
                .chars()
                .take(80)
                .collect::<String>();
            ensure!(!text.is_empty(), "invalid_fx_banner");
            (FxKind::Banner { text }, 0x38BDF8)
        }
        _ => anyhow::bail!("unsupported_fx_kind"),
    };
    let rgb = parse_color(q["color"].as_str(), default_rgb);
    Ok(FxEvent {
        kind,
        rgb,
        label,
        duration_ms,
    })
}

fn argb(a: u8, rgb: u32) -> u32 {
    ((a as u32) << 24) | (rgb & 0x00FF_FFFF)
}

fn scale_alpha(base: u8, mul: f32) -> u8 {
    ((base as f32) * mul.clamp(0.0, 1.0)).round() as u8
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

unsafe fn add_round_rect(path: *mut GpPath, x: f32, y: f32, w: f32, h: f32, r: f32) {
    let d = (r * 2.0).min(w).min(h).max(1.0);
    let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    let _ = GdipClosePathFigure(path);
}

unsafe fn fill_ellipse(g: *mut GpGraphics, color: u32, x: f32, y: f32, w: f32, h: f32) {
    let mut b = null_mut();
    if GdipCreateSolidFill(color, &mut b) == GdiPlus::Ok && !b.is_null() {
        let _ = GdipFillEllipse(g, b.cast(), x, y, w, h);
        let _ = GdipDeleteBrush(b.cast());
    }
}

unsafe fn stroke_ellipse(
    g: *mut GpGraphics,
    color: u32,
    width: f32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) {
    let mut p = null_mut();
    if GdipCreatePen1(color, width, UnitPixel, &mut p) == GdiPlus::Ok && !p.is_null() {
        let _ = GdipDrawEllipse(g, p, x, y, w, h);
        let _ = GdipDeletePen(p);
    }
}

unsafe fn stroke_path_round(g: *mut GpGraphics, path: *mut GpPath, color: u32, width: f32) {
    let mut p = null_mut();
    if GdipCreatePen1(color, width, UnitPixel, &mut p) == GdiPlus::Ok && !p.is_null() {
        let _ = GdipSetPenLineJoin(p, LineJoinRound);
        let _ = GdipDrawPath(g, p, path);
        let _ = GdipDeletePen(p);
    }
}

unsafe fn fill_path_solid(g: *mut GpGraphics, path: *mut GpPath, color: u32) {
    let mut b = null_mut();
    if GdipCreateSolidFill(color, &mut b) == GdiPlus::Ok && !b.is_null() {
        let _ = GdipFillPath(g, b.cast(), path);
        let _ = GdipDeleteBrush(b.cast());
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_line_round(
    g: *mut GpGraphics,
    color: u32,
    width: f32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    dashed: bool,
) {
    let mut pen = null_mut();
    if GdipCreatePen1(color, width, UnitPixel, &mut pen) == GdiPlus::Ok && !pen.is_null() {
        let _ = GdipSetPenStartCap(pen, LineCapRound);
        let _ = GdipSetPenEndCap(pen, LineCapRound);
        if dashed {
            let _ = GdipSetPenDashStyle(pen, DashStyleDash);
        }
        let _ = GdipDrawLine(g, pen, x0, y0, x1, y1);
        let _ = GdipDeletePen(pen);
    }
}

unsafe fn resolve_ui_font_family() -> *mut GpFontFamily {
    let mut fam = null_mut();
    let yahei = wide_null("Microsoft YaHei UI");
    if GdipCreateFontFamilyFromName(PCWSTR(yahei.as_ptr()), null_mut(), &mut fam) != GdiPlus::Ok
        || fam.is_null()
    {
        let segoe = wide_null("Segoe UI");
        let _ = GdipCreateFontFamilyFromName(PCWSTR(segoe.as_ptr()), null_mut(), &mut fam);
    }
    if fam.is_null() {
        let _ = GdipGetGenericFontFamilySansSerif(&mut fam);
    }
    fam
}

unsafe fn create_font(fam: *mut GpFontFamily, size: f32, bold: bool) -> *mut GpFont {
    if fam.is_null() {
        return null_mut();
    }
    let style = if bold { FontStyleBold.0 } else { FontStyleRegular.0 };
    let mut font = null_mut();
    let _ = GdipCreateFont(fam, size, style, UnitPixel, &mut font);
    font
}

unsafe fn create_typo_fmt(align: StringAlignment, line_align: StringAlignment) -> *mut GpStringFormat {
    let mut generic_typo = null_mut();
    let _ = GdipStringFormatGetGenericTypographic(&mut generic_typo);
    let mut fmt = null_mut();
    if !generic_typo.is_null() {
        let _ = GdipCloneStringFormat(generic_typo, &mut fmt);
    }
    if fmt.is_null() {
        let _ = GdipCreateStringFormat(0, 0, &mut fmt);
    }
    if !fmt.is_null() {
        let _ = GdipSetStringFormatAlign(fmt, align);
        let _ = GdipSetStringFormatLineAlign(fmt, line_align);
    }
    fmt
}

unsafe fn measure_text(
    g: *mut GpGraphics,
    font: *mut GpFont,
    fmt: *mut GpStringFormat,
    text: &str,
    max_w: f32,
    max_h: f32,
) -> (f32, f32) {
    if text.is_empty() || font.is_null() || fmt.is_null() {
        return (0.0, 0.0);
    }
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let layout = RectF {
        X: 0.0,
        Y: 0.0,
        Width: max_w.max(16.0),
        Height: max_h.max(16.0),
    };
    let mut measured = RectF::default();
    let _ = GdipMeasureString(
        g,
        PCWSTR(utf16.as_ptr()),
        utf16.len() as i32,
        font,
        &layout,
        fmt,
        &mut measured,
        null_mut(),
        null_mut(),
    );
    (measured.Width.ceil(), measured.Height.ceil())
}

unsafe fn draw_text_rect(
    g: *mut GpGraphics,
    font: *mut GpFont,
    fmt: *mut GpStringFormat,
    text: &str,
    rect: RectF,
    color: u32,
) {
    if text.is_empty() || font.is_null() || fmt.is_null() {
        return;
    }
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let mut fg = null_mut();
    if GdipCreateSolidFill(color, &mut fg) == GdiPlus::Ok && !fg.is_null() {
        let _ = GdipDrawString(
            g,
            PCWSTR(utf16.as_ptr()),
            utf16.len() as i32,
            font,
            &rect,
            fmt,
            fg.cast(),
        );
        let _ = GdipDeleteBrush(fg.cast());
    }
}

struct DrawCtx {
    g: *mut GpGraphics,
    fam: *mut GpFontFamily,
    wf: f32,
    hf: f32,
    scale: f32,
    now_sec: f32,
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_soft_shadow(
    g: *mut GpGraphics,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    s: f32,
    alpha: f32,
    compact: bool,
) {
    let layers: [(f32, f32, u8); 3] = if compact {
        [(2.0, 5.5, 18), (1.0, 3.2, 30), (0.0, 1.6, 44)]
    } else {
        [(3.0, 9.0, 20), (1.5, 5.2, 34), (0.0, 2.4, 48)]
    };
    for (pad, dy, base_a) in layers {
        let mut sp = null_mut();
        if GdipCreatePath(FillModeAlternate, &mut sp) == GdiPlus::Ok && !sp.is_null() {
            add_round_rect(
                sp,
                x - pad * s,
                y + dy * s,
                w + pad * 2.0 * s,
                h + pad * s,
                r + pad * s,
            );
            fill_path_solid(g, sp, argb(scale_alpha(base_a, alpha), 0x020617));
            let _ = GdipDeletePath(sp);
        }
    }
}

unsafe fn draw_pill_label_alpha(
    dc: &DrawCtx,
    anchor_x: f32,
    anchor_y: f32,
    prefer_above: bool,
    text: &str,
    accent_rgb: u32,
    alpha: f32,
) {
    if text.is_empty() || alpha <= 0.02 {
        return;
    }
    let scale = dc.scale;
    let font = create_font(dc.fam, (13.8 * scale).clamp(12.5, 24.0), true);
    if font.is_null() {
        return;
    }
    let fmt = create_typo_fmt(StringAlignmentNear, StringAlignmentCenter);
    let max_text_w = (dc.wf * 0.46).clamp(160.0 * scale, 440.0 * scale);
    let (mw, mh) = measure_text(dc.g, font, fmt, text, max_text_w, 160.0 * scale);

    let pad_l = 10.5 * scale;
    let pad_r = 12.0 * scale;
    let pad_y = 5.5 * scale;
    let dot_d = 7.2 * scale;
    let dot_gap = 6.8 * scale;
    let text_w = mw + 3.0 * scale;
    let pill_w = (pad_l + dot_d + dot_gap + text_w + pad_r)
        .min((dc.wf - 16.0).max(40.0))
        .max(40.0);
    let pill_h = (mh + pad_y * 2.0).max(25.0 * scale);
    let margin = 8.0 * scale;

    let px = (anchor_x - pill_w * 0.5).clamp(margin, (dc.wf - pill_w - margin).max(margin));
    let mut py = if prefer_above {
        anchor_y - pill_h - 10.0 * scale
    } else {
        anchor_y + 10.0 * scale
    };
    if py < margin {
        py = (anchor_y + 10.0 * scale).min((dc.hf - pill_h - margin).max(margin));
    } else if py + pill_h > dc.hf - margin {
        py = (anchor_y - pill_h - 10.0 * scale).max(margin);
    }
    let radius = (pill_h * 0.44).min(14.0 * scale);

    draw_soft_shadow(dc.g, px, py, pill_w, pill_h, radius, scale, alpha, true);

    let mut path = null_mut();
    if GdipCreatePath(FillModeAlternate, &mut path) == GdiPlus::Ok && !path.is_null() {
        add_round_rect(path, px, py, pill_w, pill_h, radius);
        fill_path_solid(dc.g, path, argb(scale_alpha(238, alpha), 0x0B1220));
        stroke_path_round(
            dc.g,
            path,
            argb(scale_alpha(215, alpha), accent_rgb),
            1.6 * scale,
        );
        let _ = GdipDeletePath(path);
    }

    fill_ellipse(
        dc.g,
        argb(scale_alpha(255, alpha), accent_rgb),
        px + pad_l,
        py + (pill_h - dot_d) * 0.5,
        dot_d,
        dot_d,
    );

    let text_rect = RectF {
        X: px + pad_l + dot_d + dot_gap,
        Y: py,
        Width: (pill_w - pad_l - dot_d - dot_gap - pad_r + 6.0).max(16.0),
        Height: pill_h,
    };
    draw_text_rect(
        dc.g,
        font,
        fmt,
        text,
        text_rect,
        argb(scale_alpha(255, alpha), 0xF8FAFC),
    );
    let _ = GdipDeleteStringFormat(fmt);
    let _ = GdipDeleteFont(font);
}

unsafe fn draw_pill_label(
    dc: &DrawCtx,
    anchor_x: f32,
    anchor_y: f32,
    prefer_above: bool,
    text: &str,
    accent_rgb: u32,
) {
    draw_pill_label_alpha(dc, anchor_x, anchor_y, prefer_above, text, accent_rgb, 1.0);
}

unsafe fn draw_badge(dc: &DrawCtx, cx: f32, cy: f32, badge: &str, rgb: u32, mul: f32) {
    let scale = dc.scale * mul;
    let d = (24.0 * scale).clamp(20.0, 40.0);
    let x = cx - d * 0.5;
    let y = cy - d * 0.5;

    fill_ellipse(dc.g, argb(100, 0x000000), x, y + 2.0 * scale, d, d);
    fill_ellipse(dc.g, argb(250, rgb), x, y, d, d);
    stroke_ellipse(dc.g, argb(245, 0xFFFFFF), 2.0 * scale, x, y, d, d);

    let font = create_font(dc.fam, (12.5 * scale).clamp(11.0, 22.0), true);
    if !font.is_null() {
        let fmt = create_typo_fmt(StringAlignmentCenter, StringAlignmentCenter);
        let rect = RectF {
            X: x - 2.0,
            Y: y - 0.5,
            Width: d + 4.0,
            Height: d + 1.0,
        };
        draw_text_rect(dc.g, font, fmt, badge, rect, argb(255, 0xFFFFFF));
        let _ = GdipDeleteStringFormat(fmt);
        let _ = GdipDeleteFont(font);
    }
}

unsafe fn draw_rect_mark(dc: &DrawCtx, rect: [f64; 4], fill: bool, spotlight: bool, m: &Mark) {
    let pad = if spotlight { 7.5 } else { 2.0 } * dc.scale;
    let x = ((rect[0] as f32) * dc.wf - pad).max(1.0);
    let y = ((rect[1] as f32) * dc.hf - pad).max(1.0);
    let rw = (((rect[2] as f32) * dc.wf).max(8.0) + pad * 2.0).min((dc.wf - x - 1.0).max(8.0));
    let rh = (((rect[3] as f32) * dc.hf).max(8.0) + pad * 2.0).min((dc.hf - y - 1.0).max(8.0));
    let r = if spotlight { 13.0 } else { 8.5 } * dc.scale;

    let mut path = null_mut();
    if GdipCreatePath(FillModeAlternate, &mut path) == GdiPlus::Ok && !path.is_null() {
        add_round_rect(path, x, y, rw, rh, r);
        if fill {
            fill_path_solid(dc.g, path, argb(34, m.rgb));
        }
        stroke_path_round(
            dc.g,
            path,
            argb(if spotlight { 95 } else { 82 }, m.rgb),
            if spotlight { 8.0 } else { 7.5 } * dc.scale,
        );
        stroke_path_round(
            dc.g,
            path,
            argb(if spotlight { 248 } else { 245 }, m.rgb),
            2.8 * dc.scale,
        );
        let _ = GdipDeletePath(path);
    }
    if let Some(badge) = &m.badge {
        draw_badge(dc, x, y, badge, m.rgb, 1.0);
    }
    if let Some(label) = &m.label {
        draw_pill_label(dc, x + rw * 0.5, y, true, label, m.rgb);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_skydive_card(
    dc: &DrawCtx,
    is_question: bool,
    point: Option<[f64; 2]>,
    title: Option<&str>,
    body: &str,
    options: &[String],
    position: CardPos,
    voice_hint: bool,
    accent_rgb: u32,
    entrance: f32,
) {
    let s = dc.scale;
    let alpha = entrance.clamp(0.0, 1.0);
    if alpha <= 0.02 {
        return;
    }
    let slide_y = (1.0 - alpha) * 10.0 * s;

    let margin = 14.0 * s;
    let pad_x = 16.0 * s;
    let pad_y = 13.0 * s;
    let card_w = (dc.wf * 0.45)
        .clamp(270.0 * s, 440.0 * s)
        .min((dc.wf - margin * 2.0).max(160.0));
    let inner_w = (card_w - pad_x * 2.0).max(120.0);

    let title_font = create_font(dc.fam, (13.0 * s).clamp(12.0, 21.0), true);
    let body_font = create_font(dc.fam, (14.8 * s).clamp(13.0, 24.0), false);
    let chip_font = create_font(dc.fam, (13.0 * s).clamp(11.5, 21.0), true);
    let hint_font = create_font(dc.fam, (11.8 * s).clamp(10.8, 19.0), false);
    let fmt_near = create_typo_fmt(StringAlignmentNear, StringAlignmentNear);
    let fmt_center_v = create_typo_fmt(StringAlignmentNear, StringAlignmentCenter);
    let fmt_center = create_typo_fmt(StringAlignmentCenter, StringAlignmentCenter);

    let header_h = 22.0 * s;
    let (_, body_h_raw) = if body.is_empty() {
        (0.0, 0.0)
    } else {
        measure_text(dc.g, body_font, fmt_near, body, inner_w, 260.0 * s)
    };
    let body_h = if body.is_empty() {
        0.0
    } else {
        body_h_raw.max(20.0 * s) + 2.0 * s
    };

    // Pre-layout option chips so we know exact card height.
    struct ChipLayout {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        idx: usize,
    }
    let chip_h = 27.0 * s;
    let chip_gap_x = 8.0 * s;
    let chip_gap_y = 7.0 * s;
    let mut chips: Vec<ChipLayout> = Vec::with_capacity(options.len());
    let mut chips_h = 0.0_f32;
    if !options.is_empty() {
        let mut cx = 0.0_f32;
        let mut cy = 0.0_f32;
        for (idx, opt) in options.iter().enumerate() {
            let (ow, _) = measure_text(dc.g, chip_font, fmt_center_v, opt, inner_w - 36.0 * s, chip_h);
            let cw = (ow + 36.0 * s).clamp(58.0 * s, inner_w);
            if cx > 0.0 && cx + cw > inner_w + 0.5 {
                cx = 0.0;
                cy += chip_h + chip_gap_y;
            }
            chips.push(ChipLayout {
                x: cx,
                y: cy,
                w: cw,
                h: chip_h,
                idx,
            });
            cx += cw + chip_gap_x;
        }
        chips_h = cy + chip_h;
    }

    let footer_h = if is_question && voice_hint {
        26.0 * s
    } else {
        0.0
    };

    let mut content_h = header_h;
    if body_h > 0.0 {
        content_h += 8.0 * s + body_h;
    }
    if chips_h > 0.0 {
        content_h += 10.0 * s + chips_h;
    }
    if footer_h > 0.0 {
        content_h += 10.0 * s + footer_h;
    }
    let card_h = (pad_y * 2.0 + content_h).min((dc.hf - margin * 2.0).max(80.0));

    // Decide card position (anchored beside target point OR clean top/bottom HUD).
    let (card_x, card_y) = if let Some([nx, ny]) = point {
        let ax = (nx as f32) * dc.wf;
        let ay = (ny as f32) * dc.hf;
        let gap = 28.0 * s;
        let mut cx = (ax - card_w * 0.5).clamp(margin, (dc.wf - card_w - margin).max(margin));
        let cy = if ay - gap - card_h >= margin {
            ay - gap - card_h
        } else if ay + gap + card_h <= dc.hf - margin {
            ay + gap
        } else {
            // Side placement if vertically tight
            if ax + gap + card_w <= dc.wf - margin {
                cx = ax + gap;
            } else if ax - gap - card_w >= margin {
                cx = ax - gap - card_w;
            }
            (ay - card_h * 0.5).clamp(margin, (dc.hf - card_h - margin).max(margin))
        };
        (cx, cy + slide_y)
    } else {
        let cx = ((dc.wf - card_w) * 0.5).clamp(margin, (dc.wf - card_w - margin).max(margin));
        let cy = match position {
            CardPos::Bottom => (dc.hf - card_h - margin - 10.0 * s).max(margin) + slide_y,
            CardPos::Top | CardPos::Auto => margin + 6.0 * s + slide_y,
        };
        (cx, cy)
    };

    // Draw anchor connector & pulsing target dot if anchored to a screen point.
    if let Some([nx, ny]) = point {
        let ax = (nx as f32) * dc.wf;
        let ay = (ny as f32) * dc.hf;
        let near_x = ax.clamp(card_x + 18.0 * s, (card_x + card_w - 18.0 * s).max(card_x));
        let near_y = if ay < card_y {
            card_y
        } else if ay > card_y + card_h {
            card_y + card_h
        } else {
            ay.clamp(card_y + 18.0 * s, (card_y + card_h - 18.0 * s).max(card_y))
        };
        draw_line_round(
            dc.g,
            argb(scale_alpha(78, alpha), accent_rgb),
            6.2 * s,
            ax,
            ay,
            near_x,
            near_y,
            false,
        );
        draw_line_round(
            dc.g,
            argb(scale_alpha(248, alpha), accent_rgb),
            2.4 * s,
            ax,
            ay,
            near_x,
            near_y,
            false,
        );
        let pulse = 0.5 + 0.5 * (dc.now_sec * 3.8).sin();
        let ring_r = (9.0 + pulse * 5.0) * s;
        stroke_ellipse(
            dc.g,
            argb(scale_alpha((150.0 * (1.0 - pulse * 0.45)) as u8, alpha), accent_rgb),
            2.2 * s,
            ax - ring_r,
            ay - ring_r,
            ring_r * 2.0,
            ring_r * 2.0,
        );
        let dot_r = 5.2 * s;
        fill_ellipse(
            dc.g,
            argb(scale_alpha(255, alpha), accent_rgb),
            ax - dot_r,
            ay - dot_r,
            dot_r * 2.0,
            dot_r * 2.0,
        );
        stroke_ellipse(
            dc.g,
            argb(scale_alpha(245, alpha), 0xFFFFFF),
            1.6 * s,
            ax - dot_r,
            ay - dot_r,
            dot_r * 2.0,
            dot_r * 2.0,
        );
    }

    let radius = 14.0 * s;
    // Multi-layer diffused soft drop shadow
    draw_soft_shadow(dc.g, card_x, card_y, card_w, card_h, radius, s, alpha, false);

    // Outer subtle accent halo + main frosted dark card + crisp accent border
    let mut card_path = null_mut();
    if GdipCreatePath(FillModeAlternate, &mut card_path) == GdiPlus::Ok && !card_path.is_null() {
        add_round_rect(card_path, card_x, card_y, card_w, card_h, radius);
        stroke_path_round(
            dc.g,
            card_path,
            argb(scale_alpha(62, alpha), accent_rgb),
            6.0 * s,
        );
        fill_path_solid(dc.g, card_path, argb(scale_alpha(244, alpha), 0x0B1220));
        stroke_path_round(
            dc.g,
            card_path,
            argb(scale_alpha(225, alpha), accent_rgb),
            1.8 * s,
        );
        let _ = GdipDeletePath(card_path);
    }

    // Header row: glowing icon badge + title + optional status pill
    let mut cur_y = card_y + pad_y;
    let icon_d = 20.0 * s;
    let ix = card_x + pad_x;
    let iy = cur_y + (header_h - icon_d) * 0.5;
    if is_question {
        let pulse = 0.5 + 0.5 * (dc.now_sec * 3.4).sin();
        let halo_r = icon_d * 0.5 + (2.0 + pulse * 3.5) * s;
        stroke_ellipse(
            dc.g,
            argb(scale_alpha((125.0 * (1.0 - pulse * 0.4)) as u8, alpha), accent_rgb),
            1.8 * s,
            ix + icon_d * 0.5 - halo_r,
            iy + icon_d * 0.5 - halo_r,
            halo_r * 2.0,
            halo_r * 2.0,
        );
    }
    fill_ellipse(
        dc.g,
        argb(scale_alpha(252, alpha), accent_rgb),
        ix,
        iy,
        icon_d,
        icon_d,
    );
    let glyph = if is_question { "?" } else { "✦" };
    draw_text_rect(
        dc.g,
        title_font,
        fmt_center,
        glyph,
        RectF {
            X: ix - 1.0,
            Y: iy - 0.5,
            Width: icon_d + 2.0,
            Height: icon_d + 1.0,
        },
        argb(scale_alpha(255, alpha), 0xFFFFFF),
    );

    let header_title = title.unwrap_or(if is_question { "需要确认" } else { "GSH 回复" });
    draw_text_rect(
        dc.g,
        title_font,
        fmt_center_v,
        header_title,
        RectF {
            X: ix + icon_d + 8.0 * s,
            Y: cur_y,
            Width: inner_w - icon_d - 80.0 * s,
            Height: header_h,
        },
        argb(scale_alpha(245, alpha), 0xE2E8F0),
    );

    if is_question {
        let tag_w = 64.0 * s;
        let tag_h = 19.0 * s;
        let tx = card_x + card_w - pad_x - tag_w;
        let ty = cur_y + (header_h - tag_h) * 0.5;
        let mut tp = null_mut();
        if GdipCreatePath(FillModeAlternate, &mut tp) == GdiPlus::Ok && !tp.is_null() {
            add_round_rect(tp, tx, ty, tag_w, tag_h, tag_h * 0.5);
            fill_path_solid(dc.g, tp, argb(scale_alpha(52, alpha), accent_rgb));
            stroke_path_round(dc.g, tp, argb(scale_alpha(150, alpha), accent_rgb), 1.1 * s);
            let _ = GdipDeletePath(tp);
        }
        draw_text_rect(
            dc.g,
            hint_font,
            fmt_center,
            "等你回答",
            RectF {
                X: tx,
                Y: ty,
                Width: tag_w,
                Height: tag_h,
            },
            argb(scale_alpha(240, alpha), 0xE2E8F0),
        );
    }
    cur_y += header_h;

    // Body text
    if body_h > 0.0 {
        cur_y += 8.0 * s;
        draw_text_rect(
            dc.g,
            body_font,
            fmt_near,
            body,
            RectF {
                X: card_x + pad_x,
                Y: cur_y,
                Width: inner_w + 4.0,
                Height: body_h + 6.0,
            },
            argb(scale_alpha(255, alpha), 0xF8FAFC),
        );
        cur_y += body_h;
    }

    // Numbered option chips
    if !chips.is_empty() {
        cur_y += 10.0 * s;
        let num_d = 17.5 * s;
        for ch in &chips {
            let rx = card_x + pad_x + ch.x;
            let ry = cur_y + ch.y;
            let mut cp = null_mut();
            if GdipCreatePath(FillModeAlternate, &mut cp) == GdiPlus::Ok && !cp.is_null() {
                add_round_rect(cp, rx, ry, ch.w, ch.h, ch.h * 0.45);
                fill_path_solid(dc.g, cp, argb(scale_alpha(232, alpha), 0x1E293B));
                stroke_path_round(
                    dc.g,
                    cp,
                    argb(scale_alpha(165, alpha), accent_rgb),
                    1.25 * s,
                );
                let _ = GdipDeletePath(cp);
            }
            let nx = rx + 6.0 * s;
            let ny = ry + (ch.h - num_d) * 0.5;
            fill_ellipse(
                dc.g,
                argb(scale_alpha(245, alpha), accent_rgb),
                nx,
                ny,
                num_d,
                num_d,
            );
            let idx_str = (ch.idx + 1).to_string();
            draw_text_rect(
                dc.g,
                hint_font,
                fmt_center,
                &idx_str,
                RectF {
                    X: nx - 1.0,
                    Y: ny - 0.5,
                    Width: num_d + 2.0,
                    Height: num_d + 1.0,
                },
                argb(scale_alpha(255, alpha), 0xFFFFFF),
            );
            draw_text_rect(
                dc.g,
                chip_font,
                fmt_center_v,
                &options[ch.idx],
                RectF {
                    X: nx + num_d + 6.0 * s,
                    Y: ry,
                    Width: (ch.w - num_d - 16.0 * s).max(16.0),
                    Height: ch.h,
                },
                argb(scale_alpha(250, alpha), 0xF1F5F9),
            );
        }
        cur_y += chips_h;
    }

    // Voice reply footer bar on Question cards
    if footer_h > 0.0 {
        cur_y += 10.0 * s;
        draw_line_round(
            dc.g,
            argb(scale_alpha(52, alpha), 0x94A3B8),
            1.0 * s,
            card_x + pad_x,
            cur_y,
            card_x + card_w - pad_x,
            cur_y,
            false,
        );
        let row_y = cur_y + 6.0 * s;
        let pulse = 0.55 + 0.45 * (dc.now_sec * 4.2).sin();
        let dot_d = 7.5 * s;
        fill_ellipse(
            dc.g,
            argb(scale_alpha((255.0 * pulse) as u8, alpha), 0x10B981),
            card_x + pad_x,
            row_y + (footer_h - 6.0 * s - dot_d) * 0.5,
            dot_d,
            dot_d,
        );
        let hint_text = if options.is_empty() {
            "按 Ctrl+M 语音回答  ·  或直接在助手窗口回复"
        } else {
            "按 Ctrl+M 语音说出编号或选项  ·  或直接输入回复"
        };
        draw_text_rect(
            dc.g,
            hint_font,
            fmt_center_v,
            hint_text,
            RectF {
                X: card_x + pad_x + dot_d + 7.0 * s,
                Y: row_y,
                Width: inner_w - dot_d - 7.0 * s,
                Height: footer_h - 6.0 * s,
            },
            argb(scale_alpha(225, alpha), 0xCBD5E1),
        );
    }

    let _ = GdipDeleteStringFormat(fmt_near);
    let _ = GdipDeleteStringFormat(fmt_center_v);
    let _ = GdipDeleteStringFormat(fmt_center);
    let _ = GdipDeleteFont(title_font);
    let _ = GdipDeleteFont(body_font);
    let _ = GdipDeleteFont(chip_font);
    let _ = GdipDeleteFont(hint_font);
}

unsafe fn draw_fx_layer(dc: &DrawCtx, fx: &ActionFxState, now: Instant) {
    let s = dc.scale;

    // 1. Render active per-action visual effects
    for item in &fx.effects {
        let elapsed_ms = now.saturating_duration_since(item.started_at).as_secs_f32() * 1000.0;
        let dur = (item.duration_ms as f32).max(1.0);
        if elapsed_ms >= dur {
            continue;
        }
        let progress = (elapsed_ms / dur).clamp(0.0, 1.0);

        match &item.kind {
            FxKind::Click { point, rect } => {
                let cx = (point[0] as f32) * dc.wf;
                let cy = (point[1] as f32) * dc.hf;
                // Target UIA control lock-on highlight box
                if let Some(r) = rect {
                    let ease_in = (elapsed_ms / 140.0).clamp(0.0, 1.0);
                    let fade_out = if progress > 0.6 {
                        1.0 - (progress - 0.6) / 0.4
                    } else {
                        1.0
                    };
                    let expand = (1.0 - ease_in) * 6.0 * s + 2.0 * s;
                    let rx = ((r[0] as f32) * dc.wf - expand).max(1.0);
                    let ry = ((r[1] as f32) * dc.hf - expand).max(1.0);
                    let rw = (((r[2] as f32) * dc.wf).max(12.0) + expand * 2.0)
                        .min((dc.wf - rx - 1.0).max(12.0));
                    let rh = (((r[3] as f32) * dc.hf).max(12.0) + expand * 2.0)
                        .min((dc.hf - ry - 1.0).max(12.0));
                    let mut p = null_mut();
                    if GdipCreatePath(FillModeAlternate, &mut p) == GdiPlus::Ok && !p.is_null() {
                        add_round_rect(p, rx, ry, rw, rh, 8.0 * s);
                        fill_path_solid(dc.g, p, argb(scale_alpha(44, fade_out), item.rgb));
                        stroke_path_round(
                            dc.g,
                            p,
                            argb(scale_alpha(95, fade_out), item.rgb),
                            7.0 * s,
                        );
                        stroke_path_round(
                            dc.g,
                            p,
                            argb(scale_alpha(248, fade_out), item.rgb),
                            2.6 * s,
                        );
                        let _ = GdipDeletePath(p);
                    }
                }
                // Dual concentric expanding click ripples
                for &(delay_ms, span_ms, max_r, base_a) in &[
                    (0.0_f32, 560.0_f32, 38.0_f32, 235u8),
                    (110.0_f32, 600.0_f32, 54.0_f32, 165u8),
                ] {
                    if elapsed_ms >= delay_ms && elapsed_ms <= delay_ms + span_ms {
                        let t = ((elapsed_ms - delay_ms) / span_ms).clamp(0.0, 1.0);
                        let ease = 1.0 - (1.0 - t).powi(3);
                        let rr = (5.0 + ease * max_r) * s;
                        let a = scale_alpha(base_a, (1.0 - t).powf(1.3));
                        let stroke = (3.0 - 1.6 * ease) * s;
                        stroke_ellipse(dc.g, argb(a, item.rgb), stroke, cx - rr, cy - rr, rr * 2.0, rr * 2.0);
                    }
                }
                // Impact core burst
                if elapsed_ms < 260.0 {
                    let t = elapsed_ms / 260.0;
                    let cr = (7.5 * (1.0 - t * 0.7)) * s;
                    fill_ellipse(
                        dc.g,
                        argb(scale_alpha(230, 1.0 - t), item.rgb),
                        cx - cr,
                        cy - cr,
                        cr * 2.0,
                        cr * 2.0,
                    );
                }
            }
            FxKind::Scroll { point, down } => {
                let fade = if progress < 0.14 {
                    progress / 0.14
                } else if progress > 0.72 {
                    1.0 - (progress - 0.72) / 0.28
                } else {
                    1.0
                };
                let px = ((point[0] as f32) * dc.wf).clamp(24.0 * s, (dc.wf - 24.0 * s).max(24.0 * s));
                let cy = ((point[1] as f32) * dc.hf).clamp(58.0 * s, (dc.hf - 58.0 * s).max(58.0 * s));
                let cap_w = 36.0 * s;
                let cap_h = 86.0 * s;
                // Offset scroll capsule cleanly beside the cursor so chevrons are never occluded.
                let side_off = 44.0 * s;
                let cx = if px + side_off + cap_w * 0.5 <= dc.wf - 12.0 * s {
                    px + side_off
                } else {
                    (px - side_off).max(12.0 * s + cap_w * 0.5)
                };
                let rx = cx - cap_w * 0.5;
                let ry = cy - cap_h * 0.5;

                draw_soft_shadow(dc.g, rx, ry, cap_w, cap_h, cap_w * 0.5, s, fade, true);

                // Frosted scroll capsule
                let mut sp = null_mut();
                if GdipCreatePath(FillModeAlternate, &mut sp) == GdiPlus::Ok && !sp.is_null() {
                    add_round_rect(sp, rx, ry, cap_w, cap_h, cap_w * 0.5);
                    fill_path_solid(dc.g, sp, argb(scale_alpha(232, fade), 0x0B1220));
                    stroke_path_round(
                        dc.g,
                        sp,
                        argb(scale_alpha(225, fade), item.rgb),
                        1.8 * s,
                    );
                    let _ = GdipDeletePath(sp);
                }

                // 3 crisp flowing directional chevrons sweeping in scroll direction
                let phase = (elapsed_ms / 240.0) % 1.0;
                let dir = if *down { 1.0_f32 } else { -1.0_f32 };
                let chev_w = 9.0 * s;
                let chev_h = 5.8 * s;
                for i in 0..3 {
                    let slot = ((i as f32) / 3.0 + phase) % 1.0;
                    let y_norm = if *down { slot } else { 1.0 - slot };
                    let y = ry + 17.0 * s + y_norm * (cap_h - 34.0 * s);
                    let wave_alpha = (0.42 + 0.58 * (slot * PI).sin()) * fade;
                    let mut cp = null_mut();
                    if GdipCreatePath(FillModeAlternate, &mut cp) == GdiPlus::Ok && !cp.is_null() {
                        let tip_y = y + dir * chev_h * 0.5;
                        let arm_y = y - dir * chev_h * 0.5;
                        let _ = GdipAddPathLine(cp, cx - chev_w, arm_y, cx, tip_y);
                        let _ = GdipAddPathLine(cp, cx, tip_y, cx + chev_w, arm_y);
                        stroke_path_round(
                            dc.g,
                            cp,
                            argb(scale_alpha(95, wave_alpha), item.rgb),
                            5.2 * s,
                        );
                        stroke_path_round(
                            dc.g,
                            cp,
                            argb(scale_alpha(255, wave_alpha), 0x67E8F9),
                            2.8 * s,
                        );
                        let _ = GdipDeletePath(cp);
                    }
                }
                let lbl = item
                    .label
                    .as_deref()
                    .unwrap_or(if *down { "向下翻页" } else { "向上翻页" });
                draw_pill_label_alpha(dc, cx, ry, true, lbl, item.rgb, fade);
            }
            FxKind::Drag { from, to, move_ms } => {
                let move_dur = (*move_ms as f32).max(120.0);
                let raw_t = (elapsed_ms / move_dur).clamp(0.0, 1.0);
                let t = raw_t * raw_t * (3.0 - 2.0 * raw_t);
                let fade = if progress > 0.72 {
                    1.0 - (progress - 0.72) / 0.28
                } else {
                    1.0
                };
                let x0 = (from[0] as f32) * dc.wf;
                let y0 = (from[1] as f32) * dc.hf;
                let x1 = (to[0] as f32) * dc.wf;
                let y1 = (to[1] as f32) * dc.hf;
                let tx = x0 + (x1 - x0) * t;
                let ty = y0 + (y1 - y0) * t;

                let tr = 8.5 * s;
                let head_len = 13.0 * s;
                let full_dist = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
                let angle = (y1 - y0).atan2(x1 - x0);
                // End dashed ghost line cleanly at arrowhead base so zero dash stub pokes inside destination ring.
                let dash_stop_dist = (full_dist - (tr + head_len + 2.0 * s)).max(0.0);
                let cur_dist = ((tx - x0).powi(2) + (ty - y0).powi(2)).sqrt();
                if dash_stop_dist > cur_dist + 4.0 * s {
                    let gx = x0 + angle.cos() * dash_stop_dist;
                    let gy = y0 + angle.sin() * dash_stop_dist;
                    draw_line_round(
                        dc.g,
                        argb(scale_alpha(120, fade), item.rgb),
                        2.2 * s,
                        tx,
                        ty,
                        gx,
                        gy,
                        true,
                    );
                }
                // Sleek luminous trajectory halo + bright core (no muddy dark outline)
                draw_line_round(
                    dc.g,
                    argb(scale_alpha(76, fade), item.rgb),
                    8.0 * s,
                    x0,
                    y0,
                    tx,
                    ty,
                    false,
                );
                draw_line_round(
                    dc.g,
                    argb(scale_alpha(250, fade), item.rgb),
                    3.4 * s,
                    x0,
                    y0,
                    tx,
                    ty,
                    false,
                );
                // Origin anchor dot + subtle live head dot
                let ar = 6.0 * s;
                fill_ellipse(dc.g, argb(scale_alpha(248, fade), item.rgb), x0 - ar, y0 - ar, ar * 2.0, ar * 2.0);
                stroke_ellipse(dc.g, argb(scale_alpha(245, fade), 0xFFFFFF), 1.8 * s, x0 - ar, y0 - ar, ar * 2.0, ar * 2.0);
                let hr = 4.2 * s;
                fill_ellipse(dc.g, argb(scale_alpha(245, fade), item.rgb), tx - hr, ty - hr, hr * 2.0, hr * 2.0);

                // Destination ring + crisp directional arrowhead at destination (avoids cursor pileup)
                stroke_ellipse(dc.g, argb(scale_alpha(210, fade), item.rgb), 2.0 * s, x1 - tr, y1 - tr, tr * 2.0, tr * 2.0);
                if full_dist > 22.0 * s {
                    let tip_x = x1 - angle.cos() * (tr + 2.0 * s);
                    let tip_y = y1 - angle.sin() * (tr + 2.0 * s);
                    let spread = 0.46_f32;
                    let tri = [
                        PointF { X: tip_x, Y: tip_y },
                        PointF {
                            X: tip_x - head_len * (angle - spread).cos(),
                            Y: tip_y - head_len * (angle - spread).sin(),
                        },
                        PointF {
                            X: tip_x - head_len * (angle + spread).cos(),
                            Y: tip_y - head_len * (angle + spread).sin(),
                        },
                    ];
                    let mut hb = null_mut();
                    if GdipCreateSolidFill(argb(scale_alpha(235, fade), item.rgb), &mut hb)
                        == GdiPlus::Ok
                        && !hb.is_null()
                    {
                        let _ = GdipFillPolygon(dc.g, hb.cast(), tri.as_ptr(), 3, FillModeAlternate);
                        let _ = GdipDeleteBrush(hb.cast());
                    }
                }
            }
            FxKind::Type { point, rect, preview } => {
                let fade = if progress < 0.1 {
                    progress / 0.1
                } else if progress > 0.78 {
                    1.0 - (progress - 0.78) / 0.22
                } else {
                    1.0
                };
                if let Some(r) = rect {
                    let pad = 2.0 * s;
                    let rx = ((r[0] as f32) * dc.wf - pad).max(1.0);
                    let ry = ((r[1] as f32) * dc.hf - pad).max(1.0);
                    let rw = (((r[2] as f32) * dc.wf).max(16.0) + pad * 2.0)
                        .min((dc.wf - rx - 1.0).max(16.0));
                    let rh = (((r[3] as f32) * dc.hf).max(16.0) + pad * 2.0)
                        .min((dc.hf - ry - 1.0).max(16.0));
                    let mut p = null_mut();
                    if GdipCreatePath(FillModeAlternate, &mut p) == GdiPlus::Ok && !p.is_null() {
                        add_round_rect(p, rx, ry, rw, rh, 7.5 * s);
                        fill_path_solid(dc.g, p, argb(scale_alpha(30, fade), item.rgb));
                        stroke_path_round(dc.g, p, argb(scale_alpha(75, fade), item.rgb), 6.5 * s);
                        stroke_path_round(dc.g, p, argb(scale_alpha(245, fade), item.rgb), 2.5 * s);
                        let _ = GdipDeletePath(p);
                    }
                }
                let blink = (elapsed_ms % 520.0) < 340.0;
                let caret = if blink { "│" } else { " " };
                let bubble = if !preview.is_empty() {
                    format!("输入: {preview}{caret}")
                } else if let Some(ref lbl) = item.label {
                    format!("{lbl}{caret}")
                } else {
                    format!("输入文字{caret}")
                };
                let (ax, ay) = if let Some(r) = rect {
                    (((r[0] + r[2] * 0.5) as f32) * dc.wf, (r[1] as f32) * dc.hf)
                } else if let Some([nx, ny]) = *point {
                    ((nx as f32) * dc.wf, (ny as f32) * dc.hf)
                } else {
                    (dc.wf * 0.5, dc.hf - 56.0 * s)
                };
                draw_pill_label_alpha(dc, ax, ay, true, &bubble, item.rgb, fade);
            }
            FxKind::Key { key_text, point } => {
                let pop = if progress < 0.14 {
                    let t = progress / 0.14;
                    0.86 + 0.14 * (1.0 - (1.0 - t).powi(3))
                } else {
                    1.0
                };
                let fade = if progress < 0.12 {
                    progress / 0.12
                } else if progress > 0.72 {
                    1.0 - (progress - 0.72) / 0.28
                } else {
                    1.0
                };
                let font = create_font(dc.fam, (15.5 * s * pop).clamp(13.0, 26.0), true);
                let fmt = create_typo_fmt(StringAlignmentCenter, StringAlignmentCenter);
                let (tw, th) = measure_text(dc.g, font, fmt, key_text, dc.wf * 0.5, 48.0 * s);
                let kw = (tw + 28.0 * s).max(52.0 * s);
                let kh = (th + 15.0 * s).max(36.0 * s);
                let (cx, cy) = match *point {
                    Some([nx, ny]) => ((nx as f32) * dc.wf, ((ny as f32) * dc.hf - 36.0 * s).max(36.0 * s)),
                    None => (dc.wf * 0.5, (dc.hf - 64.0 * s).max(40.0 * s)),
                };
                let kx = (cx - kw * 0.5).clamp(12.0 * s, (dc.wf - kw - 12.0 * s).max(12.0 * s));
                let ky = (cy - kh * 0.5).clamp(12.0 * s, (dc.hf - kh - 12.0 * s).max(12.0 * s));
                let r = 9.0 * s;

                // 3D tactile keycap base shadow + main keycap face
                let mut base = null_mut();
                if GdipCreatePath(FillModeAlternate, &mut base) == GdiPlus::Ok && !base.is_null() {
                    add_round_rect(base, kx, ky + 4.0 * s, kw, kh, r);
                    fill_path_solid(dc.g, base, argb(scale_alpha(180, fade), 0x020617));
                    let _ = GdipDeletePath(base);
                }
                let mut face = null_mut();
                if GdipCreatePath(FillModeAlternate, &mut face) == GdiPlus::Ok && !face.is_null() {
                    add_round_rect(face, kx, ky, kw, kh, r);
                    fill_path_solid(dc.g, face, argb(scale_alpha(244, fade), 0x111827));
                    stroke_path_round(dc.g, face, argb(scale_alpha(230, fade), item.rgb), 2.0 * s);
                    let _ = GdipDeletePath(face);
                }
                draw_text_rect(
                    dc.g,
                    font,
                    fmt,
                    key_text,
                    RectF {
                        X: kx,
                        Y: ky,
                        Width: kw,
                        Height: kh,
                    },
                    argb(scale_alpha(255, fade), 0xF8FAFC),
                );
                let _ = GdipDeleteStringFormat(fmt);
                let _ = GdipDeleteFont(font);
            }
            FxKind::Banner { text } => {
                let fade = if progress < 0.12 {
                    progress / 0.12
                } else if progress > 0.78 {
                    1.0 - (progress - 0.78) / 0.22
                } else {
                    1.0
                };
                let slide = (1.0 - (progress / 0.14).clamp(0.0, 1.0)) * 8.0 * s;
                let font = create_font(dc.fam, (13.2 * s).clamp(12.0, 22.0), true);
                let fmt = create_typo_fmt(StringAlignmentNear, StringAlignmentCenter);
                let (tw, th) = measure_text(dc.g, font, fmt, text, dc.wf * 0.45, 36.0 * s);
                let pad_l = 12.0 * s;
                let pad_r = 13.0 * s;
                let dot_d = 7.5 * s;
                let bw = (pad_l + dot_d + 8.0 * s + tw + pad_r).min((dc.wf - 28.0 * s).max(80.0));
                let bh = (th + 11.0 * s).max(28.0 * s);
                let bx = (dc.wf - bw - 14.0 * s).max(12.0 * s);
                let by = 12.0 * s - slide;
                let mut bp = null_mut();
                if GdipCreatePath(FillModeAlternate, &mut bp) == GdiPlus::Ok && !bp.is_null() {
                    add_round_rect(bp, bx, by, bw, bh, bh * 0.46);
                    fill_path_solid(dc.g, bp, argb(scale_alpha(236, fade), 0x0B1220));
                    stroke_path_round(dc.g, bp, argb(scale_alpha(200, fade), item.rgb), 1.5 * s);
                    let _ = GdipDeletePath(bp);
                }
                let pulse = 0.55 + 0.45 * (dc.now_sec * 5.0).sin();
                fill_ellipse(
                    dc.g,
                    argb(scale_alpha((255.0 * pulse) as u8, fade), item.rgb),
                    bx + pad_l,
                    by + (bh - dot_d) * 0.5,
                    dot_d,
                    dot_d,
                );
                draw_text_rect(
                    dc.g,
                    font,
                    fmt,
                    text,
                    RectF {
                        X: bx + pad_l + dot_d + 8.0 * s,
                        Y: by,
                        Width: (bw - pad_l - dot_d - 8.0 * s - pad_r + 6.0).max(20.0),
                        Height: bh,
                    },
                    argb(scale_alpha(252, fade), 0xF8FAFC),
                );
                let _ = GdipDeleteStringFormat(fmt);
                let _ = GdipDeleteFont(font);
            }
        }
    }

    // 2. Render smooth gliding virtual cursor + sleek tapering comet trail + floating intent pill
    if let Some(ref cur) = fx.cursor {
        let alpha = cur.alpha_at(now);
        if alpha > 0.02 {
            let pos = cur.pos_at(now);
            let cx = (pos[0] as f32) * dc.wf;
            let cy = (pos[1] as f32) * dc.hf;
            let has_active_drag = fx
                .effects
                .iter()
                .any(|e| matches!(e.kind, FxKind::Drag { .. }));
            let has_active_scroll = fx
                .effects
                .iter()
                .any(|e| matches!(e.kind, FxKind::Scroll { .. }));

            // Seamless tapered gradient comet ribbon (single filled polygon -> ZERO vertex beading!)
            if !has_active_drag && !cur.trail.is_empty() {
                let mut raw: Vec<(f32, f32)> = Vec::with_capacity(cur.trail.len() + 1);
                for (pt, ts) in &cur.trail {
                    let age = now.saturating_duration_since(*ts).as_secs_f32() * 1000.0;
                    if age < 220.0 {
                        let px = (pt[0] as f32) * dc.wf;
                        let py = (pt[1] as f32) * dc.hf;
                        if raw
                            .last()
                            .is_none_or(|&(lx, ly)| (px - lx).hypot(py - ly) >= 2.0)
                        {
                            raw.push((px, py));
                        }
                    }
                }
                if raw
                    .last()
                    .is_none_or(|&(lx, ly)| (cx - lx).hypot(cy - ly) >= 2.0)
                {
                    raw.push((cx, cy));
                }
                if raw.len() >= 2 {
                    let n = raw.len();
                    let mut left = Vec::with_capacity(n);
                    let mut right = Vec::with_capacity(n);
                    for i in 0..n {
                        let t = (i as f32) / ((n - 1) as f32);
                        let (dx, dy) = if i == 0 {
                            (raw[1].0 - raw[0].0, raw[1].1 - raw[0].1)
                        } else if i + 1 == n {
                            (raw[i].0 - raw[i - 1].0, raw[i].1 - raw[i - 1].1)
                        } else {
                            (raw[i + 1].0 - raw[i - 1].0, raw[i + 1].1 - raw[i - 1].1)
                        };
                        let len = dx.hypot(dy).max(0.001);
                        let nx = -dy / len;
                        let ny = dx / len;
                        let half_w = (0.35 + 2.35 * t) * s;
                        left.push(PointF {
                            X: raw[i].0 + nx * half_w,
                            Y: raw[i].1 + ny * half_w,
                        });
                        right.push(PointF {
                            X: raw[i].0 - nx * half_w,
                            Y: raw[i].1 - ny * half_w,
                        });
                    }
                    let mut poly = Vec::with_capacity(n * 2);
                    poly.extend_from_slice(&left);
                    for p in right.into_iter().rev() {
                        poly.push(p);
                    }
                    let p0 = PointF {
                        X: raw[0].0,
                        Y: raw[0].1,
                    };
                    let p1 = PointF {
                        X: raw[n - 1].0,
                        Y: raw[n - 1].1,
                    };
                    let mut grad = null_mut();
                    if GdipCreateLineBrush(
                        &p0,
                        &p1,
                        argb(0, cur.rgb),
                        argb(scale_alpha(200, alpha), cur.rgb),
                        WrapModeTileFlipX,
                        &mut grad,
                    ) == GdiPlus::Ok
                        && !grad.is_null()
                    {
                        let _ = GdipFillPolygon(
                            dc.g,
                            grad.cast(),
                            poly.as_ptr(),
                            poly.len() as i32,
                            FillModeAlternate,
                        );
                        let _ = GdipDeleteBrush(grad.cast());
                    }
                }
            }

            // Soft glowing ring under cursor tip (omitted during drag/scroll to keep silhouette clean)
            if !has_active_drag && !has_active_scroll {
                let ring_r = 8.5 * s;
                stroke_ellipse(
                    dc.g,
                    argb(scale_alpha(150, alpha), cur.rgb),
                    1.8 * s,
                    cx - ring_r,
                    cy - ring_r,
                    ring_r * 2.0,
                    ring_r * 2.0,
                );
            }

            // Crisp pointer silhouette (with press-down bounce)
            let pscale = s * cur.press_scale(now);
            let sz = 21.0 * pscale;
            let pointer = [
                PointF { X: cx, Y: cy },
                PointF { X: cx + sz * 0.14, Y: cy + sz * 0.94 },
                PointF { X: cx + sz * 0.40, Y: cy + sz * 0.68 },
                PointF { X: cx + sz * 0.62, Y: cy + sz * 0.96 },
                PointF { X: cx + sz * 0.74, Y: cy + sz * 0.87 },
                PointF { X: cx + sz * 0.54, Y: cy + sz * 0.58 },
                PointF { X: cx + sz * 0.88, Y: cy + sz * 0.54 },
            ];
            let mut halo = null_mut();
            if GdipCreatePen1(argb(scale_alpha(160, alpha), cur.rgb), 5.0 * pscale, UnitPixel, &mut halo)
                == GdiPlus::Ok
                && !halo.is_null()
            {
                let _ = GdipSetPenLineJoin(halo, LineJoinRound);
                let _ = GdipDrawPolygon(dc.g, halo, pointer.as_ptr(), pointer.len() as i32);
                let _ = GdipDeletePen(halo);
            }
            let mut outline = null_mut();
            if GdipCreatePen1(
                argb(scale_alpha(245, alpha), 0x0B1220),
                2.4 * pscale,
                UnitPixel,
                &mut outline,
            ) == GdiPlus::Ok
                && !outline.is_null()
            {
                let _ = GdipSetPenLineJoin(outline, LineJoinRound);
                let _ = GdipDrawPolygon(dc.g, outline, pointer.as_ptr(), pointer.len() as i32);
                let _ = GdipDeletePen(outline);
            }
            let mut fill = null_mut();
            if GdipCreateSolidFill(argb(scale_alpha(255, alpha), 0xFFFFFF), &mut fill)
                == GdiPlus::Ok
                && !fill.is_null()
            {
                let _ = GdipFillPolygon(
                    dc.g,
                    fill.cast(),
                    pointer.as_ptr(),
                    pointer.len() as i32,
                    FillModeAlternate,
                );
                let _ = GdipDeleteBrush(fill.cast());
            }

            if let Some(ref lbl) = cur.label {
                if !cur.suppress_pill {
                    // When clicking a bounded UIA control, clear the bottom edge of the lock-on rect cleanly.
                    let (pill_x, pill_y) = if let Some(r) = cur.target_rect {
                        let rx = (r[0] as f32) * dc.wf;
                        let rw = ((r[2] as f32) * dc.wf).max(12.0);
                        let rb = ((r[1] + r[3]) as f32) * dc.hf + 6.0 * s;
                        (rx + rw * 0.5, rb.max(cy + 24.0 * s))
                    } else {
                        (cx + 22.0 * s, cy + 20.0 * s)
                    };
                    draw_pill_label_alpha(dc, pill_x, pill_y, false, lbl, cur.rgb, alpha);
                }
            }
        }
    }
}

/// Renders both Layer 1 (`marks`) and Layer 2 (`fx`) into a premultiplied BGRA32 buffer.
#[allow(clippy::too_many_arguments)]
fn render_scene_pargb(
    w: i32,
    h: i32,
    dpi: u32,
    fam_override: *mut GpFontFamily,
    marks: &[Mark],
    applied_at: Instant,
    fx: &ActionFxState,
    now: Instant,
    pixels: &mut [u8],
) -> Result<()> {
    ensure!(w > 0 && h > 0 && w <= MAX_DIM && h <= MAX_DIM, "invalid_surface");
    let len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("invalid_surface"))?;
    ensure!(pixels.len() >= len, "invalid_surface");
    pixels[..len].fill(0);
    if marks.is_empty() && !fx.has_active(now) {
        return Ok(());
    }
    let dpi_scale = if dpi >= 72 { (dpi as f32) / 96.0 } else { 1.0 };
    let size_scale = (w.min(h) as f32) / 720.0;
    let scale = dpi_scale.max(size_scale * 0.85).clamp(0.85, 2.2);
    let wf = w as f32;
    let hf = h as f32;
    let now_sec = (now.saturating_duration_since(applied_at).as_secs_f32()) % 600.0;
    let card_entrance =
        (now.saturating_duration_since(applied_at).as_secs_f32() * 1000.0 / 180.0).clamp(0.0, 1.0);
    let card_ease = 1.0 - (1.0 - card_entrance).powi(3);

    unsafe {
        let mut bmp = null_mut();
        ensure!(
            GdipCreateBitmapFromScan0(
                w,
                h,
                w * 4,
                PIXEL_FORMAT_32BPP_PARGB,
                Some(pixels.as_mut_ptr().cast_const()),
                &mut bmp
            ) == GdiPlus::Ok
                && !bmp.is_null(),
            "gdiplus_bitmap_failed"
        );
        let mut g = null_mut();
        let ok = GdipGetImageGraphicsContext(bmp.cast(), &mut g) == GdiPlus::Ok && !g.is_null();
        if !ok {
            let _ = GdipDisposeImage(bmp.cast());
            anyhow::bail!("gdiplus_graphics_failed");
        }
        let _ = GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        let _ = GdipSetTextRenderingHint(g, TextRenderingHintAntiAliasGridFit);
        let own_fam = fam_override.is_null();
        let fam = if own_fam {
            resolve_ui_font_family()
        } else {
            fam_override
        };
        let dc = DrawCtx {
            g,
            fam,
            wf,
            hf,
            scale,
            now_sec,
        };

        // Pass 1: Spotlight backdrop with Winding fill so overlapping cutouts stay bright.
        let spotlights: Vec<[f64; 4]> = marks
            .iter()
            .filter_map(|m| match m.kind {
                MarkKind::Spotlight { rect } => Some(rect),
                _ => None,
            })
            .collect();
        if !spotlights.is_empty() {
            let mut excl = null_mut();
            if GdipCreatePath(FillModeWinding, &mut excl) == GdiPlus::Ok && !excl.is_null() {
                for rect in spotlights {
                    let pad = 7.5 * scale;
                    let x = ((rect[0] as f32) * wf - pad).max(1.0);
                    let y = ((rect[1] as f32) * hf - pad).max(1.0);
                    let rw = (((rect[2] as f32) * wf).max(8.0) + pad * 2.0)
                        .min((wf - x - 1.0).max(8.0));
                    let rh = (((rect[3] as f32) * hf).max(8.0) + pad * 2.0)
                        .min((hf - y - 1.0).max(8.0));
                    add_round_rect(excl, x, y, rw, rh, 13.0 * scale);
                }
                let _ = GdipSetClipPath(g, excl, CombineModeExclude);
                let mut scrim = null_mut();
                if GdipCreateSolidFill(argb(112, 0x070B16), &mut scrim) == GdiPlus::Ok
                    && !scrim.is_null()
                {
                    let _ = GdipFillRectangle(g, scrim.cast(), 0.0, 0.0, wf, hf);
                    let _ = GdipDeleteBrush(scrim.cast());
                }
                let _ = GdipResetClip(g);
                let _ = GdipDeletePath(excl);
            }
        }

        // Pass 2: Spatial marks (boxes, circles, arrows, pins, callouts, pulses)
        for m in marks {
            match m.kind {
                MarkKind::Box { rect, fill } => draw_rect_mark(&dc, rect, fill, false, m),
                MarkKind::Spotlight { rect } => draw_rect_mark(&dc, rect, false, true, m),
                MarkKind::Circle { point, radius } => {
                    let cx = (point[0] as f32) * wf;
                    let cy = (point[1] as f32) * hf;
                    let r = ((radius as f32) * wf.min(hf)).max(10.0 * scale);
                    fill_ellipse(g, argb(28, m.rgb), cx - r, cy - r, r * 2.0, r * 2.0);
                    stroke_ellipse(
                        g,
                        argb(85, m.rgb),
                        8.0 * scale,
                        cx - r,
                        cy - r,
                        r * 2.0,
                        r * 2.0,
                    );
                    stroke_ellipse(
                        g,
                        argb(248, m.rgb),
                        3.0 * scale,
                        cx - r,
                        cy - r,
                        r * 2.0,
                        r * 2.0,
                    );
                    if let Some(badge) = &m.badge {
                        draw_badge(&dc, cx + r * 0.72, cy - r * 0.72, badge, m.rgb, 1.0);
                    }
                    if let Some(label) = &m.label {
                        draw_pill_label(&dc, cx, cy - r, true, label, m.rgb);
                    }
                }
                MarkKind::Arrow { from, to } => {
                    let x0 = (from[0] as f32) * wf;
                    let y0 = (from[1] as f32) * hf;
                    let x1 = (to[0] as f32) * wf;
                    let y1 = (to[1] as f32) * hf;
                    let angle = (y1 - y0).atan2(x1 - x0);
                    let head_len = (16.0 * scale).clamp(13.0, 28.0);
                    let shaft_x1 = x1 - angle.cos() * (head_len * 0.72);
                    let shaft_y1 = y1 - angle.sin() * (head_len * 0.72);

                    draw_line_round(g, argb(140, 0x0B1120), 7.5 * scale, x0, y0, shaft_x1, shaft_y1, false);
                    draw_line_round(g, argb(252, m.rgb), 3.8 * scale, x0, y0, shaft_x1, shaft_y1, false);

                    let spread = 0.48_f32;
                    let tri = [
                        PointF { X: x1, Y: y1 },
                        PointF {
                            X: x1 - head_len * (angle - spread).cos(),
                            Y: y1 - head_len * (angle - spread).sin(),
                        },
                        PointF {
                            X: x1 - head_len * (angle + spread).cos(),
                            Y: y1 - head_len * (angle + spread).sin(),
                        },
                    ];
                    let mut head_halo = null_mut();
                    if GdipCreatePen1(argb(145, 0x0B1120), 3.6 * scale, UnitPixel, &mut head_halo)
                        == GdiPlus::Ok
                        && !head_halo.is_null()
                    {
                        let _ = GdipSetPenLineJoin(head_halo, LineJoinRound);
                        let _ = GdipDrawPolygon(g, head_halo, tri.as_ptr(), 3);
                        let _ = GdipDeletePen(head_halo);
                    }
                    let mut hb = null_mut();
                    if GdipCreateSolidFill(argb(255, m.rgb), &mut hb) == GdiPlus::Ok
                        && !hb.is_null()
                    {
                        let _ = GdipFillPolygon(g, hb.cast(), tri.as_ptr(), 3, FillModeAlternate);
                        let _ = GdipDeleteBrush(hb.cast());
                    }

                    if let Some(label) = &m.label {
                        let away_x = x0 - angle.cos() * (8.0 * scale);
                        let away_y = y0 - angle.sin() * (8.0 * scale);
                        draw_pill_label(&dc, away_x, away_y, y0 < y1, label, m.rgb);
                    }
                }
                MarkKind::Pin { point } => {
                    let cx = (point[0] as f32) * wf;
                    let cy = (point[1] as f32) * hf;
                    let badge = m.badge.as_deref().unwrap_or("1");
                    let ring_r = 18.0 * scale;
                    stroke_ellipse(
                        g,
                        argb(115, m.rgb),
                        2.0 * scale,
                        cx - ring_r,
                        cy - ring_r,
                        ring_r * 2.0,
                        ring_r * 2.0,
                    );
                    draw_badge(&dc, cx, cy, badge, m.rgb, 1.12);
                    if let Some(label) = &m.label {
                        draw_pill_label(&dc, cx, cy - 16.0 * scale, true, label, m.rgb);
                    }
                }
                MarkKind::Callout { point } => {
                    let cx = (point[0] as f32) * wf;
                    let cy = (point[1] as f32) * hf;
                    let dot_r = 5.0 * scale;
                    fill_ellipse(
                        g,
                        argb(245, m.rgb),
                        cx - dot_r,
                        cy - dot_r,
                        dot_r * 2.0,
                        dot_r * 2.0,
                    );
                    if let Some(label) = &m.label {
                        draw_pill_label(&dc, cx, cy - 4.0 * scale, true, label, m.rgb);
                    }
                }
                MarkKind::Pulse { point } => {
                    let cx = (point[0] as f32) * wf;
                    let cy = (point[1] as f32) * hf;
                    let wave = (now_sec * 1.4) % 1.0;
                    for &(phase_off, max_mul, base_a, stroke) in &[
                        (0.0_f32, 26.0_f32, 160u8, 2.4_f32),
                        (0.45_f32, 26.0_f32, 120u8, 2.0_f32),
                    ] {
                        let t = (wave + phase_off) % 1.0;
                        let r = (7.0 + t * max_mul) * scale;
                        let a = scale_alpha(base_a, 1.0 - t);
                        stroke_ellipse(g, argb(a, m.rgb), stroke * scale, cx - r, cy - r, r * 2.0, r * 2.0);
                    }
                    let core = 5.0 * scale;
                    fill_ellipse(
                        g,
                        argb(245, m.rgb),
                        cx - core,
                        cy - core,
                        core * 2.0,
                        core * 2.0,
                    );
                    let s = 15.0 * scale;
                    let px = cx + 2.0 * scale;
                    let py = cy + 2.0 * scale;
                    let pointer = [
                        PointF { X: px, Y: py },
                        PointF { X: px + s * 0.22, Y: py + s * 0.92 },
                        PointF { X: px + s * 0.45, Y: py + s * 0.62 },
                        PointF { X: px + s * 0.85, Y: py + s * 0.52 },
                    ];
                    let mut outline = null_mut();
                    if GdipCreatePen1(argb(225, 0x0F172A), 2.4 * scale, UnitPixel, &mut outline)
                        == GdiPlus::Ok
                        && !outline.is_null()
                    {
                        let _ = GdipSetPenLineJoin(outline, LineJoinRound);
                        let _ = GdipDrawPolygon(g, outline, pointer.as_ptr(), 4);
                        let _ = GdipDeletePen(outline);
                    }
                    let mut cb = null_mut();
                    if GdipCreateSolidFill(argb(250, 0xFFFFFF), &mut cb) == GdiPlus::Ok
                        && !cb.is_null()
                    {
                        let _ = GdipFillPolygon(g, cb.cast(), pointer.as_ptr(), 4, FillModeAlternate);
                        let _ = GdipDeleteBrush(cb.cast());
                    }
                    if let Some(label) = &m.label {
                        draw_pill_label(&dc, cx, cy - 22.0 * scale, true, label, m.rgb);
                    }
                }
                MarkKind::Reply { .. } | MarkKind::Question { .. } => {}
            }
        }

        // Pass 3: Skydive-style Reply & Question cards on top of spatial marks
        for m in marks {
            match &m.kind {
                MarkKind::Reply {
                    point,
                    title,
                    options,
                    position,
                } => {
                    draw_skydive_card(
                        &dc,
                        false,
                        *point,
                        title.as_deref(),
                        m.label.as_deref().unwrap_or(""),
                        options,
                        *position,
                        false,
                        m.rgb,
                        card_ease,
                    );
                }
                MarkKind::Question {
                    point,
                    title,
                    options,
                    position,
                    voice_hint,
                } => {
                    draw_skydive_card(
                        &dc,
                        true,
                        *point,
                        title.as_deref(),
                        m.label.as_deref().unwrap_or(""),
                        options,
                        *position,
                        *voice_hint,
                        m.rgb,
                        card_ease,
                    );
                }
                _ => {}
            }
        }

        // Pass 4: DeepSeek-Harness-style live 60fps action FX on top
        if fx.has_active(now) {
            draw_fx_layer(&dc, fx, now);
        }

        if own_fam && !fam.is_null() {
            let _ = GdipDeleteFontFamily(fam);
        }
        let _ = GdipDeleteGraphics(g);
        let _ = GdipDisposeImage(bmp.cast());
    }
    Ok(())
}

struct CachedSurface {
    screen_dc: HDC,
    mem_dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl CachedSurface {
    unsafe fn new(w: i32, h: i32) -> Result<Self> {
        ensure!(w > 0 && h > 0 && w <= MAX_DIM && h <= MAX_DIM, "invalid_overlay_bounds");
        let screen_dc = GetDC(None);
        ensure!(!screen_dc.is_invalid(), "screen_dc_failed");
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            ReleaseDC(None, screen_dc);
            anyhow::bail!("mem_dc_failed");
        }
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;
        let mut bits = null_mut();
        let dib = match CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(d) => d,
            Err(e) => {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return Err(e.into());
            }
        };
        if bits.is_null() {
            let _ = DeleteObject(dib);
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            anyhow::bail!("dib_bits_null");
        }
        let old = SelectObject(mem_dc, dib);
        Ok(Self {
            screen_dc,
            mem_dc,
            dib,
            old,
            bits: bits.cast(),
            w,
            h,
        })
    }
}

impl Drop for CachedSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.old.is_invalid() {
                SelectObject(self.mem_dc, self.old);
            }
            if !self.dib.is_invalid() {
                let _ = DeleteObject(self.dib);
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.screen_dc.is_invalid() {
                ReleaseDC(None, self.screen_dc);
            }
        }
    }
}

struct WindowCtx {
    source: Source,
    rx: mpsc::Receiver<Command>,
    state: OverlayState,
    fx: ActionFxState,
    bounds: Option<Bounds>,
    visible: bool,
    affinity_visible: bool,
    dirty: bool,
    timer_ms: u32,
    surface: Option<CachedSurface>,
    font_family: *mut GpFontFamily,
    active_count: Arc<AtomicUsize>,
}

thread_local! {
    static CTX: RefCell<Option<WindowCtx>> = const { RefCell::new(None) };
}

unsafe fn set_affinity(hwnd: HWND, capture_visible: bool) -> bool {
    if capture_visible {
        return SetWindowDisplayAffinity(hwnd, WDA_NONE).is_ok();
    }
    if SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok() {
        return true;
    }
    SetWindowDisplayAffinity(hwnd, WDA_MONITOR).is_ok()
}

unsafe fn target_insert_after(overlay: HWND, source: Source) -> (HWND, bool) {
    match source {
        Source::Display(_) => (HWND_TOPMOST, false),
        Source::Window(w) => {
            let target = win_hwnd(w.id);
            let ex = GetWindowLongW(target, GWL_EXSTYLE) as u32;
            if (ex & WS_EX_TOPMOST.0) != 0 {
                return (HWND_TOPMOST, true);
            }
            let prev = GetWindow(target, GW_HWNDPREV).unwrap_or_default();
            if prev == overlay {
                return (HWND_TOP, false);
            }
            if prev.0.is_null() {
                (HWND_TOP, true)
            } else {
                (prev, true)
            }
        }
    }
}

unsafe fn present_overlay(hwnd: HWND, bounds: Bounds, ctx: &mut WindowCtx, now: Instant) -> Result<()> {
    let [x, y, w, h] = bounds;
    let recreate = ctx
        .surface
        .as_ref()
        .is_none_or(|s| s.w != w || s.h != h);
    if recreate {
        ctx.surface = None;
        ctx.surface = Some(CachedSurface::new(w, h)?);
    }
    let surf = ctx.surface.as_ref().unwrap();
    let len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("invalid_overlay_bounds"))?;
    let dpi = GetDpiForWindow(hwnd);
    let slice = std::slice::from_raw_parts_mut(surf.bits, len);
    render_scene_pargb(
        w,
        h,
        dpi,
        ctx.font_family,
        &ctx.state.marks,
        ctx.state.applied_at,
        &ctx.fx,
        now,
        slice,
    )?;

    let pt_dst = POINT { x, y };
    let pt_src = POINT { x: 0, y: 0 };
    let sz = SIZE { cx: w, cy: h };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    UpdateLayeredWindow(
        hwnd,
        surf.screen_dc,
        Some(&pt_dst),
        Some(&sz),
        surf.mem_dc,
        Some(&pt_src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    )?;
    Ok(())
}

unsafe fn set_timer_cadence(hwnd: HWND, ctx: &mut WindowCtx, target_ms: u32) {
    if ctx.timer_ms == target_ms {
        return;
    }
    if ctx.timer_ms != 0 {
        let _ = KillTimer(hwnd, TIMER_TRACK);
        ctx.timer_ms = 0;
    }
    if target_ms != 0 && SetTimer(hwnd, TIMER_TRACK, target_ms, None) != 0 {
        ctx.timer_ms = target_ms;
    }
}

fn marks_need_animation(state: &OverlayState, now: Instant) -> bool {
    if state.marks.is_empty() {
        return false;
    }
    let has_card = state
        .marks
        .iter()
        .any(|m| matches!(m.kind, MarkKind::Reply { .. } | MarkKind::Question { .. }));
    if has_card && now.saturating_duration_since(state.applied_at).as_millis() < 240 {
        return true;
    }
    state.marks.iter().any(|m| {
        matches!(
            m.kind,
            MarkKind::Pulse { .. } | MarkKind::Question { .. } | MarkKind::Reply { point: Some(_), .. }
        )
    })
}

unsafe fn sync_window(hwnd: HWND, ctx: &mut WindowCtx, force_redraw: bool) {
    let now = Instant::now();
    if ctx.state.expires_at.is_some_and(|t| now >= t) {
        ctx.state.marks.clear();
        ctx.state.expires_at = None;
        ctx.active_count.store(0, Ordering::Release);
        ctx.dirty = true;
    }
    let had_fx = ctx.fx.has_active(now);
    ctx.fx.prune(now);
    let has_fx = ctx.fx.has_active(now);
    if had_fx && !has_fx {
        ctx.dirty = true;
    }
    if has_fx {
        ctx.fx.record_trail_sample(now);
    }

    let has_marks = !ctx.state.marks.is_empty();
    let has_content = has_marks || has_fx;
    let animating = has_fx || marks_need_animation(&ctx.state, now);
    let cadence = if !has_content {
        0
    } else if animating {
        16 // ~60fps while animating FX or pulsing cards
    } else {
        70 // low-power geometry tracking for static marks
    };
    set_timer_cadence(hwnd, ctx, cadence);

    let show_ok = has_content
        && ctx
            .source
            .window()
            .is_none_or(|w| w.on_screen() && !w.minimized());
    let bounds = if show_ok {
        ctx.source.bounds().ok()
    } else {
        None
    };

    let Some(bounds) = bounds else {
        if ctx.visible {
            let _ = ShowWindow(hwnd, SW_HIDE);
            ctx.visible = false;
        }
        ctx.bounds = None;
        ctx.dirty = false;
        return;
    };

    // Action FX must NEVER be captured into WGC frames; only explicit captureVisible marks enable capture.
    let want_capture_visible = has_marks && ctx.state.capture_visible && !has_fx;
    if ctx.affinity_visible != want_capture_visible
        && set_affinity(hwnd, want_capture_visible)
    {
        ctx.affinity_visible = want_capture_visible;
    }

    let prev_bounds = ctx.bounds;
    let size_changed = prev_bounds.is_none_or(|b| b[2] != bounds[2] || b[3] != bounds[3]);
    let pos_changed = prev_bounds.is_none_or(|b| b[0] != bounds[0] || b[1] != bounds[1]);
    let (insert_after, z_changed) = target_insert_after(hwnd, ctx.source);
    let need_render = force_redraw || ctx.dirty || animating || size_changed || !ctx.visible;

    if need_render {
        match present_overlay(hwnd, bounds, ctx, now) {
            Ok(()) => {
                let mut flags = SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOSENDCHANGING;
                if matches!(ctx.source, Source::Window(_)) && !z_changed && ctx.visible {
                    flags |= SWP_NOZORDER;
                }
                let _ = SetWindowPos(
                    hwnd,
                    insert_after,
                    bounds[0],
                    bounds[1],
                    bounds[2],
                    bounds[3],
                    flags,
                );
                ctx.bounds = Some(bounds);
                ctx.visible = true;
                ctx.dirty = false;
            }
            Err(_) => {
                ctx.dirty = true;
                if ctx.visible {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    ctx.visible = false;
                }
            }
        }
    } else if pos_changed || z_changed {
        let mut flags = SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOSENDCHANGING;
        if !pos_changed {
            flags |= SWP_NOMOVE;
        }
        if !z_changed {
            flags |= SWP_NOZORDER;
        }
        let _ = SetWindowPos(hwnd, insert_after, bounds[0], bounds[1], 0, 0, flags);
        ctx.bounds = Some(bounds);
    }
}

fn drain_commands(ctx: &mut WindowCtx) -> (bool, bool) {
    let mut should_destroy = false;
    let mut changed = false;
    let now = Instant::now();
    loop {
        match ctx.rx.try_recv() {
            Ok(Command::Apply {
                marks,
                replace,
                ttl_ms,
                capture_visible,
            }) => {
                if ctx.state.expires_at.is_some_and(|t| now >= t) {
                    ctx.state.marks.clear();
                    ctx.state.expires_at = None;
                }
                if replace {
                    ctx.state.marks = marks;
                } else {
                    ctx.state.marks.extend(marks);
                    if ctx.state.marks.len() > MAX_MARKS {
                        let drop_n = ctx.state.marks.len() - MAX_MARKS;
                        ctx.state.marks.drain(0..drop_n);
                    }
                }
                ctx.active_count.store(ctx.state.marks.len(), Ordering::Release);
                ctx.state.applied_at = now;
                ctx.state.expires_at = if ttl_ms == 0 || ctx.state.marks.is_empty() {
                    None
                } else {
                    Some(now + Duration::from_millis(ttl_ms))
                };
                ctx.state.capture_visible = capture_visible;
                ctx.dirty = true;
                changed = true;
            }
            Ok(Command::ActionFx(ev)) => {
                ctx.fx.push_event(ev, now);
                ctx.dirty = true;
                changed = true;
            }
            Ok(Command::ClearMarks) => {
                ctx.state.marks.clear();
                ctx.state.expires_at = None;
                ctx.active_count.store(0, Ordering::Release);
                ctx.dirty = true;
                changed = true;
            }
            Ok(Command::ClearAll) => {
                ctx.state.marks.clear();
                ctx.state.expires_at = None;
                ctx.active_count.store(0, Ordering::Release);
                ctx.fx.clear();
                ctx.dirty = true;
                changed = true;
            }
            Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => {
                should_destroy = true;
                break;
            }
            Err(TryRecvError::Empty) => break,
        }
    }
    (should_destroy, changed)
}

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_UPDATE_MARKS => {
            let mut should_destroy = false;
            CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    let (destroy, changed) = drain_commands(ctx);
                    should_destroy = destroy;
                    if !should_destroy && changed {
                        sync_window(hwnd, ctx, true);
                    }
                }
            });
            if should_destroy {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_SHUTDOWN => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_TRACK => {
            let mut should_destroy = false;
            CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    let (destroy, changed) = drain_commands(ctx);
                    should_destroy = destroy;
                    if !should_destroy {
                        sync_window(hwnd, ctx, changed);
                    }
                }
            });
            if should_destroy {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    if ctx.timer_ms != 0 {
                        let _ = KillTimer(hwnd, TIMER_TRACK);
                        ctx.timer_ms = 0;
                    }
                    ctx.surface = None;
                    if !ctx.font_family.is_null() {
                        let _ = GdipDeleteFontFamily(ctx.font_family);
                        ctx.font_family = null_mut();
                    }
                }
            });
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub struct Overlay {
    hwnd: isize,
    tx: Option<Sender<Command>>,
    thread: Option<JoinHandle<()>>,
    active_count: Arc<AtomicUsize>,
    expires_at: Option<Instant>,
}

impl Overlay {
    pub fn spawn(source: Source) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Command>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize>>();
        let active_count = Arc::new(AtomicUsize::new(0));
        let count_c = active_count.clone();
        let thread = thread::spawn(move || unsafe {
            let mut gdip_token = 0usize;
            let startup = GdiplusStartupInput {
                GdiplusVersion: 1,
                ..Default::default()
            };
            if GdiplusStartup(&mut gdip_token, &startup, null_mut()) != GdiPlus::Ok {
                let _ = ready_tx.send(Err(anyhow!("gdiplus_init_failed")));
                return;
            }
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            static REG: Once = Once::new();
            REG.call_once(|| {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(overlay_proc),
                    hInstance: hinst,
                    lpszClassName: OVERLAY_CLASS,
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
            });
            let mut ex_style =
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            if matches!(source, Source::Display(_)) {
                ex_style |= WS_EX_TOPMOST;
            }
            let hwnd = CreateWindowExW(
                ex_style,
                OVERLAY_CLASS,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                hinst,
                None,
            );
            let Ok(hwnd) = hwnd else {
                GdiplusShutdown(gdip_token);
                let _ = ready_tx.send(Err(anyhow!("overlay_window_failed")));
                return;
            };
            let _ = set_affinity(hwnd, false);
            let font_family = resolve_ui_font_family();
            CTX.with(|cell| {
                *cell.borrow_mut() = Some(WindowCtx {
                    source,
                    rx,
                    state: OverlayState {
                        marks: vec![],
                        applied_at: Instant::now(),
                        expires_at: None,
                        capture_visible: false,
                    },
                    fx: ActionFxState::default(),
                    bounds: None,
                    visible: false,
                    affinity_visible: false,
                    dirty: false,
                    timer_ms: 0,
                    surface: None,
                    font_family,
                    active_count: count_c,
                });
            });
            if ready_tx.send(Ok(hwnd.0 as isize)).is_err() {
                let _ = DestroyWindow(hwnd);
                CTX.with(|cell| *cell.borrow_mut() = None);
                GdiplusShutdown(gdip_token);
                return;
            }

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            CTX.with(|cell| *cell.borrow_mut() = None);
            GdiplusShutdown(gdip_token);
        });

        let hwnd = ready_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| anyhow!("overlay_init_timeout"))??;
        Ok(Self {
            hwnd,
            tx: Some(tx),
            thread: Some(thread),
            active_count,
            expires_at: None,
        })
    }

    pub fn handle(&mut self, q: &Value) -> Result<Value> {
        if q["clear"] == true && q["marks"].as_array().is_none_or(Vec::is_empty) {
            self.clear_marks();
            return Ok(json!({"annotated": false, "count": 0, "cleared": true}));
        }
        let marks = parse_marks(&q["marks"])?;
        let replace = q["replace"].as_bool().unwrap_or(true);
        let ttl_ms = q["ttlMs"].as_u64().unwrap_or(15_000).min(300_000);
        let capture_visible = q["captureVisible"].as_bool().unwrap_or(false);
        let expired = self.expires_at.is_some_and(|t| Instant::now() >= t);
        let prior = if replace || expired {
            0
        } else {
            self.active_count.load(Ordering::Acquire)
        };
        let count = (prior + marks.len()).min(MAX_MARKS);
        self.active_count.store(count, Ordering::Release);
        self.expires_at = if ttl_ms == 0 || count == 0 {
            None
        } else {
            Some(Instant::now() + Duration::from_millis(ttl_ms))
        };
        self.tx
            .as_ref()
            .ok_or_else(|| anyhow!("overlay_closed"))?
            .send(Command::Apply {
                marks,
                replace,
                ttl_ms,
                capture_visible,
            })
            .map_err(|_| anyhow!("overlay_closed"))?;
        unsafe {
            let _ = PostMessageW(HWND(self.hwnd as _), WM_UPDATE_MARKS, WPARAM(0), LPARAM(0));
        }
        Ok(json!({
            "annotated": count > 0,
            "count": count,
            "ttlMs": ttl_ms,
            "overlayHwnd": self.hwnd as u64,
        }))
    }

    pub fn play_fx(&mut self, q: &Value) -> Result<Value> {
        let ev = parse_fx_event(q)?;
        self.tx
            .as_ref()
            .ok_or_else(|| anyhow!("overlay_closed"))?
            .send(Command::ActionFx(ev))
            .map_err(|_| anyhow!("overlay_closed"))?;
        unsafe {
            let _ = PostMessageW(HWND(self.hwnd as _), WM_UPDATE_MARKS, WPARAM(0), LPARAM(0));
        }
        Ok(json!({ "ok": true, "overlayHwnd": self.hwnd as u64 }))
    }

    pub fn clear_marks(&mut self) {
        self.active_count.store(0, Ordering::Release);
        self.expires_at = None;
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::ClearMarks);
        }
        unsafe {
            let _ = PostMessageW(HWND(self.hwnd as _), WM_UPDATE_MARKS, WPARAM(0), LPARAM(0));
        }
    }

    pub fn clear(&mut self) {
        self.active_count.store(0, Ordering::Release);
        self.expires_at = None;
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::ClearAll);
        }
        unsafe {
            let _ = PostMessageW(HWND(self.hwnd as _), WM_UPDATE_MARKS, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Command::Shutdown);
        }
        unsafe {
            let _ = PostMessageW(HWND(self.hwnd as _), WM_SHUTDOWN, WPARAM(0), LPARAM(0));
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_colors_and_marks_including_cards_and_edge_clamping() {
        assert_eq!(parse_color(Some("blue"), 0), 0x3B82F6);
        assert_eq!(parse_color(Some("RED"), 0), 0xEF4444);
        assert_eq!(parse_color(Some("#12ab34"), 0), 0x12AB34);
        assert_eq!(parse_color(None, 0x2563EB), 0x2563EB);

        let parsed = parse_marks(&json!([
            {"type": "box", "x": 0.1, "y": 0.2, "width": 0.3, "height": 0.15, "label": "点击这里", "color": "blue"},
            {"type": "arrow", "x": 0.5, "y": 0.5, "toX": 0.25, "toY": 0.25, "color": "red"},
            {"type": "pin", "x": 0.7, "y": 0.3, "label": "第一步"},
            {"type": "circle", "x": 0.8, "y": 0.8, "radius": 0.05},
            {"type": "spotlight", "x": 0.9995, "y": 0.9995, "width": 0.05, "height": 0.05},
            {"type": "callout", "x": 0.5, "y": 0.9, "text": "说明提示"},
            {"type": "pulse", "x": 0.4, "y": 0.4},
            {"type": "reply", "title": "页面概览", "text": "当前页面显示概览码 SIMPLE-4021。", "position": "top"},
            {"type": "question", "x": 0.65, "y": 0.45, "title": "请确认操作", "text": "你想点击左边保存草稿还是立即发布？", "options": ["保存草稿", "立即发布"]}
        ]))
        .unwrap();
        assert_eq!(parsed.len(), 9);
        assert_eq!(parsed[2].badge.as_deref(), Some("3"));
        match parsed[4].kind {
            MarkKind::Spotlight { rect } => {
                assert!(rect[0] <= 0.998 && rect[1] <= 0.998);
                assert!(rect[2] >= 0.002 && rect[0] + rect[2] <= 1.0 + 1e-9);
            }
            _ => panic!("expected spotlight"),
        }
        match &parsed[8].kind {
            MarkKind::Question { point, options, voice_hint, .. } => {
                assert_eq!(*point, Some([0.65, 0.45]));
                assert_eq!(options, &vec!["保存草稿".to_string(), "立即发布".to_string()]);
                assert!(*voice_hint);
            }
            _ => panic!("expected question"),
        }
        assert!(parse_marks(&json!([{"type": "unknown", "x": 0.1, "y": 0.1}])).is_err());
    }

    #[test]
    fn parse_fx_events_covers_all_action_types() {
        let click = parse_fx_event(&json!({"kind": "click", "rect": [0.2, 0.3, 0.1, 0.05], "label": "点击 · 保存"})).unwrap();
        assert!(matches!(click.kind, FxKind::Click { rect: Some(_), .. }));
        let scroll = parse_fx_event(&json!({"kind": "scroll", "delta": 400})).unwrap();
        assert!(matches!(scroll.kind, FxKind::Scroll { down: true, .. }));
        let scroll_up = parse_fx_event(&json!({"kind": "scroll", "delta": -400})).unwrap();
        assert!(matches!(scroll_up.kind, FxKind::Scroll { down: false, .. }));
        let drag = parse_fx_event(&json!({"kind": "drag", "x": 0.1, "y": 0.2, "toX": 0.6, "toY": 0.7, "moveMs": 320})).unwrap();
        assert!(matches!(drag.kind, FxKind::Drag { move_ms: 320, .. }));
        let typed = parse_fx_event(&json!({"kind": "type", "text": "KEY-7781"})).unwrap();
        assert!(matches!(typed.kind, FxKind::Type { .. }));
        let key = parse_fx_event(&json!({"kind": "key", "key": "Enter"})).unwrap();
        assert!(matches!(key.kind, FxKind::Key { .. }));
        let banner = parse_fx_event(&json!({"kind": "banner", "text": "打开网页"})).unwrap();
        assert!(matches!(banner.kind, FxKind::Banner { .. }));
    }

    #[test]
    fn render_marks_and_action_fx_writes_premultiplied_alpha() {
        unsafe {
            let mut token = 0usize;
            let startup = GdiplusStartupInput {
                GdiplusVersion: 1,
                ..Default::default()
            };
            assert_eq!(GdiplusStartup(&mut token, &startup, null_mut()), GdiPlus::Ok);
            let marks = parse_marks(&json!([
                {"type": "spotlight", "x": 0.15, "y": 0.15, "width": 0.3, "height": 0.25, "label": "设置按钮", "color": "blue"},
                {"type": "spotlight", "x": 0.30, "y": 0.20, "width": 0.25, "height": 0.25, "color": "green"},
                {"type": "question", "x": 0.72, "y": 0.78, "title": "语音确认", "text": "是否立即提交审核并继续？", "options": ["立即提交", "先检查一下"]}
            ]))
            .unwrap();
            let now = Instant::now();
            let applied_at = now - Duration::from_millis(300);
            let mut fx = ActionFxState::default();
            fx.push_event(
                parse_fx_event(&json!({"kind": "click", "x": 0.28, "y": 0.26, "rect": [0.22, 0.22, 0.12, 0.08], "label": "点击 · 设置"})).unwrap(),
                now - Duration::from_millis(120),
            );
            fx.push_event(
                parse_fx_event(&json!({"kind": "scroll", "x": 0.80, "y": 0.50, "delta": 400})).unwrap(),
                now - Duration::from_millis(160),
            );
            fx.push_event(
                parse_fx_event(&json!({"kind": "key", "key": "Enter"})).unwrap(),
                now - Duration::from_millis(120),
            );
            let (w, h) = (960, 600);
            let mut buf = vec![0u8; (w * h * 4) as usize];
            render_scene_pargb(w, h, 96, null_mut(), &marks, applied_at, &fx, now, &mut buf)
                .unwrap();
            let opaque_count = buf.as_chunks::<4>().0.iter().filter(|px| px[3] > 200).count();
            let translucent_count = buf
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 20 && px[3] < 200)
                .count();
            assert!(opaque_count > 10000, "expected crisp cards & FX pixels, got {opaque_count}");
            assert!(translucent_count > 5000, "expected spotlight scrim & glow alpha, got {translucent_count}");
            // Overlap interior of two spotlights must stay transparent (FillModeWinding).
            let ox = (w as f32 * 0.37) as usize;
            let oy = (h as f32 * 0.30) as usize;
            assert_eq!(buf[(oy * w as usize + ox) * 4 + 3], 0);
            GdiplusShutdown(token);
        }
    }

    #[test]
    #[ignore]
    fn render_visual_audit_snapshots_to_build() {
        // Composite realistic mock app canvas + overlay layers so a visual auditor can inspect
        // exact typography, spacing, anchor connectors, option chips, and DeepSeek-style action FX.
        use std::fs;
        let out_dir = std::path::Path::new("../../build/overlay_audit");
        let _ = fs::create_dir_all(out_dir);

        let composite_and_save = |name: &str, w: u32, h: u32, overlay_pargb: &[u8]| {
            let mut rgb = vec![0u8; (w * h * 3) as usize];
            for y in 0..h {
                for x in 0..w {
                    // Clean realistic light desktop app background (top toolbar + white canvas + subtle cards)
                    let (mut br, mut bg, mut bb) = if y < 48 {
                        (241u8, 245u8, 249u8)
                    } else if y == 48 {
                        (203, 213, 225)
                    } else if (60..=320).contains(&x) && (110..=170).contains(&y) {
                        (239, 246, 255) // simulated button 1
                    } else if (350..=560).contains(&x) && (110..=170).contains(&y) {
                        (236, 253, 245) // simulated button 2
                    } else if (60..=560).contains(&x) && (220..=270).contains(&y) {
                        (248, 250, 252) // simulated text input field
                    } else {
                        (255, 255, 255)
                    };
                    // Crisp borders around simulated UI controls
                    if (x == 60 || x == 320) && (110..=170).contains(&y)
                        || (y == 110 || y == 170) && (60..=320).contains(&x)
                        || (x == 350 || x == 560) && (110..=170).contains(&y)
                        || (y == 110 || y == 170) && (350..=560).contains(&x)
                        || (x == 60 || x == 560) && (220..=270).contains(&y)
                        || (y == 220 || y == 270) && (60..=560).contains(&x)
                    {
                        br = 148;
                        bg = 163;
                        bb = 184;
                    }
                    let oi = ((y * w + x) * 4) as usize;
                    let ob = overlay_pargb[oi] as f32;
                    let og = overlay_pargb[oi + 1] as f32;
                    let or = overlay_pargb[oi + 2] as f32;
                    let oa = overlay_pargb[oi + 3] as f32 / 255.0;
                    // Premultiplied alpha-over blend
                    let rr = (or + (br as f32) * (1.0 - oa)).clamp(0.0, 255.0) as u8;
                    let rg = (og + (bg as f32) * (1.0 - oa)).clamp(0.0, 255.0) as u8;
                    let rb = (ob + (bb as f32) * (1.0 - oa)).clamp(0.0, 255.0) as u8;
                    let di = ((y * w + x) * 3) as usize;
                    rgb[di] = rr;
                    rgb[di + 1] = rg;
                    rgb[di + 2] = rb;
                }
            }
            let file = fs::File::create(out_dir.join(name)).unwrap();
            let mut enc = png::Encoder::new(file, w, h);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&rgb).unwrap();
        };

        unsafe {
            let mut token = 0usize;
            let startup = GdiplusStartupInput {
                GdiplusVersion: 1,
                ..Default::default()
            };
            assert_eq!(GdiplusStartup(&mut token, &startup, null_mut()), GdiPlus::Ok);
            let (w, h) = (1024i32, 640i32);
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let now = Instant::now();
            let applied = now - Duration::from_millis(400);
            let empty_fx = ActionFxState::default();

            // 1. Skydive Question Card with anchor, spotlight, and numbered voice option chips
            let q_marks = parse_marks(&json!([
                {"type": "spotlight", "x": 0.055, "y": 0.165, "width": 0.498, "height": 0.108, "color": "purple"},
                {"type": "box", "x": 0.058, "y": 0.172, "width": 0.254, "height": 0.094, "badge": "1", "color": "blue"},
                {"type": "box", "x": 0.342, "y": 0.172, "width": 0.205, "height": 0.094, "badge": "2", "color": "green"},
                {
                    "type": "question",
                    "x": 0.327,
                    "y": 0.285,
                    "title": "请确认下一步",
                    "text": "检测到两个提交入口：你想先「保存草稿」稍后修改，还是直接「立即发布」到线上？",
                    "options": ["保存草稿", "立即发布", "先取消"]
                }
            ]))
            .unwrap();
            render_scene_pargb(w, h, 96, null_mut(), &q_marks, applied, &empty_fx, now, &mut buf).unwrap();
            composite_and_save("1_skydive_question_card.png", w as u32, h as u32, &buf);

            // 2. Skydive Reply Card (top HUD + anchored arrow highlight)
            let r_marks = parse_marks(&json!([
                {"type": "box", "x": 0.058, "y": 0.344, "width": 0.488, "height": 0.078, "label": "访问密钥输入框", "color": "green"},
                {
                    "type": "reply",
                    "title": "已完成 · GSH 回复",
                    "text": "已经帮你把访问密钥 KEY-7781 填入并保存，审核已通过，绿色框内的最终令牌为 FINAL-9315。",
                    "position": "bottom",
                    "color": "emerald"
                }
            ]))
            .unwrap();
            render_scene_pargb(w, h, 96, null_mut(), &r_marks, applied, &empty_fx, now, &mut buf).unwrap();
            composite_and_save("2_skydive_reply_card.png", w as u32, h as u32, &buf);

            // 3. DeepSeek Harness Action FX: Click ripples + UIA lock-on + Scroll capsule + Keycap + Status banner
            let mut fx = ActionFxState::default();
            let t0 = now - Duration::from_millis(140);
            fx.push_event(
                parse_fx_event(&json!({"kind": "click", "x": 0.185, "y": 0.218, "rect": [0.058, 0.172, 0.254, 0.094], "label": "点击 · 保存配置"})).unwrap(),
                t0,
            );
            fx.push_event(
                parse_fx_event(&json!({"kind": "scroll", "x": 0.74, "y": 0.52, "delta": 500, "label": "向下翻页"})).unwrap(),
                now - Duration::from_millis(140),
            );
            // Smooth short glide trail arriving cleanly beside the scroll capsule
            if let Some(ref mut cur) = fx.cursor {
                cur.from = [0.62, 0.44];
                cur.to = [0.74, 0.52];
                cur.move_start = now - Duration::from_millis(130);
                cur.move_ms = 180.0;
                cur.trail.clear();
                for step in 0..=5 {
                    let frac = (step as f64) / 6.0;
                    cur.trail.push_back((
                        [0.62 + (0.74 - 0.62) * frac, 0.44 + (0.52 - 0.44) * frac],
                        now - Duration::from_millis((6 - step) * 20),
                    ));
                }
            }
            fx.push_event(
                parse_fx_event(&json!({"kind": "key", "key": "Enter"})).unwrap(),
                now - Duration::from_millis(160),
            );
            fx.push_event(
                parse_fx_event(&json!({"kind": "banner", "text": "正在操作 · 任务控制台"})).unwrap(),
                now - Duration::from_millis(220),
            );
            render_scene_pargb(w, h, 96, null_mut(), &[], applied, &fx, now, &mut buf).unwrap();
            composite_and_save("3_action_fx_click_scroll_key.png", w as u32, h as u32, &buf);

            // 4. DeepSeek Harness Action FX: Drag trajectory + Type focus box & preview bubble
            let mut fx2 = ActionFxState::default();
            fx2.push_event(
                parse_fx_event(&json!({"kind": "type", "rect": [0.058, 0.344, 0.488, 0.078], "text": "KEY-7781"})).unwrap(),
                now - Duration::from_millis(240),
            );
            fx2.push_event(
                parse_fx_event(&json!({"kind": "drag", "x": 0.25, "y": 0.62, "toX": 0.72, "toY": 0.78, "moveMs": 420, "label": "拖动元素"})).unwrap(),
                now - Duration::from_millis(260),
            );
            render_scene_pargb(w, h, 96, null_mut(), &[], applied, &fx2, now, &mut buf).unwrap();
            composite_and_save("4_action_fx_drag_type.png", w as u32, h as u32, &buf);

            // 5. Pure single-action Click mid-glide (cursor + tapering comet trail + lock-on + ripples + pill)
            let mut fx3 = ActionFxState::default();
            fx3.push_event(
                parse_fx_event(&json!({"kind": "click", "x": 0.185, "y": 0.218, "rect": [0.058, 0.172, 0.254, 0.094], "label": "点击 · 保存配置"})).unwrap(),
                now - Duration::from_millis(110),
            );
            if let Some(ref mut cur) = fx3.cursor {
                cur.from = [0.09, 0.36];
                cur.to = [0.185, 0.218];
                cur.move_start = now - Duration::from_millis(120);
                cur.move_ms = 170.0;
                cur.trail.clear();
                for step in 0..=5 {
                    let frac = (step as f64) / 6.0;
                    cur.trail.push_back((
                        [0.09 + (0.185 - 0.09) * frac, 0.36 + (0.218 - 0.36) * frac],
                        now - Duration::from_millis((6 - step) * 20),
                    ));
                }
            }
            render_scene_pargb(w, h, 96, null_mut(), &[], applied, &fx3, now, &mut buf).unwrap();
            composite_and_save("5_action_fx_click_glide.png", w as u32, h as u32, &buf);

            GdiplusShutdown(token);
        }
    }
}
