//! Image-space motion only. No application names, target classes or input dispatch.
pub(crate) struct Frame {
    w: i32,
    h: i32,
    rgb: Vec<[u8; 3]>,
}

impl Frame {
    pub(crate) fn from_rgb([w, h]: [u32; 2], bytes: &[u8]) -> Option<Self> {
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
    pub fn locate(
        &self,
        next: &Self,
        [x, y]: [i32; 2],
        [cx, cy]: [i32; 2],
        radius: i32,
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
        for j in -5..=5 {
            for i in -5..=5 {
                let (u, v) = (i * r / 5, j * r / 5);
                let pixel = self.at(x + u, y + v);
                contrast += distance(pixel, self.at(x, y));
                patch.push((u, v, pixel));
            }
        }
        if contrast < patch.len() as u32 * 18 {
            return None;
        }
        let mut best = (u32::MAX, [0, 0]);
        let mut scores = Vec::new();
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
