use super::ToolFeedback;
use serde_json::{json, Value};

// A coarse grounding may land at the edge of a small feature. Only snap
// to its centroid when the surrounding band is uniform and the feature is
// isolated. Leave textured patches to the normal image tracker.
pub(super) fn anchor(
    [w, h]: [u32; 2],
    rgb: &[u8],
    point: [u64; 2],
    moving: bool,
) -> Option<[u64; 2]> {
    let (w, h) = (w as usize, h as usize);
    if w < 64 || h < 64 || w > 1024 || h > 1024 || rgb.len() != w * h * 3 {
        return None;
    }
    let x = (point[0] as usize * w / 1000).min(w - 1);
    let y = (point[1] as usize * h / 1000).min(h - 1);
    let r = (w.min(h) / 7)
        .min(64)
        .min(x)
        .min(y)
        .min(w - 1 - x)
        .min(h - 1 - y);
    if r < 6 {
        return None;
    }
    let pixels = rgb.as_chunks::<3>().0;
    // A faint grid or texture crossing the search boundary need not
    // disqualify an isolated, high contrast moving foreground feature.
    let threshold = if moving { 64 } else { 24 };
    let differs = |a: [u8; 3], b: [u8; 3]| (0..3).any(|c| a[c].abs_diff(b[c]) > threshold);
    let bg = pixels[(y - r) * w + x - r];
    let mut sum = [0usize; 2];
    let mut n = 0;
    let mut nearest = r;
    // On a coarse miss pick the nearest contrasting seed. Do not average
    // unrelated foreground objects into a point between them.
    let seed = if moving {
        let mut best = (usize::MAX, bg);
        for j in y - r / 4..=y + r / 4 {
            for i in x - r / 4..=x + r / 4 {
                let p = pixels[j * w + i];
                let d = i.abs_diff(x).pow(2) + j.abs_diff(y).pow(2);
                let contrast = (0..3).map(|c| p[c].abs_diff(bg[c]) as usize).sum::<usize>();
                if differs(p, bg) && d * 16 + 765 - contrast < best.0 {
                    best = (d * 16 + 765 - contrast, p);
                }
            }
        }
        (best.0 != usize::MAX).then_some(best.1)
    } else {
        None
    };
    for j in y - r..=y + r {
        for i in x - r..=x + r {
            let p = pixels[j * w + i];
            if !differs(p, bg) || seed.is_some_and(|s| (0..3).any(|c| p[c].abs_diff(s[c]) > 112)) {
                continue;
            }
            let distance = i.abs_diff(x).max(j.abs_diff(y));
            if distance == r {
                return Some(point);
            }
            nearest = nearest.min(distance);
            sum[0] += i;
            sum[1] += j;
            n += 1;
        }
    }
    if moving && n < 8 {
        return anchor([w as u32, h as u32], rgb, point, false);
    }
    if n < 8 || nearest > r / 4 {
        return None;
    }
    let [a, b] = sum.map(|v| (v + n / 2) / n);
    if a.abs_diff(x).max(b.abs_diff(y)) > r / 2 + 1 || !differs(pixels[b * w + a], bg) {
        return Some(point);
    }
    Some([(a * 1000).div_ceil(w) as u64, (b * 1000).div_ceil(h) as u64])
}

// Only pure relative turns may share a stable central observation.
// Buttons, typing, mixed gestures and final reports always use full validation.
pub(super) fn is_pan(body: Option<&str>) -> bool {
    let Some(call) = body.and_then(|s| crate::parse::parse_gemma_call(s).ok().flatten()) else {
        return false;
    };
    if call.name != "screen" {
        return false;
    }
    let args = Value::Object(call.args);
    if args.get("via").is_some_and(|v| v != "system") {
        return false;
    }
    if let Some(actions) = args["actions"].as_array() {
        actions.len() == 1 && actions[0]["op"] == "moveBy" && args.get("op").is_none()
    } else {
        args["op"] == "moveBy"
    }
}

pub(super) fn describe(before: Option<&[u8]>, feedback: &mut ToolFeedback) {
    let (Some(before), Some(after), Some(text)) =
        (before, feedback.last_png(), feedback.texts.first())
    else {
        return;
    };
    let Ok(mut data) = serde_json::from_str::<Value>(text) else {
        return;
    };
    if data["via"] != "system"
        || data["ok"] != true
        || data["hiddenCenterCursor"] != true
        || !data["receipts"]
            .as_array()
            .is_some_and(|a| a.iter().any(|r| r["op"] == "moveBy"))
    {
        return;
    }
    data["viewFeedback"] = json!(if before == after {
        "identical frame; no visible motion confirmed"
    } else {
        "cursor remained centered; compare scene features before and after, not cursor position"
    });
    feedback.texts[0] = data.to_string();
}

// Validation is an Engine policy. The tool only supplies pixels.
pub(super) fn peripheral(first: &[u8], middle: &[u8], last: &[u8]) -> bool {
    let [Some((a, x)), Some((b, y)), Some((c, z))] =
        [first, middle, last].map(gsh_core::motion::thumbnail)
    else {
        return false;
    };
    a == b && a == c && peripheral_pixels(a, [&x, &y, &z])
}

pub(super) fn peripheral_rgb(size: [u32; 2], images: [&[u8]; 3]) -> bool {
    if images.iter().any(|f| f.len() % 3 != 0) {
        return false;
    }
    peripheral_pixels(size, images.map(|rgb| rgb.as_chunks::<3>().0))
}

fn peripheral_pixels([w, h]: [u32; 2], [a, b, c]: [&[[u8; 3]]; 3]) -> bool {
    if w == 0
        || h == 0
        || w > 1024
        || h > 1024
        || [a, b, c].iter().any(|p| p.len() != (w * h) as usize)
    {
        return false;
    }
    let mut tiles = [0u8; 16 * 10];
    for (i, (&x, (&y, &z))) in a.iter().zip(b.iter().zip(c)).enumerate() {
        if x == y && y == z {
            continue;
        }
        let col = i % w as usize * 16 / w as usize;
        let row = i / w as usize * 10 / h as usize;
        if (4..12).contains(&col) && (2..8).contains(&row) {
            return false;
        }
        tiles[row * 16 + col] |= (x != y) as u8 | (((y != z) as u8) << 1);
    }
    let active = tiles.iter().filter(|&&v| v != 0).count();
    (1..=24).contains(&active)
        && tiles.iter().filter(|&&v| v == 3).count() * 4 >= active * 3
        && !tiles.contains(&2)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_shot_or_a_mixed_batch_still_needs_full_validation() {
        assert!(!is_pan(Some(
            "call:screen{op:<|\"|>look<|\"|>,x:250,y:200}"
        )));
        assert!(is_pan(Some(
            "call:screen{actions:[{op:<|\"|>moveBy<|\"|>,dx:5}]}"
        )));
        assert!(!is_pan(Some(
            "call:screen{actions:[{op:<|\"|>moveBy<|\"|>,dx:5},{op:<|\"|>click<|\"|>}]}"
        )));
        assert!(!is_pan(Some("call:screen{op:<|\"|>click<|\"|>}")));
    }
    #[test]
    fn new_activity_and_central_changes_are_not_ambient() {
        let a = vec![[32u8; 3]; 320 * 180];
        let mut b = vec![[32u8; 3]; 320 * 180];
        let mut c = vec![[32u8; 3]; 320 * 180];
        b[0] = [80; 3];
        c[0] = [100; 3];
        assert!(peripheral_pixels([320, 180], [&a, &b, &c]));
        c[90 * 320 + 160] = [100; 3];
        assert!(!peripheral_pixels([320, 180], [&a, &b, &c]));
        c[90 * 320 + 160] = a[90 * 320 + 160];
        c[319] = [110; 3];
        assert!(!peripheral_pixels([320, 180], [&a, &b, &c]));
    }
}
