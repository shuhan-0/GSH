//! Pure-Rust image helpers replacing the legacy .NET Framework Render.cs helper.
//! Supports:
//!   --render equal <first_png_bytes>
//!   --render <x> <y> <w> <h> <max_edge>
//!   --render <job.json>
use anyhow::{anyhow, bail, ensure, Result};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read, Write},
};

struct Rgba {
    w: u32,
    h: u32,
    pixels: Vec<u8>,
}

fn decode_png(bytes: &[u8]) -> Result<Rgba> {
    let mut dec = png::Decoder::new(bytes);
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    let raw = &buf[..info.buffer_size()];
    let mut pixels = Vec::with_capacity((info.width * info.height * 4) as usize);
    match info.color_type {
        png::ColorType::Rgba => pixels.extend_from_slice(raw),
        png::ColorType::Rgb => {
            for px in raw.as_chunks::<3>().0 {
                pixels.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.as_chunks::<2>().0 {
                pixels.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                pixels.extend_from_slice(&[g, g, g, 255]);
            }
        }
        _ => bail!("unsupported_png_color"),
    }
    Ok(Rgba {
        w: info.width,
        h: info.height,
        pixels,
    })
}

fn crop_rgba(img: &Rgba, left: u32, top: u32, right: u32, bottom: u32) -> Result<Rgba> {
    ensure!(
        left < right && top < bottom && right <= img.w && bottom <= img.h,
        "invalid_crop"
    );
    let cw = right - left;
    let ch = bottom - top;
    let mut pixels = Vec::with_capacity((cw * ch * 4) as usize);
    for y in top..bottom {
        let start = ((y * img.w + left) * 4) as usize;
        let end = start + (cw * 4) as usize;
        pixels.extend_from_slice(&img.pixels[start..end]);
    }
    Ok(Rgba {
        w: cw,
        h: ch,
        pixels,
    })
}

fn resize_rgba(img: &Rgba, edge: u32) -> (u32, u32, Vec<u8>) {
    let scale = if edge == 0 {
        1.0
    } else {
        (edge as f64 / img.w.max(img.h) as f64).min(1.0)
    };
    let a = ((img.w as f64 * scale).round() as u32).max(1);
    let b = ((img.h as f64 * scale).round() as u32).max(1);
    if (a, b) == (img.w, img.h) {
        return (img.w, img.h, img.pixels.clone());
    }
    let mut out = vec![0u8; (a * b * 4) as usize];
    for y in 0..b {
        let y0 = y * img.h / b;
        let y1 = ((y + 1) * img.h / b).max(y0 + 1).min(img.h);
        for x in 0..a {
            let x0 = x * img.w / a;
            let x1 = ((x + 1) * img.w / a).max(x0 + 1).min(img.w);
            let mut sum = [0u64; 4];
            let mut n = 0u64;
            for row in y0..y1 {
                let base = (row * img.w) as usize;
                for col in x0..x1 {
                    let p = (base + col as usize) * 4;
                    for c in 0..4 {
                        sum[c] += img.pixels[p + c] as u64;
                    }
                    n += 1;
                }
            }
            let dst = ((y * a + x) * 4) as usize;
            for c in 0..4 {
                out[dst + c] = ((sum[c] + n / 2) / n) as u8;
            }
        }
    }
    (a, b, out)
}

fn encode_rgba(img: &Rgba, edge: u32) -> Result<Vec<u8>> {
    let (w, h, pixels) = resize_rgba(img, edge);
    let mut data = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut data, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header()?;
        writer.write_image_data(&pixels)?;
    }
    ensure!(data.len() <= 32_000_000, "oversize");
    Ok(data)
}

fn clip_ltrb(area: &[f64], w: u32, h: u32) -> Result<[u32; 4]> {
    ensure!(area.len() == 4 && area.iter().all(|v| v.is_finite()), "invalid_crop");
    let left = (area[0] * w as f64).floor().clamp(0.0, w as f64) as u32;
    let top = (area[1] * h as f64).floor().clamp(0.0, h as f64) as u32;
    let right = (area[2] * w as f64).ceil().clamp(0.0, w as f64) as u32;
    let bottom = (area[3] * h as f64).ceil().clamp(0.0, h as f64) as u32;
    ensure!(left < right && top < bottom, "invalid_crop");
    Ok([left, top, right, bottom])
}

fn put_pixel(img: &mut Rgba, x: i32, y: i32, rgba: [u8; 4]) {
    if x < 0 || y < 0 || x >= img.w as i32 || y >= img.h as i32 {
        return;
    }
    let i = ((y as u32 * img.w + x as u32) * 4) as usize;
    img.pixels[i..i + 4].copy_from_slice(&rgba);
}

fn draw_disc(img: &mut Rgba, cx: i32, cy: i32, radius: i32, rgba: [u8; 4]) {
    let r = radius.max(0);
    let r2 = r * r;
    for dy in -r..=r {
        for dx in -r..=r {
            if dx * dx + dy * dy <= r2 {
                put_pixel(img, cx + dx, cy + dy, rgba);
            }
        }
    }
}

fn draw_segment(img: &mut Rgba, x0: f64, y0: f64, x1: f64, y1: f64, width: f64, rgba: [u8; 4]) {
    let steps = (x1 - x0).hypot(y1 - y0).ceil().max(1.0) as i32;
    let radius = ((width / 2.0).round() as i32).max(1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let x = (x0 + (x1 - x0) * t).round() as i32;
        let y = (y0 + (y1 - y0) * t).round() as i32;
        draw_disc(img, x, y, radius, rgba);
    }
}

fn draw_marks(img: &mut Rgba, job: &Value) -> Result<()> {
    let view: Vec<f64> = serde_json::from_value(job["view"].clone())
        .map_err(|_| anyhow!("invalid_view"))?;
    ensure!(view.len() == 4 && view[2] > 0.0 && view[3] > 0.0, "invalid_view");
    let marks = job["marks"].as_array().ok_or_else(|| anyhow!("invalid_marks"))?;
    let unit = (img.w as f64 / view[2]).max(img.h as f64 / view[3]) / 1000.0;
    for mark in marks {
        let kind = mark["kind"].as_str().unwrap_or("");
        let pts: Vec<f64> = serde_json::from_value(mark["points"].clone()).unwrap_or_default();
        if pts.len() < 2 || !pts.len().is_multiple_of(2) {
            continue;
        }
        let coords: Vec<(f64, f64)> = pts
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| {
                (
                    (p[0] - view[0]) * img.w as f64 / view[2],
                    (p[1] - view[1]) * img.h as f64 / view[3],
                )
            })
            .collect();
        let width = (mark["width"].as_f64().unwrap_or(3.0) * unit).clamp(1.0, 256.0);
        let rgb = mark["color"].as_u64().unwrap_or(0xe33647) as u32;
        let rgba = [((rgb >> 16) & 255) as u8, ((rgb >> 8) & 255) as u8, (rgb & 255) as u8, 255];
        match kind {
            "rect" if coords.len() >= 2 => {
                let (x0, y0) = (coords[0].0.min(coords[1].0), coords[0].1.min(coords[1].1));
                let (x1, y1) = (coords[0].0.max(coords[1].0), coords[0].1.max(coords[1].1));
                draw_segment(img, x0, y0, x1, y0, width, rgba);
                draw_segment(img, x1, y0, x1, y1, width, rgba);
                draw_segment(img, x1, y1, x0, y1, width, rgba);
                draw_segment(img, x0, y1, x0, y0, width, rgba);
            }
            "oval" if coords.len() >= 2 => {
                let cx = (coords[0].0 + coords[1].0) * 0.5;
                let cy = (coords[0].1 + coords[1].1) * 0.5;
                let rx = (coords[1].0 - coords[0].0).abs() * 0.5;
                let ry = (coords[1].1 - coords[0].1).abs() * 0.5;
                let steps = ((rx + ry) * 4.0).clamp(32.0, 720.0) as usize;
                let mut prev = (cx + rx, cy);
                for i in 1..=steps {
                    let angle = std::f64::consts::TAU * i as f64 / steps as f64;
                    let next = (cx + rx * angle.cos(), cy + ry * angle.sin());
                    draw_segment(img, prev.0, prev.1, next.0, next.1, width, rgba);
                    prev = next;
                }
            }
            "text" => {
                let text = mark["text"].as_str().unwrap_or("");
                let bw = ((text.chars().count().max(1) as f64) * width * 0.65 + width).round() as i32;
                let bh = (width * 1.4).round() as i32;
                let x0 = coords[0].0.round() as i32;
                let y0 = coords[0].1.round() as i32;
                for y in y0..y0 + bh {
                    for x in x0..x0 + bw {
                        put_pixel(img, x, y, rgba);
                    }
                }
            }
            _ => {
                for seg in coords.windows(2) {
                    draw_segment(img, seg[0].0, seg[0].1, seg[1].0, seg[1].1, width, rgba);
                }
                if kind == "arrow" && coords.len() >= 2 {
                    let (ax, ay) = coords[coords.len() - 2];
                    let (bx, by) = coords[coords.len() - 1];
                    let angle = (by - ay).atan2(bx - ax);
                    let head = (width * 4.0).max(8.0);
                    for delta in [2.6_f64, -2.6_f64] {
                        let hx = bx + head * (angle + delta).cos();
                        let hy = by + head * (angle + delta).sin();
                        draw_segment(img, bx, by, hx, hy, width, rgba);
                    }
                }
            }
        }
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input)?;
    let mut out = io::stdout().lock();
    if args.len() == 2 && args[0] == "equal" {
        let split: usize = args[1].parse()?;
        ensure!(split <= input.len(), "invalid_split");
        let a = decode_png(&input[..split])?;
        let b = decode_png(&input[split..])?;
        writeln!(out, "{}", if a.w == b.w && a.h == b.h && a.pixels == b.pixels { 1 } else { 0 })?;
        return Ok(());
    }
    if args.len() == 1 {
        let job: Value = serde_json::from_str(&fs::read_to_string(&args[0])?)?;
        if job["window"].as_u64().unwrap_or(0) != 0 {
            bail!("overlay_unavailable");
        }
        let mut img = decode_png(&input)?;
        draw_marks(&mut img, &job)?;
        let crop: Vec<f64> = serde_json::from_value(job["crop"].clone())
            .map_err(|_| anyhow!("invalid_crop"))?;
        let [l, t, r, b] = clip_ltrb(&crop, img.w, img.h)?;
        let cropped = crop_rgba(&img, l, t, r, b)?;
        out.write_all(&encode_rgba(&cropped, 0)?)?;
        return Ok(());
    }
    ensure!(args.len() == 5, "expected equal <n>, <job.json>, or <x> <y> <w> <h> <edge>");
    let x: f64 = args[0].parse()?;
    let y: f64 = args[1].parse()?;
    let rw: f64 = args[2].parse()?;
    let rh: f64 = args[3].parse()?;
    let edge: u32 = args[4].parse()?;
    let img = decode_png(&input)?;
    let [l, t, r, b] = clip_ltrb(&[x, y, x + rw, y + rh], img.w, img.h)?;
    let overview = encode_rgba(&img, 512)?;
    let detail = encode_rgba(&crop_rgba(&img, l, t, r, b)?, edge)?;
    writeln!(out, "[{},{},{},{},{}]", l, t, r - l, b - t, overview.len())?;
    out.flush()?;
    out.write_all(&overview)?;
    out.write_all(&detail)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn solid_png(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            pixels.extend_from_slice(&px);
        }
        encode_rgba(&Rgba { w, h, pixels }, 0).unwrap()
    }

    #[test]
    fn roundtrip_and_equal() {
        let a = decode_png(&solid_png(8, 6, [10, 20, 30, 255])).unwrap();
        let b = decode_png(&solid_png(8, 6, [10, 20, 30, 255])).unwrap();
        let c = decode_png(&solid_png(8, 6, [10, 20, 31, 255])).unwrap();
        assert_eq!((a.w, a.h), (8, 6));
        assert_eq!(a.pixels, b.pixels);
        assert_ne!(a.pixels, c.pixels);
    }

    #[test]
    fn split_crop_and_resize() {
        let img = decode_png(&solid_png(1000, 600, [40, 80, 120, 255])).unwrap();
        let [l, t, r, b] = clip_ltrb(&[0.0, 0.0, 0.5, 0.5], img.w, img.h).unwrap();
        assert_eq!([l, t, r, b], [0, 0, 500, 300]);
        let ov = decode_png(&encode_rgba(&img, 512).unwrap()).unwrap();
        assert_eq!(ov.w, 512);
        let det = decode_png(&encode_rgba(&crop_rgba(&img, l, t, r, b).unwrap(), 0).unwrap()).unwrap();
        assert_eq!((det.w, det.h), (500, 300));
    }

    #[test]
    fn draw_marks_changes_pixels_safely() {
        let base = solid_png(64, 64, [255, 255, 255, 255]);
        let mut img = decode_png(&base).unwrap();
        let job = json!({
            "view": [0.0, 0.0, 1.0, 1.0],
            "crop": [0.0, 0.0, 1.0, 1.0],
            "marks": [
                {"kind": "rect", "points": [0.1, 0.2, 0.5, 0.6], "color": 0xe33647, "width": 20.0},
                {"kind": "arrow", "points": [0.1, 0.1, 0.8, 0.8], "color": 0x265fee, "width": 15.0},
                {"kind": "text", "text": "Hi", "points": [0.2, 0.2], "color": 0x142f51, "width": 20.0}
            ]
        });
        draw_marks(&mut img, &job).unwrap();
        let out = encode_rgba(&img, 0).unwrap();
        assert_ne!(out, base);
    }
}
