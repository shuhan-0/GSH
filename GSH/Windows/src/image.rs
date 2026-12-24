use crate::gpu::{Rect, Size};
use anyhow::{ensure, Result};
use serde_json::Value;

pub fn region(value: &Value, [w, h]: Size) -> Result<Rect> {
    if value.is_null() {
        return Ok([0, 0, w, h]);
    }
    let [x, y, a, b]: [f64; 4] =
        serde_json::from_value(value.clone()).map_err(|_| anyhow::anyhow!("invalid_rect"))?;
    ensure!(
        x >= 0. && y >= 0. && a > 0. && b > 0. && x + a <= 1.0000001 && y + b <= 1.0000001,
        "invalid_rect"
    );
    let (l, t) = ((x * w as f64).floor() as u32, (y * h as f64).floor() as u32);
    let r = (((x + a) * w as f64).ceil() as u32).min(w);
    let d = (((y + b) * h as f64).ceil() as u32).min(h);
    ensure!(l < r && t < d, "invalid_rect");
    Ok([l, t, r - l, d - t])
}

// Average the pixel footprint of each reduced sample. Opaque content in WGC
// is premultiplied BGRA. Unpremultiply before writing straight-alpha PNG.
pub fn encode(mut bgra: Vec<u8>, [w, h]: Size, edge: u32) -> Result<(Vec<u8>, Size)> {
    let scale = if edge == 0 {
        1.0
    } else {
        (edge as f64 / w.max(h) as f64).min(1.0)
    };
    let (a, b) = (
        ((w as f64 * scale).round() as u32).max(1),
        ((h as f64 * scale).round() as u32).max(1),
    );
    if (a, b) != (w, h) {
        for y in 0..b {
            for x in 0..a {
                let mut sum = [0u64; 4];
                let mut n = 0;
                for row in y * h / b..(y + 1) * h / b {
                    let i = ((row * w + x * w / a) * 4) as usize;
                    let j = ((row * w + (x + 1) * w / a) * 4) as usize;
                    for p in bgra[i..j].as_chunks::<4>().0 {
                        for c in 0..4 {
                            sum[c] += p[c] as u64
                        }
                        n += 1;
                    }
                }
                let i = ((y * a + x) * 4) as usize;
                for c in 0..4 {
                    bgra[i + c] = ((sum[c] + n / 2) / n) as u8
                }
            }
        }
        bgra.truncate((a * b * 4) as usize);
    }
    for p in bgra.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
        let alpha = p[3] as u32;
        if alpha != 0 && alpha != 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    let mut data = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut data, a, b);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header()?;
        writer.write_image_data(&bgra)?;
    }
    ensure!(data.len() <= 32_000_000, "oversize");
    Ok((data, [a, b]))
}
