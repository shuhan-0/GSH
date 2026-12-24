//! Win32 drawing on a double-buffered surface. Positions are logical pixels.
use crate::runtime::Picture;
use std::ptr::null_mut;
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{RECT, SIZE},
        Graphics::{Gdi::*, GdiPlus::*},
    },
};

pub const INK: u32 = 0x142f51;
pub const BLUE: u32 = 0x265fee;
pub const MUTED: u32 = 0x617794;
pub const WHITE: u32 = 0xffffff;
pub const RED: u32 = 0xa13b48;
pub const SELECT_BG: u32 = 0xcbe0ff;

#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub struct Rect(pub i32, pub i32, pub i32, pub i32);
impl Rect {
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.0 && x < self.0 + self.2 && y >= self.1 && y < self.1 + self.3
    }
    pub fn intersect(self, other: Rect) -> Option<Rect> {
        let x0 = self.0.max(other.0);
        let y0 = self.1.max(other.1);
        let x1 = (self.0 + self.2).min(other.0 + other.2);
        let y1 = (self.1 + self.3).min(other.1 + other.3);
        (x1 > x0 && y1 > y0).then_some(Rect(x0, y0, x1 - x0, y1 - y0))
    }
    pub fn physical(self, scale: f32) -> RECT {
        let p = |v: i32| (v as f32 * scale).round() as i32;
        RECT {
            left: p(self.0),
            top: p(self.1),
            right: p(self.0 + self.2),
            bottom: p(self.1 + self.3),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FontSpec {
    pub size: i32,
    pub bold: bool,
    pub mono: bool,
}

impl FontSpec {
    pub const fn ui(size: i32, bold: bool) -> Self {
        Self { size, bold, mono: false }
    }
    pub const fn code(size: i32) -> Self {
        Self { size, bold: false, mono: true }
    }
}

pub fn create_font(spec: FontSpec, scale: f32) -> HFONT {
    unsafe {
        CreateFontW(
            -((spec.size.abs() as f32 * scale).round() as i32),
            0,
            0,
            0,
            if spec.bold { 700 } else { 400 },
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            if spec.mono { w!("Consolas") } else { w!("Microsoft YaHei UI") },
        )
    }
}

pub fn font(size: i32, scale: f32) -> HFONT {
    create_font(FontSpec::ui(size.abs(), size < 0), scale)
}

pub fn color(rgb: u32) -> u32 {
    rgb.swap_bytes() >> 8
}
fn argb(rgb: u32) -> u32 {
    0xff000000 | rgb
}
fn point(x: i32, y: i32) -> Point {
    Point { X: x, Y: y }
}

pub struct Canvas {
    dc: HDC,
    original: HGDIOBJ,
    buffer: HBITMAP,
    graphics: *mut GpGraphics,
    size: (i32, i32),
    scale: f32,
    fonts: Vec<(FontSpec, HFONT)>,
}

impl Canvas {
    pub unsafe fn new(target: HDC, w: i32, h: i32, scale: f32) -> Self {
        let dc = CreateCompatibleDC(target);
        let buffer = CreateCompatibleBitmap(target, w, h);
        let original = SelectObject(dc, buffer);
        SetBkMode(dc, TRANSPARENT as i32);
        let mut graphics = null_mut();
        GdipCreateFromHDC(dc, &mut graphics);
        GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
        GdipScaleWorldTransform(graphics, scale, scale, MatrixOrderAppend);
        Self {
            dc,
            buffer,
            original,
            graphics,
            size: (w, h),
            scale,
            fonts: vec![],
        }
    }
    pub unsafe fn present(&self, to: HDC) {
        BitBlt(to, 0, 0, self.size.0, self.size.1, self.dc, 0, 0, SRCCOPY);
    }
    pub fn clip(&self, area: Option<Rect>) {
        unsafe {
            SelectClipRgn(self.dc, null_mut());
            GdipResetClip(self.graphics);
            if let Some(r) = area {
                let px = r.physical(self.scale);
                IntersectClipRect(self.dc, px.left, px.top, px.right, px.bottom);
                GdipSetClipRectI(self.graphics, r.0, r.1, r.2, r.3, CombineModeReplace);
            }
        }
    }

    fn get_font(&mut self, spec: FontSpec) -> HFONT {
        if let Some((_, f)) = self.fonts.iter().find(|(k, _)| *k == spec) {
            return *f;
        }
        let f = create_font(spec, self.scale);
        self.fonts.push((spec, f));
        f
    }

    pub fn sky(&self, w: i32, h: i32, home: bool) {
        unsafe {
            let mut brush = null_mut();
            for (top, bottom, a, b) in [
                (0, h / 2, 0xeff6ff, 0xfbfdfd),
                (h / 2, h, 0xfbfdfd, if home { 0xe1f1ff } else { 0xf1f7ff }),
            ] {
                GdipCreateLineBrushI(
                    &point(0, top),
                    &point(0, bottom),
                    argb(a),
                    argb(b),
                    WrapModeTileFlipXY,
                    &mut brush,
                );
                GdipFillRectangleI(self.graphics, brush.cast(), 0, top, w + 2, bottom - top + 2);
                GdipDeleteBrush(brush.cast());
            }
        }
        if home {
            let base = h.min(780);
            for (i, c) in [0xd5e9ff, 0xbfdcfb, 0xa6cdf9, 0x85b4f0].into_iter().enumerate() {
                let heights = [205, 174, 182, 118, 103, 62, 78, 65, 71, 92, 116, 164, 161, 231, 208];
                let mut ridge = vec![(0, h + 2)];
                for (k, v) in heights.into_iter().enumerate() {
                    let d = match i {
                        0 => v,
                        1 => v - 19 - (k * 17 % 23) as i32,
                        2 => v - 40 - (k * 11 % 25) as i32,
                        _ => v - 90,
                    };
                    ridge.push((k as i32 * (w + 2) / 14, h - base * d / 1000));
                }
                ridge.push((w + 2, h + 2));
                self.poly(c, &ridge);
            }
        }
    }

    pub fn fill_rect(&self, r: Rect, c: u32) {
        if r.2 <= 0 || r.3 <= 0 {
            return;
        }
        unsafe {
            let mut brush = null_mut();
            GdipCreateSolidFill(argb(c), &mut brush);
            GdipFillRectangleI(self.graphics, brush.cast(), r.0, r.1, r.2, r.3);
            GdipDeleteBrush(brush.cast());
        }
    }

    pub fn pill(&self, Rect(x, y, w, h): Rect, r: i32, c: u32, border: Option<u32>) {
        if w <= 0 || h <= 0 {
            return;
        }
        unsafe {
            let d = (r * 2).min(w).min(h).max(1);
            let mut path = null_mut();
            GdipCreatePath(FillModeAlternate, &mut path);
            for (left, top, a) in [
                (x, y, 180),
                (x + w - d, y, 270),
                (x + w - d, y + h - d, 0),
                (x, y + h - d, 90),
            ] {
                GdipAddPathArcI(path, left, top, d, d, a as f32, 90.);
            }
            GdipClosePathFigure(path);
            let mut brush = null_mut();
            GdipCreateSolidFill(argb(c), &mut brush);
            GdipFillPath(self.graphics, brush.cast(), path);
            GdipDeleteBrush(brush.cast());
            if let Some(b) = border {
                let mut pen = null_mut();
                GdipCreatePen1(argb(b), 1., UnitPixel, &mut pen);
                GdipDrawPath(self.graphics, pen, path);
                GdipDeletePen(pen);
            }
            GdipDeletePath(path);
        }
    }

    pub fn line(&self, c: u32, width: f32, pts: &[(i32, i32)]) {
        let pts: Vec<_> = pts.iter().map(|&(x, y)| point(x, y)).collect();
        unsafe {
            let mut pen = null_mut();
            GdipCreatePen1(argb(c), width, UnitPixel, &mut pen);
            GdipSetPenStartCap(pen, LineCapRound);
            GdipSetPenEndCap(pen, LineCapRound);
            GdipDrawLinesI(self.graphics, pen, pts.as_ptr(), pts.len() as i32);
            GdipDeletePen(pen);
        }
    }

    pub fn poly(&self, c: u32, pts: &[(i32, i32)]) {
        let pts: Vec<_> = pts.iter().map(|&(x, y)| point(x, y)).collect();
        unsafe {
            let mut brush = null_mut();
            GdipCreateSolidFill(argb(c), &mut brush);
            GdipFillPolygonI(
                self.graphics,
                brush.cast(),
                pts.as_ptr(),
                pts.len() as i32,
                FillModeAlternate,
            );
            GdipDeleteBrush(brush.cast());
        }
    }

    pub fn plane(&self, x: i32, y: i32, width: i32) {
        let p = |a: i32, b: i32| (x + a * width / 110, y + b * width / 110);
        let nose = p(108, 3);
        self.poly(0x194dcb, &[p(35, 49), nose, p(44, 88)]);
        self.poly(0x87bcff, &[p(0, 36), nose, p(35, 50)]);
        self.poly(0x578fff, &[p(0, 36), p(35, 50), p(63, 20)]);
        self.poly(0x91c9ff, &[p(44, 88), p(52, 55), nose]);
        self.poly(0x3268f6, &[p(52, 55), nose, p(86, 80)]);
        self.poly(0x528dff, &[p(52, 55), nose, p(72, 54)]);
    }

    fn draw(&mut self, rect: Rect, s: &str, size: i32, c: u32, flags: u32) -> RECT {
        let f = self.get_font(FontSpec::ui(size.abs(), size < 0));
        let mut area = rect.physical(self.scale);
        let text: Vec<_> = s.encode_utf16().collect();
        if !text.is_empty() {
            unsafe {
                let old = SelectObject(self.dc, f);
                SetTextColor(self.dc, color(c));
                DrawTextW(self.dc, text.as_ptr(), text.len() as i32, &mut area, DT_NOPREFIX | flags);
                SelectObject(self.dc, old);
            }
        }
        area
    }

    pub fn label(&mut self, r: Rect, s: &str, size: i32, c: u32, center: bool) {
        self.draw(
            r,
            s,
            size,
            c,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | if center { DT_CENTER } else { 0 },
        );
    }

    pub fn measure_line(&mut self, s: &str, spec: FontSpec) -> (i32, i32) {
        let f = self.get_font(spec);
        let text: Vec<_> = s.encode_utf16().collect();
        let mut sz = SIZE::default();
        unsafe {
            let old = SelectObject(self.dc, f);
            if text.is_empty() {
                let sp = [b' ' as u16];
                GetTextExtentPoint32W(self.dc, sp.as_ptr(), 1, &mut sz);
                sz.cx = 0;
            } else {
                GetTextExtentPoint32W(self.dc, text.as_ptr(), text.len() as i32, &mut sz);
            }
            SelectObject(self.dc, old);
        }
        (
            (sz.cx as f32 / self.scale).ceil() as i32,
            (sz.cy as f32 / self.scale).ceil() as i32,
        )
    }

    /// Returns `(char_widths_cumulative, line_height)` in logical pixels for `s`.
    /// `char_widths` has length `s.chars().count() + 1` starting with `0`.
    pub fn char_positions(&mut self, s: &str, spec: FontSpec) -> (Vec<i32>, i32) {
        let f = self.get_font(spec);
        let utf16: Vec<u16> = s.encode_utf16().collect();
        let mut sz = SIZE::default();
        if utf16.is_empty() {
            let (_, h) = self.measure_line("", spec);
            return (vec![0], h);
        }
        let mut partial = vec![0i32; utf16.len()];
        let mut fit = 0i32;
        unsafe {
            let old = SelectObject(self.dc, f);
            GetTextExtentExPointW(
                self.dc,
                utf16.as_ptr(),
                utf16.len() as i32,
                i32::MAX,
                &mut fit,
                partial.as_mut_ptr(),
                &mut sz,
            );
            SelectObject(self.dc, old);
        }
        let mut xs = Vec::with_capacity(s.chars().count() + 1);
        xs.push(0);
        let mut u16_pos = 0usize;
        for ch in s.chars() {
            u16_pos += ch.len_utf16();
            let px = partial.get(u16_pos.saturating_sub(1)).copied().unwrap_or(sz.cx);
            xs.push((px as f32 / self.scale).round() as i32);
        }
        let h = (sz.cy as f32 / self.scale).ceil() as i32;
        (xs, h)
    }

    pub fn draw_run(&mut self, x: i32, y: i32, s: &str, spec: FontSpec, c: u32) {
        if s.is_empty() {
            return;
        }
        let f = self.get_font(spec);
        let utf16: Vec<u16> = s.encode_utf16().collect();
        let px = (x as f32 * self.scale).round() as i32;
        let py = (y as f32 * self.scale).round() as i32;
        unsafe {
            let old = SelectObject(self.dc, f);
            SetTextColor(self.dc, color(c));
            ExtTextOutW(self.dc, px, py, 0, null_mut(), utf16.as_ptr(), utf16.len() as u32, null_mut());
            SelectObject(self.dc, old);
        }
    }

    pub fn image(&self, rect: Rect, img: &Picture) {
        let px = rect.physical(self.scale);
        let ratio = ((px.right - px.left) as f64 / img.width as f64)
            .min((px.bottom - px.top) as f64 / img.height as f64);
        let w = (img.width as f64 * ratio) as i32;
        let h = (img.height as f64 * ratio) as i32;
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = img.width;
        bmi.bmiHeader.biHeight = -img.height;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        unsafe {
            SetStretchBltMode(self.dc, HALFTONE);
            SetBrushOrgEx(self.dc, 0, 0, null_mut());
            StretchDIBits(
                self.dc,
                (px.left + px.right - w) / 2,
                (px.top + px.bottom - h) / 2,
                w,
                h,
                0,
                0,
                img.width,
                img.height,
                img.pixels.as_ptr().cast(),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            GdipDeleteGraphics(self.graphics);
            for (_, font) in self.fonts.drain(..) {
                DeleteObject(font);
            }
            SelectObject(self.dc, self.original);
            DeleteObject(self.buffer);
            DeleteDC(self.dc);
        }
    }
}
