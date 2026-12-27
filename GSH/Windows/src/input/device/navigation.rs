//! Preserve the active end of a selection across requests. EM_GETSEL only
//! returns sorted offsets, even when the caret moved to the left.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Selection {
    hwnd: HWND,
    anchor: usize,
    caret: usize,
}

fn previous(text: &[u16], at: usize) -> usize {
    let i = at.saturating_sub(1);
    if i > 0 && pair(text[i - 1], text[i]) {
        i - 1
    } else {
        i
    }
}

fn next(text: &[u16], at: usize) -> usize {
    if at >= text.len() {
        return text.len();
    }
    if at + 1 < text.len() && pair(text[at], text[at + 1]) {
        at + 2
    } else {
        at + 1
    }
}

fn pair(first: u16, second: u16) -> bool {
    (first == 13 && second == 10)
        || ((0xd800..=0xdbff).contains(&first) && (0xdc00..=0xdfff).contains(&second))
}

fn category(text: &[u16], i: usize) -> u8 {
    let c = char::decode_utf16(text[i..].iter().copied())
        .next()
        .unwrap()
        .unwrap_or(char::REPLACEMENT_CHARACTER);
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

fn horizontal(text: &[u16], mut at: usize, right: bool, word: bool) -> usize {
    if !word {
        return if right {
            next(text, at)
        } else {
            previous(text, at)
        };
    }
    if right {
        if at < text.len() {
            let kind = category(text, at);
            while at < text.len() && category(text, at) == kind {
                at = next(text, at);
            }
            while at < text.len() && category(text, at) == 0 {
                at = next(text, at);
            }
        }
    } else {
        while at > 0 && category(text, previous(text, at)) == 0 {
            at = previous(text, at);
        }
        if at > 0 {
            let kind = category(text, previous(text, at));
            while at > 0 && category(text, previous(text, at)) == kind {
                at = previous(text, at);
            }
        }
    }
    at
}

fn contents(h: HWND) -> Result<Option<Vec<u16>>> {
    // Do not inspect masked fields to find word boundaries.
    if unsafe { GetWindowLongW(h, GWL_STYLE) } & 0x20 != 0 || send_control(h, 0x00d2, 0, 0)? != 0 {
        return Ok(None);
    }
    let len = send_control(h, WM_GETTEXTLENGTH, 0, 0)?;
    if len >= 0xffff {
        return Ok(None);
    }
    let mut text = vec![0u16; len + 1];
    let n = send_control(h, WM_GETTEXT, text.len(), text.as_mut_ptr() as isize)?;
    ensure!(n <= len, "selection_out_of_range");
    text.truncate(n);
    // Rich Edit stores a paragraph break as one position even when WM_GETTEXT
    // returns CRLF. Keep plain Edit's two UTF-16 positions.
    if rich_edit(h) {
        let mut last = 0;
        text.retain(|&unit| {
            let keep = unit != 10 || last != 13;
            last = unit;
            keep
        });
    }
    Ok(Some(text))
}

impl Device {
    // Only Ok(false) permits fallback to a key message. A timeout, stale
    // selection, or any error after EM_SETSEL must never repeat the action.
    pub(super) fn navigate(&mut self, w: Window, h: HWND, vk: u16) -> Result<bool> {
        let raw = send_control(h, 0x00b0, 0, 0)? as u32;
        if raw == u32::MAX {
            return Ok(false);
        }
        let (start, end) = ((raw & 65535) as usize, (raw >> 16) as usize);
        let prior = self.selection.filter(|s| {
            s.hwnd == h && s.anchor.min(s.caret) == start && s.anchor.max(s.caret) == end
        });
        let right = matches!(vk, 35 | 39);
        let caret = prior.map_or(if right { end } else { start }, |s| s.caret);
        let anchor = prior.map_or(if right { start } else { end }, |s| s.anchor);
        let destination = match vk {
            37 | 39 if !self.shift() && !self.ctrl() && start != end => {
                if right {
                    end
                } else {
                    start
                }
            }
            37 | 39 => {
                let Some(text) = contents(h)? else {
                    return Ok(false);
                };
                ensure!(caret <= text.len(), "selection_out_of_range");
                horizontal(&text, caret, right, self.ctrl())
            }
            36 if self.ctrl() => 0,
            35 if self.ctrl() => send_control(h, WM_GETTEXTLENGTH, 0, 0)?,
            35 | 36 => {
                let line = send_control(h, 0x00c9, caret, 0)?;
                let first = send_control(h, 0x00bb, line, 0)?;
                if first > 65535 {
                    return Ok(false);
                }
                if right {
                    first + send_control(h, 0x00c1, caret, 0)?
                } else {
                    first
                }
            }
            _ => bail!("unsupported_key"),
        };
        let anchor = if self.shift() { anchor } else { destination };
        ensure!(
            inside(w, h) && self.target(w)? == h,
            "keyboard_target_changed"
        );
        ensure!(
            send_control(h, 0x00b0, 0, 0)? as u32 == raw,
            "selection_changed"
        );
        send_control(h, 0x00b1, anchor, destination as isize)?;
        self.selection = Some(Selection {
            hwnd: h,
            anchor,
            caret: destination,
        });
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utf16_navigation_preserves_surrogates_and_lines() {
        let text: Vec<_> = "one  two\r\n🌙".encode_utf16().collect();
        assert_eq!(horizontal(&text, 0, true, true), 5);
        assert_eq!(horizontal(&text, 8, false, true), 5);
        assert_eq!(horizontal(&text, 5, false, true), 0);
        assert_eq!(next(&text, 8), 10);
        assert_eq!(previous(&text, 12), 10);
        assert_eq!(next(&text, 10), 12);
        assert_eq!(previous(&text, 10), 8);
        assert_eq!(next(&text, text.len()), text.len());
        assert_eq!(previous(&text, 0), 0);
        assert_eq!(next(&[0xd800, 65], 0), 1);
        assert_eq!(previous(&[65, 0xdc00], 2), 1);
    }
}
