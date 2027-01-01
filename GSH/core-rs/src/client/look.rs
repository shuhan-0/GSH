//! One bounded visual control loop. A look never presses any key or button.
use super::*;
use crate::motion::Frame;

struct Turn {
    anchor: Frame,
    target: [i32; 2],
    center: [i32; 2],
    point: [i32; 2],
    gain: Option<f64>,
}

impl Turn {
    fn remaining(&self) -> f64 {
        let [x, y] = self.error();
        (x as f64).hypot(y as f64)
    }
    fn error(&self) -> [i32; 2] {
        let [x, y] = self.center;
        [self.point[0] - x, self.point[1] - y]
    }
    fn next(&self) -> Option<[i32; 2]> {
        let [x, y] = self.error();
        let distance = self.remaining();
        if distance <= 3. {
            return None;
        }
        // First measure the response. Later moves remain within the tracker's
        // search window even when the target is far from the center.
        let length = self.gain.map_or(distance.min(16.), |gain| {
            (distance.min(46.) / gain).clamp(1., 160.)
        });
        Some([x, y].map(|n| (n as f64 * length / distance).round() as i32))
    }
    fn observe(&mut self, frame: &Frame, [dx, dy]: [i32; 2]) -> Result<(), &'static str> {
        let point = self
            .anchor
            .locate(frame, self.target, self.point, 72)
            .ok_or("tracking_lost")?;
        let [x, y] = [self.point[0] - point[0], self.point[1] - point[1]];
        let dot = x * dx + y * dy;
        let gain = dot as f64 / (dx * dx + dy * dy) as f64;
        if dot <= 0 || (x * dy - y * dx).abs() > dot / 2 || !(0.03..=4.).contains(&gain) {
            return Err("motion_unconfirmed");
        }
        let remaining =
            ((point[0] - self.center[0]) as f64).hypot((point[1] - self.center[1]) as f64);
        if self.gain.is_some() && remaining >= self.remaining() {
            return Err("motion_not_converging");
        }
        self.point = point;
        self.gain = Some(gain);
        Ok(())
    }
}

pub(super) fn run(
    c: &Connection,
    input: &Value,
    page: bool,
    cancel: &AtomicBool,
) -> Result<CallOutput, CoreError> {
    if input["actions"].as_array().is_none_or(|a| a.len() != 1) || input.get("waitMs").is_some() {
        return Err(CoreError::with_hint(
            "look_requires_single_action",
            "Use screen op look with x,y alone. Check the returned frame before further input.",
        ));
    }
    if !WINDOWS
        || page
        || c.desktop
        || c.background_only
        || !c.system_input
        || input.get("via").is_some_and(|v| v != "system")
    {
        return Err(CoreError::new("look_requires_system_window"));
    }
    if c.input.lock().unwrap().held() {
        return Err(CoreError::new("input_route_held"));
    }
    let e = &input["actions"][0];
    let tracking = e
        .get("trackMs")
        .map(|v| {
            v.as_u64()
                .filter(|ms| (1..=3000).contains(ms))
                .map(Duration::from_millis)
                .ok_or_else(|| CoreError::new("invalid_track_duration"))
        })
        .transpose()?;
    let coordinate = |key: &str| {
        e[key]
            .as_i64()
            .filter(|n| (0..=1000).contains(n))
            .ok_or_else(|| CoreError::new("point_required"))
    };
    let (x, y) = (coordinate("x")?, coordinate("y")?);
    let raw = c
        .tail
        .lock()
        .unwrap()
        .raw
        .clone()
        .ok_or_else(|| CoreError::new("refresh_view_first"))?;
    let rgb = |id: &str| {
        let sample = c.observations.as_ref()?.get(id)?;
        Frame::from_rgb(sample.extent, &sample.rgb)
    };
    let anchor = rgb(&raw.image_id)
        .or_else(|| Frame::decode(&raw.png))
        .ok_or_else(|| CoreError::new("invalid_image"))?;
    let target = anchor.point(x, y);
    let center = anchor.view_center(crate::screen::viewport(&raw.meta()), target)
        .ok_or_else(|| CoreError::with_hint(
            "look_full_view_required",
            "Use vision action view with full:true and choose x,y on that image. The crop excludes the center or its tracking area.",
        ))?;
    // Only accelerate the existing RGB subscription during this one turn.
    // No extra capturer, model decode, or input owner between corrections.
    struct Tracking<'a>(&'a AtomicBool);
    impl Drop for Tracking<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let stream = c.observations.as_ref().filter(|_| raw.png.is_empty());
    let _tracking = stream.map(|s| {
        s.tracking.store(true, Ordering::Release);
        Tracking(&s.tracking)
    });
    let capture = |after| {
        if let Some(s) = stream {
            s.acquire(c, cancel, after)
                .ok_or_else(|| CoreError::new("fresh_video_required"))
        } else {
            sample_conn(c, cancel, true)
        }
    };
    let mut shot = capture(None)?;
    let mut turn = Turn {
        anchor,
        target,
        center,
        point: target,
        gain: None,
    };
    let mut trace = Vec::<Value>::new();
    let mut result = json!({"via":"system","sent":false,"done":0});
    let mut reason = None;
    let mut centered = false;
    let mut last_delta = None;
    let mut follow = tracking.map(|_| crate::motion::Follow::new(target, center));
    let started = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) {
            reason = Some("aborted");
            break;
        }
        if !c.tail.lock().unwrap().raw.as_ref().is_some_and(|r| {
            r.capture_epoch == raw.capture_epoch
                && r.size == raw.size
                && r.pixels == raw.pixels
                && r.image_size == raw.image_size
        }) {
            reason = Some("geometry_changed");
            break;
        }
        if shot.data["hiddenCenterCursor"] != true {
            reason = Some("center_cursor_not_detected");
            break;
        }
        let Some(image) = shot.data["imageID"]
            .as_str()
            .and_then(rgb)
            .or_else(|| shot.png.as_deref().and_then(Frame::decode))
        else {
            reason = Some("invalid_image");
            break;
        };
        let next = if let Some(tracker) = follow.as_mut() {
            let (point, delta) = match tracker.step(&turn.anchor, &image) {
                Ok(step) => step,
                Err(code) => {
                    reason = Some(code);
                    break;
                }
            };
            turn.point = point;
            if last_delta.is_some() {
                trace.last_mut().unwrap()["after"] = json!(turn.anchor.units(point));
            }
            if tracking.is_some_and(|limit| started.elapsed() >= limit) {
                centered = delta == [0, 0];
                break;
            }
            if delta == [0, 0] {
                last_delta = None;
                thread::sleep(Duration::from_millis(12));
                match capture(None) {
                    Ok(next) => shot = next,
                    Err(e) => {
                        result["viewError"] = json!(e.code);
                        reason = Some("capture_failed");
                        break;
                    }
                }
                continue;
            }
            Some(delta)
        } else {
            if let (Some(delta), Some(step)) = (last_delta, trace.last_mut()) {
                if let Err(e) = turn.observe(&image, delta) {
                    reason = Some(e);
                    break;
                }
                step["after"] = json!(turn.anchor.units(turn.point));
            } else {
                // Reacquire on a fresh frame before the first real movement.
                let Some(point) = turn.anchor.locate(&image, target, target, 12) else {
                    reason = Some("tracking_lost");
                    break;
                };
                turn.point = point;
            }
            turn.next()
        };
        let Some([dx, dy]) = next else {
            centered = true;
            break;
        };
        if trace.len() >= 120
            || tracking.is_none()
                && (trace.len() >= 12 || started.elapsed() > Duration::from_millis(1200))
        {
            reason = Some("correction_limit");
            break;
        }
        let previous = c
            .tail
            .lock()
            .unwrap()
            .raw
            .as_ref()
            .map(|r| r.version)
            .ok_or_else(|| CoreError::new("refresh_view_first"))?;
        let wait = if stream.is_some() { 12 } else { 32 };
        let move_arg = json!({"via":"system","waitMs":wait,"actions":[{"op":"moveBy","dx":dx,"dy":dy,"durationMs":16}]});
        let mut batch = actions::compile(&move_arg, None, false)?;
        batch.look_epoch = Some(raw.capture_epoch);
        let sent = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let (out, _) = actions::run(c, batch, false, cancel)?;
        trace.push(json!({"dx":dx,"dy":dy,"before":turn.anchor.units(turn.point),"actionID":out.data["actionID"],"sent":out.data["sent"]}));
        // Never attach the pre-move screenshot to a partial or failed move.
        // Require a new sample before reusing its geometry for another action.
        c.needs_view.store(true, Ordering::Relaxed);
        if out.data["ok"] != true {
            result = out.data;
            if trace.len() > 1 {
                result["sent"] = json!(true);
            }
            result["viewError"] = json!("refresh_view_first");
            reason = Some("input_interrupted");
            break;
        }
        result["sent"] = json!(true);
        result["actionID"] = out.data["actionID"].clone();
        last_delta = Some([dx, dy]);
        match capture(Some((previous, sent))) {
            Ok(next) => shot = next,
            Err(e) => {
                result["viewError"] = json!(e.code);
                reason = Some("capture_failed");
                break;
            }
        }
    }
    if result.get("viewError").is_some() {
        let mut tail = c.tail.lock().unwrap();
        if tail
            .raw
            .as_ref()
            .is_some_and(|r| shot.data["imageID"] == r.image_id)
        {
            tail.raw = None;
        }
        shot = CallOutput::from_value(json!({}));
    }
    result["centered"] = json!(centered);
    let complete = reason.is_none() && (centered || tracking.is_some());
    result["ok"] = json!(complete);
    result["done"] = json!(usize::from(complete));
    result["centerPoint"] = json!(turn.anchor.units(turn.center));
    result["lookSteps"] = json!(trace);
    result["lookMs"] = json!(started.elapsed().as_millis() as u64);
    if let Some(code) = reason {
        if result["error"].is_null() {
            result["error"] = json!(code);
        }
        if result["hint"].is_null() {
            result["hint"] =
                json!("Look stopped. Check the latest view before retrying. No click was sent.");
        }
    } else {
        result["trackedPoint"] = json!(turn.anchor.units(turn.point));
    }
    shot.merge_json(result);
    Ok(shot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene([x, y]: [i32; 2]) -> Frame {
        let mut rgb = vec![32u8; 320 * 180 * 3];
        for j in y - 6..=y + 6 {
            for i in x - 6..=x + 6 {
                let k = ((j * 320 + i) * 3) as usize;
                rgb[k..k + 3].copy_from_slice(&[180, 90, 35]);
            }
        }
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, 320, 180);
        encoder.set_color(png::ColorType::Rgb);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&rgb)
            .unwrap();
        Frame::decode(&png).unwrap()
    }

    fn turn() -> Turn {
        let target = [242, 55];
        Turn {
            anchor: scene(target),
            target,
            center: [160, 90],
            point: target,
            gain: None,
        }
    }

    #[test]
    fn corrects_for_unknown_mouse_sensitivity_using_measured_displacement() {
        for gains in [[0.3; 5], [0.6; 5], [1.3; 5], [0.55, 0.67, 0.68, 0.68, 0.68]] {
            let mut turn = turn();
            let mut actual = turn.target;
            for gain in gains {
                let Some(delta) = turn.next() else { break };
                for i in 0..2 {
                    actual[i] -= (delta[i] as f64 * gain).round() as i32;
                }
                turn.observe(&scene(actual), delta).unwrap();
            }
            assert_eq!(turn.point, actual);
            assert_eq!(turn.next(), None, "gain={gains:?}, end={actual:?}");
        }
    }

    #[test]
    fn far_target_with_fixed_reticle_and_variable_sensitivity() {
        let scene = |[x, y]: [i32; 2]| {
            let mut rgb = vec![26u8; 480 * 300 * 3];
            for b in y - 10..=y + 10 {
                for a in x - 10..=x + 10 {
                    if (a - x).pow(2) + (b - y).pow(2) <= 100 {
                        let k = ((b * 480 + a) * 3) as usize;
                        rgb[k..k + 3].copy_from_slice(&[80, 217, 170]);
                    }
                }
            }
            for n in -5..=5 {
                for (a, b) in [(240 + n, 150), (240, 150 + n)] {
                    let k = ((b * 480 + a) * 3) as usize;
                    rgb[k..k + 3].fill(255);
                }
            }
            Frame::from_rgb([480, 300], &rgb).unwrap()
        };
        for target in [[451, 41], [27, 259], [40, 92], [445, 222]] {
            for sensitivity in [0.2, 0.6, 1.5, 3.5] {
                let mut turn = Turn {
                    anchor: scene(target),
                    target,
                    center: [240, 150],
                    point: target,
                    gain: None,
                };
                let mut actual = target;
                let mut steps = 0;
                while let Some(delta) = turn.next() {
                    assert!(steps < 12);
                    for i in 0..2 {
                        actual[i] -= (delta[i] as f64 * sensitivity).round() as i32;
                    }
                    turn.observe(&scene(actual), delta).unwrap();
                    steps += 1;
                }
                let error = ((actual[0] - 240) as f64).hypot((actual[1] - 150) as f64);
                println!("target={target:?} gain={sensitivity} steps={steps} error={error:.1}px");
                assert!(error <= 3.);
            }
        }
    }

    #[test]
    fn stationary_wrong_direction_and_lost_features_cannot_calibrate_a_turn() {
        let mut turn = turn();
        let delta = turn.next().unwrap();
        for point in [turn.target, [260, 47], [242, 80]] {
            assert_eq!(
                turn.observe(&scene(point), delta),
                Err("motion_unconfirmed")
            );
        }
        assert_eq!(turn.observe(&scene([64, 80]), delta), Err("tracking_lost"));
        assert_eq!(turn.gain, None);
        assert_eq!(turn.point, turn.target);
    }
}
