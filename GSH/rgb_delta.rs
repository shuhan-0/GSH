//! Lossless RGB24 patches shared by the native video writer and its consumer.
//! The leading revision byte also gives identical images a non-empty payload.
//! Each rectangle is four little-endian u16s (x,y,width,height) then RGB rows.

pub const FORMAT: &str = "rgb24-golden.v1";

#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    fn rows(self, pitch: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
        (self.y..self.y + self.h).map(move |y| {
            let start = y * pitch + self.x * 3;
            start..start + self.w * 3
        })
    }
}

fn pitch([w, h]: [u32; 2], len: usize) -> Option<usize> {
    if !(1..=1024).contains(&w) || !(1..=1024).contains(&h) || len != (3 * w * h) as usize {
        return None;
    }
    Some(3 * w as usize)
}

#[allow(dead_code)]
pub fn encode(size: [u32; 2], base: &[u8], rgb: &[u8]) -> Option<Vec<u8>> {
    let pitch = pitch(size, rgb.len())?;
    if base.len() != rgb.len() {
        return None;
    }
    // Plan before copying pixels. A dense update may merge all the way to
    // the root, in which case the writer can send the original RGB directly.
    fn visit(r: Rect, pitch: usize, base: &[u8], rgb: &[u8], blocks: &mut Vec<Rect>) -> usize {
        let Rect { x, y, w, h } = r;
        let longest = w.max(h);
        if longest <= 8 {
            if r.rows(pitch).all(|i| base[i.clone()] == rgb[i]) {
                return 0;
            }
        } else {
            let start = blocks.len();
            let cut = (longest * 618034 + 500000) / 1000000;
            let (left, right) = if w >= h {
                (
                    Rect { w: cut, ..r },
                    Rect {
                        x: x + cut,
                        w: w - cut,
                        ..r
                    },
                )
            } else {
                (
                    Rect { h: cut, ..r },
                    Rect {
                        y: y + cut,
                        h: h - cut,
                        ..r
                    },
                )
            };
            let cost =
                visit(left, pitch, base, rgb, blocks) + visit(right, pitch, base, rgb, blocks);
            // Include rectangle headers when deciding whether to coalesce.
            if cost < 8 + w * h * 3 {
                return cost;
            }
            blocks.truncate(start);
        }
        blocks.push(r);
        8 + w * h * 3
    }
    let mut blocks = Vec::new();
    let bytes = 1 + visit(
        Rect {
            x: 0,
            y: 0,
            w: size[0] as usize,
            h: size[1] as usize,
        },
        pitch,
        base,
        rgb,
        &mut blocks,
    );
    if bytes >= rgb.len() {
        return None;
    }
    let mut out = Vec::with_capacity(bytes);
    out.push(1);
    for r in blocks {
        for n in [r.x, r.y, r.w, r.h] {
            out.extend_from_slice(&(n as u16).to_le_bytes());
        }
        for row in r.rows(pitch) {
            out.extend_from_slice(&rgb[row]);
        }
    }
    Some(out)
}

#[allow(dead_code)]
pub fn decode(size: [u32; 2], base: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let pitch = pitch(size, base.len())?;
    if data.len() >= base.len() {
        return None;
    }
    let mut rest = data.strip_prefix(&[1])?;
    let mut rgb = base.to_vec();
    let mut remaining = base.len();
    while !rest.is_empty() {
        let (hdr, body) = rest.split_at_checked(8)?;
        let [x, y, w, h] = [0, 2, 4, 6].map(|i| u16::from_le_bytes([hdr[i], hdr[i + 1]]) as usize);
        if w == 0 || h == 0 || x + w > size[0] as usize || y + h > size[1] as usize {
            return None;
        }
        remaining = remaining.checked_sub(3 * w * h)?;
        let (pixels, tail) = body.split_at_checked(3 * w * h)?;
        for (row, src) in (Rect { x, y, w, h })
            .rows(pitch)
            .zip(pixels.chunks_exact(w * 3))
        {
            rgb[row].copy_from_slice(src);
        }
        rest = tail;
    }
    Some(rgb)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sparse_changes_round_trip_at_odd_edges_and_dense_changes_use_full_rgb() {
        let size = [127, 93];
        let base = vec![12; 127 * 93 * 3];
        let mut next = base.clone();
        next[0] = 13;
        next[3 * (50 * 127 + 46) + 1] = 200;
        *next.last_mut().unwrap() = 11;
        let patch = encode(size, &base, &next).unwrap();
        assert_eq!(decode(size, &base, &patch).unwrap(), next);
        assert!(decode(size, &base, &patch[..patch.len() - 1]).is_none());
        assert!(decode(size, &base, &[1, 255, 255, 0, 0, 1, 0, 1, 0, 0, 0, 0]).is_none());
        assert_eq!(encode(size, &base, &base).unwrap(), [1]);
        assert!(encode(size, &base, &vec![255; base.len()]).is_none());
    }
}
