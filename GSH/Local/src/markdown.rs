//! Minimal streaming-safe Markdown block & inline parser for the Rust desktop UI.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpanStyle {
    Normal,
    Bold,
    Code,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Span {
    pub text: String,
    pub style: SpanStyle,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Block {
    Heading { level: u8, spans: Vec<Span> },
    Paragraph(Vec<Span>),
    Bullet { marker: String, spans: Vec<Span> },
    Code { lang: String, lines: Vec<String> },
}

pub fn parse_inline(input: &str) -> Vec<Span> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    let flush = |buf: &mut String, out: &mut Vec<Span>| {
        if !buf.is_empty() {
            out.push(Span {
                text: std::mem::take(buf),
                style: SpanStyle::Normal,
            });
        }
    };

    while i < bytes.len() {
        if bytes[i] == b'`' {
            if let Some(rel) = input[i + 1..].find('`') {
                let content = &input[i + 1..i + 1 + rel];
                if !content.is_empty() {
                    flush(&mut buf, &mut out);
                    out.push(Span {
                        text: content.to_string(),
                        style: SpanStyle::Code,
                    });
                    i += rel + 2;
                    continue;
                }
            }
        }
        if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'*' {
            if let Some(rel) = input[i + 2..].find("**") {
                let content = &input[i + 2..i + 2 + rel];
                if !content.is_empty() {
                    flush(&mut buf, &mut out);
                    out.push(Span {
                        text: content.to_string(),
                        style: SpanStyle::Bold,
                    });
                    i += rel + 4;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    flush(&mut buf, &mut out);
    if out.is_empty() {
        out.push(Span {
            text: String::new(),
            style: SpanStyle::Normal,
        });
    }
    out
}

fn parse_heading(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=3).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if let Some(body) = rest.strip_prefix(' ') {
            return Some((hashes as u8, body.trim()));
        }
    }
    None
}

fn parse_bullet(line: &str) -> Option<(String, &str)> {
    let trimmed = line.trim_start();
    for prefix in ["- ", "* ", "• "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return Some(("•".to_string(), rest.trim_start()));
        }
    }
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if (1..=3).contains(&digits) {
        let rest = &trimmed[digits..];
        if let Some(body) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some((format!("{}.", &trimmed[..digits]), body.trim_start()));
        }
    }
    None
}

fn fence_marker(line: &str) -> Option<(char, usize, &str)> {
    let trimmed = line.trim_start();
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = trimmed.chars().take_while(|&c| c == ch).count();
    if len >= 3 {
        Some((ch, len, trimmed[len..].trim()))
    } else {
        None
    }
}

pub fn parse(input: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut para: Vec<&str> = Vec::new();
    let mut code: Option<(char, usize, String, Vec<String>)> = None;

    let flush_para = |para: &mut Vec<&str>, blocks: &mut Vec<Block>| {
        if !para.is_empty() {
            let joined = para.join("\n");
            blocks.push(Block::Paragraph(parse_inline(&joined)));
            para.clear();
        }
    };

    let normalized = input.replace("\r\n", "\n");
    for raw_line in normalized.lines() {
        if let Some((fch, flen, lang, mut lines)) = code.take() {
            if let Some((c, len, rest)) = fence_marker(raw_line) {
                if c == fch && len >= flen && rest.is_empty() {
                    blocks.push(Block::Code { lang, lines });
                    continue;
                }
            }
            lines.push(raw_line.to_string());
            code = Some((fch, flen, lang, lines));
            continue;
        }
        if let Some((ch, len, lang)) = fence_marker(raw_line) {
            flush_para(&mut para, &mut blocks);
            code = Some((ch, len, lang.to_string(), Vec::new()));
            continue;
        }
        if raw_line.trim().is_empty() {
            flush_para(&mut para, &mut blocks);
            continue;
        }
        if let Some((level, body)) = parse_heading(raw_line) {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Heading {
                level,
                spans: parse_inline(body),
            });
            continue;
        }
        if let Some((marker, body)) = parse_bullet(raw_line) {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Bullet {
                marker,
                spans: parse_inline(body),
            });
            continue;
        }
        para.push(raw_line);
    }

    flush_para(&mut para, &mut blocks);
    if let Some((_, _, lang, lines)) = code {
        blocks.push(Block::Code { lang, lines });
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bold_inline_code_and_unclosed_streaming() {
        let spans = parse_inline("标题是 **Rust**，命令 `screen {}` 和 **未闭合");
        assert_eq!(
            spans,
            vec![
                Span { text: "标题是 ".into(), style: SpanStyle::Normal },
                Span { text: "Rust".into(), style: SpanStyle::Bold },
                Span { text: "，命令 ".into(), style: SpanStyle::Normal },
                Span { text: "screen {}".into(), style: SpanStyle::Code },
                Span { text: " 和 **未闭合".into(), style: SpanStyle::Normal },
            ]
        );
    }

    #[test]
    fn parses_headings_lists_and_fenced_code() {
        let md = "# 标题\n\n普通段落 **加粗**\n- 第一项 `a`\n2. 第二项\n```rust\nfn main() {}\n```";
        let blocks = parse(md);
        assert_eq!(blocks.len(), 5);
        assert!(matches!(&blocks[0], Block::Heading { level: 1, .. }));
        assert!(matches!(&blocks[1], Block::Paragraph(_)));
        assert!(matches!(&blocks[2], Block::Bullet { marker, .. } if marker == "•"));
        assert!(matches!(&blocks[3], Block::Bullet { marker, .. } if marker == "2."));
        assert!(matches!(&blocks[4], Block::Code { lang, lines } if lang == "rust" && lines == &["fn main() {}"]));
    }

    #[test]
    fn keeps_unclosed_code_fence_while_streaming() {
        let blocks = parse("```python\nprint(1)");
        assert_eq!(
            blocks,
            vec![Block::Code {
                lang: "python".into(),
                lines: vec!["print(1)".into()],
            }]
        );
    }
}
