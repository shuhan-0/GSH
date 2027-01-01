//! Image-space motion only. No application names, target classes or input dispatch.
pub struct Frame {
    w: i32,
    h: i32,
    rgb: Vec<[u8; 3]>,
}

impl Frame {
    pub fn from_rgb([w, h]: [u32; 2], bytes: &[u8]) -> Option<Self> {
        if !(64..=1024).contains(&w)
            || !(64..=1024).contains(&h)
            || bytes.len() != (w * h * 3) as usize
        {
            return None;
        }
        Self::from_pixels(w as usize, h as usize, 3, bytes)
    }
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut reader = png::Decoder::new(bytes).read_info().ok()?;
        let info = reader.info();
        if info.width < 64 || info.height < 64 || reader.output_buffer_size() > 48 * 1024 * 1024 {
            return None;
        }
        let mut raw = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut raw).ok()?;
        if info.bit_depth != png::BitDepth::Eight {
            return None;
        }
        let channels = match info.color_type {
            png::ColorType::Rgba => 4,
            png::ColorType::Rgb => 3,
            _ => return None,
        };
        let (w, h) = (info.width as usize, info.height as usize);
        Self::from_pixels(w, h, channels, &raw)
    }

    fn from_pixels(w: usize, h: usize, channels: usize, raw: &[u8]) -> Option<Self> {
        let step = w.max(h).div_ceil(640);
        let mut rgb = Vec::with_capacity(w.div_ceil(step) * h.div_ceil(step));
        for row in raw.chunks_exact(w * channels).step_by(step) {
            rgb.extend(
                row.chunks_exact(channels)
                    .step_by(step)
                    .map(|p| [p[0], p[1], p[2]]),
            );
        }
        Some(Self {
            w: w.div_ceil(step) as i32,
            h: h.div_ceil(step) as i32,
            rgb,
        })
    }

    // Coordinates in the screenshot are local to its crop. Only the optical
    // center belongs to the full source. Keep room for the complete patch.
    pub fn view_center(&self, [l, t, w, h]: [f64; 4], target: [i32; 2]) -> Option<[i32; 2]> {
        if !(w > 0. && h > 0.) {
            return None;
        }
        let x = ((0.5 - l) / w * self.w as f64).floor() as i32;
        let y = ((0.5 - t) / h * self.h as f64).floor() as i32;
        let r = self.patch_radius(target).max(6);
        ((r..self.w - r).contains(&x) && (r..self.h - r).contains(&y)).then_some([x, y])
    }
    pub fn point(&self, x: i64, y: i64) -> [i32; 2] {
        [
            ((x * self.w as i64 / 1000) as i32).min(self.w - 1),
            ((y * self.h as i64 / 1000) as i32).min(self.h - 1),
        ]
    }
    pub fn units(&self, [x, y]: [i32; 2]) -> [i32; 2] {
        [x * 1000 / self.w, y * 1000 / self.h]
    }
    fn at(&self, x: i32, y: i32) -> [u8; 3] {
        self.rgb[(y * self.w + x) as usize]
    }
    fn patch_radius(&self, [x, y]: [i32; 2]) -> i32 {
        (self.h.min(self.w) / 16)
            .clamp(8, 30)
            .min(x)
            .min(y)
            .min(self.w - 1 - x)
            .min(self.h - 1 - y)
    }

    // Search a sparse square patch around the requested feature. Keep the
    // original patch across corrections so that a weak match cannot drift.
    pub(crate) fn locate(
        &self,
        next: &Self,
        target: [i32; 2],
        center: [i32; 2],
        radius: i32,
    ) -> Option<[i32; 2]> {
        self.match_patch(next, target, center, radius, false)
    }

    // A compact foreground may grow, shrink or cross a dissimilar object.
    // Track its mass, rejecting dispersed or duplicate matches.
    fn cluster(&self, [cx, cy]: [i32; 2], radius: i32, seed: [u8; 3]) -> Option<([i32; 2], i32)> {
        let stride = (radius * 2 + 3) as usize;
        let mut mask = vec![false; stride * stride];
        for y in (cy - radius).max(0)..=(cy + radius).min(self.h - 1) {
            for x in (cx - radius).max(0)..=(cx + radius).min(self.w - 1) {
                let i = (y - cy + radius + 1) as usize * stride + (x - cx + radius + 1) as usize;
                mask[i] = distance(seed, self.at(x, y)) <= 140;
            }
        }
        let mut stack = Vec::new();
        let (mut best, mut second) = (([0, 0], 0), 0);
        for start in 0..mask.len() {
            if !std::mem::take(&mut mask[start]) {
                continue;
            }
            stack.push(start);
            let (mut sx, mut sy, mut n, mut spread) = (0, 0, 0, 0);
            while let Some(i) = stack.pop() {
                let x = (i % stride) as i32 - radius - 1;
                let y = (i / stride) as i32 - radius - 1;
                sx += x;
                sy += y;
                n += 1;
                spread += x * x + y * y;
                for j in [i - 1, i + 1, i - stride, i + stride] {
                    if std::mem::take(&mut mask[j]) {
                        stack.push(j);
                    }
                }
            }
            if n < 16 {
                continue;
            }
            let (x, y) = (sx as f64 / n as f64, sy as f64 / n as f64);
            let variance = spread as f64 / n as f64 - x * x - y * y;
            if variance > n as f64 * 0.29 {
                continue;
            }
            if n > best.1 {
                second = best.1;
                best = ([cx + x.round() as i32, cy + y.round() as i32], n);
            } else {
                second = second.max(n);
            }
        }
        (best.1 > second * 2).then_some(best)
    }

    fn match_patch(
        &self,
        next: &Self,
        [x, y]: [i32; 2],
        [cx, cy]: [i32; 2],
        radius: i32,
        moving: bool,
    ) -> Option<[i32; 2]> {
        if self.w != next.w || self.h != next.h {
            return None;
        }
        let r = self.patch_radius([x, y]);
        if r < 6 {
            return None;
        }
        let mut patch = Vec::new();
        let mut contrast = 0;
        let seed = self.at(x, y);
        for j in -5..=5 {
            for i in -5..=5 {
                let (u, v) = (i * r / 5, j * r / 5);
                let pixel = self.at(x + u, y + v);
                contrast += distance(pixel, seed);
                patch.push((u, v, pixel));
            }
        }
        if contrast < patch.len() as u32 * 18 {
            return None;
        }
        let mut best = (u32::MAX, [0, 0]);
        let mut scores = Vec::new();
        if moving && contrast > patch.len() as u32 * 140 {
            if let Some((origin, area)) = self.cluster([x, y], r * 2, seed) {
                if (origin[0] - x).abs().max((origin[1] - y).abs()) <= r / 3 {
                    let (point, size) = next.cluster([cx, cy], radius + r, seed)?;
                    return (size * 2 >= area
                        && size <= area * 2
                        && (point[0] - cx).abs().max((point[1] - cy).abs()) <= radius)
                        .then_some(point);
                }
            }
        }
        let limit = (contrast / 2).min(patch.len() as u32 * 64);
        for b in (cy - radius).max(r)..=(cy + radius).min(self.h - r - 1) {
            for a in (cx - radius).max(r)..=(cx + radius).min(self.w - r - 1) {
                let mut cost = 0;
                for &(u, v, pixel) in &patch {
                    cost += distance(pixel, next.at(a + u, b + v));
                    if cost > limit {
                        break;
                    }
                }
                if cost <= limit {
                    scores.push((cost, [a, b]));
                    if cost < best.0 {
                        best = (cost, [a, b]);
                    }
                }
            }
        }
        if best.0 == u32::MAX {
            return None;
        }
        let [bx, by] = best.1;
        if scores.iter().any(|&(cost, [a, b])| {
            (a - bx).abs().max((b - by).abs()) > r / 3
                && cost <= best.0 * 5 / 4 + patch.len() as u32 * 3
        }) {
            return None;
        }
        Some(best.1)
    }
}

/// A moving feature need not converge monotonically. Calibrate only on
/// substantial moves, then use bounded corrections until the caller stops.
pub struct Follow {
    target: [i32; 2],
    center: [i32; 2],
    previous: Option<([i32; 2], [i32; 2])>,
    gain: Option<f64>,
    stalled: u8,
}

impl Follow {
    pub fn new(target: [i32; 2], center: [i32; 2]) -> Self {
        Self {
            target,
            center,
            previous: None,
            gain: None,
            stalled: 0,
        }
    }

    /// Call once per fresh frame, after applying the preceding delta.
    /// Zero delta means keep observing. A lost or ambiguous match ends the turn.
    pub fn step(
        &mut self,
        anchor: &Frame,
        image: &Frame,
    ) -> Result<([i32; 2], [i32; 2]), &'static str> {
        if !(0..anchor.w).contains(&self.target[0])
            || !(0..anchor.h).contains(&self.target[1])
            || !(0..anchor.w).contains(&self.center[0])
            || !(0..anchor.h).contains(&self.center[1])
        {
            return Err("invalid_point");
        }
        let (last, [dx, dy]) = self.previous.unwrap_or((self.target, [0, 0]));
        let radius = if self.previous.is_none() {
            84
        } else if dx == 0 && dy == 0 {
            24
        } else {
            64
        };
        let p = anchor
            .match_patch(image, self.target, last, radius, true)
            .ok_or("tracking_lost")?;
        let norm = dx * dx + dy * dy;
        // At steady speed the world can move by the entire correction
        // between samples. Only recalibrate on a substantial turn.
        if norm >= 144 {
            let dot = (last[0] - p[0]) * dx + (last[1] - p[1]) * dy;
            let response = dot as f64 / norm as f64;
            if !(0.05..=4.0).contains(&response) {
                self.stalled += 1;
                if self.stalled >= 2 {
                    return Err("motion_unconfirmed");
                }
            } else {
                self.stalled = 0;
                self.gain = Some(self.gain.map_or(response, |g| g * 0.8 + response * 0.2));
            }
        } else {
            self.stalled = 0;
        }
        let error = [p[0] - self.center[0], p[1] - self.center[1]];
        let dist = (error[0] as f64).hypot(error[1] as f64);
        let delta = if dist <= 3. {
            [0, 0]
        } else {
            let length = self
                .gain
                .map_or(dist.min(14.), |g| (dist.min(34.) / g).clamp(1., 96.));
            error.map(|e| (e as f64 * length / dist).round() as i32)
        };
        self.previous = Some((p, delta));
        Ok((p, delta))
    }
}

fn distance(a: [u8; 3], b: [u8; 3]) -> u32 {
    (0..3).map(|i| a[i].abs_diff(b[i]) as u32).sum()
}

// Shared small RGB representation for clients that compare observations.
pub fn thumbnail(png: &[u8]) -> Option<([u32; 2], Vec<[u8; 3]>)> {
    let f = Frame::decode(png)?;
    Some(([f.w as u32, f.h as u32], f.rgb))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scene(x: i32, y: i32) -> Frame {
        let mut frame = Frame {
            w: 320,
            h: 180,
            rgb: vec![[32; 3]; 320 * 180],
        };
        for j in -6..=6 {
            for i in -6..=6 {
                frame.rgb[((y + j) * 320 + x + i) as usize] = [180, 90, 35];
            }
        }
        frame
    }
    #[test]
    fn follow_resumes_after_centering_and_stops_on_a_lost_or_stalled_view() {
        let anchor = scene(160, 90);
        let mut follow = Follow::new([160, 90], [160, 90]);
        assert_eq!(follow.step(&anchor, &anchor).unwrap().1, [0, 0]);
        let moved = scene(171, 90);
        assert!(follow.step(&anchor, &moved).unwrap().1[0] > 0);
        assert_eq!(follow.step(&anchor, &scene(160, 90)).unwrap().1, [0, 0]);
        assert!(follow.step(&anchor, &scene(151, 90)).unwrap().1[0] < 0);
        assert_eq!(follow.step(&anchor, &scene(30, 90)), Err("tracking_lost"));
        let mut stalled = Follow::new([160, 90], [100, 90]);
        for _ in 0..2 {
            stalled.step(&anchor, &anchor).unwrap();
        }
        assert_eq!(stalled.step(&anchor, &anchor), Err("motion_unconfirmed"));
    }

    #[test]
    fn crop_maps_the_window_center_without_remapping_the_target() {
        let frame = scene(240, 90);
        let target = frame.point(750, 500);
        assert_eq!(target, [240, 90]);
        assert_eq!(
            frame.view_center([0.375, 0.25, 0.5, 0.5], target),
            Some([80, 90])
        );
        assert_eq!(frame.view_center([0.6, 0.25, 0.4, 0.5], target), None);
        assert_eq!(frame.view_center([0.49, 0.25, 0.5, 0.5], target), None);
    }
    #[test]
    fn follows_motion_but_rejects_a_lost_or_repeated_patch() {
        let a = scene(190, 85);
        let mut b = scene(167, 92);
        assert_eq!(a.locate(&b, [190, 85], [190, 85], 40), Some([167, 92]));
        assert_eq!(a.locate(&scene(50, 80), [190, 85], [190, 85], 40), None);
        for j in 79..=91 {
            for i in 184..=196 {
                b.rgb[j * 320 + i] = [180, 90, 35];
            }
        }
        assert_eq!(a.locate(&b, [190, 85], [190, 85], 40), None);
    }
}
