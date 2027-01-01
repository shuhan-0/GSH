//! Optional single-step latency compensation. No object detector, persistent
//! track or cross-command state. Inputs are the model's point and two RGB views.
use gsh_core::client::VideoSample;

type Pt = [i32; 2];
fn patch(frame: &VideoSample, [x, y]: Pt) -> Option<[i32; 49]> {
    let [w, h] = frame.extent;
    if x < 6 || y < 6 || x + 6 >= w as i32 || y + 6 >= h as i32 {
        return None;
    }
    let mut out = [0; 49];
    for (n, v) in out.iter_mut().enumerate() {
        let i = (y - 6 + 2 * (n / 7) as i32) as usize * w as usize
            + (x - 6 + 2 * (n % 7) as i32) as usize;
        let rgb = frame.rgb.get(3 * i..3 * i + 3)?;
        *v = (rgb[0] as i32 + 2 * rgb[1] as i32 + rgb[2] as i32) / 4;
    }
    Some(out)
}

fn search(a: &VideoSample, b: &VideoSample, p: Pt, r: i32) -> Option<Pt> {
    let template = patch(a, p)?;
    let mean = template.iter().sum::<i32>() / 49;
    if template.iter().map(|x| (x - mean).abs()).sum::<i32>() < 49 * 8 {
        return None;
    }
    let cost = |at| -> Option<i32> {
        let target = patch(b, at)?;
        Some(
            template
                .iter()
                .zip(target)
                .map(|(x, y)| (x - y).abs())
                .sum(),
        )
    };
    let base = cost(p)?;
    if base < 49 * 4 {
        return None;
    }
    let mut best = (base, p);
    let mut scores = Vec::new();
    // Full integer search: a stride of two aliases high-frequency texture
    // after odd-pixel motion and can miss the correct basin entirely.
    for j in -r..=r {
        for i in -r..=r {
            let q = [p[0] + i, p[1] + j];
            if let Some(e) = cost(q) {
                scores.push((e, q));
                if e < best.0 {
                    best = (e, q);
                }
            }
        }
    }
    let (err, [x, y]) = best;
    // Require a unique local minimum away from the search boundary.
    if err > 49 * 12
        || err * 2 >= base
        || (x - p[0]).abs().max((y - p[1]).abs()) >= r
        || scores
            .iter()
            .any(|(e, [i, j])| (x - i).abs().max((y - j).abs()) > 3 && *e <= err + 49 * 3)
    {
        return None;
    }
    Some([x, y])
}

pub(super) fn offset(a: &VideoSample, b: &VideoSample, point: Pt) -> Option<Pt> {
    if !b.accepts_input_from(a, true) || b.version <= a.version || b.timestamp_ms <= a.timestamp_ms
    {
        return None;
    }
    let wh = a.extent.map(|n| n as i32 - 1);
    let r = (wh[0].min(wh[1]) / 16).min(20);
    if r < 4 || point.iter().any(|v| !(0..=1000).contains(v)) {
        return None;
    }
    let p = std::array::from_fn(|i| (point[i] * wh[i] + 500) / 1000);
    let q = search(a, b, p, r)?;
    let rev = search(b, a, q, r)?;
    if (rev[0] - p[0]).abs().max((rev[1] - p[1]).abs()) > 1 {
        return None;
    }
    Some(std::array::from_fn(|i| {
        point[i] + (((q[i] - p[i]) * 1000) as f64 / wh[i] as f64).round() as i32
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(v: u64, shift: i32) -> VideoSample {
        let mut rgb = vec![0u8; 160 * 160 * 3];
        for y in 67..93 {
            for x in 68..92 {
                let i = ((y * 160 + x + shift) * 3) as usize;
                rgb[i..i + 3].fill(((x * 71 + y * x * 47) % 251) as u8);
            }
        }
        VideoSample {
            connection: 1,
            epoch: 1,
            version: v,
            timestamp_ms: v * 80,
            image_id: v.to_string(),
            size: [160., 160.],
            pixels: [0., 0., 160., 160.],
            extent: [160, 160],
            rgb,
        }
    }
    #[test]
    fn translation_requires_texture_and_consistent_views() {
        let a = frame(1, 0);
        let mut b = frame(2, 5);
        assert_eq!(offset(&a, &b, [500, 500]), Some([531, 500]));
        assert_eq!(offset(&a, &b, [200, 200]), None);
        assert_eq!(offset(&a, &frame(2, 0), [500, 500]), None);
        assert_eq!(offset(&a, &frame(2, 38), [500, 500]), None);
        b.epoch += 1;
        assert_eq!(offset(&a, &b, [500, 500]), None);
    }
}
