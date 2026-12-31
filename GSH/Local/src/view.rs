use crate::canvas::*;
use crate::markdown::{self, Block, Span, SpanStyle};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    New,
    Settings,
    Model,
    Control,
    Mic,
    ClearAnnotations,
    Submit,
    Example(usize),
    Picture(usize),
    Copy(usize),
    ClosePicture,
    PrevPicture,
    NextPicture,
    Bottom,
}
use Action::*;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct TextPos {
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, Debug)]
struct StyledSeg {
    start_col: usize,
    end_col: usize,
    x_offset: i32,
    width: i32,
    spec: FontSpec,
    color: u32,
    code_bg: bool,
}

#[derive(Clone, Debug)]
pub struct LayoutLine {
    pub content_y: i32,
    pub x: i32,
    pub h: i32,
    pub text: String,
    pub xs: Vec<i32>,
    pub soft_wrap: bool,
    pub group: usize,
    segs: Vec<StyledSeg>,
}

enum Decor {
    UserBubble(Rect),
    SteerChip(i32, String),
    Logo(i32),
    BulletMarker(i32, i32, String),
    CodeBox(Rect, String),
    Step(i32, usize, usize),
    Meta(usize, i32, String, bool),
}

// Finished turns keep their measured text and card positions across token,
// pointer and scroll events. Only the in-progress tail needs fresh layout.
#[derive(Default)]
struct HistoryLayout {
    width: i32,
    turns: usize,
    y: i32,
    group: usize,
    lines: usize,
    decor: Vec<Decor>,
    fixed_decor: usize,
}

pub const EXAMPLES: [&str; 3] = [
    "在临时浏览器中打开 https://www.python.org/ ，告诉我首页上最新两条新闻的标题和日期。",
    "看看我现在打开了哪些窗口，按应用归类。",
    "帮我把下面这段话改得简洁自然，保留原意。\r\n\r\n",
];

pub fn model_name(name: &str) -> &'static str {
    match name {
        "qwen3.5-4b" => "Qwen3.5 4B · 视觉",
        "gui-owl-2b" => "GUI-Owl 1.5 2B · 视觉",
        "gemma4-e4b" => "Gemma-4-E4B · 视听",
        "gemma4" => "Gemma-4-E2B · 视听",
        _ => "未找到模型",
    }
}

pub fn seconds(ms: &Value) -> String {
    ms.as_f64()
        .map_or("—".into(), |t| format!("{:.2} 秒", t / 1000.))
}

fn find_col(xs: &[i32], rel_x: i32) -> usize {
    if xs.len() <= 1 || rel_x <= xs[0] {
        return 0;
    }
    for i in 0..xs.len() - 1 {
        let mid = (xs[i] + xs[i + 1]) / 2;
        if rel_x < mid {
            return i;
        }
    }
    xs.len() - 1
}

pub fn extract_selection(lines: &[LayoutLine], anchor: TextPos, focus: TextPos) -> Option<String> {
    if anchor == focus || lines.is_empty() {
        return None;
    }
    let (a, b) = if anchor < focus { (anchor, focus) } else { (focus, anchor) };
    let last = b.line.min(lines.len() - 1);
    let mut out = String::new();
    for idx in a.line..=last {
        let line = &lines[idx];
        let chars: Vec<char> = line.text.chars().collect();
        let start = if idx == a.line { a.col.min(chars.len()) } else { 0 };
        let end = if idx == last { b.col.min(chars.len()) } else { chars.len() };
        if idx > a.line {
            let prev = &lines[idx - 1];
            if prev.group != line.group {
                out.push_str("\n\n");
            } else if !prev.soft_wrap {
                out.push('\n');
            }
        }
        if start < end {
            for &ch in &chars[start..end] {
                out.push(ch);
            }
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || ('\u{4e00}'..='\u{9fff}').contains(&c)
}

#[derive(Default)]
pub struct View {
    pub state: Value,
    pub turns: Vec<Value>,
    pub live: bool,
    pub fast: bool,
    pub control: bool,
    pub stream: bool,
    pub hive: bool,
    pub animations: bool,
    pub model: String,
    pub error: String,
    pub waiting: bool,
    pub steering: bool,
    pub recording: bool,
    pub mic_level: u8,
    pub has_input: bool,
    pub preview: Option<(usize, Option<crate::runtime::Picture>)>,
    pub hover: Option<Action>,
    pub selection: Option<(TextPos, TextPos)>,
    hits: Vec<(Rect, Action)>,
    lines_cache: Vec<LayoutLine>,
    history_layout: HistoryLayout,
    history_clip: Rect,
    history_offset: i32,
    scroll: i32,
    max_scroll: i32,
    pub w: i32,
    pub h: i32,
    pub lines: i32,
}

#[derive(Clone, Copy)]
struct SpanLayout {
    size: i32,
    bold: bool,
    color: u32,
    x: i32,
    max_w: i32,
    group: usize,
}

impl View {
    pub fn new() -> Self {
        Self {
            live: true,
            fast: false,
            control: true,
            stream: true,
            hive: gsh_local_engine::live::hive_default(),
            animations: true,
            ..Self::default()
        }
    }

    pub fn invalidate_layout(&mut self) {
        self.lines_cache.clear();
        self.history_layout = HistoryLayout::default();
        self.selection = None;
    }

    pub fn patch(&mut self, mut msg: Value) -> bool {
        if let Some(error) = msg["error"].as_str() {
            self.waiting = false;
            self.error = error.to_string();
            return false;
        }
        if self.state["id"] != msg["id"] {
            // Use the engine's defaults on startup and its retained choices on reset.
            self.model = msg["model"].as_str().unwrap_or_default().into();
            self.control = msg["control"].as_bool().unwrap_or(self.control);
            self.fast = msg["fast"].as_bool().unwrap_or(self.fast);
            self.live = msg["live"].as_bool().unwrap_or(self.live);
            self.hive = msg["hive"].as_bool().unwrap_or(self.hive);
            self.animations = msg["animations"].as_bool().unwrap_or(self.animations);
            self.stream = msg["stream"].as_bool().unwrap_or(self.stream);
            self.turns.clear();
            self.preview = None;
            self.invalidate_layout();
            self.scroll = 0;
            self.max_scroll = 0;
            self.steering = false;
            self.error.clear();
        }
        let count = msg["count"].as_u64().unwrap_or(0) as usize;
        if count < self.turns.len() {
            return false;
        }
        let new = count > self.turns.len();
        if count > 0 {
            if !new && self.history_layout.turns == count && self.turns.last() != Some(&msg["turn"]) {
                self.invalidate_layout();
            }
            self.turns.truncate(count - 1);
            self.turns.push(msg["turn"].take());
            if new {
                self.scroll = 0;
                self.selection = None;
            } else if self.selection.is_some_and(|(a,b)| a.line.max(b.line) >= self.history_layout.lines)
                && matches!(msg["phase"].as_str(), Some("thinking" | "working")) {
                self.selection = None;
            }
        }
        if new || msg["phase"] != "idle" || msg["id"] != self.state["id"] {
            self.waiting = false;
        }
        self.state = msg;
        new
    }

    pub fn send(&self, text: &str) -> Value {
        json!({
            "id": self.state["id"], "type": "send", "text": text,
            "live": self.live, "model": self.model, "fast": self.fast, "control": self.control, "hive": self.hive
        })
    }

    pub fn config_msg(&self) -> Value {
        json!({
            "id": self.state["id"], "type": "config",
            "live": self.live, "model": self.model, "fast": self.fast, "control": self.control,
            "stream": self.stream, "hive": self.hive, "animations": self.animations
        })
    }

    pub fn accepts_updates(&self) -> bool {
        self.live && !self.steering && !self.state["voiceStatus"].is_string()
            && matches!(self.state["phase"].as_str(), Some("thinking" | "working"))
    }

    pub fn can_steer(&self) -> bool {
        self.accepts_updates() && self.has_input
    }

    pub fn idle(&self) -> bool {
        self.state["phase"] == "idle" && !self.waiting && !self.steering
            && !self.state["voiceStatus"].is_string()
    }
    fn disconnected(&self) -> bool {
        !self.state["runtime"].is_object() && self.state["phase"] == "idle"
            && self.turns.iter().any(|turn| turn["readyMs"].is_number())
    }
    pub fn adjustable(&self) -> bool {
        self.idle() && self.turns.is_empty()
    }
    pub fn can_send(&self) -> bool {
        self.idle()
            && self.has_input
            && !self.model.is_empty()
            && !self.disconnected()
    }
    pub fn can_mic(&self) -> bool {
        !self.model.is_empty()
            && ((self.idle() && !self.disconnected()) || self.accepts_updates())
    }
    pub fn running(&self) -> bool {
        matches!(
            self.state["phase"].as_str(),
            Some("working" | "loading" | "connecting" | "thinking")
        )
    }
    pub fn can_stop(&self) -> bool {
        self.running() || self.state["voiceStatus"].is_string()
    }

    pub fn page(&mut self, amount: i32) {
        self.scroll = self.scroll.saturating_add(amount).clamp(0, self.max_scroll);
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<Action> {
        self.hits
            .iter()
            .rev()
            .find(|(r, _)| r.contains(x, y))
            .map(|(_, a)| *a)
    }

    pub fn all_pictures(&self) -> Vec<usize> {
        let mut pics = Vec::new();
        for t in &self.turns {
            for part in t["flow"].as_array().into_iter().flatten() {
                if let Some(n) = part["image"].as_u64() {
                    pics.push(n as usize);
                }
            }
        }
        pics
    }

    pub fn adjacent_picture(&self, delta: isize) -> Option<usize> {
        let cur = self.preview.as_ref()?.0;
        let pics = self.all_pictures();
        let idx = pics.iter().position(|&n| n == cur)? as isize + delta;
        if idx >= 0 && (idx as usize) < pics.len() {
            Some(pics[idx as usize])
        } else {
            None
        }
    }

    pub fn over_text(&self, x: i32, y: i32) -> bool {
        if self.preview.is_some() || !self.history_clip.contains(x, y) {
            return false;
        }
        let cy = y - self.history_clip.1 + self.history_offset;
        self.lines_cache.iter().any(|l| {
            let w = l.xs.last().copied().unwrap_or(0);
            cy >= l.content_y - 2 && cy <= l.content_y + l.h + 2 && x >= l.x - 4 && x <= l.x + w + 4
        })
    }

    pub fn hit_text(&self, x: i32, y: i32) -> Option<TextPos> {
        if self.preview.is_some() || self.lines_cache.is_empty() {
            return None;
        }
        let clamped_y = y.clamp(self.history_clip.1, self.history_clip.1 + self.history_clip.3);
        let cy = clamped_y - self.history_clip.1 + self.history_offset;
        let mut best_idx = 0usize;
        let mut best_dist = i32::MAX;
        for (i, line) in self.lines_cache.iter().enumerate() {
            let dist = if cy < line.content_y {
                line.content_y - cy
            } else if cy > line.content_y + line.h {
                cy - (line.content_y + line.h)
            } else {
                0
            };
            if dist < best_dist {
                best_dist = dist;
                best_idx = i;
            }
        }
        let line = &self.lines_cache[best_idx];
        let col = if cy < line.content_y && best_idx == 0 {
            0
        } else if cy > line.content_y + line.h && best_idx + 1 == self.lines_cache.len() {
            line.xs.len().saturating_sub(1)
        } else {
            find_col(&line.xs, x - line.x)
        };
        Some(TextPos { line: best_idx, col })
    }

    pub fn select_word_at(&mut self, x: i32, y: i32) -> bool {
        if !self.over_text(x, y) {
            return false;
        }
        let Some(pos) = self.hit_text(x, y) else {
            return false;
        };
        let chars: Vec<char> = self.lines_cache[pos.line].text.chars().collect();
        if chars.is_empty() {
            return false;
        }
        let idx = pos.col.min(chars.len().saturating_sub(1));
        let mut start = idx;
        let mut end = idx + 1;
        if is_word_char(chars[idx]) {
            while start > 0 && is_word_char(chars[start - 1]) {
                start -= 1;
            }
            while end < chars.len() && is_word_char(chars[end]) {
                end += 1;
            }
        }
        self.selection = Some((
            TextPos { line: pos.line, col: start },
            TextPos { line: pos.line, col: end },
        ));
        true
    }

    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selection?;
        extract_selection(&self.lines_cache, a, b)
    }

    pub fn clear_selection(&mut self) -> bool {
        self.selection.take().is_some()
    }

    pub fn history_viewport(&self) -> Rect {
        self.history_clip
    }

    pub fn status(&self) -> &'static str {
        if self.recording {
            return "正在录音";
        }
        if self.state["voiceStatus"].is_string() {
            return "识别语音";
        }
        let stage = self
            .turns
            .last()
            .and_then(|t| t["generating"]["stage"].as_str());
        match self.state["phase"].as_str() {
            None => "启动中",
            Some("offline") => "服务已退出",
            Some("loading") => "加载模型",
            Some("connecting") => "连接中",
            Some("thinking") => match stage {
                Some("call") => "准备操作",
                Some("think") => "思考中",
                Some("queen:think") => "蜂后规划中",
                Some("queen:call") => "蜂后派发中",
                Some("queen:text") => "蜂后回复中",
                Some("worker:call") => "工蜂操作中",
                Some("worker:think") | Some("worker:text") => "工蜂执行中",
                _ => "生成中",
            },
            Some("working") => "操作中",
            Some("stopping") => "停止中",
            Some("closing") => "释放模型",
            _ if self.model.is_empty() => "缺少权重",
            _ if self.disconnected() => "连接已结束",
            _ if self.state["warming"] == true => "预热中",
            _ if self.state["runtime"].is_object()
                || (self.state["warmMs"].is_number()
                    && self.state["model"] == self.model
                    && self.live) =>
            {
                "本地就绪"
            }
            _ => "本地模式",
        }
    }

    pub fn input(&self) -> Rect {
        let (w, h) = (self.w, self.h);
        let home = self.turns.is_empty();
        let width = (w - 48).min(740);
        let edit_h = self
            .lines
            .clamp(if home { 2 } else { 1 }, ((h - 290) / 25).clamp(2, 7))
            * 25;
        let height = edit_h + 92;
        let top = if home {
            (h / 2 - 12).min(h - height - 87).max(87)
        } else {
            h - height - 40
        };
        Rect((w - width) / 2, top, width, height)
    }

    fn header(&mut self, c: &mut Canvas) {
        let w = self.w;
        if !self.turns.is_empty() {
            c.fill_rect(Rect(0, 0, w, 66), 0xf2f7ff);
            c.line(0xdbe6f6, 1.0, &[(0, 66), (w, 66)]);
        }
        c.plane(25, 23, 32);
        c.label(Rect(65, 16, 57, 36), "GSH", -23, INK, false);
        c.pill(
            Rect(134, 31, 7, 7),
            4,
            if self.running() || self.state["warming"] == true {
                BLUE
            } else if self.idle() && !self.model.is_empty() && !self.disconnected() {
                0x14b88a
            } else {
                0x96a9cc
            },
            None,
        );
        let show_clear = self.state["annotated"] == true;
        let status_w = if show_clear { w - 424 } else { w - 318 };
        if status_w >= 48 {
            c.label(Rect(149, 17, status_w, 34), self.status(), 13, MUTED, false);
        }
        if show_clear {
            let clear = Rect(w - 268, 16, 94, 36);
            c.pill(
                clear,
                18,
                if self.hover == Some(ClearAnnotations) { 0xffe9ec } else { WHITE },
                Some(0xf2c6cc),
            );
            c.label(clear, "清除标注", 13, RED, true);
            self.hits.push((clear, ClearAnnotations));
        }
        let new = Rect(w - 164, 16, 101, 36);
        c.pill(
            new,
            18,
            if self.hover == Some(New) { 0xe4edff } else { WHITE },
            Some(0xd7e5f8),
        );
        let tint = if self.idle() { INK } else { 0x9aadc4 };
        c.line(tint, 1.5, &[(w - 147, 34), (w - 137, 34)]);
        c.line(tint, 1.5, &[(w - 142, 29), (w - 142, 39)]);
        c.label(Rect(w - 128, 16, 61, 36), "新对话", 14, tint, false);
        if self.idle() {
            self.hits.push((new, New));
        }
        let settings = Rect(w - 56, 16, 36, 36);
        if self.hover == Some(Settings) {
            c.pill(settings, 17, 0xe0edff, None);
        }
        for (y, x) in [(30, w - 41), (38, w - 35)] {
            c.line(INK, 1.4, &[(w - 46, y), (w - 30, y)]);
            c.pill(Rect(x - 2, y - 2, 4, 4), 2, WHITE, Some(INK));
        }
        self.hits.push((settings, Settings));
    }

    fn welcome(&mut self, c: &mut Canvas) {
        let Rect(_, y, _, h) = self.input();
        let mid = self.w / 2;
        if y > 205 {
            let s = (y - 145).min(116);
            let cy = y - 96 - s / 3;
            c.plane(mid - s / 2, cy - s / 2, s);
            for (x, b, r) in [(-70, 0, 10), (87, 22, 8), (70, -22, 6)] {
                let a = mid + x;
                let b = cy + b;
                c.poly(
                    0x81afff,
                    &[
                        (a - r, b),
                        (a - 2, b - 2),
                        (a, b - r),
                        (a + 2, b - 2),
                        (a + r, b),
                        (a + 2, b + 2),
                        (a, b + r),
                        (a - 2, b + 2),
                    ],
                );
            }
            for n in 0..14 {
                let t = n as f32 / 14.;
                let x = mid - 160 + (139. * t) as i32;
                let v = cy + s / 3 + (12. * (t * 8.).sin()) as i32;
                c.line(0x81a9ff, 1.5, &[(x, v), (x + 3, v + (2. * (t * 8.).cos()) as i32)]);
            }
        }
        if y > 130 {
            c.label(Rect(0, y - 77, self.w, 56), "想一起做点什么？", -29, INK, true);
        }
        let total = if self.control { 3 } else { 1 };
        for (i, label) in ["浏览网页", "查看窗口", "润色文字"].into_iter().enumerate() {
            if !self.control && i < 2 {
                continue;
            }
            let x = mid - total * 61 + if self.control { i as i32 * 122 } else { 0 } + 4;
            let top = y + h + 22;
            let a = Example(i);
            let r = Rect(x, top, 114, 38);
            c.pill(r, 19, if self.hover == Some(a) { 0xe7efff } else { WHITE }, Some(0xd1e3fb));
            let (m, n) = (x + 23, top + 19);
            match i {
                0 => {
                    c.pill(Rect(m - 7, n - 7, 14, 14), 7, WHITE, Some(BLUE));
                    c.pill(Rect(m - 3, n - 7, 6, 14), 3, WHITE, Some(BLUE));
                    c.line(BLUE, 1., &[(m - 7, n), (m + 7, n)]);
                }
                1 => {
                    for k in [-2, 2] {
                        c.pill(Rect(m - 6 + k, n - 5 + k, 12, 10), 2, WHITE, Some(0x059e97));
                    }
                }
                _ => {
                    c.line(
                        0x7b5be7,
                        1.4,
                        &[
                            (m - 6, n + 6),
                            (m - 5, n + 2),
                            (m + 4, n - 7),
                            (m + 7, n - 4),
                            (m - 2, n + 5),
                            (m - 6, n + 6),
                        ],
                    );
                    c.line(0x7b5be7, 1., &[(m + 1, n + 6), (m + 7, n + 6)]);
                }
            }
            c.label(Rect(x + 40, top, 69, 38), label, 14, INK, false);
            self.hits.push((r, a));
        }
    }

    fn composer(&mut self, c: &mut Canvas) {
        let r = self.input();
        let Rect(x, y, w, h) = r;
        let baseline = y + h - 34;
        let compact = w < 465;
        c.pill(Rect(x - 3, y - 2, w + 6, h + 7), 26, 0xe4efff, None);
        c.pill(r, 23, WHITE, Some(if self.has_input { 0x6e9bff } else { 0xb3cefb }));
        let name = model_name(&self.model);
        let model_label = if compact {
            name.to_owned()
        } else {
            format!("{} · {}", name, if self.fast { "快速" } else { "思考" })
        };
        let (label_w, _) = c.measure_line(&model_label, FontSpec::ui(14, false));
        let max_model_w = (w - 252).max(118);
        let model_w = (label_w + 34).clamp(if compact { 118 } else { 156 }, max_model_w);
        let model = Rect(x + 13, baseline - 17, model_w, 34);
        if self.hover == Some(Model) {
            c.pill(model, 12, 0xf1f6ff, None);
        }
        c.label(Rect(x + 23, baseline - 17, model.2 - 28, 34), &model_label, 14, INK, false);
        let end = model.0 + model.2 - 14;
        c.line(MUTED, 1.25, &[(end - 4, baseline - 2), (end, baseline + 2), (end + 4, baseline - 2)]);
        self.hits.push((model, Model));
        let left = model.0 + model.2 + 12;
        c.line(0xd1e3f5, 1., &[(left - 6, baseline - 8), (left - 6, baseline + 8)]);
        let enabled = self.control;
        let caption = if enabled { "电脑操作" } else { "仅对话" };
        let color = if enabled { BLUE } else { MUTED };
        c.label(Rect(left + 9, baseline - 17, 62, 34), caption, 14, color, false);
        let tx = left + 75;
        c.pill(Rect(tx, baseline - 7, 25, 14), 7, if enabled { 0x4880ff } else { 0xb6c6de }, None);
        c.pill(Rect(tx + if enabled { 13 } else { 2 }, baseline - 5, 10, 10), 5, WHITE, None);
        self.hits.push((Rect(left, baseline - 17, 108, 34), Control));
        // Microphone voice input button (to the left of Send)
        let mic = Rect(x + w - 107, baseline - 21, 42, 42);
        let mic_enabled = self.can_mic();
        if self.recording {
            let halo = 3 + (self.mic_level as i32 / 18).min(6);
            c.pill(
                Rect(mic.0 - halo, mic.1 - halo, mic.2 + halo * 2, mic.3 + halo * 2),
                21 + halo,
                0xffdfe6,
                None,
            );
            c.pill(mic, 21, 0xe11d48, None);
        } else {
            c.pill(
                mic,
                21,
                if mic_enabled && self.hover == Some(Mic) { 0xe8f1ff } else { 0xf5f9ff },
                Some(if mic_enabled { 0xc9ddfb } else { 0xe1eaf6 }),
            );
        }
        let mx = mic.0 + 21;
        let my = baseline;
        let mic_fg = if self.recording {
            WHITE
        } else if mic_enabled {
            INK
        } else {
            0x9eb2cb
        };
        if self.recording {
            c.pill(Rect(mx - 6, my - 6, 12, 12), 3, WHITE, None);
        } else {
            c.pill(Rect(mx - 4, my - 9, 8, 12), 4, mic_fg, None);
            c.line(mic_fg, 1.6, &[(mx - 7, my - 1), (mx - 6, my + 4), (mx, my + 6), (mx + 6, my + 4), (mx + 7, my - 1)]);
            c.line(mic_fg, 1.6, &[(mx, my + 6), (mx, my + 10)]);
            c.line(mic_fg, 1.6, &[(mx - 4, my + 10), (mx + 4, my + 10)]);
        }
        if mic_enabled || self.recording {
            self.hits.push((mic, Mic));
        }

        let send = Rect(x + w - 59, baseline - 21, 42, 42);
        let steer_ready = self.can_steer() && !self.recording;
        let active = self.recording || self.can_stop() || self.can_send();
        c.pill(
            send,
            21,
            if !active {
                0x98b9ff
            } else if steer_ready {
                if self.hover == Some(Submit) { 0x059669 } else { 0x10b981 }
            } else if self.hover == Some(Submit) {
                0x1548dc
            } else {
                BLUE
            },
            None,
        );
        let m = x + w - 38;
        if !self.recording && (self.can_stop() || self.state["phase"] == "stopping") && !steer_ready {
            c.pill(Rect(m - 7, baseline - 7, 14, 14), 3, WHITE, None);
        } else {
            c.line(WHITE, 2.2, &[(m - 7, baseline), (m, baseline - 7), (m + 7, baseline)]);
            c.line(WHITE, 2.2, &[(m, baseline - 7), (m, baseline + 8)]);
        }
        if active {
            self.hits.push((send, Submit));
        }
        let hint = if self.recording {
            "正在录音… 再点麦克风或按 Enter 发送语音    ·    Esc 取消"
        } else if self.state["id"].is_string() && self.model.is_empty() {
            "请将 GGUF 权重和视觉投影放入 models 文件夹，重新打开应用"
        } else if self.state["voiceStatus"].is_string() {
            "正在识别语音    ·    Esc 停止"
        } else if self.disconnected() {
            "连接已结束，按 Ctrl + N 新建对话后可重新发送，输入框草稿会保留"
        } else if !self.turns.is_empty() {
            if self.running() {
                if self.accepts_updates() {
                    "运行中直接输入并按 Enter 实时插话    ·    Ctrl + M 语音插话    ·    Esc 停止"
                } else {
                    "可继续编辑下一条消息    ·    Esc 停止"
                }
            } else if self.selection.is_some() {
                "Ctrl + C 复制选中文字    ·    Esc 取消选择"
            } else if self.w < 520 {
                "Enter 发送  ·  Ctrl + M 语音  ·  拖动复制"
            } else {
                "Enter 发送    ·    Shift + Enter 换行    ·    Ctrl + M 语音    ·    拖动可选中复制"
            }
        } else {
            "Enter 发送    ·    Ctrl + M 语音输入"
        };
        c.label(Rect(0, self.h - 38, self.w, 34), hint, 12, MUTED, true);
    }

    fn layout_spans(
        c: &mut Canvas,
        spans: &[Span],
        cfg: SpanLayout,
        y: &mut i32,
        out: &mut Vec<LayoutLine>,
    ) -> i32 {
        let (base_size, base_bold, base_color, x, group) = (cfg.size, cfg.bold, cfg.color, cfg.x, cfg.group);
        let max_w = cfg.max_w.max(60);
        let mut widest = 0i32;

        // Split spans on explicit '\n' into hard lines first.
        let mut hard_lines: Vec<Vec<(String, SpanStyle)>> = vec![vec![]];
        for sp in spans {
            for (k, chunk) in sp.text.split('\n').enumerate() {
                if k > 0 {
                    hard_lines.push(vec![]);
                }
                if !chunk.is_empty() {
                    hard_lines.last_mut().unwrap().push((chunk.to_string(), sp.style));
                }
            }
        }

        for hline in hard_lines {
            if hline.is_empty() {
                let (_, lh) = c.measure_line("", FontSpec::ui(base_size, base_bold));
                let lh = (lh + 4).max(20);
                out.push(LayoutLine {
                    content_y: *y,
                    x,
                    h: lh,
                    text: String::new(),
                    xs: vec![0],
                    soft_wrap: false,
                    group,
                    segs: vec![],
                });
                *y += lh;
                continue;
            }

            let mut cur_text = String::new();
            let mut cur_xs = vec![0i32];
            let mut cur_segs: Vec<StyledSeg> = Vec::new();
            let mut cur_x = 0i32;
            let mut cur_h = 0i32;
            let mut cur_col = 0usize;

            let push_line = |soft_wrap: bool,
                             cur_text: &mut String,
                             cur_xs: &mut Vec<i32>,
                             cur_segs: &mut Vec<StyledSeg>,
                             cur_x: &mut i32,
                             cur_h: &mut i32,
                             cur_col: &mut usize,
                             widest: &mut i32,
                             y: &mut i32,
                             out: &mut Vec<LayoutLine>| {
                let lh = (*cur_h + 5).max(base_size + 7);
                *widest = (*widest).max(*cur_x);
                out.push(LayoutLine {
                    content_y: *y,
                    x,
                    h: lh,
                    text: std::mem::take(cur_text),
                    xs: std::mem::replace(cur_xs, vec![0]),
                    soft_wrap,
                    group,
                    segs: std::mem::take(cur_segs),
                });
                *y += lh;
                *cur_x = 0;
                *cur_h = 0;
                *cur_col = 0;
            };

            for (text, style) in hline {
                let (spec, color, pad, code_bg) = match style {
                    SpanStyle::Normal => (FontSpec::ui(base_size, base_bold), base_color, 0, false),
                    SpanStyle::Bold => (FontSpec::ui(base_size, true), base_color, 0, false),
                    SpanStyle::Code => (FontSpec::code((base_size - 1).max(12)), 0x164196, 4, true),
                };
                let chars: Vec<char> = text.chars().collect();
                let (positions, lh) = c.char_positions(&text, spec);
                cur_h = cur_h.max(lh);
                let mut pos = 0usize;
                while pos < chars.len() {
                    let avail = max_w - cur_x - pad * 2;
                    let base_px = positions[pos];
                    let mut end = pos;
                    while end < chars.len() && positions[end + 1] - base_px <= avail {
                        end += 1;
                    }
                    if end == pos {
                        if cur_x > 0 {
                            push_line(
                                true,
                                &mut cur_text,
                                &mut cur_xs,
                                &mut cur_segs,
                                &mut cur_x,
                                &mut cur_h,
                                &mut cur_col,
                                &mut widest,
                                y,
                                out,
                            );
                            cur_h = lh;
                            continue;
                        }
                        end = pos + 1;
                    } else if end < chars.len() {
                        // Prefer breaking at a whitespace boundary for Latin words when wrapping.
                        let next_ch = chars[end];
                        if next_ch.is_ascii_alphanumeric() {
                            if let Some(space_rel) = chars[pos..end].iter().rposition(|ch| ch.is_ascii_whitespace()) {
                                if space_rel > 0 {
                                    end = pos + space_rel + 1;
                                }
                            }
                        }
                    }

                    let seg_w = positions[end] - base_px;
                    let start_col = cur_col;
                    let seg_x = cur_x + pad;
                    for ch_idx in pos..end {
                        cur_text.push(chars[ch_idx]);
                        let w_after = positions[ch_idx + 1] - base_px;
                        cur_xs.push(seg_x + w_after + if ch_idx + 1 == end { pad } else { 0 });
                    }
                    cur_col += end - pos;
                    cur_segs.push(StyledSeg {
                        start_col,
                        end_col: cur_col,
                        x_offset: seg_x,
                        width: seg_w,
                        spec,
                        color,
                        code_bg,
                    });
                    cur_x = seg_x + seg_w + pad;
                    pos = end;
                    if pos < chars.len() {
                        push_line(
                            true,
                            &mut cur_text,
                            &mut cur_xs,
                            &mut cur_segs,
                            &mut cur_x,
                            &mut cur_h,
                            &mut cur_col,
                            &mut widest,
                            y,
                            out,
                        );
                        cur_h = lh;
                    }
                }
            }

            if !cur_text.is_empty() || cur_segs.is_empty() {
                push_line(
                    false,
                    &mut cur_text,
                    &mut cur_xs,
                    &mut cur_segs,
                    &mut cur_x,
                    &mut cur_h,
                    &mut cur_col,
                    &mut widest,
                    y,
                    out,
                );
            }
        }
        widest
    }

    fn history(&mut self, c: &mut Canvas) {
        let Rect(x, top, width, _) = self.input();
        let (y1, y2) = (68, top - 14);
        let left = x + 48;
        let limit = (width - 52).max(160);
        if self.history_layout.width != self.w {
            self.invalidate_layout();
            self.history_layout.width = self.w;
        }
        let mut cache = std::mem::take(&mut self.history_layout);
        let mut decor = std::mem::take(&mut cache.decor);
        decor.truncate(cache.fixed_decor);
        let mut layout_lines = std::mem::take(&mut self.lines_cache);
        layout_lines.truncate(cache.lines);
        let mut y = cache.y.max(12);
        let mut group = cache.group;
        let active_idx = if self.running() { self.turns.len().checked_sub(1) } else { None };

        for (i, t) in self.turns.iter().enumerate().skip(cache.turns) {
            // User prompt bubble (selectable!)
            let prompt = t["prompt"].as_str().unwrap_or_default().replace('\r', "");
            let bubble_max = (width * 4 / 5 - 34).max(120);
            let start_line = layout_lines.len();
            let top_y = y;
            let mut inner_y = y + 10;
            let user_spans = [Span {
                text: prompt,
                style: SpanStyle::Normal,
            }];
            let widest = Self::layout_spans(
                c,
                &user_spans,
                SpanLayout { size: 16, bold: false, color: INK, x: 0, max_w: bubble_max, group },
                &mut inner_y,
                &mut layout_lines,
            );
            group += 1;
            let bw = (widest + 34).min(width * 4 / 5);
            let bx = x + width - bw;
            for line in &mut layout_lines[start_line..] {
                line.x = bx + 17;
            }
            let bh = (inner_y - top_y + 8).max(38);
            decor.push(Decor::UserBubble(Rect(bx, top_y, bw, bh)));
            y = top_y + bh + 22;

            // Assistant logo + flow
            decor.push(Decor::Logo(y));
            let mut has_text = false;
            for (part_idx, part) in t["flow"].as_array().into_iter().flatten().enumerate() {
                if let Some(s) = part["text"].as_str() {
                    has_text = true;
                    for block in markdown::parse(s) {
                        match block {
                            Block::Heading { level, spans } => {
                                if y > 12 {
                                    y += 4;
                                }
                                let sz = match level {
                                    1 => 20,
                                    2 => 18,
                                    _ => 17,
                                };
                                Self::layout_spans(
                                    c,
                                    &spans,
                                    SpanLayout { size: sz, bold: true, color: INK, x: left, max_w: limit, group },
                                    &mut y,
                                    &mut layout_lines,
                                );
                                group += 1;
                                y += 6;
                            }
                            Block::Paragraph(spans) => {
                                Self::layout_spans(
                                    c,
                                    &spans,
                                    SpanLayout { size: 16, bold: false, color: INK, x: left, max_w: limit, group },
                                    &mut y,
                                    &mut layout_lines,
                                );
                                group += 1;
                                y += 10;
                            }
                            Block::Bullet { marker, spans } => {
                                let marker_y = y;
                                decor.push(Decor::BulletMarker(left + 4, marker_y, marker));
                                Self::layout_spans(
                                    c,
                                    &spans,
                                    SpanLayout { size: 16, bold: false, color: INK, x: left + 22, max_w: limit - 22, group },
                                    &mut y,
                                    &mut layout_lines,
                                );
                                group += 1;
                                y += 6;
                            }
                            Block::Code { lang, lines } => {
                                let box_top = y;
                                y += 10;
                                if !lang.is_empty() {
                                    y += 16;
                                }
                                let mut cy = y;
                                for line_str in if lines.is_empty() { vec![String::new()] } else { lines } {
                                    let single = [Span { text: line_str, style: SpanStyle::Code }];
                                    let before = layout_lines.len();
                                    Self::layout_spans(
                                        c,
                                        &single,
                                        SpanLayout { size: 15, bold: false, color: 0x173154, x: left + 12, max_w: limit - 24, group },
                                        &mut cy,
                                        &mut layout_lines,
                                    );
                                    for l in &mut layout_lines[before..] {
                                        for seg in &mut l.segs {
                                            seg.code_bg = false;
                                            seg.color = 0x173154;
                                        }
                                    }
                                }
                                y = cy + 8;
                                decor.push(Decor::CodeBox(Rect(left, box_top, limit, y - box_top), lang));
                                group += 1;
                                y += 10;
                            }
                        }
                    }
                } else if let Some(steer) = part["steer"].as_str() {
                    let source = if part["kind"] == "hive" { "蜂群" } else { "实时补充" };
                    decor.push(Decor::SteerChip(y, format!("{source} · {steer}")));
                    y += 42;
                } else {
                    decor.push(Decor::Step(y, i, part_idx));
                    y += 46;
                    if let Some(reason) = part["error"].as_str() {
                        let spans = [Span { text: reason.replace('\r', ""), style: SpanStyle::Normal }];
                        Self::layout_spans(
                            c,
                            &spans,
                            SpanLayout { size: 14, bold: false, color: RED, x: left, max_w: limit, group },
                            &mut y,
                            &mut layout_lines,
                        );
                        group += 1;
                        y += 8;
                    }
                }
            }
            if let Some(reason) = t["error"].as_str() {
                let spans = [Span { text: reason.replace('\r', ""), style: SpanStyle::Normal }];
                Self::layout_spans(
                    c,
                    &spans,
                    SpanLayout { size: 14, bold: false, color: RED, x: left, max_w: limit, group },
                    &mut y,
                    &mut layout_lines,
                );
                group += 1;
                y += 10;
            }
            let meta = if t["elapsed"].is_number() {
                format!(
                    "{}{}{}{}",
                    if t["stopped"] == true { "已停止   ·   " } else { "" },
                    if t["escalated"] == true { "蜂后接管   ·   " } else { "" },
                    if t["speculativeHit"] == true { "实时画面已命中   ·   " } else { "" },
                    seconds(&t["elapsed"])
                )
            } else {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                format!(
                    "{}   ·   {} 秒",
                    self.status(),
                    now.saturating_sub(t["start"].as_u64().unwrap_or(now)) / 1000
                )
            };
            let can_copy = has_text && active_idx != Some(i)
                && t["finalReply"].as_str().is_some_and(|s| !s.is_empty());
            decor.push(Decor::Meta(i, y, meta, can_copy));
            y += 50;
            if t["elapsed"].is_number() {
                cache.turns = i + 1;
                cache.y = y;
                cache.group = group;
                cache.lines = layout_lines.len();
                cache.fixed_decor = decor.len();
            }
        }

        let height = (y2 - y1).max(1);
        let max = (y - height - 10).max(0);
        if self.scroll > 0 {
            self.scroll = (self.scroll + max - self.max_scroll).clamp(0, max);
        }
        self.max_scroll = max;
        let offset = max - self.scroll;
        self.history_clip = Rect(0, y1, self.w, height);
        self.history_offset = offset;
        self.lines_cache = layout_lines;

        c.clip(Some(self.history_clip));

        // 1. Paint backgrounds (bubbles, code boxes, logos, bullets, step cards, meta)
        for item in &decor {
            match item {
                Decor::UserBubble(r) => {
                    let top = y1 + r.1 - offset;
                    if top + r.3 >= y1 && top < y2 {
                        c.pill(Rect(r.0, top, r.2, r.3), 16, 0xe4efff, None);
                    }
                }
                Decor::SteerChip(cy, text) => {
                    let top = y1 + cy - offset;
                    if top + 34 >= y1 && top < y2 {
                        let r = Rect(left, top, limit, 32);
                        c.pill(r, 12, 0xecfdf5, Some(0xa7f3d0));
                        c.label(Rect(left + 12, top, limit - 24, 32), text, 13, 0x065f46, false);
                    }
                }
                Decor::CodeBox(r, lang) => {
                    let top = y1 + r.1 - offset;
                    if top + r.3 >= y1 && top < y2 {
                        c.pill(Rect(r.0, top, r.2, r.3), 10, 0xf2f6fd, Some(0xd6e3f5));
                        if !lang.is_empty() {
                            c.label(Rect(r.0 + 12, top + 4, r.2 - 24, 18), lang, 12, MUTED, false);
                        }
                    }
                }
                Decor::Logo(cy) => {
                    let top = y1 + cy - offset;
                    if top + 32 >= y1 && top < y2 {
                        c.plane(x, top, 32);
                    }
                }
                Decor::BulletMarker(mx, cy, marker) => {
                    let top = y1 + cy - offset;
                    if top + 24 >= y1 && top < y2 {
                        c.draw_run(*mx, top, marker, FontSpec::ui(16, true), BLUE);
                    }
                }
                Decor::Step(cy, turn_idx, part_idx) => {
                    let top = y1 + cy - offset;
                    if top + 37 < y1 || top >= y2 {
                        continue;
                    }
                    let step = &self.turns[*turn_idx]["flow"][*part_idx];
                    let r = Rect(left, top, limit, 37);
                    let action = step["image"].as_u64().map(|n| Picture(n as usize));
                    let unverified = step["inputEffect"] == "unverified" || step["error"] == "input_effect_unverified";
                    let bad = step["ok"] == false && !unverified;
                    let active = action.is_some() && action == self.hover;
                    c.pill(
                        r,
                        11,
                        if active {
                            0xe8f1ff
                        } else if bad {
                            0xfff3f1
                        } else {
                            WHITE
                        },
                        Some(0xdce7f4),
                    );
                    let dot = if bad {
                        RED
                    } else if unverified {
                        0xb57414
                    } else if step["ok"] == true {
                        0x0ca285
                    } else {
                        0x498bfe
                    };
                    c.pill(Rect(left + 14, top + 15, 7, 7), 4, dot, None);
                    let status = if let Some(matched) = step["observation"]["valueMatched"].as_bool() {
                        if matched { " · 输入框内容已核对" } else { " · 输入框读回内容不符" }.to_owned()
                    } else if unverified && step["observation"]["movedY"].is_null() {
                        " · 已发送，效果未核实".to_owned()
                    } else if let Some(moved) = step["observation"]["movedY"].as_i64() {
                        let end = if step["observation"]["remainingY"] == 0 { " · 已到底" } else { "" };
                        if moved == 0 {
                            format!(" · 主页面未移动{end}")
                        } else {
                            let dir = if moved > 0 { "下" } else { "上" };
                            format!(" · 主页面向{dir} {} px{end}", moved.unsigned_abs())
                        }
                    } else {
                        match step["observation"].as_str() {
                            Some("pixels_unchanged") => " · 画面未变",
                            Some("pixels_changed") => " · 画面已变",
                            Some("timeout") => " · 等待画面超时",
                            _ => "",
                        }.to_owned()
                    };
                    let caller = match step["caller"].as_str() {
                        Some("queen") => "蜂后 · ",
                        Some("worker") => "工蜂 · ",
                        _ => "",
                    };
                    let label = format!("{caller}{}{status}", step["label"].as_str().unwrap_or("GSH"));
                    c.label(Rect(left + 31, top, limit - 123, 37), &label, 14, if bad { RED } else { INK }, false);
                    if let Some(a) = action {
                        c.label(Rect(left + limit - 85, top, 80, 37), "查看画面", 13, BLUE, true);
                        if let Some(clipped) = r.intersect(self.history_clip) {
                            self.hits.push((clipped, a));
                        }
                    } else {
                        let text = if bad {
                            "失败"
                        } else if unverified {
                            "待核实"
                        } else if step["ok"].is_null() {
                            "执行中"
                        } else {
                            "已返回"
                        };
                        c.label(Rect(left + limit - 85, top, 80, 37), text, 13, MUTED, true);
                    }
                }
                Decor::Meta(i, cy, s, can_copy) => {
                    let top = y1 + cy - offset;
                    if top + 26 < y1 || top >= y2 {
                        continue;
                    }
                    let (mw, _) = c.measure_line(s, FontSpec::ui(13, false));
                    c.label(Rect(left, top, mw + 8, 26), s, 13, MUTED, false);
                    if *can_copy {
                        let copy = Rect(left + mw + 16, top, 66, 26);
                        if self.hover == Some(Copy(*i)) {
                            c.pill(copy, 8, 0xe8f1ff, None);
                        }
                        c.label(
                            copy,
                            "复制回复",
                            13,
                            if self.hover == Some(Copy(*i)) { BLUE } else { MUTED },
                            true,
                        );
                        if let Some(clipped) = copy.intersect(self.history_clip) {
                            self.hits.push((clipped, Copy(*i)));
                        }
                    }
                }
            }
        }

        cache.decor = decor;
        self.history_layout = cache;

        // 2. Paint selection highlights + text runs
        let norm_sel = self.selection.and_then(|(a, b)| {
            if a == b {
                None
            } else if a < b {
                Some((a, b))
            } else {
                Some((b, a))
            }
        });
        for (line_idx, line) in self.lines_cache.iter().enumerate() {
            let top = y1 + line.content_y - offset;
            if top + line.h < y1 || top >= y2 {
                continue;
            }
            for seg in &line.segs {
                if seg.code_bg {
                    c.pill(
                        Rect(line.x + seg.x_offset - 3, top, seg.width + 6, line.h - 2),
                        5,
                        0xe9f0fc,
                        None,
                    );
                }
            }
            if let Some((a, b)) = norm_sel {
                if line_idx >= a.line && line_idx <= b.line && !line.xs.is_empty() {
                    let max_c = line.xs.len() - 1;
                    let s = if line_idx == a.line { a.col.min(max_c) } else { 0 };
                    let e = if line_idx == b.line { b.col.min(max_c) } else { max_c };
                    if s < e {
                        let x0 = line.x + line.xs[s];
                        let x1 = line.x + line.xs[e];
                        c.fill_rect(Rect(x0, top, (x1 - x0).max(2), line.h - 2), SELECT_BG);
                    }
                }
            }
            let chars: Vec<char> = line.text.chars().collect();
            for seg in &line.segs {
                let piece: String = chars[seg.start_col..seg.end_col.min(chars.len())].iter().collect();
                c.draw_run(line.x + seg.x_offset, top + 1, &piece, seg.spec, seg.color);
            }
        }

        c.clip(None);
        if max > 0 {
            let size = (height * height / (height + max)).max(18);
            c.pill(
                Rect(
                    self.w - 9,
                    y1 + ((height - size) as i64 * offset as i64 / max as i64) as i32,
                    4,
                    size,
                ),
                2,
                0xb9cbe2,
                None,
            );
            if self.scroll > 0 {
                let r = Rect(self.w / 2 - 52, y2 - 33, 104, 30);
                c.pill(r, 15, if self.hover == Some(Bottom) { 0xe8f1ff } else { WHITE }, Some(0xc6dcff));
                c.label(r, "回到最新 ↓", 13, BLUE, true);
                self.hits.push((r, Bottom));
            }
        }
    }

    pub fn paint(&mut self, c: &mut Canvas) {
        self.hits.clear();
        let (w, h) = (self.w, self.h);
        c.sky(w, h, self.turns.is_empty());
        if let Some(n) = self.preview.as_ref().map(|p| p.0) {
            let pics = self.all_pictures();
            let pos = pics.iter().position(|&id| id == n).map(|i| i + 1);
            let title = match pos {
                Some(idx) if pics.len() > 1 => format!("操作画面  ·  {idx} / {}", pics.len()),
                _ => format!("操作画面  ·  {n}"),
            };
            c.label(Rect(24, 14, w - 340, 38), &title, -17, INK, false);
            self.hits.push((Rect(0, 60, w, (h - 60).max(0)), ClosePicture));
            if pics.len() > 1 {
                let has_prev = pos.is_some_and(|p| p > 1);
                let has_next = pos.is_some_and(|p| p < pics.len());
                let prev = Rect(w - 296, 16, 76, 34);
                let next = Rect(w - 212, 16, 76, 34);
                c.pill(
                    prev,
                    17,
                    if has_prev && self.hover == Some(PrevPicture) { 0xe4edff } else { WHITE },
                    Some(0xd7e5f8),
                );
                c.label(prev, "‹ 上一张", 13, if has_prev { INK } else { 0xa5b6cc }, true);
                if has_prev {
                    self.hits.push((prev, PrevPicture));
                }
                c.pill(
                    next,
                    17,
                    if has_next && self.hover == Some(NextPicture) { 0xe4edff } else { WHITE },
                    Some(0xd7e5f8),
                );
                c.label(next, "下一张 ›", 13, if has_next { INK } else { 0xa5b6cc }, true);
                if has_next {
                    self.hits.push((next, NextPicture));
                }
            }
            let close = Rect(w - 124, 16, 100, 34);
            c.pill(close, 17, if self.hover == Some(ClosePicture) { 0xe4edff } else { WHITE }, Some(0xd7e5f8));
            c.label(close, "关闭 · Esc", 13, BLUE, true);
            self.hits.push((close, ClosePicture));
            if let Some((_, Some(image))) = &self.preview {
                c.image(Rect(18, 62, w - 36, h - 78), image);
            } else {
                c.label(Rect(0, h / 2 - 20, w, 40), "正在读取画面…", 16, MUTED, true);
            }
            return;
        }
        if self.turns.is_empty() {
            self.header(c);
            self.welcome(c);
        } else {
            self.history(c);
            self.header(c);
        }
        self.composer(c);
        let error = if self.error.is_empty() {
            self.state["warmError"].as_str().unwrap_or_default()
        } else {
            &self.error
        };
        if !error.is_empty() {
            let y = (self.input().1 - 57).max(4);
            let r = Rect(20, y, w - 40, 44);
            c.pill(r, 12, 0xfff5ee, Some(0xffdfd8));
            c.label(Rect(30, y, w - 60, 44), error, 14, RED, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_line(text: &str, soft_wrap: bool, group: usize) -> LayoutLine {
        let xs: Vec<i32> = (0..=text.chars().count()).map(|i| i as i32 * 10).collect();
        LayoutLine {
            content_y: 0,
            x: 0,
            h: 20,
            text: text.to_string(),
            xs,
            soft_wrap,
            group,
            segs: vec![],
        }
    }

    #[test]
    fn selection_joins_soft_wraps_and_preserves_breaks() {
        let lines = vec![
            mk_line("你好世界", true, 0),
            mk_line("继续同一段", false, 0),
            mk_line("第二段内容", false, 1),
        ];
        // Backward drag from line 2 col 3 to line 0 col 2
        let text = extract_selection(
            &lines,
            TextPos { line: 2, col: 3 },
            TextPos { line: 0, col: 2 },
        );
        assert_eq!(text.as_deref(), Some("世界继续同一段\n\n第二段"));
    }

    #[test]
    fn view_patch_status_and_picture_navigation() {
        let mut v = View::new();
        assert_eq!(v.hive, gsh_local_engine::live::hive_default());
        assert_eq!(v.status(), "启动中");
        assert!(!v.patch(json!({"id":"s1","phase":"idle","model":"gemma4","models":["gemma4"],"warmMs":1200,"count":0,
            "hive":true,"animations":false})));
        assert_eq!(v.send("hi")["hive"], true);
        assert_eq!(v.config_msg()["animations"], false);
        assert_eq!(v.model, "gemma4");
        assert_eq!(v.status(), "本地就绪");
        assert!(v.adjustable());

        assert!(v.patch(json!({
            "id":"s1","phase":"thinking","model":"gemma4","count":1,
            "turn":{"prompt":"hi","generating":{"stage":"call"},"flow":[{"label":"a","image":1},{"label":"b","image":2}]}
        })));
        assert_eq!(v.status(), "准备操作");
        assert!(!v.adjustable());
        v.has_input = true;
        assert!(v.can_steer());
        assert!(!v.patch(json!({
            "id":"s1","phase":"thinking","model":"gemma4","count":1,
            "turn":{"prompt":"hi","generating":{"stage":"queen:think"},"flow":[{"label":"a","image":1},{"label":"b","image":2}]}
        })));
        assert_eq!(v.status(), "蜂后规划中");
        assert!(!v.patch(json!({
            "id":"s1","phase":"thinking","model":"gemma4","count":1,
            "turn":{"prompt":"hi","generating":{"stage":"worker:call"},"flow":[{"label":"a","image":1},{"label":"b","image":2}]}
        })));
        assert_eq!(v.status(), "工蜂操作中");
        assert_eq!(model_name("gemma4-e4b"), "Gemma-4-E4B · 视听");
        assert_eq!(model_name("gemma4"), "Gemma-4-E2B · 视听");
        assert_eq!(model_name("unknown"), "未找到模型");
        v.preview = Some((1, None));
        assert_eq!(v.adjacent_picture(1), Some(2));
        assert_eq!(v.adjacent_picture(-1), None);
    }
}
