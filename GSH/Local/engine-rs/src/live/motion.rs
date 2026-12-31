use super::ToolFeedback;
use serde_json::{json, Value};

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
