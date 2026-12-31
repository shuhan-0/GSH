//! GPU-accelerated native-refresh (up to 240Hz/360Hz VSync) overlay for:
//! 1) Skydive-style on-screen communication cards (`reply` / `question` with voice options) & spatial marks
//! 2) DSH-style Cobalt glowing window takeover border + curved Bézier virtual cursor + snappy action FX
//!
//! Architecture:
//! - Direct3D 11 + Direct2D 1.1 + DirectWrite (`D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE`) + DirectComposition
//! - Flip-model premultiplied-alpha DXGI SwapChain (`DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT`)
//! - `MsgWaitForMultipleObjectsEx` event loop: locks onto exact hardware VSync while animating
//!   (240Hz = 4.16ms/frame, <0.4ms GPU draw), 50ms geometry tracking on static marks, 0.00% CPU when idle
//! - Strictly click-through (`WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`)
//!   and excluded from WGC capture (`WDA_EXCLUDEFROMCAPTURE`) whenever action FX are active.
use crate::desktop::{hwnd as win_hwnd, Bounds, Source};
use anyhow::{anyhow, ensure, Result};
use serde_json::{json, Value};
use std::{
    f32::consts::PI,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Sender, TryRecvError},
        Arc, Once,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    core::{w, Interface, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            Direct3D::*,
            Direct3D11::*,
            DirectComposition::*,
            DirectWrite::*,
            Dxgi::{Common::*, *},
        },
        System::{
            Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
            LibraryLoader::GetModuleHandleW,
            Threading::INFINITE,
        },
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
};

const OVERLAY_CLASS: PCWSTR = w!("GSH.Overlay.v2");
const WM_UPDATE_MARKS: u32 = WM_APP + 11;
const WM_SHUTDOWN: u32 = WM_APP + 12;
const MAX_MARKS: usize = 32;
const MAX_FX: usize = 16;
const MAX_DIM: i32 = 16_384;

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
    Session {
        active: bool,
        thinking: bool,
    },
    Move {
        point: [f64; 2],
        rect: Option<[f64; 4]>,
        move_ms: u64,
    },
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
        char_count: Option<u64>,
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
    ctrl: [f64; 2], // quadratic Bézier control point for smooth DSH-style arc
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
}

fn compute_arc_ctrl(from: [f64; 2], to: [f64; 2], curved: bool) -> [f64; 2] {
    let mx = (from[0] + to[0]) * 0.5;
    let my = (from[1] + to[1]) * 0.5;
    if !curved {
        return [mx, my];
    }
    let dx = to[0] - from[0];
    let dy = to[1] - from[1];
    let dist = dx.hypot(dy);
    if dist < 0.025 {
        return [mx, my];
    }
    // Gentle perpendicular bow (~13% of span, capped) for natural human/DSH sweep feel.
    let bow = (dist * 0.13).min(0.068);
    let mut nx = -dy / dist;
    let mut ny = dx / dist;
    // Prefer arcing gently upward when moving roughly horizontally.
    if ny > 0.25 {
        nx = -nx;
        ny = -ny;
    }
    [
        (mx + nx * bow).clamp(0.01, 0.99),
        (my + ny * bow).clamp(0.01, 0.99),
    ]
}

fn eval_quad(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2], t: f32) -> [f64; 2] {
    let u = (1.0 - t) as f64;
    let tf = t as f64;
    [
        u * u * p0[0] + 2.0 * u * tf * p1[0] + tf * tf * p2[0],
        u * u * p0[1] + 2.0 * u * tf * p1[1] + tf * tf * p2[1],
    ]
}

impl VirtualCursor {
    fn raw_progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.move_start).as_secs_f32() * 1000.0;
        if self.move_ms <= 1.0 {
            1.0
        } else {
            (elapsed / self.move_ms).clamp(0.0, 1.0)
        }
    }

    fn eased_t(&self, raw_t: f32) -> f32 {
        if self.smoothstep {
            raw_t * raw_t * (3.0 - 2.0 * raw_t)
        } else {
            // Crisp quartic ease-out: fast launch, velvety 240Hz deceleration.
            1.0 - (1.0 - raw_t).powi(4)
        }
    }

    fn pos_at(&self, now: Instant) -> [f64; 2] {
        let t = self.eased_t(self.raw_progress(now));
        eval_quad(self.from, self.ctrl, self.to, t)
    }

    /// Mathematically exact trailing Bézier arc sampled over the last `window_ms` —
    /// 100% smooth at 60Hz, 144Hz, 240Hz, or 360Hz with zero sample-rate jitter.
    fn trail_points(&self, now: Instant, window_ms: f32, steps: usize) -> Vec<[f64; 2]> {
        let elapsed = now.saturating_duration_since(self.move_start).as_secs_f32() * 1000.0;
        if elapsed <= 1.0 || elapsed >= self.move_ms + window_ms {
            return Vec::new();
        }
        let t_head = self.eased_t((elapsed / self.move_ms.max(1.0)).clamp(0.0, 1.0));
        let t_tail = self.eased_t(((elapsed - window_ms) / self.move_ms.max(1.0)).clamp(0.0, 1.0));
        if t_head - t_tail < 0.015 {
            return Vec::new();
        }
        let mut pts = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let frac = (i as f32) / (steps as f32);
            let t = t_tail + (t_head - t_tail) * frac;
            pts.push(eval_quad(self.from, self.ctrl, self.to, t));
        }
        pts
    }

    fn alpha_at(&self, now: Instant, session_active: bool, session_fade_start: Option<Instant>) -> f32 {
        if session_active {
            return 1.0;
        }
        if let Some(fs) = session_fade_start {
            let ms = now.saturating_duration_since(fs).as_secs_f32() * 1000.0;
            return (1.0 - ms / 420.0).clamp(0.0, 1.0);
        }
        // Standalone MCP grace period: keep cursor smoothly resident across consecutive tool calls.
        let idle_ms = now.saturating_duration_since(self.last_active).as_secs_f32() * 1000.0;
        if idle_ms <= 6500.0 {
            1.0
        } else if idle_ms >= 6920.0 {
            0.0
        } else {
            1.0 - (idle_ms - 6500.0) / 420.0
        }
    }

    fn label_alpha_at(&self, now: Instant) -> f32 {
        let idle_ms = now.saturating_duration_since(self.last_active).as_secs_f32() * 1000.0;
        if idle_ms <= 620.0 {
            1.0
        } else if idle_ms >= 880.0 {
            0.0
        } else {
            1.0 - (idle_ms - 620.0) / 260.0
        }
    }

    fn press_scale(&self, now: Instant) -> f32 {
        let Some(pa) = self.press_at else {
            return 1.0;
        };
        let ms = now.saturating_duration_since(pa).as_secs_f32() * 1000.0;
        if !(0.0..=165.0).contains(&ms) {
            1.0
        } else if ms < 55.0 {
            1.0 - 0.19 * (ms / 55.0)
        } else {
            0.81 + 0.19 * ((ms - 55.0) / 110.0)
        }
    }
}

#[derive(Clone, Debug, Default)]
struct ActionFxState {
    cursor: Option<VirtualCursor>,
    effects: Vec<FxItem>,
    session_active: bool,
    session_thinking: bool,
    session_fade_start: Option<Instant>,
    border_until: Option<Instant>,
    border_pulse_at: Option<Instant>,
    border_rgb: u32,
}

impl ActionFxState {
    fn clear(&mut self) {
        self.cursor = None;
        self.effects.clear();
        self.session_active = false;
        self.session_thinking = false;
        self.session_fade_start = None;
        self.border_until = None;
        self.border_pulse_at = None;
    }

    fn prune(&mut self, now: Instant) {
        self.effects.retain(|e| {
            now.saturating_duration_since(e.started_at).as_millis() < e.duration_ms as u128
        });
        if let Some(ref cur) = self.cursor {
            if cur.alpha_at(now, self.session_active, self.session_fade_start) <= 0.001 {
                self.cursor = None;
            }
        }
        if !self.session_active && self.border_until.is_some_and(|u| now >= u) {
            self.border_until = None;
        }
        if !self.session_active
            && self
                .session_fade_start
                .is_some_and(|fs| now.saturating_duration_since(fs).as_millis() >= 450)
        {
            self.session_fade_start = None;
        }
    }

    fn border_alpha(&self, now: Instant) -> f32 {
        let fade_in = self
            .border_pulse_at
            .map(|p| (now.saturating_duration_since(p).as_secs_f32() * 1000.0 / 90.0).clamp(0.35, 1.0))
            .unwrap_or(1.0);
        if self.session_active {
            // Calm subtle presence while thinking; brighter while actively dispatching actions.
            let base = if self.session_thinking { 0.72 } else { 1.0 };
            return base * fade_in;
        }
        if let Some(fs) = self.session_fade_start {
            let ms = now.saturating_duration_since(fs).as_secs_f32() * 1000.0;
            return (1.0 - ms / 420.0).clamp(0.0, 1.0);
        }
        let Some(until) = self.border_until else {
            return 0.0;
        };
        if now >= until {
            return 0.0;
        }
        let rem_ms = until.saturating_duration_since(now).as_secs_f32() * 1000.0;
        let fade_out = (rem_ms / 420.0).clamp(0.0, 1.0);
        fade_out * fade_in
    }

    fn border_boost(&self, now: Instant) -> f32 {
        let Some(p) = self.border_pulse_at else {
            return 0.0;
        };
        let ms = now.saturating_duration_since(p).as_secs_f32() * 1000.0;
        if ms >= 260.0 {
            0.0
        } else {
            (1.0 - ms / 260.0).powi(2)
        }
    }

    fn has_active(&self, now: Instant) -> bool {
        self.session_active
            || self
                .cursor
                .as_ref()
                .is_some_and(|c| c.alpha_at(now, self.session_active, self.session_fade_start) > 0.001)
            || self.border_alpha(now) > 0.001
            || self
                .effects
                .iter()
                .any(|e| now.saturating_duration_since(e.started_at).as_millis() < e.duration_ms as u128)
    }

    fn activate_border(&mut self, now: Instant, rgb: u32, hold_ms: u64) {
        self.border_rgb = rgb;
        self.border_pulse_at = Some(now);
        self.session_fade_start = None;
        let target = now + Duration::from_millis(hold_ms);
        self.border_until = Some(match self.border_until {
            Some(prev) if prev > target => prev,
            _ => target,
        });
    }

    fn push_event(&mut self, ev: FxEvent, now: Instant) {
        self.prune(now);

        if let FxKind::Session { active, thinking } = ev.kind {
            if active {
                let was_active = self.session_active;
                self.session_active = true;
                self.session_thinking = thinking;
                self.session_fade_start = None;
                if self.border_rgb == 0 || !was_active {
                    self.border_rgb = ev.rgb;
                    self.border_pulse_at = Some(now);
                }
            } else {
                if self.session_active {
                    self.session_fade_start = Some(now);
                }
                self.session_active = false;
                self.session_thinking = false;
                self.border_until = None;
            }
            return;
        }

        let move_cursor = |cursor: &mut Option<VirtualCursor>,
                           target: [f64; 2],
                           explicit_ms: Option<f32>,
                           base_ms: f32,
                           curved: bool,
                           smoothstep: bool,
                           press: bool,
                           rgb: u32,
                           label: Option<String>,
                           suppress_pill: bool,
                           target_rect: Option<[f64; 4]>| {
            let start_pos = match cursor.as_ref() {
                // Native input has already arrived. Do not replay a second
                // flight from the previous virtual pointer or a made-up offset.
                _ if ev.system_pointer => target,
                Some(c) => c.pos_at(now),
                // First appearance enters smoothly from a readable offset instead of popping beside target.
                None => [
                    (target[0] + 0.14).clamp(0.08, 0.92),
                    (target[1] - 0.12).clamp(0.08, 0.92),
                ],
            };
            let dist = (target[0] - start_pos[0]).hypot(target[1] - start_pos[1]) as f32;
            let move_ms = if let Some(em) = explicit_ms {
                em.clamp(0.0, 260.0)
            } else if dist < 0.012 {
                0.0
            } else {
                (base_ms * (0.72 + dist * 0.95)).clamp(80.0, 175.0)
            };
            let ctrl = compute_arc_ctrl(start_pos, target, curved && move_ms > 1.0);
            *cursor = Some(VirtualCursor {
                from: start_pos,
                ctrl,
                to: target,
                move_start: now,
                move_ms,
                smoothstep,
                press_at: if press {
                    Some(now + Duration::from_millis(move_ms as u64))
                } else {
                    None
                },
                last_active: now + Duration::from_millis(move_ms as u64),
                rgb,
                label,
                suppress_pill,
                target_rect,
            });
        };

        // Cobalt blue window takeover border on actions; emerald/custom tint on voice banners.
        let border_color = match ev.kind {
            FxKind::Banner { .. } => ev.rgb,
            _ => 0x3B82F6,
        };
        let border_hold = ev.duration_ms.unwrap_or(6500).max(6500);
        self.activate_border(now, border_color, border_hold);

        match ev.kind {
            FxKind::Session { .. } => {}
            FxKind::Move {
                point,
                rect,
                move_ms,
            } => {
                move_cursor(
                    &mut self.cursor,
                    point,
                    Some(move_ms as f32),
                    118.0,
                    true,
                    false,
                    false,
                    ev.rgb,
                    ev.label.clone(),
                    false,
                    rect,
                );
                self.effects.retain(|e| !matches!(e.kind, FxKind::Move { .. }));
                if rect.is_some() {
                    self.effects.push(FxItem {
                        kind: FxKind::Move {
                            point,
                            rect,
                            move_ms,
                        },
                        rgb: ev.rgb,
                        label: ev.label,
                        started_at: now,
                        duration_ms: move_ms + 120,
                    });
                }
            }
            FxKind::Click { point, rect } => {
                move_cursor(
                    &mut self.cursor,
                    point,
                    None,
                    118.0,
                    true,
                    false,
                    true,
                    ev.rgb,
                    ev.label.clone(),
                    false,
                    rect,
                );
                self.effects.retain(|e| !matches!(e.kind, FxKind::Move { .. }));
                self.effects.push(FxItem {
                    kind: FxKind::Click { point, rect },
                    rgb: ev.rgb,
                    label: ev.label,
                    started_at: now,
                    duration_ms: ev.duration_ms.unwrap_or(560),
                });
            }
            FxKind::Scroll { point, down } => {
                move_cursor(
                    &mut self.cursor,
                    point,
                    None,
                    110.0,
                    true,
                    false,
                    false,
                    ev.rgb,
                    ev.label.clone(),
                    true,
                    None,
                );
                self.effects.retain(|e| !matches!(e.kind, FxKind::Scroll { .. } | FxKind::Move { .. }));
                self.effects.push(FxItem {
                    kind: FxKind::Scroll { point, down },
                    rgb: ev.rgb,
                    label: ev.label,
                    started_at: now,
                    duration_ms: ev.duration_ms.unwrap_or(620),
                });
            }
            FxKind::Drag { from, to, move_ms } => {
                let ctrl = compute_arc_ctrl(from, to, false);
                self.cursor = Some(VirtualCursor {
                    from,
                    ctrl,
                    to,
                    move_start: now,
                    move_ms: (move_ms as f32).max(100.0),
                    smoothstep: true,
                    press_at: Some(now),
                    last_active: now + Duration::from_millis(move_ms + 240),
                    rgb: ev.rgb,
                    label: ev.label.clone(),
                    suppress_pill: false,
                    target_rect: None,
                });
                self.effects.retain(|e| !matches!(e.kind, FxKind::Move { .. }));
                self.effects.push(FxItem {
                    kind: FxKind::Drag { from, to, move_ms },
                    rgb: ev.rgb,
                    label: ev.label,
                    started_at: now,
                    duration_ms: ev.duration_ms.unwrap_or(move_ms + 380),
                });
            }
            FxKind::Type { point, rect, char_count } => {
                let anchor = point.or_else(|| rect.map(|r| [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]));
                if let Some(pt) = anchor {
                    move_cursor(
                        &mut self.cursor,
                        pt,
                        None,
                        110.0,
                        true,
                        false,
                        false,
                        ev.rgb,
                        ev.label.clone(),
                        true,
                        rect,
                    );
                }
                self.effects.retain(|e| !matches!(e.kind, FxKind::Type { .. } | FxKind::Move { .. }));
                self.effects.push(FxItem {
                    kind: FxKind::Type { point, rect, char_count },
                    rgb: ev.rgb,
                    label: ev.label,
                    started_at: now,
                    duration_ms: ev.duration_ms.unwrap_or(1020),
                });
            }
            FxKind::Key { key_text, point } => {
                if let Some(pt) = point {
                    move_cursor(
                        &mut self.cursor,
                        pt,
                        None,
                        105.0,
                        true,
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
                    duration_ms: ev.duration_ms.unwrap_or(720),
                });
            }
            FxKind::Banner { text } => {
                self.effects.retain(|e| !matches!(e.kind, FxKind::Banner { .. }));
                self.effects.push(FxItem {
                    kind: FxKind::Banner { text },
                    rgb: ev.rgb,
                    label: ev.label,
                    started_at: now,
                    duration_ms: ev.duration_ms.unwrap_or(1400),
                });
            }
        }
        if self.effects.len() > MAX_FX {
            let drop_n = self.effects.len() - MAX_FX;
            self.effects.drain(0..drop_n);
        }
    }
}

#[derive(Clone, Debug)]
struct FxEvent {
    kind: FxKind,
    system_pointer: bool,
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
        "blue" | "cobalt" => 0x3B82F6,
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
    let kind_str = q["kind"].as_str().unwrap_or("").to_ascii_lowercase();
    // Older clients put literal input in both text and cursor labels.
    let label = match kind_str.as_str() {
        "type" | "set" | "key" => None,
        _ => q["label"]
            .as_str()
            .map(|s| s.trim().chars().take(64).collect::<String>())
            .filter(|s| !s.is_empty()),
    };
    let duration_ms = q["durationMs"].as_u64().map(|d| d.clamp(120, 6000));
    let (kind, default_rgb) = match kind_str.as_str() {
        "session" => {
            let active = q["active"].as_bool().unwrap_or(true);
            let thinking = q["thinking"].as_bool().unwrap_or(false);
            (FxKind::Session { active, thinking }, 0x3B82F6)
        }
        "move" | "approach" => {
            let rect = read_opt_rect(q);
            let point = read_opt_pair(q, ("x", "y"))?
                .or_else(|| rect.map(|r| [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]))
                .ok_or_else(|| anyhow!("invalid_fx_point"))?;
            let move_ms = q["moveMs"].as_u64().unwrap_or(120).clamp(0, 400);
            (FxKind::Move { point, rect, move_ms }, 0x3B82F6)
        }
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
                .unwrap_or(320)
                .clamp(100, 3000);
            (FxKind::Drag { from, to, move_ms }, 0x8B5CF6)
        }
        "type" | "set" => {
            let rect = read_opt_rect(q);
            let point = read_opt_pair(q, ("x", "y"))?;
            let char_count = q["charCount"].as_u64();
            (FxKind::Type { point, rect, char_count }, 0x10B981)
        }
        "key" => {
            let key = q["key"].as_str().unwrap_or("").trim();
            let key_text = if key.chars().count() <= 1 && !matches!(key, "←" | "→" | "↑" | "↓") {
                "•".to_owned()
            } else {
                key.chars().take(28).collect::<String>()
            };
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
        system_pointer: q["systemPointer"] == true,
        rgb,
        label,
        duration_ms,
    })
}

fn color_f(rgb: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 0xFF) as f32 / 255.0,
        g: ((rgb >> 8) & 0xFF) as f32 / 255.0,
        b: (rgb & 0xFF) as f32 / 255.0,
        a: a.clamp(0.0, 1.0),
    }
}

fn pt(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}

fn rect_f(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> D2D1_ROUNDED_RECT {
    let rad = r.min(w * 0.5).min(h * 0.5).max(0.5);
    D2D1_ROUNDED_RECT {
        rect: rect_f(x, y, w, h),
        radiusX: rad,
        radiusY: rad,
    }
}

fn ellipse(cx: f32, cy: f32, rx: f32, ry: f32) -> D2D1_ELLIPSE {
    D2D1_ELLIPSE {
        point: pt(cx, cy),
        radiusX: rx,
        radiusY: ry,
    }
}

struct FontSet {
    scale: f32,
    pill: IDWriteTextFormat,
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    chip: IDWriteTextFormat,
    hint: IDWriteTextFormat,
    key: IDWriteTextFormat,
    badge: IDWriteTextFormat,
}

impl FontSet {
    unsafe fn new(dw: &IDWriteFactory, scale: f32) -> Result<Self> {
        let mk = |size: f32, bold: bool, align: DWRITE_TEXT_ALIGNMENT, palign: DWRITE_PARAGRAPH_ALIGNMENT| -> Result<IDWriteTextFormat> {
            let weight = if bold {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            };
            let fmt = dw
                .CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("zh-CN"),
                )
                .or_else(|_| {
                    dw.CreateTextFormat(
                        w!("Segoe UI"),
                        None,
                        weight,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!("en-US"),
                    )
                })?;
            let _ = fmt.SetTextAlignment(align);
            let _ = fmt.SetParagraphAlignment(palign);
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
            Ok(fmt)
        };
        Ok(Self {
            scale,
            pill: mk((13.4 * scale).clamp(12.0, 23.0), true, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?,
            title: mk((12.8 * scale).clamp(11.8, 20.5), true, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?,
            body: mk((14.4 * scale).clamp(12.8, 23.5), false, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?,
            chip: mk((12.8 * scale).clamp(11.5, 20.5), true, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?,
            hint: mk((11.6 * scale).clamp(10.6, 18.5), false, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?,
            key: mk((15.0 * scale).clamp(13.0, 25.0), true, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?,
            badge: mk((12.2 * scale).clamp(11.0, 21.0), true, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?,
        })
    }
}

struct GpuRenderer {
    #[allow(dead_code)]
    d3d_dev: ID3D11Device,
    #[allow(dead_code)]
    d3d_ctx: ID3D11DeviceContext,
    dxgi_dev: IDXGIDevice,
    d2d_factory: ID2D1Factory1,
    d2d_ctx: ID2D1DeviceContext,
    dwrite: IDWriteFactory,
    brush: ID2D1SolidColorBrush,
    stroke_round: ID2D1StrokeStyle,
    stroke_dash: ID2D1StrokeStyle,
    fonts: Option<FontSet>,
}

impl GpuRenderer {
    unsafe fn new() -> Result<Self> {
        let mut dev = None;
        let mut ctx = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let hw = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            flags,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        );
        if hw.is_err() {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )?;
        }
        let d3d_dev = dev.ok_or_else(|| anyhow!("d3d11_device_null"))?;
        let d3d_ctx = ctx.ok_or_else(|| anyhow!("d3d11_ctx_null"))?;
        let dxgi_dev: IDXGIDevice = d3d_dev.cast()?;

        let d2d_factory: ID2D1Factory1 =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let d2d_dev: ID2D1Device = d2d_factory.CreateDevice(&dxgi_dev)?;
        let d2d_ctx: ID2D1DeviceContext =
            d2d_dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        d2d_ctx.SetUnitMode(D2D1_UNIT_MODE_PIXELS);
        d2d_ctx.SetDpi(96.0, 96.0);
        d2d_ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        // Grayscale AA is mandatory for transparent premultiplied DComp surfaces (ClearType corrupts alpha).
        d2d_ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let brush = d2d_ctx.CreateSolidColorBrush(&color_f(0xFFFFFF, 1.0), None)?;

        let solid_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 4.0,
            dashStyle: D2D1_DASH_STYLE_SOLID,
            dashOffset: 0.0,
        };
        let stroke_round = ID2D1Factory::CreateStrokeStyle(&d2d_factory, &solid_props, None)?;
        let dash_props = D2D1_STROKE_STYLE_PROPERTIES {
            dashStyle: D2D1_DASH_STYLE_CUSTOM,
            ..solid_props
        };
        let stroke_dash =
            ID2D1Factory::CreateStrokeStyle(&d2d_factory, &dash_props, Some(&[2.4, 2.2]))?;

        Ok(Self {
            d3d_dev,
            d3d_ctx,
            dxgi_dev,
            d2d_factory,
            d2d_ctx,
            dwrite,
            brush,
            stroke_round,
            stroke_dash,
            fonts: None,
        })
    }

    unsafe fn ensure_fonts(&mut self, scale: f32) -> Result<()> {
        let rebuild = self
            .fonts
            .as_ref()
            .is_none_or(|f| (f.scale - scale).abs() > 0.03);
        if rebuild {
            self.fonts = Some(FontSet::new(&self.dwrite, scale)?);
        }
        Ok(())
    }

    #[inline]
    unsafe fn set_color(&self, rgb: u32, a: f32) {
        self.brush.SetColor(&color_f(rgb, a));
    }

    unsafe fn make_layout(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        max_w: f32,
        max_h: f32,
    ) -> Result<(IDWriteTextLayout, f32, f32)> {
        let u16s: Vec<u16> = text.encode_utf16().collect();
        let layout = self
            .dwrite
            .CreateTextLayout(&u16s, fmt, max_w.max(12.0), max_h.max(12.0))?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics)?;
        Ok((
            layout,
            metrics.widthIncludingTrailingWhitespace.ceil(),
            metrics.height.ceil(),
        ))
    }

    unsafe fn draw_layout(&self, layout: &IDWriteTextLayout, x: f32, y: f32, rgb: u32, a: f32) {
        self.set_color(rgb, a);
        self.d2d_ctx.DrawTextLayout(
            pt(x, y),
            layout,
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_centered_text(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rgb: u32,
        a: f32,
    ) {
        if let Ok((layout, _, _)) = self.make_layout(text, fmt, w, h) {
            let _ = layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            self.draw_layout(&layout, x, y, rgb, a);
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_soft_shadow(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        s: f32,
        alpha: f32,
        compact: bool,
    ) {
        let layers: [(f32, f32, f32); 3] = if compact {
            [(2.0, 5.2, 0.08), (1.0, 3.0, 0.13), (0.0, 1.5, 0.19)]
        } else {
            [(3.5, 9.0, 0.08), (1.8, 5.2, 0.14), (0.0, 2.4, 0.21)]
        };
        for (pad, dy, base_a) in layers {
            self.set_color(0x020617, base_a * alpha);
            self.d2d_ctx.FillRoundedRectangle(
                &rrect(
                    x - pad * s,
                    y + dy * s,
                    w + pad * 2.0 * s,
                    h + pad * s,
                    r + pad * s,
                ),
                &self.brush,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_line(
        &self,
        rgb: u32,
        a: f32,
        width: f32,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        dashed: bool,
    ) {
        self.set_color(rgb, a);
        let style = if dashed {
            &self.stroke_dash
        } else {
            &self.stroke_round
        };
        self.d2d_ctx
            .DrawLine(pt(x0, y0), pt(x1, y1), &self.brush, width, style);
    }

    unsafe fn fill_polygon(&self, pts: &[D2D_POINT_2F], rgb: u32, a: f32) {
        if pts.len() < 3 {
            return;
        }
        if let Ok(path) = self.d2d_factory.CreatePathGeometry() {
            if let Ok(sink) = path.Open() {
                sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLines(&pts[1..]);
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                if sink.Close().is_ok() {
                    self.set_color(rgb, a);
                    self.d2d_ctx.FillGeometry(&path, &self.brush, None);
                }
            }
        }
    }

    unsafe fn stroke_polygon(&self, pts: &[D2D_POINT_2F], rgb: u32, a: f32, width: f32) {
        if pts.len() < 3 {
            return;
        }
        if let Ok(path) = self.d2d_factory.CreatePathGeometry() {
            if let Ok(sink) = path.Open() {
                sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddLines(&pts[1..]);
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                if sink.Close().is_ok() {
                    self.set_color(rgb, a);
                    self.d2d_ctx
                        .DrawGeometry(&path, &self.brush, width, &self.stroke_round);
                }
            }
        }
    }

    unsafe fn stroke_open_polyline(&self, pts: &[D2D_POINT_2F], rgb: u32, a: f32, width: f32) {
        if pts.len() < 2 {
            return;
        }
        if let Ok(path) = self.d2d_factory.CreatePathGeometry() {
            if let Ok(sink) = path.Open() {
                sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddLines(&pts[1..]);
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                if sink.Close().is_ok() {
                    self.set_color(rgb, a);
                    self.d2d_ctx
                        .DrawGeometry(&path, &self.brush, width, &self.stroke_round);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_pill_label_alpha(
        &self,
        wf: f32,
        hf: f32,
        s: f32,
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
        let Some(fonts) = self.fonts.as_ref() else {
            return;
        };
        let max_text_w = (wf * 0.46).clamp(160.0 * s, 440.0 * s);
        let Ok((layout, mw, mh)) = self.make_layout(text, &fonts.pill, max_text_w, 120.0 * s)
        else {
            return;
        };
        let pad_l = 10.5 * s;
        let pad_r = 12.0 * s;
        let pad_y = 5.5 * s;
        let dot_d = 7.2 * s;
        let dot_gap = 6.8 * s;
        let pill_w = (pad_l + dot_d + dot_gap + mw + 2.0 * s + pad_r)
            .min((wf - 16.0).max(40.0))
            .max(40.0);
        let pill_h = (mh + pad_y * 2.0).max(25.0 * s);
        let margin = 8.0 * s;

        let px = (anchor_x - pill_w * 0.5).clamp(margin, (wf - pill_w - margin).max(margin));
        let mut py = if prefer_above {
            anchor_y - pill_h - 10.0 * s
        } else {
            anchor_y + 10.0 * s
        };
        if py < margin {
            py = (anchor_y + 10.0 * s).min((hf - pill_h - margin).max(margin));
        } else if py + pill_h > hf - margin {
            py = (anchor_y - pill_h - 10.0 * s).max(margin);
        }
        let radius = (pill_h * 0.44).min(14.0 * s);

        self.draw_soft_shadow(px, py, pill_w, pill_h, radius, s, alpha, true);
        let rr = rrect(px, py, pill_w, pill_h, radius);
        self.set_color(0x0B1220, 0.94 * alpha);
        self.d2d_ctx.FillRoundedRectangle(&rr, &self.brush);
        self.set_color(accent_rgb, 0.86 * alpha);
        self.d2d_ctx
            .DrawRoundedRectangle(&rr, &self.brush, 1.55 * s, &self.stroke_round);

        self.set_color(accent_rgb, alpha);
        self.d2d_ctx.FillEllipse(
            &ellipse(px + pad_l + dot_d * 0.5, py + pill_h * 0.5, dot_d * 0.5, dot_d * 0.5),
            &self.brush,
        );
        let text_w = (pill_w - pad_l - dot_d - dot_gap - pad_r + 4.0).max(16.0);
        let _ = layout.SetMaxWidth(text_w);
        let _ = layout.SetMaxHeight(pill_h);
        self.draw_layout(
            &layout,
            px + pad_l + dot_d + dot_gap,
            py,
            0xF8FAFC,
            alpha,
        );
    }

    unsafe fn draw_badge(&self, s: f32, cx: f32, cy: f32, badge: &str, rgb: u32, mul: f32) {
        let Some(fonts) = self.fonts.as_ref() else {
            return;
        };
        let bs = s * mul;
        let r = (12.0 * bs).clamp(10.0, 20.0);
        self.set_color(0x020617, 0.36);
        self.d2d_ctx
            .FillEllipse(&ellipse(cx, cy + 2.0 * bs, r, r), &self.brush);
        self.set_color(rgb, 0.98);
        self.d2d_ctx.FillEllipse(&ellipse(cx, cy, r, r), &self.brush);
        self.set_color(0xFFFFFF, 0.96);
        self.d2d_ctx
            .DrawEllipse(&ellipse(cx, cy, r, r), &self.brush, 1.8 * bs, None);
        self.draw_centered_text(
            badge,
            &fonts.badge,
            cx - r - 1.0,
            cy - r,
            r * 2.0 + 2.0,
            r * 2.0,
            0xFFFFFF,
            1.0,
        );
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_rect_mark(
        &self,
        wf: f32,
        hf: f32,
        s: f32,
        rect: [f64; 4],
        fill: bool,
        spotlight: bool,
        m: &Mark,
    ) {
        let pad = if spotlight { 7.5 } else { 2.0 } * s;
        let x = ((rect[0] as f32) * wf - pad).max(1.0);
        let y = ((rect[1] as f32) * hf - pad).max(1.0);
        let rw = (((rect[2] as f32) * wf).max(8.0) + pad * 2.0).min((wf - x - 1.0).max(8.0));
        let rh = (((rect[3] as f32) * hf).max(8.0) + pad * 2.0).min((hf - y - 1.0).max(8.0));
        let rr = rrect(x, y, rw, rh, if spotlight { 13.0 } else { 8.5 } * s);
        if fill {
            self.set_color(m.rgb, 0.13);
            self.d2d_ctx.FillRoundedRectangle(&rr, &self.brush);
        }
        self.set_color(m.rgb, if spotlight { 0.36 } else { 0.32 });
        self.d2d_ctx.DrawRoundedRectangle(
            &rr,
            &self.brush,
            if spotlight { 8.0 } else { 7.2 } * s,
            &self.stroke_round,
        );
        self.set_color(m.rgb, 0.97);
        self.d2d_ctx
            .DrawRoundedRectangle(&rr, &self.brush, 2.6 * s, &self.stroke_round);
        if let Some(badge) = &m.badge {
            self.draw_badge(s, x, y, badge, m.rgb, 1.0);
        }
        if let Some(label) = &m.label {
            self.draw_pill_label_alpha(wf, hf, s, x + rw * 0.5, y, true, label, m.rgb, 1.0);
        }
    }

    /// DSH-style Cobalt glowing window takeover perimeter + smooth 240Hz traveling light sweep.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_dsh_window_border(
        &self,
        wf: f32,
        hf: f32,
        s: f32,
        rgb: u32,
        alpha: f32,
        boost: f32,
        now_sec: f32,
    ) {
        if alpha <= 0.01 {
            return;
        }
        let breathe = 0.84 + 0.16 * (now_sec * 2.8).sin();
        let a = (alpha * (breathe + boost * 0.25)).clamp(0.0, 1.0);
        let inset = 2.0 * s;
        let bw = (wf - inset * 2.0).max(8.0);
        let bh = (hf - inset * 2.0).max(8.0);
        let rad = 10.0 * s;

        // Soft luminous inner ambient bloom (never obstructs content)
        let bloom_rr = rrect(inset + 2.0 * s, inset + 2.0 * s, (bw - 4.0 * s).max(4.0), (bh - 4.0 * s).max(4.0), rad);
        self.set_color(rgb, (0.14 + boost * 0.14) * a);
        self.d2d_ctx
            .DrawRoundedRectangle(&bloom_rr, &self.brush, 10.0 * s, &self.stroke_round);

        // Mid glow + crisp Cobalt perimeter stroke
        let frame_rr = rrect(inset, inset, bw, bh, rad);
        self.set_color(rgb, (0.34 + boost * 0.22) * a);
        self.d2d_ctx
            .DrawRoundedRectangle(&frame_rr, &self.brush, 5.2 * s, &self.stroke_round);
        self.set_color(rgb, (0.86 + boost * 0.14) * a);
        self.d2d_ctx
            .DrawRoundedRectangle(&frame_rr, &self.brush, 2.2 * s, &self.stroke_round);

        // 240Hz traveling specular light sweep gliding continuously around the window perimeter.
        let perim = 2.0 * (bw + bh);
        let sweep_pos = ((now_sec * 0.42) % 1.0) * perim;
        let sweep_len = (perim * 0.14).clamp(110.0 * s, 280.0 * s);
        let sample_perim = |d: f32| -> D2D_POINT_2F {
            let m = d.rem_euclid(perim);
            if m <= bw {
                pt(inset + m, inset)
            } else if m <= bw + bh {
                pt(inset + bw, inset + (m - bw))
            } else if m <= 2.0 * bw + bh {
                pt(inset + bw - (m - bw - bh), inset + bh)
            } else {
                pt(inset, inset + bh - (m - 2.0 * bw - bh))
            }
        };
        let segs = 14usize;
        let mut pts = Vec::with_capacity(segs + 1);
        for i in 0..=segs {
            let frac = (i as f32) / (segs as f32);
            pts.push(sample_perim(sweep_pos + frac * sweep_len));
        }
        let p0 = pts[0];
        let p1 = pts[segs];
        if (p1.x - p0.x).hypot(p1.y - p0.y) > 4.0 {
            let stops_arr = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: color_f(0xE0F2FE, 0.0),
                },
                D2D1_GRADIENT_STOP {
                    position: 0.5,
                    color: color_f(0xE0F2FE, (0.88 + boost * 0.12) * a),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: color_f(0xE0F2FE, 0.0),
                },
            ];
            if let Ok(sc) = ID2D1RenderTarget::CreateGradientStopCollection(
                &self.d2d_ctx,
                &stops_arr,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: p0,
                    endPoint: p1,
                };
                if let Ok(lgb) = self.d2d_ctx.CreateLinearGradientBrush(&props, None, &sc) {
                    if let Ok(path) = self.d2d_factory.CreatePathGeometry() {
                        if let Ok(sink) = path.Open() {
                            sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
                            sink.AddLines(&pts[1..]);
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                            if sink.Close().is_ok() {
                                self.d2d_ctx.DrawGeometry(
                                    &path,
                                    &lgb,
                                    3.2 * s,
                                    &self.stroke_round,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_skydive_card(
        &self,
        wf: f32,
        hf: f32,
        s: f32,
        now_sec: f32,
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
        let Some(fonts) = self.fonts.as_ref() else {
            return;
        };
        let alpha = entrance.clamp(0.0, 1.0);
        if alpha <= 0.02 {
            return;
        }
        let slide_y = (1.0 - alpha) * 9.0 * s;

        let margin = 14.0 * s;
        let pad_x = 16.0 * s;
        let pad_y = 13.0 * s;
        let card_w = (wf * 0.45)
            .clamp(270.0 * s, 440.0 * s)
            .min((wf - margin * 2.0).max(160.0));
        let inner_w = (card_w - pad_x * 2.0).max(120.0);

        let header_h = 22.0 * s;
        let body_layout = if body.is_empty() {
            None
        } else {
            self.make_layout(body, &fonts.body, inner_w, 260.0 * s).ok()
        };
        let body_h = body_layout
            .as_ref()
            .map(|(_, _, h)| h.max(20.0 * s) + 2.0 * s)
            .unwrap_or(0.0);

        struct ChipLayout {
            x: f32,
            y: f32,
            w: f32,
            h: f32,
            idx: usize,
            layout: IDWriteTextLayout,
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
                let Ok((layout, ow, _)) =
                    self.make_layout(opt, &fonts.chip, inner_w - 36.0 * s, chip_h)
                else {
                    continue;
                };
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
                    layout,
                });
                cx += cw + chip_gap_x;
            }
            if !chips.is_empty() {
                chips_h = cy + chip_h;
            }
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
        let card_h = (pad_y * 2.0 + content_h).min((hf - margin * 2.0).max(80.0));

        let (card_x, card_y) = if let Some([nx, ny]) = point {
            let ax = (nx as f32) * wf;
            let ay = (ny as f32) * hf;
            let gap = 28.0 * s;
            let mut cx = (ax - card_w * 0.5).clamp(margin, (wf - card_w - margin).max(margin));
            let cy = if ay - gap - card_h >= margin {
                ay - gap - card_h
            } else if ay + gap + card_h <= hf - margin {
                ay + gap
            } else {
                if ax + gap + card_w <= wf - margin {
                    cx = ax + gap;
                } else if ax - gap - card_w >= margin {
                    cx = ax - gap - card_w;
                }
                (ay - card_h * 0.5).clamp(margin, (hf - card_h - margin).max(margin))
            };
            (cx, cy + slide_y)
        } else {
            let cx = ((wf - card_w) * 0.5).clamp(margin, (wf - card_w - margin).max(margin));
            let cy = match position {
                CardPos::Bottom => (hf - card_h - margin - 10.0 * s).max(margin) + slide_y,
                CardPos::Top | CardPos::Auto => margin + 6.0 * s + slide_y,
            };
            (cx, cy)
        };

        // Luminous anchor connector & pulsing target dot
        if let Some([nx, ny]) = point {
            let ax = (nx as f32) * wf;
            let ay = (ny as f32) * hf;
            let near_x = ax.clamp(card_x + 18.0 * s, (card_x + card_w - 18.0 * s).max(card_x));
            let near_y = if ay < card_y {
                card_y
            } else if ay > card_y + card_h {
                card_y + card_h
            } else {
                ay.clamp(card_y + 18.0 * s, (card_y + card_h - 18.0 * s).max(card_y))
            };
            self.draw_line(accent_rgb, 0.31 * alpha, 6.2 * s, ax, ay, near_x, near_y, false);
            self.draw_line(accent_rgb, 0.97 * alpha, 2.4 * s, ax, ay, near_x, near_y, false);
            let pulse = 0.5 + 0.5 * (now_sec * 3.8).sin();
            let ring_r = (9.0 + pulse * 5.0) * s;
            self.set_color(accent_rgb, (0.58 * (1.0 - pulse * 0.45)) * alpha);
            self.d2d_ctx
                .DrawEllipse(&ellipse(ax, ay, ring_r, ring_r), &self.brush, 2.2 * s, None);
            let dot_r = 5.2 * s;
            self.set_color(accent_rgb, alpha);
            self.d2d_ctx
                .FillEllipse(&ellipse(ax, ay, dot_r, dot_r), &self.brush);
            self.set_color(0xFFFFFF, 0.96 * alpha);
            self.d2d_ctx
                .DrawEllipse(&ellipse(ax, ay, dot_r, dot_r), &self.brush, 1.6 * s, None);
        }

        let radius = 14.0 * s;
        self.draw_soft_shadow(card_x, card_y, card_w, card_h, radius, s, alpha, false);
        let crr = rrect(card_x, card_y, card_w, card_h, radius);
        self.set_color(accent_rgb, 0.24 * alpha);
        self.d2d_ctx
            .DrawRoundedRectangle(&crr, &self.brush, 6.0 * s, &self.stroke_round);
        self.set_color(0x0B1220, 0.96 * alpha);
        self.d2d_ctx.FillRoundedRectangle(&crr, &self.brush);
        self.set_color(accent_rgb, 0.88 * alpha);
        self.d2d_ctx
            .DrawRoundedRectangle(&crr, &self.brush, 1.8 * s, &self.stroke_round);

        // Header row
        let mut cur_y = card_y + pad_y;
        let icon_r = 10.0 * s;
        let icx = card_x + pad_x + icon_r;
        let icy = cur_y + header_h * 0.5;
        if is_question {
            let pulse = 0.5 + 0.5 * (now_sec * 3.4).sin();
            let halo_r = icon_r + (2.0 + pulse * 3.5) * s;
            self.set_color(accent_rgb, (0.49 * (1.0 - pulse * 0.4)) * alpha);
            self.d2d_ctx
                .DrawEllipse(&ellipse(icx, icy, halo_r, halo_r), &self.brush, 1.8 * s, None);
        }
        self.set_color(accent_rgb, 0.99 * alpha);
        self.d2d_ctx
            .FillEllipse(&ellipse(icx, icy, icon_r, icon_r), &self.brush);
        let glyph = if is_question { "?" } else { "✦" };
        self.draw_centered_text(
            glyph,
            &fonts.badge,
            icx - icon_r - 1.0,
            icy - icon_r,
            icon_r * 2.0 + 2.0,
            icon_r * 2.0,
            0xFFFFFF,
            alpha,
        );

        let header_title = title.unwrap_or(if is_question { "需要确认" } else { "GSH 回复" });
        if let Ok((hl, _, _)) = self.make_layout(
            header_title,
            &fonts.title,
            (inner_w - icon_r * 2.0 - 80.0 * s).max(40.0),
            header_h,
        ) {
            self.draw_layout(
                &hl,
                card_x + pad_x + icon_r * 2.0 + 8.0 * s,
                cur_y,
                0xE2E8F0,
                0.96 * alpha,
            );
        }

        if is_question {
            let tag_w = 64.0 * s;
            let tag_h = 19.0 * s;
            let tx = card_x + card_w - pad_x - tag_w;
            let ty = cur_y + (header_h - tag_h) * 0.5;
            let trr = rrect(tx, ty, tag_w, tag_h, tag_h * 0.5);
            self.set_color(accent_rgb, 0.21 * alpha);
            self.d2d_ctx.FillRoundedRectangle(&trr, &self.brush);
            self.set_color(accent_rgb, 0.60 * alpha);
            self.d2d_ctx
                .DrawRoundedRectangle(&trr, &self.brush, 1.1 * s, &self.stroke_round);
            self.draw_centered_text("等你回答", &fonts.hint, tx, ty, tag_w, tag_h, 0xE2E8F0, 0.95 * alpha);
        }
        cur_y += header_h;

        // Body text
        if let Some((ref bl, _, _)) = body_layout {
            cur_y += 8.0 * s;
            self.draw_layout(bl, card_x + pad_x, cur_y, 0xF8FAFC, alpha);
            cur_y += body_h;
        }

        // Numbered option chips
        if !chips.is_empty() {
            cur_y += 10.0 * s;
            let num_r = 8.75 * s;
            for ch in &chips {
                let rx = card_x + pad_x + ch.x;
                let ry = cur_y + ch.y;
                let chrr = rrect(rx, ry, ch.w, ch.h, ch.h * 0.45);
                self.set_color(0x1E293B, 0.92 * alpha);
                self.d2d_ctx.FillRoundedRectangle(&chrr, &self.brush);
                self.set_color(accent_rgb, 0.66 * alpha);
                self.d2d_ctx
                    .DrawRoundedRectangle(&chrr, &self.brush, 1.25 * s, &self.stroke_round);
                let ncx = rx + 6.0 * s + num_r;
                let ncy = ry + ch.h * 0.5;
                self.set_color(accent_rgb, 0.96 * alpha);
                self.d2d_ctx
                    .FillEllipse(&ellipse(ncx, ncy, num_r, num_r), &self.brush);
                let idx_str = (ch.idx + 1).to_string();
                self.draw_centered_text(
                    &idx_str,
                    &fonts.hint,
                    ncx - num_r - 1.0,
                    ncy - num_r,
                    num_r * 2.0 + 2.0,
                    num_r * 2.0,
                    0xFFFFFF,
                    alpha,
                );
                let _ = ch.layout.SetMaxWidth((ch.w - num_r * 2.0 - 16.0 * s).max(16.0));
                let _ = ch.layout.SetMaxHeight(ch.h);
                self.draw_layout(
                    &ch.layout,
                    ncx + num_r + 6.0 * s,
                    ry,
                    0xF1F5F9,
                    0.98 * alpha,
                );
            }
            cur_y += chips_h;
        }

        // Voice reply footer bar on Question cards
        if footer_h > 0.0 {
            cur_y += 10.0 * s;
            self.draw_line(
                0x94A3B8,
                0.22 * alpha,
                1.0 * s,
                card_x + pad_x,
                cur_y,
                card_x + card_w - pad_x,
                cur_y,
                false,
            );
            let row_y = cur_y + 6.0 * s;
            let row_h = footer_h - 6.0 * s;
            let pulse = 0.55 + 0.45 * (now_sec * 4.2).sin();
            let dot_r = 3.75 * s;
            self.set_color(0x10B981, pulse * alpha);
            self.d2d_ctx.FillEllipse(
                &ellipse(card_x + pad_x + dot_r, row_y + row_h * 0.5, dot_r, dot_r),
                &self.brush,
            );
            let hint_text = if options.is_empty() {
                "按 Ctrl+M 语音回答  ·  或直接在助手窗口回复"
            } else {
                "按 Ctrl+M 语音说出编号或选项  ·  或直接输入回复"
            };
            if let Ok((hl, _, _)) =
                self.make_layout(hint_text, &fonts.hint, (inner_w - dot_r * 2.0 - 7.0 * s).max(40.0), row_h)
            {
                self.draw_layout(
                    &hl,
                    card_x + pad_x + dot_r * 2.0 + 7.0 * s,
                    row_y,
                    0xCBD5E1,
                    0.90 * alpha,
                );
            }
        }
    }

    unsafe fn draw_fx_layer(&self, wf: f32, hf: f32, s: f32, now_sec: f32, fx: &ActionFxState, now: Instant) {
        let Some(fonts) = self.fonts.as_ref() else {
            return;
        };

        // 0. DSH-style Cobalt glowing window takeover perimeter
        let border_a = fx.border_alpha(now);
        if border_a > 0.01 {
            self.draw_dsh_window_border(
                wf,
                hf,
                s,
                fx.border_rgb,
                border_a,
                fx.border_boost(now),
                now_sec,
            );
        }

        // 1. Per-action effects
        for item in &fx.effects {
            let total_elapsed_ms = now.saturating_duration_since(item.started_at).as_secs_f32() * 1000.0;
            let arrival_ms = if matches!(item.kind, FxKind::Drag { .. }) {
                0.0
            } else {
                fx.cursor
                    .as_ref()
                    .filter(|cur| cur.move_start == item.started_at)
                    .map(|cur| cur.move_ms)
                    .unwrap_or(0.0)
            };
            // The action cue starts when the virtual pointer reaches the
            // target.  This keeps the cursor approach and the click/type
            // feedback in one readable sequence.
            if total_elapsed_ms < arrival_ms {
                continue;
            }
            let dur = (item.duration_ms as f32).max(1.0);
            if total_elapsed_ms >= dur {
                continue;
            }
            let elapsed_ms = total_elapsed_ms - arrival_ms;
            let progress = (elapsed_ms / dur).clamp(0.0, 1.0);

            match &item.kind {
                FxKind::Session { .. } => {}
                FxKind::Move { rect, .. } => {
                    if let Some(r) = rect {
                        let ease_in = (progress / 0.65).clamp(0.0, 1.0);
                        let expand = (1.0 - ease_in) * 5.0 * s + 2.0 * s;
                        let rx = ((r[0] as f32) * wf - expand).max(1.0);
                        let ry = ((r[1] as f32) * hf - expand).max(1.0);
                        let rw = (((r[2] as f32) * wf).max(12.0) + expand * 2.0)
                            .min((wf - rx - 1.0).max(12.0));
                        let rh = (((r[3] as f32) * hf).max(12.0) + expand * 2.0)
                            .min((hf - ry - 1.0).max(12.0));
                        let rr = rrect(rx, ry, rw, rh, 8.5 * s);
                        self.set_color(item.rgb, 0.11 * ease_in);
                        self.d2d_ctx.FillRoundedRectangle(&rr, &self.brush);
                        self.set_color(item.rgb, 0.62 * ease_in);
                        self.d2d_ctx
                            .DrawRoundedRectangle(&rr, &self.brush, 2.0 * s, &self.stroke_round);
                    }
                }
                FxKind::Click { point, rect } => {
                    let cx = (point[0] as f32) * wf;
                    let cy = (point[1] as f32) * hf;
                    if let Some(r) = rect {
                        let ease_in = (elapsed_ms / 95.0).clamp(0.0, 1.0);
                        let fade_out = if progress > 0.58 {
                            1.0 - (progress - 0.58) / 0.42
                        } else {
                            1.0
                        };
                        let expand = (1.0 - ease_in) * 5.0 * s + 2.0 * s;
                        let rx = ((r[0] as f32) * wf - expand).max(1.0);
                        let ry = ((r[1] as f32) * hf - expand).max(1.0);
                        let rw = (((r[2] as f32) * wf).max(12.0) + expand * 2.0)
                            .min((wf - rx - 1.0).max(12.0));
                        let rh = (((r[3] as f32) * hf).max(12.0) + expand * 2.0)
                            .min((hf - ry - 1.0).max(12.0));
                        let rr = rrect(rx, ry, rw, rh, 8.5 * s);
                        self.set_color(item.rgb, 0.09 * fade_out);
                        self.d2d_ctx.FillRoundedRectangle(&rr, &self.brush);
                        self.set_color(item.rgb, 0.24 * fade_out);
                        self.d2d_ctx
                            .DrawRoundedRectangle(&rr, &self.brush, 7.0 * s, &self.stroke_round);
                        self.set_color(item.rgb, 0.84 * fade_out);
                        self.d2d_ctx
                            .DrawRoundedRectangle(&rr, &self.brush, 2.5 * s, &self.stroke_round);
                    }
                    // Snappy dual concentric expanding click ripples
                    for &(delay_ms, span_ms, max_r, base_a) in &[
                        (0.0_f32, 330.0_f32, 30.0_f32, 0.72_f32),
                        (70.0_f32, 380.0_f32, 44.0_f32, 0.38_f32),
                    ] {
                        if elapsed_ms >= delay_ms && elapsed_ms <= delay_ms + span_ms {
                            let t = ((elapsed_ms - delay_ms) / span_ms).clamp(0.0, 1.0);
                            let ease = 1.0 - (1.0 - t).powi(3);
                            let rr = (5.0 + ease * max_r) * s;
                            let a = base_a * (1.0 - t).powf(1.3);
                            let stroke = (2.9 - 1.5 * ease) * s;
                            self.set_color(item.rgb, a);
                            self.d2d_ctx
                                .DrawEllipse(&ellipse(cx, cy, rr, rr), &self.brush, stroke, None);
                        }
                    }
                    if elapsed_ms < 190.0 {
                        let t = elapsed_ms / 190.0;
                        let cr = (7.2 * (1.0 - t * 0.72)) * s;
                        self.set_color(item.rgb, 0.90 * (1.0 - t));
                        self.d2d_ctx
                            .FillEllipse(&ellipse(cx, cy, cr, cr), &self.brush);
                    }
                }
                FxKind::Scroll { point, down } => {
                    let fade = if progress < 0.12 {
                        progress / 0.12
                    } else if progress > 0.72 {
                        1.0 - (progress - 0.72) / 0.28
                    } else {
                        1.0
                    };
                    let px = ((point[0] as f32) * wf).clamp(24.0 * s, (wf - 24.0 * s).max(24.0 * s));
                    let cy = ((point[1] as f32) * hf).clamp(58.0 * s, (hf - 58.0 * s).max(58.0 * s));
                    let cap_w = 36.0 * s;
                    let cap_h = 86.0 * s;
                    let side_off = 44.0 * s;
                    let cx = if px + side_off + cap_w * 0.5 <= wf - 12.0 * s {
                        px + side_off
                    } else {
                        (px - side_off).max(12.0 * s + cap_w * 0.5)
                    };
                    let rx = cx - cap_w * 0.5;
                    let ry = cy - cap_h * 0.5;

                    self.draw_soft_shadow(rx, ry, cap_w, cap_h, cap_w * 0.5, s, fade, true);
                    let srr = rrect(rx, ry, cap_w, cap_h, cap_w * 0.5);
                    self.set_color(0x0B1220, 0.92 * fade);
                    self.d2d_ctx.FillRoundedRectangle(&srr, &self.brush);
                    self.set_color(item.rgb, 0.88 * fade);
                    self.d2d_ctx
                        .DrawRoundedRectangle(&srr, &self.brush, 1.8 * s, &self.stroke_round);

                    let phase = (elapsed_ms / 180.0) % 1.0;
                    let dir = if *down { 1.0_f32 } else { -1.0_f32 };
                    let chev_w = 9.0 * s;
                    let chev_h = 5.8 * s;
                    for i in 0..3 {
                        let slot = ((i as f32) / 3.0 + phase) % 1.0;
                        let y_norm = if *down { slot } else { 1.0 - slot };
                        let y = ry + 17.0 * s + y_norm * (cap_h - 34.0 * s);
                        let wave_alpha = (0.42 + 0.58 * (slot * PI).sin()) * fade;
                        let tip_y = y + dir * chev_h * 0.5;
                        let arm_y = y - dir * chev_h * 0.5;
                        let chev = [pt(cx - chev_w, arm_y), pt(cx, tip_y), pt(cx + chev_w, arm_y)];
                        self.stroke_open_polyline(&chev, item.rgb, 0.38 * wave_alpha, 5.2 * s);
                        self.stroke_open_polyline(&chev, 0x67E8F9, wave_alpha, 2.7 * s);
                    }
                    let lbl = item
                        .label
                        .as_deref()
                        .unwrap_or(if *down { "向下翻页" } else { "向上翻页" });
                    self.draw_pill_label_alpha(wf, hf, s, cx, ry, true, lbl, item.rgb, fade);
                }
                FxKind::Drag { from, to, move_ms } => {
                    let move_dur = (*move_ms as f32).max(100.0);
                    let raw_t = (elapsed_ms / move_dur).clamp(0.0, 1.0);
                    let t = raw_t * raw_t * (3.0 - 2.0 * raw_t);
                    let fade = if progress > 0.72 {
                        1.0 - (progress - 0.72) / 0.28
                    } else {
                        1.0
                    };
                    let x0 = (from[0] as f32) * wf;
                    let y0 = (from[1] as f32) * hf;
                    let x1 = (to[0] as f32) * wf;
                    let y1 = (to[1] as f32) * hf;
                    let tx = x0 + (x1 - x0) * t;
                    let ty = y0 + (y1 - y0) * t;

                    let tr = 8.5 * s;
                    let head_len = 13.0 * s;
                    let full_dist = (x1 - x0).hypot(y1 - y0);
                    let angle = (y1 - y0).atan2(x1 - x0);
                    let dash_stop_dist = (full_dist - (tr + head_len + 2.0 * s)).max(0.0);
                    let cur_dist = (tx - x0).hypot(ty - y0);
                    if dash_stop_dist > cur_dist + 4.0 * s {
                        let gx = x0 + angle.cos() * dash_stop_dist;
                        let gy = y0 + angle.sin() * dash_stop_dist;
                        self.draw_line(item.rgb, 0.48 * fade, 2.2 * s, tx, ty, gx, gy, true);
                    }
                    self.draw_line(item.rgb, 0.30 * fade, 8.0 * s, x0, y0, tx, ty, false);
                    self.draw_line(item.rgb, 0.98 * fade, 3.4 * s, x0, y0, tx, ty, false);

                    let ar = 6.0 * s;
                    self.set_color(item.rgb, 0.97 * fade);
                    self.d2d_ctx
                        .FillEllipse(&ellipse(x0, y0, ar, ar), &self.brush);
                    self.set_color(0xFFFFFF, 0.96 * fade);
                    self.d2d_ctx
                        .DrawEllipse(&ellipse(x0, y0, ar, ar), &self.brush, 1.8 * s, None);
                    let hr = 4.2 * s;
                    self.set_color(item.rgb, 0.96 * fade);
                    self.d2d_ctx
                        .FillEllipse(&ellipse(tx, ty, hr, hr), &self.brush);

                    self.set_color(item.rgb, 0.84 * fade);
                    self.d2d_ctx
                        .DrawEllipse(&ellipse(x1, y1, tr, tr), &self.brush, 2.0 * s, None);
                    if full_dist > 22.0 * s {
                        let tip_x = x1 - angle.cos() * (tr + 2.0 * s);
                        let tip_y = y1 - angle.sin() * (tr + 2.0 * s);
                        let spread = 0.46_f32;
                        let tri = [
                            pt(tip_x, tip_y),
                            pt(
                                tip_x - head_len * (angle - spread).cos(),
                                tip_y - head_len * (angle - spread).sin(),
                            ),
                            pt(
                                tip_x - head_len * (angle + spread).cos(),
                                tip_y - head_len * (angle + spread).sin(),
                            ),
                        ];
                        self.fill_polygon(&tri, item.rgb, 0.93 * fade);
                    }
                }
                FxKind::Type { point, rect, char_count } => {
                    let fade = if progress < 0.09 {
                        progress / 0.09
                    } else if progress > 0.78 {
                        1.0 - (progress - 0.78) / 0.22
                    } else {
                        1.0
                    };
                    if let Some(r) = rect {
                        let pad = 2.0 * s;
                        let rx = ((r[0] as f32) * wf - pad).max(1.0);
                        let ry = ((r[1] as f32) * hf - pad).max(1.0);
                        let rw = (((r[2] as f32) * wf).max(16.0) + pad * 2.0)
                            .min((wf - rx - 1.0).max(16.0));
                        let rh = (((r[3] as f32) * hf).max(16.0) + pad * 2.0)
                            .min((hf - ry - 1.0).max(16.0));
                        let trr = rrect(rx, ry, rw, rh, 7.5 * s);
                        self.set_color(item.rgb, 0.12 * fade);
                        self.d2d_ctx.FillRoundedRectangle(&trr, &self.brush);
                        self.set_color(item.rgb, 0.30 * fade);
                        self.d2d_ctx
                            .DrawRoundedRectangle(&trr, &self.brush, 6.5 * s, &self.stroke_round);
                        self.set_color(item.rgb, 0.96 * fade);
                        self.d2d_ctx
                            .DrawRoundedRectangle(&trr, &self.brush, 2.4 * s, &self.stroke_round);
                    }
                    let blink = (elapsed_ms % 520.0) < 340.0;
                    let caret = if blink { "│" } else { " " };
                    let bubble = if let Some(count) = char_count {
                        format!("输入 {count} 个字符{caret}")
                    } else {
                        format!("输入文字{caret}")
                    };
                    let (ax, ay) = if let Some(r) = rect {
                        (((r[0] + r[2] * 0.5) as f32) * wf, (r[1] as f32) * hf)
                    } else if let Some([nx, ny]) = *point {
                        ((nx as f32) * wf, (ny as f32) * hf)
                    } else {
                        (wf * 0.5, hf - 56.0 * s)
                    };
                    self.draw_pill_label_alpha(wf, hf, s, ax, ay, true, &bubble, item.rgb, fade);
                }
                FxKind::Key { key_text, point } => {
                    let pop = if progress < 0.12 {
                        let t = progress / 0.12;
                        0.88 + 0.12 * (1.0 - (1.0 - t).powi(3))
                    } else {
                        1.0
                    };
                    let fade = if progress < 0.10 {
                        progress / 0.10
                    } else if progress > 0.72 {
                        1.0 - (progress - 0.72) / 0.28
                    } else {
                        1.0
                    };
                    let Ok((layout, tw, th)) =
                        self.make_layout(key_text, &fonts.key, wf * 0.5, 48.0 * s)
                    else {
                        continue;
                    };
                    let kw = ((tw + 28.0 * s).max(52.0 * s)) * pop;
                    let kh = ((th + 15.0 * s).max(36.0 * s)) * pop;
                    let (cx, cy) = match *point {
                        Some([nx, ny]) => ((nx as f32) * wf, ((ny as f32) * hf - 36.0 * s).max(36.0 * s)),
                        None => (wf * 0.5, (hf - 64.0 * s).max(40.0 * s)),
                    };
                    let kx = (cx - kw * 0.5).clamp(12.0 * s, (wf - kw - 12.0 * s).max(12.0 * s));
                    let ky = (cy - kh * 0.5).clamp(12.0 * s, (hf - kh - 12.0 * s).max(12.0 * s));
                    let r = 9.0 * s;

                    self.set_color(0x020617, 0.72 * fade);
                    self.d2d_ctx
                        .FillRoundedRectangle(&rrect(kx, ky + 4.0 * s, kw, kh, r), &self.brush);
                    let face = rrect(kx, ky, kw, kh, r);
                    self.set_color(0x111827, 0.96 * fade);
                    self.d2d_ctx.FillRoundedRectangle(&face, &self.brush);
                    self.set_color(item.rgb, 0.91 * fade);
                    self.d2d_ctx
                        .DrawRoundedRectangle(&face, &self.brush, 2.0 * s, &self.stroke_round);
                    let _ = layout.SetMaxWidth(kw);
                    let _ = layout.SetMaxHeight(kh);
                    self.draw_layout(&layout, kx, ky, 0xF8FAFC, fade);
                }
                FxKind::Banner { text } => {
                    let fade = if progress < 0.10 {
                        progress / 0.10
                    } else if progress > 0.78 {
                        1.0 - (progress - 0.78) / 0.22
                    } else {
                        1.0
                    };
                    let slide = (1.0 - (progress / 0.12).clamp(0.0, 1.0)) * 8.0 * s;
                    let Ok((layout, tw, th)) =
                        self.make_layout(text, &fonts.pill, wf * 0.45, 36.0 * s)
                    else {
                        continue;
                    };
                    let pad_l = 12.0 * s;
                    let pad_r = 13.0 * s;
                    let dot_r = 3.75 * s;
                    let bw = (pad_l + dot_r * 2.0 + 8.0 * s + tw + pad_r)
                        .min((wf - 28.0 * s).max(80.0));
                    let bh = (th + 11.0 * s).max(28.0 * s);
                    let bx = (wf - bw - 14.0 * s).max(12.0 * s);
                    let by = 12.0 * s - slide;
                    self.draw_soft_shadow(bx, by, bw, bh, bh * 0.46, s, fade, true);
                    let brr = rrect(bx, by, bw, bh, bh * 0.46);
                    self.set_color(0x0B1220, 0.93 * fade);
                    self.d2d_ctx.FillRoundedRectangle(&brr, &self.brush);
                    self.set_color(item.rgb, 0.80 * fade);
                    self.d2d_ctx
                        .DrawRoundedRectangle(&brr, &self.brush, 1.5 * s, &self.stroke_round);
                    let pulse = 0.55 + 0.45 * (now_sec * 5.0).sin();
                    self.set_color(item.rgb, pulse * fade);
                    self.d2d_ctx.FillEllipse(
                        &ellipse(bx + pad_l + dot_r, by + bh * 0.5, dot_r, dot_r),
                        &self.brush,
                    );
                    let _ = layout.SetMaxWidth((bw - pad_l - dot_r * 2.0 - 8.0 * s - pad_r + 6.0).max(20.0));
                    let _ = layout.SetMaxHeight(bh);
                    self.draw_layout(
                        &layout,
                        bx + pad_l + dot_r * 2.0 + 8.0 * s,
                        by,
                        0xF8FAFC,
                        0.99 * fade,
                    );
                }
            }
        }

        // 2. Persistent 240Hz curved Bézier virtual cursor + GPU gradient comet ribbon + floating intent pill
        if let Some(ref cur) = fx.cursor {
            let alpha = cur.alpha_at(now, fx.session_active, fx.session_fade_start);
            if alpha > 0.02 {
                let pos = cur.pos_at(now);
                let cx = (pos[0] as f32) * wf;
                let cy = (pos[1] as f32) * hf;
                let has_active_drag = fx
                    .effects
                    .iter()
                    .any(|e| matches!(e.kind, FxKind::Drag { .. }));
                let has_active_scroll = fx
                    .effects
                    .iter()
                    .any(|e| matches!(e.kind, FxKind::Scroll { .. }));

                // Seamless GPU linear-gradient curved comet ribbon (zero vertex beading at any Hz)
                if !has_active_drag {
                    let trail = cur.trail_points(now, 145.0, 12);
                    if trail.len() >= 2 {
                        let raw: Vec<(f32, f32)> = trail
                            .iter()
                            .map(|p| ((p[0] as f32) * wf, (p[1] as f32) * hf))
                            .collect();
                        let n = raw.len();
                        let total_len = (raw[n - 1].0 - raw[0].0).hypot(raw[n - 1].1 - raw[0].1);
                        if total_len > 3.0 {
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
                                let half_w = (0.35 + 2.4 * t) * s;
                                left.push(pt(raw[i].0 + nx * half_w, raw[i].1 + ny * half_w));
                                right.push(pt(raw[i].0 - nx * half_w, raw[i].1 - ny * half_w));
                            }
                            let mut poly = Vec::with_capacity(n * 2);
                            poly.extend_from_slice(&left);
                            for p in right.into_iter().rev() {
                                poly.push(p);
                            }
                            let stops_arr = [
                                D2D1_GRADIENT_STOP {
                                    position: 0.0,
                                    color: color_f(cur.rgb, 0.0),
                                },
                                D2D1_GRADIENT_STOP {
                                    position: 1.0,
                                    color: color_f(cur.rgb, 0.52 * alpha),
                                },
                            ];
                            if let Ok(sc) = ID2D1RenderTarget::CreateGradientStopCollection(
                                &self.d2d_ctx,
                                &stops_arr,
                                D2D1_GAMMA_2_2,
                                D2D1_EXTEND_MODE_CLAMP,
                            ) {
                                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                                    startPoint: pt(raw[0].0, raw[0].1),
                                    endPoint: pt(raw[n - 1].0, raw[n - 1].1),
                                };
                                if let Ok(lgb) =
                                    self.d2d_ctx.CreateLinearGradientBrush(&props, None, &sc)
                                {
                                    if let Ok(path) = self.d2d_factory.CreatePathGeometry() {
                                        if let Ok(sink) = path.Open() {
                                            sink.BeginFigure(poly[0], D2D1_FIGURE_BEGIN_FILLED);
                                            sink.AddLines(&poly[1..]);
                                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                                            if sink.Close().is_ok() {
                                                self.d2d_ctx.FillGeometry(&path, &lgb, None);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Soft glowing ring under cursor tip (subtle breathing halo when thinking/resting)
                if !has_active_drag && !has_active_scroll {
                    let resting = cur.raw_progress(now) >= 0.99;
                    let pulse = if resting && fx.session_thinking {
                        0.5 + 0.5 * (now_sec * 3.4).sin()
                    } else {
                        0.0
                    };
                    let ring_r = (8.5 + pulse * 3.2) * s;
                    let ring_a = if resting && fx.session_thinking {
                        (0.32 + 0.34 * (1.0 - pulse * 0.4)) * alpha
                    } else {
                        0.60 * alpha
                    };
                    self.set_color(cur.rgb, ring_a);
                    self.d2d_ctx
                        .DrawEllipse(&ellipse(cx, cy, ring_r, ring_r), &self.brush, 1.8 * s, None);
                }

                // Crisp DSH-style pointer silhouette with fast press-down bounce
                let pscale = s * cur.press_scale(now);
                let sz = 21.0 * pscale;
                let pointer = [
                    pt(cx, cy),
                    pt(cx + sz * 0.14, cy + sz * 0.94),
                    pt(cx + sz * 0.40, cy + sz * 0.68),
                    pt(cx + sz * 0.62, cy + sz * 0.96),
                    pt(cx + sz * 0.74, cy + sz * 0.87),
                    pt(cx + sz * 0.54, cy + sz * 0.58),
                    pt(cx + sz * 0.88, cy + sz * 0.54),
                ];
                self.stroke_polygon(&pointer, cur.rgb, 0.62 * alpha, 5.0 * pscale);
                self.stroke_polygon(&pointer, 0x0B1220, 0.96 * alpha, 2.3 * pscale);
                self.fill_polygon(&pointer, 0xFFFFFF, alpha);

                if let Some(ref lbl) = cur.label {
                    let lbl_alpha = alpha * cur.label_alpha_at(now);
                    if !cur.suppress_pill && lbl_alpha > 0.02 {
                        let (pill_x, pill_y) = if let Some(r) = cur.target_rect {
                            let rx = (r[0] as f32) * wf;
                            let rw = ((r[2] as f32) * wf).max(12.0);
                            let rb = ((r[1] + r[3]) as f32) * hf + 6.0 * s;
                            (rx + rw * 0.5, rb.max(cy + 24.0 * s))
                        } else {
                            (cx + 22.0 * s, cy + 20.0 * s)
                        };
                        self.draw_pill_label_alpha(wf, hf, s, pill_x, pill_y, false, lbl, cur.rgb, lbl_alpha);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_scene(
        &mut self,
        w: i32,
        h: i32,
        dpi: u32,
        marks: &[Mark],
        applied_at: Instant,
        fx: &ActionFxState,
        now: Instant,
    ) -> Result<()> {
        let dpi_scale = if dpi >= 72 { (dpi as f32) / 96.0 } else { 1.0 };
        let size_scale = (w.min(h) as f32) / 720.0;
        let s = dpi_scale.max(size_scale * 0.85).clamp(0.85, 2.2);
        self.ensure_fonts(s)?;

        let wf = w as f32;
        let hf = h as f32;
        let now_sec = (now.saturating_duration_since(applied_at).as_secs_f32()) % 600.0;
        let card_entrance =
            (now.saturating_duration_since(applied_at).as_secs_f32() * 1000.0 / 150.0).clamp(0.0, 1.0);
        let card_ease = 1.0 - (1.0 - card_entrance).powi(3);

        self.d2d_ctx.BeginDraw();
        self.d2d_ctx.Clear(Some(&color_f(0x000000, 0.0)));

        if !marks.is_empty() || fx.has_active(now) {
            // Pass 1: Spotlight backdrop with exact GPU geometry exclusion
            let spotlights: Vec<[f64; 4]> = marks
                .iter()
                .filter_map(|m| match m.kind {
                    MarkKind::Spotlight { rect } => Some(rect),
                    _ => None,
                })
                .collect();
            if !spotlights.is_empty() {
                if let Ok(full_rect) = self.d2d_factory.CreateRectangleGeometry(&rect_f(0.0, 0.0, wf, hf)) {
                    let mut current: ID2D1Geometry = full_rect.cast()?;
                    for rect in spotlights {
                        let pad = 7.5 * s;
                        let x = ((rect[0] as f32) * wf - pad).max(1.0);
                        let y = ((rect[1] as f32) * hf - pad).max(1.0);
                        let rw = (((rect[2] as f32) * wf).max(8.0) + pad * 2.0)
                            .min((wf - x - 1.0).max(8.0));
                        let rh = (((rect[3] as f32) * hf).max(8.0) + pad * 2.0)
                            .min((hf - y - 1.0).max(8.0));
                        if let Ok(cut) = self
                            .d2d_factory
                            .CreateRoundedRectangleGeometry(&rrect(x, y, rw, rh, 13.0 * s))
                        {
                            if let Ok(next_path) = self.d2d_factory.CreatePathGeometry() {
                                if let Ok(sink) = next_path.Open() {
                                    if current
                                        .CombineWithGeometry(
                                            &cut,
                                            D2D1_COMBINE_MODE_EXCLUDE,
                                            None,
                                            0.25,
                                            &sink,
                                        )
                                        .is_ok()
                                        && sink.Close().is_ok()
                                    {
                                        current = next_path.cast()?;
                                    }
                                }
                            }
                        }
                    }
                    self.set_color(0x070B16, 0.44);
                    self.d2d_ctx.FillGeometry(&current, &self.brush, None);
                }
            }

            // Pass 2: Spatial marks
            for m in marks {
                match m.kind {
                    MarkKind::Box { rect, fill } => self.draw_rect_mark(wf, hf, s, rect, fill, false, m),
                    MarkKind::Spotlight { rect } => self.draw_rect_mark(wf, hf, s, rect, false, true, m),
                    MarkKind::Circle { point, radius } => {
                        let cx = (point[0] as f32) * wf;
                        let cy = (point[1] as f32) * hf;
                        let r = ((radius as f32) * wf.min(hf)).max(10.0 * s);
                        self.set_color(m.rgb, 0.11);
                        self.d2d_ctx.FillEllipse(&ellipse(cx, cy, r, r), &self.brush);
                        self.set_color(m.rgb, 0.34);
                        self.d2d_ctx.DrawEllipse(&ellipse(cx, cy, r, r), &self.brush, 8.0 * s, None);
                        self.set_color(m.rgb, 0.97);
                        self.d2d_ctx.DrawEllipse(&ellipse(cx, cy, r, r), &self.brush, 3.0 * s, None);
                        if let Some(badge) = &m.badge {
                            self.draw_badge(s, cx + r * 0.72, cy - r * 0.72, badge, m.rgb, 1.0);
                        }
                        if let Some(label) = &m.label {
                            self.draw_pill_label_alpha(wf, hf, s, cx, cy - r, true, label, m.rgb, 1.0);
                        }
                    }
                    MarkKind::Arrow { from, to } => {
                        let x0 = (from[0] as f32) * wf;
                        let y0 = (from[1] as f32) * hf;
                        let x1 = (to[0] as f32) * wf;
                        let y1 = (to[1] as f32) * hf;
                        let angle = (y1 - y0).atan2(x1 - x0);
                        let head_len = (16.0 * s).clamp(13.0, 28.0);
                        let sx1 = x1 - angle.cos() * (head_len * 0.72);
                        let sy1 = y1 - angle.sin() * (head_len * 0.72);
                        self.draw_line(0x0B1120, 0.55, 7.5 * s, x0, y0, sx1, sy1, false);
                        self.draw_line(m.rgb, 0.99, 3.8 * s, x0, y0, sx1, sy1, false);
                        let spread = 0.48_f32;
                        let tri = [
                            pt(x1, y1),
                            pt(x1 - head_len * (angle - spread).cos(), y1 - head_len * (angle - spread).sin()),
                            pt(x1 - head_len * (angle + spread).cos(), y1 - head_len * (angle + spread).sin()),
                        ];
                        self.stroke_polygon(&tri, 0x0B1120, 0.58, 3.5 * s);
                        self.fill_polygon(&tri, m.rgb, 1.0);
                        if let Some(label) = &m.label {
                            let ax = x0 - angle.cos() * (8.0 * s);
                            let ay = y0 - angle.sin() * (8.0 * s);
                            self.draw_pill_label_alpha(wf, hf, s, ax, ay, y0 < y1, label, m.rgb, 1.0);
                        }
                    }
                    MarkKind::Pin { point } => {
                        let cx = (point[0] as f32) * wf;
                        let cy = (point[1] as f32) * hf;
                        let badge = m.badge.as_deref().unwrap_or("1");
                        let rr = 18.0 * s;
                        self.set_color(m.rgb, 0.45);
                        self.d2d_ctx.DrawEllipse(&ellipse(cx, cy, rr, rr), &self.brush, 2.0 * s, None);
                        self.draw_badge(s, cx, cy, badge, m.rgb, 1.12);
                        if let Some(label) = &m.label {
                            self.draw_pill_label_alpha(wf, hf, s, cx, cy - 16.0 * s, true, label, m.rgb, 1.0);
                        }
                    }
                    MarkKind::Callout { point } => {
                        let cx = (point[0] as f32) * wf;
                        let cy = (point[1] as f32) * hf;
                        let r = 5.0 * s;
                        self.set_color(m.rgb, 0.96);
                        self.d2d_ctx.FillEllipse(&ellipse(cx, cy, r, r), &self.brush);
                        if let Some(label) = &m.label {
                            self.draw_pill_label_alpha(wf, hf, s, cx, cy - 4.0 * s, true, label, m.rgb, 1.0);
                        }
                    }
                    MarkKind::Pulse { point } => {
                        let cx = (point[0] as f32) * wf;
                        let cy = (point[1] as f32) * hf;
                        let wave = (now_sec * 1.6) % 1.0;
                        for &(off, max_mul, base_a, stroke) in &[
                            (0.0_f32, 26.0_f32, 0.64_f32, 2.4_f32),
                            (0.45_f32, 26.0_f32, 0.48_f32, 2.0_f32),
                        ] {
                            let t = (wave + off) % 1.0;
                            let r = (7.0 + t * max_mul) * s;
                            self.set_color(m.rgb, base_a * (1.0 - t));
                            self.d2d_ctx
                                .DrawEllipse(&ellipse(cx, cy, r, r), &self.brush, stroke * s, None);
                        }
                        self.set_color(m.rgb, 0.96);
                        self.d2d_ctx
                            .FillEllipse(&ellipse(cx, cy, 5.0 * s, 5.0 * s), &self.brush);
                        let ps = 15.0 * s;
                        let px = cx + 2.0 * s;
                        let py = cy + 2.0 * s;
                        let pointer = [
                            pt(px, py),
                            pt(px + ps * 0.22, py + ps * 0.92),
                            pt(px + ps * 0.45, py + ps * 0.62),
                            pt(px + ps * 0.85, py + ps * 0.52),
                        ];
                        self.stroke_polygon(&pointer, 0x0F172A, 0.88, 2.4 * s);
                        self.fill_polygon(&pointer, 0xFFFFFF, 0.98);
                        if let Some(label) = &m.label {
                            self.draw_pill_label_alpha(wf, hf, s, cx, cy - 22.0 * s, true, label, m.rgb, 1.0);
                        }
                    }
                    MarkKind::Reply { .. } | MarkKind::Question { .. } => {}
                }
            }

            // Pass 3: Skydive Reply & Question cards
            for m in marks {
                match &m.kind {
                    MarkKind::Reply {
                        point,
                        title,
                        options,
                        position,
                    } => {
                        self.draw_skydive_card(
                            wf,
                            hf,
                            s,
                            now_sec,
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
                        self.draw_skydive_card(
                            wf,
                            hf,
                            s,
                            now_sec,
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

            // Pass 4: DSH Cobalt border + 240Hz action FX
            if fx.has_active(now) {
                self.draw_fx_layer(wf, hf, s, now_sec, fx, now);
            }
        }

        self.d2d_ctx.EndDraw(None, None)?;
        Ok(())
    }

    /// Offscreen GPU render to premultiplied BGRA32 slice (used by unit tests, benchmarks & visual audits).
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn render_offscreen_pargb(
        &mut self,
        w: i32,
        h: i32,
        dpi: u32,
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

        let rt_desc = D3D11_TEXTURE2D_DESC {
            Width: w as u32,
            Height: h as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..Default::default()
        };
        let mut rt_tex = None;
        self.d3d_dev.CreateTexture2D(&rt_desc, None, Some(&mut rt_tex))?;
        let rt_tex = rt_tex.unwrap();
        let surf: IDXGISurface = rt_tex.cast()?;
        let bmp_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let bmp = self.d2d_ctx.CreateBitmapFromDxgiSurface(&surf, Some(&bmp_props))?;
        self.d2d_ctx.SetTarget(&bmp);
        let draw_res = self.draw_scene(w, h, dpi, marks, applied_at, fx, now);
        self.d2d_ctx.SetTarget(None);
        draw_res?;

        let stg_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..rt_desc
        };
        let mut stg_tex = None;
        self.d3d_dev.CreateTexture2D(&stg_desc, None, Some(&mut stg_tex))?;
        let stg_tex = stg_tex.unwrap();
        self.d3d_ctx.CopyResource(&stg_tex, &rt_tex);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.d3d_ctx.Map(&stg_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let row_bytes = (w as usize) * 4;
        let pitch = mapped.RowPitch as usize;
        let src = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * (h as usize));
        for y in 0..(h as usize) {
            pixels[y * row_bytes..(y + 1) * row_bytes]
                .copy_from_slice(&src[y * pitch..y * pitch + row_bytes]);
        }
        self.d3d_ctx.Unmap(&stg_tex, 0);
        Ok(())
    }
}

struct SwapSurface {
    _dcomp_dev: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    swap_chain: IDXGISwapChain1,
    waitable: HANDLE,
    target_bmp: Option<ID2D1Bitmap1>,
    w: i32,
    h: i32,
}

impl SwapSurface {
    unsafe fn new(renderer: &GpuRenderer, hwnd: HWND, w: i32, h: i32) -> Result<Self> {
        let w = w.clamp(1, MAX_DIM);
        let h = h.clamp(1, MAX_DIM);
        let adapter = renderer.dxgi_dev.GetAdapter()?;
        let factory: IDXGIFactory2 = adapter.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w as u32,
            Height: h as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
        };
        let swap_chain = factory.CreateSwapChainForComposition(&renderer.dxgi_dev, &desc, None)?;
        let sc2: IDXGISwapChain2 = swap_chain.cast()?;
        sc2.SetMaximumFrameLatency(1)?;
        let waitable = sc2.GetFrameLatencyWaitableObject();

        let dcomp_dev: IDCompositionDevice = DCompositionCreateDevice(&renderer.dxgi_dev)?;
        let dcomp_target = dcomp_dev.CreateTargetForHwnd(hwnd, true)?;
        let dcomp_visual = dcomp_dev.CreateVisual()?;
        dcomp_visual.SetContent(&swap_chain)?;
        dcomp_target.SetRoot(&dcomp_visual)?;
        dcomp_dev.Commit()?;

        let mut surf = Self {
            _dcomp_dev: dcomp_dev,
            _dcomp_target: dcomp_target,
            _dcomp_visual: dcomp_visual,
            swap_chain,
            waitable,
            target_bmp: None,
            w,
            h,
        };
        surf.bind_backbuffer(renderer)?;
        Ok(surf)
    }

    unsafe fn bind_backbuffer(&mut self, renderer: &GpuRenderer) -> Result<()> {
        let back: IDXGISurface = self.swap_chain.GetBuffer(0)?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let bmp = renderer
            .d2d_ctx
            .CreateBitmapFromDxgiSurface(&back, Some(&props))?;
        renderer.d2d_ctx.SetTarget(&bmp);
        self.target_bmp = Some(bmp);
        Ok(())
    }

    unsafe fn resize(&mut self, renderer: &GpuRenderer, w: i32, h: i32) -> Result<()> {
        let w = w.clamp(1, MAX_DIM);
        let h = h.clamp(1, MAX_DIM);
        if self.w == w && self.h == h && self.target_bmp.is_some() {
            return Ok(());
        }
        renderer.d2d_ctx.SetTarget(None);
        self.target_bmp = None;
        self.swap_chain.ResizeBuffers(
            2,
            w as u32,
            h as u32,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
        )?;
        self.w = w;
        self.h = h;
        self.bind_backbuffer(renderer)?;
        Ok(())
    }
}

impl Drop for SwapSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.waitable.is_invalid() {
                let _ = CloseHandle(self.waitable);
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
    can_present: bool,
    renderer: GpuRenderer,
    swap: Option<SwapSurface>,
    active_count: Arc<AtomicUsize>,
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

fn marks_need_animation(state: &OverlayState, now: Instant) -> bool {
    if state.marks.is_empty() {
        return false;
    }
    let has_card = state
        .marks
        .iter()
        .any(|m| matches!(m.kind, MarkKind::Reply { .. } | MarkKind::Question { .. }));
    if has_card && now.saturating_duration_since(state.applied_at).as_millis() < 200 {
        return true;
    }
    state.marks.iter().any(|m| {
        matches!(
            m.kind,
            MarkKind::Pulse { .. } | MarkKind::Question { .. } | MarkKind::Reply { point: Some(_), .. }
        )
    })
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitMode {
    Idle,
    StaticTrack,
    VsyncAnimating,
}

unsafe fn sync_window(hwnd: HWND, ctx: &mut WindowCtx) -> WaitMode {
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

    let has_marks = !ctx.state.marks.is_empty();
    let has_content = has_marks || has_fx;
    let animating = has_fx || marks_need_animation(&ctx.state, now);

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
            if let Some(ref swap) = ctx.swap {
                // Present one clean transparent frame before hiding so re-showing never flashes old pixels.
                ctx.renderer.d2d_ctx.BeginDraw();
                ctx.renderer.d2d_ctx.Clear(Some(&color_f(0x000000, 0.0)));
                let _ = ctx.renderer.d2d_ctx.EndDraw(None, None);
                let _ = swap.swap_chain.Present(0, DXGI_PRESENT(0));
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
            ctx.visible = false;
        }
        ctx.bounds = None;
        ctx.dirty = false;
        return if has_content {
            WaitMode::StaticTrack
        } else {
            WaitMode::Idle
        };
    };

    // Action FX must NEVER enter WGC capture; only explicit captureVisible marks enable capture.
    let want_capture_visible = has_marks && ctx.state.capture_visible && !has_fx;
    if ctx.affinity_visible != want_capture_visible && set_affinity(hwnd, want_capture_visible) {
        ctx.affinity_visible = want_capture_visible;
    }

    let prev_bounds = ctx.bounds;
    let size_changed = prev_bounds.is_none_or(|b| b[2] != bounds[2] || b[3] != bounds[3]);
    let pos_changed = prev_bounds.is_none_or(|b| b[0] != bounds[0] || b[1] != bounds[1]);
    let (insert_after, z_changed) = target_insert_after(hwnd, ctx.source);
    let need_render = ctx.dirty || animating || size_changed || !ctx.visible;

    if need_render {
        // Ensure SwapSurface exists before checking frame latency pacing.
        if ctx.swap.is_none() {
            match SwapSurface::new(&ctx.renderer, hwnd, bounds[2], bounds[3]) {
                Ok(s) => {
                    ctx.swap = Some(s);
                    ctx.can_present = false; // waitable handle starts signaled (count=1)
                }
                Err(_) => {
                    ctx.dirty = true;
                    return WaitMode::StaticTrack;
                }
            }
        }
        if !ctx.can_present {
            // Wait for exact monitor VSync without blocking the Win32 message queue.
            return WaitMode::VsyncAnimating;
        }

        let resize_ok = ctx
            .swap
            .as_mut()
            .unwrap()
            .resize(&ctx.renderer, bounds[2], bounds[3]);
        if resize_ok.is_ok() {
            let dpi = GetDpiForWindow(hwnd);
            if ctx
                .renderer
                .draw_scene(
                    bounds[2],
                    bounds[3],
                    dpi,
                    &ctx.state.marks,
                    ctx.state.applied_at,
                    &ctx.fx,
                    now,
                )
                .is_ok()
            {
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
                // Sync interval 1 locks natively to monitor refresh rate (60/120/144/240/360Hz).
                let present_hr = ctx
                    .swap
                    .as_ref()
                    .unwrap()
                    .swap_chain
                    .Present(1, DXGI_PRESENT(0));
                if present_hr.is_ok() {
                    ctx.can_present = false;
                    ctx.bounds = Some(bounds);
                    ctx.visible = true;
                    ctx.dirty = false;
                } else {
                    // Device lost or resize race: drop swapchain to recreate cleanly next tick.
                    ctx.renderer.d2d_ctx.SetTarget(None);
                    ctx.swap = None;
                    ctx.dirty = true;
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

    if animating || ctx.dirty {
        WaitMode::VsyncAnimating
    } else {
        WaitMode::StaticTrack
    }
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
        WM_SHUTDOWN => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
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
            let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let renderer = match GpuRenderer::new() {
                Ok(r) => r,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    if com_ok {
                        CoUninitialize();
                    }
                    return;
                }
            };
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
            let mut ex_style = WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE;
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
                let _ = ready_tx.send(Err(anyhow!("overlay_window_failed")));
                if com_ok {
                    CoUninitialize();
                }
                return;
            };
            let _ = set_affinity(hwnd, false);

            let mut ctx = WindowCtx {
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
                can_present: false,
                renderer,
                swap: None,
                active_count: count_c,
            };

            if ready_tx.send(Ok(hwnd.0 as isize)).is_err() {
                let _ = DestroyWindow(hwnd);
                if com_ok {
                    CoUninitialize();
                }
                return;
            }

            // Native-refresh VSync event loop:
            // - Idle: blocks on QS_ALLINPUT (INFINITE -> 0% CPU)
            // - Static marks: tracks target window geometry every 50ms
            // - Animating: waits on DXGI frame latency waitable handle -> locks natively to 60/144/240/360Hz!
            let mut msg = MSG::default();
            let mut mode = WaitMode::Idle;
            'pump: loop {
                let wait_res = match mode {
                    WaitMode::VsyncAnimating if !ctx.can_present => {
                        if let Some(ref sw) = ctx.swap {
                            let handles = [sw.waitable];
                            MsgWaitForMultipleObjectsEx(
                                Some(&handles),
                                20,
                                QS_ALLINPUT,
                                MSG_WAIT_FOR_MULTIPLE_OBJECTS_EX_FLAGS(0),
                            )
                        } else {
                            MsgWaitForMultipleObjectsEx(
                                None,
                                8,
                                QS_ALLINPUT,
                                MSG_WAIT_FOR_MULTIPLE_OBJECTS_EX_FLAGS(0),
                            )
                        }
                    }
                    WaitMode::VsyncAnimating => WAIT_OBJECT_0,
                    WaitMode::StaticTrack => MsgWaitForMultipleObjectsEx(
                        None,
                        50,
                        QS_ALLINPUT,
                        MSG_WAIT_FOR_MULTIPLE_OBJECTS_EX_FLAGS(0),
                    ),
                    WaitMode::Idle => MsgWaitForMultipleObjectsEx(
                        None,
                        INFINITE,
                        QS_ALLINPUT,
                        MSG_WAIT_FOR_MULTIPLE_OBJECTS_EX_FLAGS(0),
                    ),
                };

                if mode == WaitMode::VsyncAnimating && !ctx.can_present && wait_res == WAIT_OBJECT_0 {
                    ctx.can_present = true;
                }

                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        break 'pump;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let (should_destroy, _) = drain_commands(&mut ctx);
                if should_destroy {
                    let _ = DestroyWindow(hwnd);
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        if msg.message == WM_QUIT {
                            break;
                        }
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    break 'pump;
                }

                mode = sync_window(hwnd, &mut ctx);
            }

            ctx.renderer.d2d_ctx.SetTarget(None);
            ctx.swap = None;
            drop(ctx);
            if com_ok {
                CoUninitialize();
            }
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
        assert_eq!(parse_color(Some("cobalt"), 0), 0x3B82F6);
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
    fn parse_fx_events_and_curved_arc_cursor() {
        let click = parse_fx_event(&json!({"kind": "click", "rect": [0.2, 0.3, 0.1, 0.05], "label": "点击 · 保存"})).unwrap();
        assert!(matches!(click.kind, FxKind::Click { rect: Some(_), .. }));
        let scroll = parse_fx_event(&json!({"kind": "scroll", "delta": 400})).unwrap();
        assert!(matches!(scroll.kind, FxKind::Scroll { down: true, .. }));
        let scroll_up = parse_fx_event(&json!({"kind": "scroll", "delta": -400})).unwrap();
        assert!(matches!(scroll_up.kind, FxKind::Scroll { down: false, .. }));
        let drag = parse_fx_event(&json!({"kind": "drag", "x": 0.1, "y": 0.2, "toX": 0.6, "toY": 0.7, "moveMs": 320})).unwrap();
        assert!(matches!(drag.kind, FxKind::Drag { move_ms: 320, .. }));
        for kind in ["type", "set"] {
            let typed = parse_fx_event(&json!({"kind": kind, "text": "KEY-7781", "label": "secret", "charCount": "8"})).unwrap();
            assert!(typed.label.is_none());
            assert!(matches!(typed.kind, FxKind::Type { char_count: None, .. }));
        }
        let counted = parse_fx_event(&json!({"kind":"type","charCount":8,"text":"secret"})).unwrap();
        assert!(matches!(counted.kind, FxKind::Type { char_count: Some(8), .. }));
        for (key, expected) in [("7", "•"), ("字", "•"), ("Ctrl + A", "Ctrl + A"), ("Left", "Left")] {
            let event = parse_fx_event(&json!({"kind":"key","key":key,"label":"secret"})).unwrap();
            assert!(event.label.is_none());
            assert!(matches!(event.kind, FxKind::Key { key_text, .. } if key_text == expected));
        }
        let key = parse_fx_event(&json!({"kind": "key", "key": "Enter"})).unwrap();
        assert!(matches!(key.kind, FxKind::Key { .. }));
        let banner = parse_fx_event(&json!({"kind": "banner", "text": "打开网页"})).unwrap();
        assert!(matches!(banner.kind, FxKind::Banner { .. }));

        // Verify Bézier arc gently bows off straight midpoint and lands exactly at `to`.
        let ctrl = compute_arc_ctrl([0.1, 0.5], [0.8, 0.5], true);
        assert!(ctrl[1] < 0.5, "horizontal sweep should bow upward: {ctrl:?}");
        let end = eval_quad([0.1, 0.5], ctrl, [0.8, 0.5], 1.0);
        assert!((end[0] - 0.8).abs() < 1e-6 && (end[1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn system_click_paints_at_the_reported_position_immediately() {
        let now = Instant::now();
        let mut fx = ActionFxState::default();
        fx.push_event(parse_fx_event(&json!({"kind":"click","systemPointer":true,"x":0.8,"y":0.3})).unwrap(), now);
        let cursor = fx.cursor.unwrap();
        assert_eq!(cursor.from, cursor.to);
        assert_eq!(cursor.move_ms, 0.);
        assert_eq!(cursor.press_at, Some(now));
    }

    #[test]
    fn action_fx_sequences_approach_press_and_rest() {
        let now = Instant::now();
        let mut fx = ActionFxState::default();
        fx.push_event(
            parse_fx_event(&json!({"kind": "session", "active": true, "thinking": false})).unwrap(),
            now,
        );
        fx.push_event(
            parse_fx_event(&json!({"kind": "move", "x": 0.72, "y": 0.38, "moveMs": 130})).unwrap(),
            now,
        );
        let first = fx.cursor.as_ref().expect("move should create cursor");
        assert!(first.move_ms >= 100.0, "approach should be visible");
        assert!(first.alpha_at(now + Duration::from_secs(10), fx.session_active, fx.session_fade_start) > 0.99);
        let first_to = first.to;

        let click_at = now + Duration::from_millis(135);
        fx.push_event(
            parse_fx_event(&json!({"kind": "click", "x": 0.72, "y": 0.38})).unwrap(),
            click_at,
        );
        let landed = fx.cursor.as_ref().expect("click should keep cursor at target");
        assert!(landed.press_at.is_some());

        // Even 3 seconds later (while model thinks), cursor stays parked and glides from first_to!
        let later = now + Duration::from_secs(3);
        fx.push_event(
            parse_fx_event(&json!({"kind": "move", "x": 0.30, "y": 0.66, "moveMs": 140})).unwrap(),
            later,
        );
        let second = fx.cursor.as_ref().expect("second move should continue from previous point");
        assert!((second.from[0] - first_to[0]).abs() < 1e-6);
        assert!((second.from[1] - first_to[1]).abs() < 1e-6);

        // Ending the session fades both border and resting cursor cleanly out.
        let end_t = later + Duration::from_millis(500);
        fx.push_event(
            parse_fx_event(&json!({"kind": "session", "active": false, "thinking": false})).unwrap(),
            end_t,
        );
        assert!(fx.has_active(end_t + Duration::from_millis(100)));
        assert!(!fx.has_active(end_t + Duration::from_millis(600)));
    }

    #[test]
    fn gpu_d2d_render_marks_and_action_fx_writes_premultiplied_alpha() {
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let mut renderer = GpuRenderer::new().unwrap();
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
                now - Duration::from_millis(80),
            );
            fx.push_event(
                parse_fx_event(&json!({"kind": "scroll", "x": 0.80, "y": 0.50, "delta": 400})).unwrap(),
                now - Duration::from_millis(90),
            );
            fx.push_event(
                parse_fx_event(&json!({"kind": "key", "key": "Enter"})).unwrap(),
                now - Duration::from_millis(90),
            );
            let (w, h) = (960, 600);
            let mut buf = vec![0u8; (w * h * 4) as usize];
            renderer
                .render_offscreen_pargb(w, h, 96, &marks, applied_at, &fx, now, &mut buf)
                .unwrap();
            let opaque_count = buf.as_chunks::<4>().0.iter().filter(|px| px[3] > 200).count();
            let translucent_count = buf
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 20 && px[3] < 200)
                .count();
            assert!(opaque_count > 10000, "expected crisp D2D cards & FX pixels, got {opaque_count}");
            assert!(translucent_count > 5000, "expected spotlight scrim & Cobalt glow alpha, got {translucent_count}");
            // Overlap interior of two spotlights must stay transparent.
            let ox = (w as f32 * 0.37) as usize;
            let oy = (h as f32 * 0.30) as usize;
            assert_eq!(buf[(oy * w as usize + ox) * 4 + 3], 0);
            drop(renderer);
            if com {
                CoUninitialize();
            }
        }
    }

    #[test]
    #[ignore]
    fn render_visual_audit_snapshots_and_benchmark_240hz() {
        use std::fs;
        let out_dir = std::path::Path::new("../../build/overlay_audit");
        let _ = fs::create_dir_all(out_dir);

        let composite_and_save = |name: &str, w: u32, h: u32, overlay_pargb: &[u8]| {
            let mut rgb = vec![0u8; (w * h * 3) as usize];
            for y in 0..h {
                for x in 0..w {
                    let (mut br, mut bg, mut bb) = if y < 48 {
                        (241u8, 245u8, 249u8)
                    } else if y == 48 {
                        (203, 213, 225)
                    } else if (60..=320).contains(&x) && (110..=170).contains(&y) {
                        (239, 246, 255)
                    } else if (350..=560).contains(&x) && (110..=170).contains(&y) {
                        (236, 253, 245)
                    } else if (60..=560).contains(&x) && (220..=270).contains(&y) {
                        (248, 250, 252)
                    } else {
                        (255, 255, 255)
                    };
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
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let mut renderer = GpuRenderer::new().unwrap();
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
            renderer
                .render_offscreen_pargb(w, h, 96, &q_marks, applied, &empty_fx, now, &mut buf)
                .unwrap();
            composite_and_save("1_skydive_question_card.png", w as u32, h as u32, &buf);

            // 2. Skydive Reply Card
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
            renderer
                .render_offscreen_pargb(w, h, 96, &r_marks, applied, &empty_fx, now, &mut buf)
                .unwrap();
            composite_and_save("2_skydive_reply_card.png", w as u32, h as u32, &buf);

            // 3. DSH Cobalt border + Click ripples + Scroll capsule + Curved Bézier trail + Keycap + Banner
            let mut fx = ActionFxState::default();
            fx.push_event(
                parse_fx_event(&json!({"kind": "click", "x": 0.185, "y": 0.218, "rect": [0.058, 0.172, 0.254, 0.094], "label": "点击 · 保存配置"})).unwrap(),
                now - Duration::from_millis(90),
            );
            fx.push_event(
                parse_fx_event(&json!({"kind": "scroll", "x": 0.74, "y": 0.52, "delta": 500, "label": "向下翻页"})).unwrap(),
                now - Duration::from_millis(90),
            );
            if let Some(ref mut cur) = fx.cursor {
                cur.from = [0.52, 0.44];
                cur.to = [0.74, 0.52];
                cur.ctrl = compute_arc_ctrl(cur.from, cur.to, true);
                cur.move_start = now - Duration::from_millis(75);
                cur.move_ms = 115.0;
            }
            fx.push_event(
                parse_fx_event(&json!({"kind": "key", "key": "Enter"})).unwrap(),
                now - Duration::from_millis(120),
            );
            fx.push_event(
                parse_fx_event(&json!({"kind": "banner", "text": "正在操作 · 任务控制台"})).unwrap(),
                now - Duration::from_millis(180),
            );
            fx.border_rgb = 0x3B82F6;
            renderer
                .render_offscreen_pargb(w, h, 96, &[], applied, &fx, now, &mut buf)
                .unwrap();
            composite_and_save("3_action_fx_click_scroll_key.png", w as u32, h as u32, &buf);

            // 4. DSH Cobalt border + Drag trajectory + Type focus box & preview bubble
            let mut fx2 = ActionFxState::default();
            fx2.push_event(
                parse_fx_event(&json!({"kind": "type", "rect": [0.058, 0.344, 0.488, 0.078], "text": "KEY-7781"})).unwrap(),
                now - Duration::from_millis(200),
            );
            fx2.push_event(
                parse_fx_event(&json!({"kind": "drag", "x": 0.25, "y": 0.62, "toX": 0.72, "toY": 0.78, "moveMs": 360, "label": "拖动元素"})).unwrap(),
                now - Duration::from_millis(210),
            );
            renderer
                .render_offscreen_pargb(w, h, 96, &[], applied, &fx2, now, &mut buf)
                .unwrap();
            composite_and_save("4_action_fx_drag_type.png", w as u32, h as u32, &buf);

            // 5. Pure single-action Click mid-glide along DSH Bézier arc + Cobalt border
            let mut fx3 = ActionFxState::default();
            fx3.push_event(
                parse_fx_event(&json!({"kind": "click", "x": 0.185, "y": 0.218, "rect": [0.058, 0.172, 0.254, 0.094], "label": "点击 · 保存配置"})).unwrap(),
                now - Duration::from_millis(75),
            );
            if let Some(ref mut cur) = fx3.cursor {
                cur.from = [0.07, 0.42];
                cur.to = [0.185, 0.218];
                cur.ctrl = compute_arc_ctrl(cur.from, cur.to, true);
                cur.move_start = now - Duration::from_millis(75);
                cur.move_ms = 115.0;
            }
            renderer
                .render_offscreen_pargb(w, h, 96, &[], applied, &fx3, now, &mut buf)
                .unwrap();
            composite_and_save("5_action_fx_click_glide.png", w as u32, h as u32, &buf);

            // Benchmark 240Hz GPU draw cost on a 1920x1080 render target (240 frames, no CPU readback!)
            let (bw, bh) = (1920i32, 1080i32);
            let rt_desc = D3D11_TEXTURE2D_DESC {
                Width: bw as u32,
                Height: bh as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            };
            let mut rt_tex = None;
            renderer.d3d_dev.CreateTexture2D(&rt_desc, None, Some(&mut rt_tex)).unwrap();
            let rt_tex = rt_tex.unwrap();
            let surf: IDXGISurface = rt_tex.cast().unwrap();
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let bmp = renderer.d2d_ctx.CreateBitmapFromDxgiSurface(&surf, Some(&props)).unwrap();
            renderer.d2d_ctx.SetTarget(&bmp);
            // Warm up font & shader caches
            renderer.draw_scene(bw, bh, 96, &[], applied, &fx, now).unwrap();
            renderer.d3d_ctx.Flush();
            let t0 = Instant::now();
            let frames = 240u32;
            for f in 0..frames {
                let sample_now = now + Duration::from_micros((f as u64) * 4166);
                renderer.draw_scene(bw, bh, 96, &[], applied, &fx, sample_now).unwrap();
            }
            renderer.d3d_ctx.Flush();
            let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let avg_ms = total_ms / (frames as f64);
            let max_fps = 1000.0 / avg_ms.max(0.001);
            println!(
                "[GPU_D2D_240HZ_BENCH] 1920x1080 x {frames} frames: total={total_ms:.2}ms avg={avg_ms:.3}ms/frame (~{max_fps:.0} FPS ceiling, 240Hz budget=4.167ms)"
            );
            assert!(
                avg_ms < 3.5,
                "GPU D2D frame time {avg_ms:.3}ms exceeded 240Hz safety budget (3.5ms)"
            );
            renderer.d2d_ctx.SetTarget(None);

            drop(renderer);
            if com {
                CoUninitialize();
            }
        }
    }
}
