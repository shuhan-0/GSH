//! Skydive-style pure-Rust Win32 layered visual annotation overlay.
//! Click-through, non-activating, DPI-aware, excluded from WGC capture by default,
//! and tracks the connected target window's extended frame bounds and Z-order.
use crate::desktop::{hwnd as win_hwnd, Bounds, Source};
use anyhow::{anyhow, ensure, Result};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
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
const MAX_DIM: i32 = 16_384;
const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E200B; // PixelFormat32bppPARGB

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
    expires_at: Option<Instant>,
    capture_visible: bool,
}

enum Command {
    Apply {
        marks: Vec<Mark>,
        replace: bool,
        ttl_ms: u64,
        capture_visible: bool,
    },
    Clear,
    Shutdown,
}

fn parse_color(v: Option<&str>) -> u32 {
    let Some(raw) = v.map(str::trim) else {
        return 0x2563EB; // vibrant blue default
    };
    match raw.to_ascii_lowercase().as_str() {
        "blue" => 0x2563EB,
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
                u32::from_str_radix(hex, 16).unwrap_or(0x2563EB)
            } else {
                0x2563EB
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
        let rgb = parse_color(item["color"].as_str());
        let label = item["label"]
            .as_str()
            .or_else(|| item["text"].as_str())
            .map(|s| s.trim().chars().take(120).collect::<String>())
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

fn argb(a: u8, rgb: u32) -> u32 {
    ((a as u32) << 24) | (rgb & 0x00FF_FFFF)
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

unsafe fn stroke_ellipse(g: *mut GpGraphics, color: u32, width: f32, x: f32, y: f32, w: f32, h: f32) {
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

struct DrawCtx {
    g: *mut GpGraphics,
    fam: *mut GpFontFamily,
    wf: f32,
    hf: f32,
    scale: f32,
}

unsafe fn draw_pill_label(
    dc: &DrawCtx,
    anchor_x: f32,
    anchor_y: f32,
    prefer_above: bool,
    text: &str,
    accent_rgb: u32,
) {
    if text.is_empty() {
        return;
    }
    let scale = dc.scale;
    let font = create_font(dc.fam, (14.5 * scale).clamp(13.0, 26.0), true);
    if font.is_null() {
        return;
    }
    let mut generic_typo = null_mut();
    let _ = GdipStringFormatGetGenericTypographic(&mut generic_typo);
    let mut fmt = null_mut();
    if !generic_typo.is_null() {
        let _ = GdipCloneStringFormat(generic_typo, &mut fmt);
    }
    if fmt.is_null() {
        let _ = GdipCreateStringFormat(0, 0, &mut fmt);
    }
    let _ = GdipSetStringFormatAlign(fmt, StringAlignmentNear);
    let _ = GdipSetStringFormatLineAlign(fmt, StringAlignmentCenter);

    let utf16: Vec<u16> = text.encode_utf16().collect();
    let max_text_w = (dc.wf * 0.48).clamp(180.0 * scale, 460.0 * scale);
    let layout = RectF {
        X: 0.0,
        Y: 0.0,
        Width: max_text_w,
        Height: 200.0 * scale,
    };
    let mut measured = RectF::default();
    let _ = GdipMeasureString(
        dc.g,
        PCWSTR(utf16.as_ptr()),
        utf16.len() as i32,
        font,
        &layout,
        fmt,
        &mut measured,
        null_mut(),
        null_mut(),
    );

    let pad_l = 11.0 * scale;
    let pad_r = 12.0 * scale;
    let pad_y = 6.0 * scale;
    let dot_d = 7.5 * scale;
    let dot_gap = 7.0 * scale;
    let text_w = measured.Width.ceil() + 2.0 * scale;
    let pill_w = (pad_l + dot_d + dot_gap + text_w + pad_r)
        .min((dc.wf - 16.0).max(40.0))
        .max(40.0);
    let pill_h = (measured.Height + pad_y * 2.0).max(26.0 * scale);
    let margin = 8.0 * scale;

    let mut px = anchor_x - pill_w * 0.5;
    px = px.clamp(margin, (dc.wf - pill_w - margin).max(margin));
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
    let radius = (pill_h * 0.42).min(14.0 * scale);

    // Soft drop shadow
    let mut shadow_path = null_mut();
    if GdipCreatePath(FillModeAlternate, &mut shadow_path) == GdiPlus::Ok && !shadow_path.is_null() {
        add_round_rect(shadow_path, px, py + 3.0 * scale, pill_w, pill_h, radius);
        fill_path_solid(dc.g, shadow_path, argb(95, 0x050914));
        let _ = GdipDeletePath(shadow_path);
    }

    // Frosted dark pill surface + subtle colored border
    let mut path = null_mut();
    if GdipCreatePath(FillModeAlternate, &mut path) == GdiPlus::Ok && !path.is_null() {
        add_round_rect(path, px, py, pill_w, pill_h, radius);
        fill_path_solid(dc.g, path, argb(236, 0x0F172A));
        stroke_path_round(dc.g, path, argb(210, accent_rgb), 1.6 * scale);
        let _ = GdipDeletePath(path);
    }

    // Accent indicator dot
    fill_ellipse(
        dc.g,
        argb(255, accent_rgb),
        px + pad_l,
        py + (pill_h - dot_d) * 0.5,
        dot_d,
        dot_d,
    );

    // Crisp white label text
    let text_rect = RectF {
        X: px + pad_l + dot_d + dot_gap,
        Y: py,
        Width: (pill_w - pad_l - dot_d - dot_gap - pad_r + 4.0).max(16.0),
        Height: pill_h,
    };
    let mut fg = null_mut();
    if GdipCreateSolidFill(argb(255, 0xF8FAFC), &mut fg) == GdiPlus::Ok && !fg.is_null() {
        let _ = GdipDrawString(
            dc.g,
            PCWSTR(utf16.as_ptr()),
            utf16.len() as i32,
            font,
            &text_rect,
            fmt,
            fg.cast(),
        );
        let _ = GdipDeleteBrush(fg.cast());
    }
    let _ = GdipDeleteStringFormat(fmt);
    let _ = GdipDeleteFont(font);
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
        let mut fmt = null_mut();
        let _ = GdipCreateStringFormat(0, 0, &mut fmt);
        let _ = GdipSetStringFormatAlign(fmt, StringAlignmentCenter);
        let _ = GdipSetStringFormatLineAlign(fmt, StringAlignmentCenter);
        let utf16: Vec<u16> = badge.encode_utf16().collect();
        let rect = RectF {
            X: x - 2.0,
            Y: y - 0.5,
            Width: d + 4.0,
            Height: d + 1.0,
        };
        let mut fg = null_mut();
        if GdipCreateSolidFill(argb(255, 0xFFFFFF), &mut fg) == GdiPlus::Ok && !fg.is_null() {
            let _ = GdipDrawString(
                dc.g,
                PCWSTR(utf16.as_ptr()),
                utf16.len() as i32,
                font,
                &rect,
                fmt,
                fg.cast(),
            );
            let _ = GdipDeleteBrush(fg.cast());
        }
        let _ = GdipDeleteStringFormat(fmt);
        let _ = GdipDeleteFont(font);
    }
}

unsafe fn draw_rect_mark(dc: &DrawCtx, rect: [f64; 4], fill: bool, spotlight: bool, m: &Mark) {
    let x = (rect[0] as f32) * dc.wf;
    let y = (rect[1] as f32) * dc.hf;
    let rw = ((rect[2] as f32) * dc.wf).max(8.0);
    let rh = ((rect[3] as f32) * dc.hf).max(8.0);
    let r = if spotlight { 10.0 } else { 8.0 } * dc.scale;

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

/// Renders all marks into a premultiplied BGRA32 pixel buffer (`w * h * 4` bytes).
fn render_marks_pargb(w: i32, h: i32, dpi: u32, marks: &[Mark], pixels: &mut [u8]) -> Result<()> {
    ensure!(w > 0 && h > 0 && w <= MAX_DIM && h <= MAX_DIM, "invalid_surface");
    let len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("invalid_surface"))?;
    ensure!(pixels.len() >= len, "invalid_surface");
    pixels[..len].fill(0);
    if marks.is_empty() {
        return Ok(());
    }
    let dpi_scale = if dpi >= 72 { (dpi as f32) / 96.0 } else { 1.0 };
    let size_scale = (w.min(h) as f32) / 720.0;
    let scale = dpi_scale.max(size_scale * 0.85).clamp(0.85, 2.2);
    let wf = w as f32;
    let hf = h as f32;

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
        let fam = resolve_ui_font_family();
        let dc = DrawCtx { g, fam, wf, hf, scale };

        // Pass 1: Draw spotlight dimmed backdrop using Winding fill so overlapping cutouts stay bright.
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
                    let x = (rect[0] as f32) * wf;
                    let y = (rect[1] as f32) * hf;
                    let rw = ((rect[2] as f32) * wf).max(8.0);
                    let rh = ((rect[3] as f32) * hf).max(8.0);
                    add_round_rect(excl, x, y, rw, rh, 10.0 * scale);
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

        // Pass 2: Draw shapes, badges, and pill labels.
        for m in marks {
            match m.kind {
                MarkKind::Box { rect, fill } => draw_rect_mark(&dc, rect, fill, false, m),
                MarkKind::Spotlight { rect } => draw_rect_mark(&dc, rect, false, true, m),
                MarkKind::Circle { point, radius } => {
                    let cx = (point[0] as f32) * wf;
                    let cy = (point[1] as f32) * hf;
                    let r = ((radius as f32) * wf.min(hf)).max(10.0 * scale);
                    fill_ellipse(g, argb(28, m.rgb), cx - r, cy - r, r * 2.0, r * 2.0);
                    stroke_ellipse(g, argb(85, m.rgb), 8.0 * scale, cx - r, cy - r, r * 2.0, r * 2.0);
                    stroke_ellipse(g, argb(248, m.rgb), 3.0 * scale, cx - r, cy - r, r * 2.0, r * 2.0);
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

                    for &(color, width) in &[
                        (argb(140, 0x0B1120), 7.5 * scale),
                        (argb(252, m.rgb), 3.8 * scale),
                    ] {
                        let mut pen = null_mut();
                        if GdipCreatePen1(color, width, UnitPixel, &mut pen) == GdiPlus::Ok
                            && !pen.is_null()
                        {
                            let _ = GdipSetPenStartCap(pen, LineCapRound);
                            let _ = GdipSetPenEndCap(pen, LineCapRound);
                            let _ = GdipDrawLine(g, pen, x0, y0, shaft_x1, shaft_y1);
                            let _ = GdipDeletePen(pen);
                        }
                    }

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
                    for &(r_mul, alpha, stroke) in &[(22.0, 70u8, 2.0), (14.0, 145u8, 2.4)] {
                        let r = r_mul * scale;
                        stroke_ellipse(
                            g,
                            argb(alpha, m.rgb),
                            stroke * scale,
                            cx - r,
                            cy - r,
                            r * 2.0,
                            r * 2.0,
                        );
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
            }
        }

        if !fam.is_null() {
            let _ = GdipDeleteFontFamily(fam);
        }
        let _ = GdipDeleteGraphics(g);
        let _ = GdipDisposeImage(bmp.cast());
    }
    Ok(())
}

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                ReleaseDC(None, self.0);
            }
        }
    }
}

struct MemDc(HDC);
impl Drop for MemDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct SelectedDib {
    mem_dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
}
impl Drop for SelectedDib {
    fn drop(&mut self) {
        unsafe {
            if !self.old.is_invalid() {
                SelectObject(self.mem_dc, self.old);
            }
            if !self.dib.is_invalid() {
                let _ = DeleteObject(self.dib);
            }
        }
    }
}

struct WindowCtx {
    source: Source,
    rx: mpsc::Receiver<Command>,
    state: OverlayState,
    bounds: Option<Bounds>,
    visible: bool,
    affinity_visible: bool,
    dirty: bool,
    timer_active: bool,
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

unsafe fn present_overlay(hwnd: HWND, bounds: Bounds, marks: &[Mark]) -> Result<()> {
    let [x, y, w, h] = bounds;
    ensure!(w > 0 && h > 0 && w <= MAX_DIM && h <= MAX_DIM, "invalid_overlay_bounds");
    let len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("invalid_overlay_bounds"))?;

    let screen_dc = ScreenDc(GetDC(None));
    ensure!(!screen_dc.0.is_invalid(), "screen_dc_failed");
    let mem_dc = MemDc(CreateCompatibleDC(screen_dc.0));
    ensure!(!mem_dc.0.is_invalid(), "mem_dc_failed");

    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h; // top-down DIB matching GDI+ scan0
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;

    let mut bits = null_mut();
    let dib = CreateDIBSection(mem_dc.0, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
    let _selected = SelectedDib {
        mem_dc: mem_dc.0,
        dib,
        old: SelectObject(mem_dc.0, dib),
    };
    ensure!(!bits.is_null(), "dib_bits_null");

    let dpi = GetDpiForWindow(hwnd);
    let slice = std::slice::from_raw_parts_mut(bits.cast::<u8>(), len);
    render_marks_pargb(w, h, dpi, marks, slice)?;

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
        screen_dc.0,
        Some(&pt_dst),
        Some(&sz),
        mem_dc.0,
        Some(&pt_src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    )?;
    Ok(())
}

unsafe fn set_track_timer(hwnd: HWND, ctx: &mut WindowCtx, active: bool) {
    if active && !ctx.timer_active {
        if SetTimer(hwnd, TIMER_TRACK, 70, None) != 0 {
            ctx.timer_active = true;
        }
    } else if !active && ctx.timer_active {
        let _ = KillTimer(hwnd, TIMER_TRACK);
        ctx.timer_active = false;
    }
}

unsafe fn sync_window(hwnd: HWND, ctx: &mut WindowCtx, force_redraw: bool) {
    if ctx.state.expires_at.is_some_and(|t| Instant::now() >= t) {
        ctx.state.marks.clear();
        ctx.state.expires_at = None;
        ctx.active_count.store(0, Ordering::Release);
    }
    let has_marks = !ctx.state.marks.is_empty();
    set_track_timer(hwnd, ctx, has_marks);

    let show_ok = has_marks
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

    if ctx.affinity_visible != ctx.state.capture_visible
        && set_affinity(hwnd, ctx.state.capture_visible)
    {
        ctx.affinity_visible = ctx.state.capture_visible;
    }

    let prev_bounds = ctx.bounds;
    let size_changed = prev_bounds.is_none_or(|b| b[2] != bounds[2] || b[3] != bounds[3]);
    let pos_changed = prev_bounds.is_none_or(|b| b[0] != bounds[0] || b[1] != bounds[1]);
    let (insert_after, z_changed) = target_insert_after(hwnd, ctx.source);
    let need_render = force_redraw || ctx.dirty || size_changed || !ctx.visible;

    if need_render {
        match present_overlay(hwnd, bounds, &ctx.state.marks) {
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
                    let mut changed = false;
                    loop {
                        match ctx.rx.try_recv() {
                            Ok(Command::Apply {
                                marks,
                                replace,
                                ttl_ms,
                                capture_visible,
                            }) => {
                                if ctx.state.expires_at.is_some_and(|t| Instant::now() >= t) {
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
                                ctx.state.expires_at = if ttl_ms == 0 || ctx.state.marks.is_empty() {
                                    None
                                } else {
                                    Some(Instant::now() + Duration::from_millis(ttl_ms))
                                };
                                ctx.state.capture_visible = capture_visible;
                                ctx.dirty = true;
                                changed = true;
                            }
                            Ok(Command::Clear) => {
                                ctx.state.marks.clear();
                                ctx.state.expires_at = None;
                                ctx.active_count.store(0, Ordering::Release);
                                ctx.dirty = false;
                                changed = true;
                            }
                            Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => {
                                should_destroy = true;
                                break;
                            }
                            Err(TryRecvError::Empty) => break,
                        }
                    }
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
                    match ctx.rx.try_recv() {
                        Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => {
                            should_destroy = true;
                            return;
                        }
                        Ok(Command::Clear) => {
                            ctx.state.marks.clear();
                            ctx.state.expires_at = None;
                            ctx.active_count.store(0, Ordering::Release);
                        }
                        Ok(Command::Apply {
                            marks,
                            replace,
                            ttl_ms,
                            capture_visible,
                        }) => {
                            if ctx.state.expires_at.is_some_and(|t| Instant::now() >= t) {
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
                            ctx.state.expires_at = if ttl_ms == 0 || ctx.state.marks.is_empty() {
                                None
                            } else {
                                Some(Instant::now() + Duration::from_millis(ttl_ms))
                            };
                            ctx.state.capture_visible = capture_visible;
                            ctx.dirty = true;
                        }
                        Err(TryRecvError::Empty) => {}
                    }
                    sync_window(hwnd, ctx, false);
                }
            });
            if should_destroy {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_TRACK);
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
            CTX.with(|cell| {
                *cell.borrow_mut() = Some(WindowCtx {
                    source,
                    rx,
                    state: OverlayState {
                        marks: vec![],
                        expires_at: None,
                        capture_visible: false,
                    },
                    bounds: None,
                    visible: false,
                    affinity_visible: false,
                    dirty: false,
                    timer_active: false,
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
        if q["clear"] == true {
            self.clear();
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

    pub fn clear(&mut self) {
        self.active_count.store(0, Ordering::Release);
        self.expires_at = None;
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::Clear);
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
    fn parse_colors_and_marks_including_edge_clamping() {
        assert_eq!(parse_color(Some("blue")), 0x2563EB);
        assert_eq!(parse_color(Some("RED")), 0xEF4444);
        assert_eq!(parse_color(Some("#12ab34")), 0x12AB34);
        assert_eq!(parse_color(None), 0x2563EB);

        let parsed = parse_marks(&json!([
            {"type": "box", "x": 0.1, "y": 0.2, "width": 0.3, "height": 0.15, "label": "点击这里", "color": "blue"},
            {"type": "arrow", "x": 0.5, "y": 0.5, "toX": 0.25, "toY": 0.25, "color": "red"},
            {"type": "pin", "x": 0.7, "y": 0.3, "label": "第一步"},
            {"type": "circle", "x": 0.8, "y": 0.8, "radius": 0.05},
            {"type": "spotlight", "x": 0.9995, "y": 0.9995, "width": 0.05, "height": 0.05},
            {"type": "callout", "x": 0.5, "y": 0.9, "text": "说明提示"},
            {"type": "pulse", "x": 0.4, "y": 0.4}
        ]))
        .unwrap();
        assert_eq!(parsed.len(), 7);
        assert_eq!(parsed[2].badge.as_deref(), Some("3"));
        // Right/bottom-edge rect must clamp without panicking.
        match parsed[4].kind {
            MarkKind::Spotlight { rect } => {
                assert!(rect[0] <= 0.998 && rect[1] <= 0.998);
                assert!(rect[2] >= 0.002 && rect[0] + rect[2] <= 1.0 + 1e-9);
            }
            _ => panic!("expected spotlight"),
        }
        assert!(parse_marks(&json!([{"type": "unknown", "x": 0.1, "y": 0.1}])).is_err());
    }

    #[test]
    fn render_marks_writes_premultiplied_alpha_and_overlapping_spotlights() {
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
                {"type": "arrow", "x": 0.7, "y": 0.65, "toX": 0.45, "toY": 0.35, "color": "red", "label": "点这里"},
                {"type": "pin", "x": 0.8, "y": 0.25, "badge": "1", "label": "步骤一", "color": "green"},
                {"type": "pulse", "x": 0.3, "y": 0.75, "color": "amber"}
            ]))
            .unwrap();
            let (w, h) = (640, 400);
            let mut buf = vec![0u8; (w * h * 4) as usize];
            render_marks_pargb(w, h, 96, &marks, &mut buf).unwrap();
            let opaque_count = buf.as_chunks::<4>().0.iter().filter(|px| px[3] > 200).count();
            let translucent_count = buf
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 20 && px[3] < 200)
                .count();
            assert!(opaque_count > 500, "expected crisp opaque strokes/labels, got {opaque_count}");
            assert!(translucent_count > 5000, "expected spotlight scrim & glow alpha, got {translucent_count}");
            // Overlap interior of two spotlights must stay transparent (FillModeWinding).
            let ox = (w as f32 * 0.37) as usize;
            let oy = (h as f32 * 0.30) as usize;
            assert_eq!(buf[(oy * w as usize + ox) * 4 + 3], 0);
            GdiplusShutdown(token);
        }
    }
}
