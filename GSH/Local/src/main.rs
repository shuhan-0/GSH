#![windows_subsystem = "windows"]
mod canvas;
mod markdown;
mod mic;
mod runtime;
mod view;

use base64::{engine::general_purpose::STANDARD, Engine};
use canvas::{Canvas, Rect};
use gsh_local_engine::assistant::NativeRecording;
use runtime::{Event, Runtime, UPDATE};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    sync::Arc,
};
use view::{model_name, seconds, Action, TextPos, View, EXAMPLES};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::*,
        Graphics::{
            Gdi::*,
            GdiPlus::{GdiplusShutdown, GdiplusStartup, GdiplusStartupInput},
        },
        System::{
            DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*, Threading::CreateMutexW,
        },
        UI::{
            Controls::*,
            HiDpi::*,
            Input::{Ime::*, KeyboardAndMouse::*},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: *const u16 = w!("GSH.Local.Rust");
const MENU: u32 = WM_APP + 2;
const INPUT: u32 = WM_APP + 3;
const EDIT_ID: usize = 100;
const NOTICE: usize = 2;
const MIC_TIMER: usize = 3;

fn env_flag(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on"
        )
    })
}

fn voice_lab_stream_configured() -> bool {
    env_flag("GSH_VOICE_LAB")
        && std::env::var("GSH_VOICE_LAB_XASR_STREAM_URL")
            .ok()
            .is_some_and(|value| !value.trim().is_empty())
}

fn available_models(v: &View) -> Vec<String> {
    v.state["models"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|m| m.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .filter(|list| !list.is_empty())
        .unwrap_or_else(|| gsh_local_engine::live::PROFILE_KEYS.iter().map(|k| k.to_string()).collect())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct Window {
    hwnd: HWND,
    edit: HWND,
    scale: f32,
    font: HFONT,
    recorder: Option<mic::Recorder>,
    native_recording: Option<NativeRecording>,
    app: Option<Runtime>,
    view: View,
    pressed: Option<Action>,
    selecting: Option<TextPos>,
    submitted: Option<String>,
    edit_rect: Rect,
}

thread_local! {
    static EDIT_HINT: Cell<&'static str> = const { Cell::new("发消息，或让我帮你操作电脑…") };
}

unsafe fn clipboard(hwnd: HWND, text: &str) -> bool {
    let data = wide(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
    let mem = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
    if mem.is_null() {
        return false;
    }
    let p = GlobalLock(mem);
    if p.is_null() {
        GlobalFree(mem);
        return false;
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), p.cast(), data.len());
    GlobalUnlock(mem);
    if OpenClipboard(hwnd) == 0 {
        GlobalFree(mem);
        return false;
    }
    let ok = EmptyClipboard() != 0 && !SetClipboardData(13, mem).is_null();
    CloseClipboard();
    if !ok {
        GlobalFree(mem);
    }
    ok
}

// Multiline EDIT does not support the single-line cue banner or send
// EN_CHANGE for WM_SETTEXT. Keep paste, IME and accessibility input in sync.
unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(edit_proc), id);
    }
    let result = DefSubclassProc(hwnd, msg, w, l);
    if msg == WM_SETTEXT {
        PostMessageW(GetParent(hwnd), INPUT, 0, 0);
    }
    if (msg == WM_PRINTCLIENT || msg == WM_PAINT) && GetWindowTextLengthW(hwnd) == 0 {
        let dc = if w == 0 { GetDC(hwnd) } else { w as HDC };
        let saved = SaveDC(dc);
        SelectObject(dc, SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT);
        SetTextColor(dc, canvas::color(0x859bb6));
        SetBkMode(dc, TRANSPARENT as i32);
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r);
        r.left += 3;
        let hint = EDIT_HINT.with(Cell::get);
        DrawTextW(
            dc,
            wide(hint).as_ptr(),
            -1,
            &mut r,
            DT_NOPREFIX | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        RestoreDC(dc, saved);
        if w == 0 {
            ReleaseDC(hwnd, dc);
        }
    }
    result
}

impl Window {
    unsafe fn new(hwnd: HWND) -> Self {
        let edit = CreateWindowExW(
            0,
            w!("EDIT"),
            null(),
            WS_VISIBLE
                | WS_CHILD
                | WS_TABSTOP
                | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN | ES_NOHIDESEL) as u32,
            0,
            0,
            1,
            1,
            hwnd,
            EDIT_ID as HMENU,
            GetModuleHandleW(null()),
            null(),
        );
        assert!(!edit.is_null());
        SetWindowSubclass(edit, Some(edit_proc), 1, 0);
        SendMessageW(edit, EM_SETLIMITTEXT, 0, 0);
        SendMessageW(edit, EM_SETMARGINS, 3, 0);
        let mut view = View::new();
        let app = match Runtime::start(hwnd) {
            Ok(app) => Some(app),
            Err(err) => {
                view.state = json!({"phase":"offline"});
                view.error = format!("本地服务未能启动，请检查 runtime 目录。{err}");
                None
            }
        };
        let mut win = Self {
            hwnd,
            edit,
            scale: 1.,
            font: null_mut(),
            recorder: None,
            native_recording: None,
            app,
            view,
            pressed: None,
            selecting: None,
            submitted: None,
            edit_rect: Rect::default(),
        };
        win.update_dpi();
        win
    }

    unsafe fn sync_edit_hint(&self) {
        let next = if self.view.recording {
            "正在录音，再点麦克风或按 Enter 发送…"
        } else if self.view.accepts_updates() {
            "输入内容并按 Enter 实时插话…"
        } else if self.view.can_stop() {
            "可以先写下一条消息…"
        } else if !self.view.control {
            "输入消息…"
        } else {
            "发消息，或让我帮你操作电脑…"
        };
        let changed = EDIT_HINT.with(|c| {
            if c.get() != next {
                c.set(next);
                true
            } else {
                false
            }
        });
        if changed && GetWindowTextLengthW(self.edit) == 0 {
            InvalidateRect(self.edit, null(), 1);
        }
    }

    unsafe fn update_dpi(&mut self) {
        self.scale = GetDpiForWindow(self.hwnd) as f32 / 96.;
        let old = self.font;
        self.font = canvas::font(17, self.scale);
        SendMessageW(self.edit, WM_SETFONT, self.font as usize, 1);
        if !old.is_null() {
            DeleteObject(old);
        }
        self.selecting = None;
        self.view.invalidate_layout();
        self.edit_rect = Rect::default();
        self.layout();
    }

    unsafe fn redraw(&self) {
        InvalidateRect(self.hwnd, null(), 0);
    }

    unsafe fn layout(&mut self) {
        let mut r = RECT::default();
        GetClientRect(self.hwnd, &mut r);
        if r.right < 1 || r.bottom < 1 {
            return;
        }
        let next_w = (r.right as f32 / self.scale).round() as i32;
        let next_h = (r.bottom as f32 / self.scale).round() as i32;
        if next_w != self.view.w || next_h != self.view.h {
            self.selecting = None;
            self.view.selection = None;
        }
        self.view.w = next_w;
        self.view.h = next_h;
        let input = GetWindowTextLengthW(self.edit) > 0 && !self.text().trim().is_empty();
        if self.view.has_input != input {
            InvalidateRect(self.edit, null(), 1);
        }
        self.view.has_input = input;
        self.sync_edit_hint();
        for _ in 0..2 {
            self.view.lines = SendMessageW(self.edit, EM_GETLINECOUNT, 0, 0) as i32;
            let Rect(x, y, w, h) = self.view.input();
            let edit = Rect(x + 22, y + 20, w - 44, h - 91);
            if self.edit_rect == edit {
                break;
            }
            self.edit_rect = edit;
            let px = edit.physical(self.scale);
            SetWindowPos(
                self.edit,
                null_mut(),
                px.left,
                px.top,
                px.right - px.left,
                px.bottom - px.top,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        self.redraw();
    }

    unsafe fn paint(&mut self, dc: HDC) {
        let mut r = RECT::default();
        GetClientRect(self.hwnd, &mut r);
        if r.right <= 0 || r.bottom <= 0 {
            return;
        }
        let mut c = Canvas::new(dc, r.right, r.bottom, self.scale);
        self.view.paint(&mut c);
        c.present(dc);
    }

    unsafe fn text(&self) -> String {
        let mut s = vec![0; GetWindowTextLengthW(self.edit) as usize + 1];
        let n = GetWindowTextW(self.edit, s.as_mut_ptr(), s.len() as i32);
        String::from_utf16_lossy(&s[..n as usize])
    }

    unsafe fn notice(&mut self, s: &str) {
        self.view.error = s.to_owned();
        SetTimer(self.hwnd, NOTICE, 5200, None);
        self.redraw();
    }

    unsafe fn received(&mut self) {
        let had_preview = self.view.preview.is_some();
        while let Some(e) = self.app.as_ref().and_then(|app| app.events.try_recv().ok()) {
            match e {
                Event::State(msg) => {
                    if msg["error"].is_string() {
                        KillTimer(self.hwnd, NOTICE);
                        self.submitted = None;
                        self.view.steering = false;
                    }
                    if self.view.patch(msg)
                        && self.submitted.take().as_deref() == Some(self.text().as_str())
                    {
                        SetWindowTextW(self.edit, w!(""));
                    }
                }
                Event::Steered(text) => {
                    self.view.steering = false;
                    if self.text() == text {
                        SetWindowTextW(self.edit, w!(""));
                    }
                }
                Event::Image(number, image) => {
                    if self.view.preview.as_ref().map(|p| p.0) == Some(number) {
                        if image.is_none() {
                            self.action(Action::ClosePicture);
                            self.notice("没有可用的截图。");
                        } else {
                            self.view.preview = Some((number, image));
                        }
                    }
                }
            }
        }
        if had_preview && self.view.preview.is_none() {
            ShowWindow(self.edit, SW_SHOWNA);
        }
        if self.view.running() {
            SetTimer(self.hwnd, 1, 1000, None);
        } else {
            KillTimer(self.hwnd, 1);
        }
        self.layout();
    }

    fn send(&self, msg: Value) {
        if let Some(app) = &self.app {
            app.send(msg);
        }
    }

    fn sync_config(&self) {
        if self.view.state["id"].is_string() {
            self.send(self.view.config_msg());
        }
    }

    fn stop_task(&mut self) {
        if self.view.state["voiceStatus"].is_string() {
            self.submitted = None;
            self.view.waiting = false;
        }
        self.send(json!({"type":"stop","id":self.view.state["id"]}));
    }

    unsafe fn stop_recording(&mut self, send_audio: bool) {
        let Some(rec) = self.recorder.take() else {
            return;
        };
        let native = self.native_recording.take();
        if let Some(stream) = &native {
            stream.freeze();
        }
        KillTimer(self.hwnd, MIC_TIMER);
        self.view.recording = false;
        self.view.mic_level = 0;
        self.sync_edit_hint();
        let stream_enabled = voice_lab_stream_configured();
        let stream_id = self.view.state["id"].clone();
        let (pcm, rec_err) = rec.finish();
        let rejected = if let Some(err) = rec_err.as_deref() {
            Some(err)
        } else if !send_audio {
            Some("已取消录音")
        } else if !self.view.can_mic() {
            Some("当前状态无法发送语音，请稍后重试")
        } else if pcm.len() < (mic::SAMPLE_RATE as usize) / 2 {
            Some("录音过短，请多说几个字再发送")
        } else {
            None
        };
        if let Some(reason) = rejected {
            if stream_enabled {
                self.send(json!({"type":"voice_lab_stream_cancel","id":stream_id}));
            }
            self.notice(reason);
            return;
        }
        let id = self.view.state["id"].clone();
        let draft = self.text();
        let pcm_b64 = STANDARD.encode(&pcm);
        self.view.error.clear();
        if self.view.idle() {
            self.view.waiting = true;
            self.submitted = Some(draft.clone());
        } else if !draft.trim().is_empty() {
            SetWindowTextW(self.edit, w!(""));
        }
        let voice_type = env_flag("GSH_VOICE_LAB");
        let recording_id = native.filter(|_| !voice_type).and_then(NativeRecording::submit);
        self.send(json!({
            "type": if voice_type { "voice_lab" } else { "voice" },
            "id": id,
            "recordingId": recording_id,
            "pcmBase64": pcm_b64,
            "sampleRate": mic::SAMPLE_RATE,
            "text": draft,
            "model": self.view.model,
            "control": self.view.control,
            "fast": self.view.fast,
            "live": self.view.live,
            "hive": self.view.hive,
        }));
    }

    unsafe fn action(&mut self, action: Action) {
        use Action::*;
        let id = self.view.state["id"].clone();
        match action {
            Mic => {
                if self.recorder.is_some() {
                    self.stop_recording(true);
                } else if !self.view.can_mic() {
                    self.notice("当前状态不支持录音，请等待就绪或新建对话");
                } else {
                    let stream_sender = if voice_lab_stream_configured() {
                        self.app.as_ref().map(Runtime::input_sender)
                    } else {
                        None
                    };
                    if stream_sender.is_some() {
                        self.send(json!({
                            "type": "voice_lab_stream_start",
                            "id": id.clone(),
                            "sampleRate": mic::SAMPLE_RATE
                        }));
                    }
                    let stream_id = id.as_str().unwrap_or("").to_string();
                    let native = if !env_flag("GSH_VOICE_LAB") && self.view.idle() {
                        self.app.as_ref().and_then(|app| app.start_native_recording(&stream_id, &self.view.model))
                    } else {
                        None
                    };
                    let callback = stream_sender.map(|sender| {
                        let stream_id = stream_id.clone();
                        Arc::new(move |chunk: &[u8]| {
                            let _ = sender.send(json!({
                                "type": "voice_lab_stream_chunk",
                                "id": stream_id,
                                "pcmBase64": STANDARD.encode(chunk)
                            }));
                        }) as mic::ChunkCallback
                    }).or_else(|| native.as_ref().map(NativeRecording::callback));
                    match mic::Recorder::start_with_callback(callback) {
                        Ok(rec) => {
                            self.recorder = Some(rec);
                            self.native_recording = native;
                            self.view.recording = true;
                            self.view.mic_level = 0;
                            self.view.error.clear();
                            self.sync_edit_hint();
                            self.send(json!({"type":"listening","id":id,"active":true}));
                            SetTimer(self.hwnd, MIC_TIMER, 80, None);
                        }
                        Err(msg) => {
                            if voice_lab_stream_configured() {
                                self.send(json!({"type":"voice_lab_stream_cancel","id":id}));
                            }
                            self.notice(&msg);
                        }
                    }
                }
            }
            ClearAnnotations => {
                self.send(json!({"type":"clear_annotations","id":id}));
            }
            Submit if self.recorder.is_some() => self.stop_recording(true),
            Submit if self.view.can_steer() => {
                let text = self.text();
                if !text.trim().is_empty() {
                    self.view.error.clear();
                    self.view.steering = true;
                    self.send(json!({"type":"steer","id":id,"text":text}));
                }
            }
            Submit if self.view.can_stop() => self.stop_task(),
            Submit if self.view.can_send() => {
                let text = self.text();
                if !text.trim().is_empty() {
                    self.view.waiting = true;
                    self.view.error.clear();
                    self.send(self.view.send(&text));
                    self.submitted = Some(text);
                }
            }
            New if self.view.idle() => {
                if self.recorder.is_some() {
                    self.stop_recording(false);
                }
                self.view.waiting = true;
                self.send(json!({"type":"reset","id":id}));
            }
            Model | Settings => {
                if self.recorder.is_none() {
                    PostMessageW(self.hwnd, MENU, (action == Settings) as usize, 0);
                }
            }
            Control if self.view.adjustable() => {
                self.view.control = !self.view.control;
                self.sync_edit_hint();
                self.sync_config();
            }
            Control => self.notice("请在新对话中切换电脑操作。"),
            Example(i) => {
                if !self.view.has_input {
                    SetWindowTextW(self.edit, wide(EXAMPLES[i]).as_ptr());
                    SendMessageW(self.edit, EM_SETSEL, usize::MAX, -1);
                } else {
                    self.notice("已保留你的草稿。清空输入框后可插入示例。");
                }
            }
            Copy(i) => {
                let text = self.view.turns.get(i).and_then(|t| t["finalReply"].as_str()).unwrap_or("");
                self.notice(if text.is_empty() {
                    "本轮还没有最终回复"
                } else if clipboard(self.hwnd, text) {
                    "已复制回复"
                } else {
                    "无法写入剪贴板"
                });
            }
            Picture(n) => {
                self.send(json!({"type":"image","id":id,"image":n}));
                self.view.preview = Some((n, None));
                ShowWindow(self.edit, SW_HIDE);
                SetFocus(self.hwnd);
            }
            PrevPicture => {
                if let Some(n) = self.view.adjacent_picture(-1) {
                    self.action(Picture(n));
                    return;
                }
            }
            NextPicture => {
                if let Some(n) = self.view.adjacent_picture(1) {
                    self.action(Picture(n));
                    return;
                }
            }
            ClosePicture => {
                self.view.preview = None;
                ShowWindow(self.edit, SW_SHOWNA);
            }
            Bottom => self.view.page(i32::MIN),
            _ => return,
        }
        if self.view.preview.is_none() && GetForegroundWindow() == self.hwnd {
            SetFocus(self.edit);
        }
        self.layout();
    }

    unsafe fn menu(&self, stats: bool) -> (HMENU, POINT) {
        let menu = CreatePopupMenu();
        let v = &self.view;
        let item = |id: usize, label: &str, check: bool, enabled: bool| {
            let style = if check { MF_CHECKED } else { MF_UNCHECKED }
                | if enabled { MF_ENABLED } else { MF_GRAYED };
            AppendMenuW(menu, style, id, wide(label).as_ptr());
        };
        let line = || {
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
        };
        let info = |s: &str| item(0, s, false, false);
        if stats {
            info(&format!("{}   ·   {}", model_name(&v.model), v.status()));
            let runtime = &v.state["runtime"];
            let caps = &v.state["capabilities"];
            if let Some(slots) = caps["slots"].as_u64() {
                info(&format!("{}   /   {slots} 槽位 KV",
                    runtime["engine"].as_str().unwrap_or("llama.cpp live-v3")));
            }
            if v.state["warmMs"].is_number() {
                info(&format!("预热用时     {}", seconds(&v.state["warmMs"])));
            }
            let audio_mode = if env_flag("GSH_VOICE_LAB") {
                "语音实验链路"
            } else if caps["audioStream"] == true {
                "支持原生流式编码"
            } else if caps["audio"] == true {
                "原生多模态语音"
            } else if !caps.is_object() {
                "等待模型加载"
            } else {
                "本机语音识别"
            };
            let stream_desc = if v.state["liveStream"]["speculated"] == true {
                format!(
                    "实时感知     已预填充 ({} ms)",
                    v.state["liveStream"]["prefillMs"].as_u64().unwrap_or(0)
                )
            } else if v.stream && v.state["liveStream"]["source"] == "video" {
                "实时感知     窗口视频".to_owned()
            } else if v.stream {
                "实时感知     待命".to_owned()
            } else {
                "实时感知     已关闭".to_owned()
            };
            info(&format!("语音通道     {audio_mode}"));
            info(&stream_desc);
            if v.hive && !v.control {
                info("蜂群协作     仅对话模式下暂停");
            } else if v.hive && caps["owlWorker"] == true && v.model == "gui-owl-2b" {
                info("蜂群协作     纯 Owl · 共享权重，独立上下文");
            } else if v.hive && caps["owlWorker"] == true {
                info("蜂群协作     Qwen 蜂后 + Owl 视觉工蜂");
            } else if v.hive && caps["slots"].as_u64().is_some_and(|n| n < 4) {
                info("蜂群协作     当前运行时槽位不足");
            } else if v.hive {
                info("蜂群协作     电脑任务均由蜂后接管");
                info(match caps["twinsEnabled"].as_bool() {
                    Some(true) if caps["twinProtocol"].as_u64().unwrap_or(0) >= 4 => "工蜂推理     新画面验证",
                    Some(true) => "工蜂推理     旧版双子工蜂",
                    Some(false) => "工蜂推理     单工蜂",
                    None => "工蜂推理     等待模型加载",
                });
            } else {
                info("蜂群协作     已关闭");
            }
            info(&format!(
                "操作动画     {}",
                if v.animations { "已开启（光标/翻页/卡片）" } else { "已关闭" }
            ));
            if let Some(t) = v.turns.last() {
                line();
                for (name, k) in [
                    ("首个 token", "firstTokenMs"),
                    ("首次操作", "firstActionMs"),
                    ("首个可见字", "firstTextMs"),
                    ("总用时", "elapsed"),
                ] {
                    if t[k].is_number() {
                        info(&format!("{name}     {}", seconds(&t[k])));
                    }
                }
                if t["escalated"] == true {
                    let delegated = t["delegations"].as_u64().unwrap_or(0);
                    let workers = t["workerGshCalls"].as_u64().unwrap_or(0);
                    info(&format!("本轮蜂群     委派 {delegated} 次，工蜂调用工具 {workers} 次"));
                }
                if let Some(pruned) = t["prunedImages"].as_u64().filter(|&n| n > 0) {
                    let freed = t["prunedTokens"].as_u64().unwrap_or(0);
                    info(&format!("视觉纸带     已修剪 {pruned} 张旧图 (-{freed} tok)"));
                }
                if let Some(context) = t["context"].as_u64() {
                    if let Some(limit) = runtime["context"].as_u64() {
                        info(&format!("上下文     {context} / {limit} tokens"));
                    } else {
                        info(&format!("上下文     {context} tokens"));
                    }
                }
                if let Some(n) = t["requests"].as_u64() {
                    let steps = t["toolCalls"].as_u64().unwrap_or(0);
                    info(&format!("本轮解码 {n} 段    ·    GSH 调用 {steps} 次"));
                }
            }
            line();
        } else {
            for (idx, key) in available_models(v).iter().enumerate() {
                let available = v.state["models"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|m| m.as_str() == Some(key.as_str())));
                item(10 + idx, model_name(key), v.model == *key, available && v.adjustable());
            }
            line();
        }
        item(20, "快速模式", v.fast, v.adjustable());
        item(21, "蜂群协作", v.hive, v.idle());
        item(22, "实时感知（流式预填充）", v.stream, v.idle());
        item(25, "操作动画与屏幕卡片", v.animations, v.idle());
        item(23, "电脑操作", v.control, v.adjustable());
        if v.state["annotated"] == true {
            line();
            item(24, "清除屏幕标注", false, true);
        }
        if !v.turns.is_empty() {
            line();
            info("新对话可切换推理模式");
        }
        let Rect(x, y, _, h) = v.input();
        let (left, top) = if stats { (v.w - 23, 55) } else { (x + 12, y + h - 55) };
        let mut anchor = POINT {
            x: (left as f32 * self.scale) as i32,
            y: (top as f32 * self.scale) as i32,
        };
        ClientToScreen(self.hwnd, &mut anchor);
        (menu, anchor)
    }

    unsafe fn choice(&mut self, command: i32) {
        match command {
            10..=19 if self.view.adjustable() => {
                if let Some(key) = available_models(&self.view).get((command - 10) as usize) {
                    self.view.model = key.clone();
                }
            }
            20 if self.view.adjustable() => {
                self.view.fast = !self.view.fast;
            }
            21 if self.view.idle() => {
                self.view.hive = !self.view.hive;
            }
            22 if self.view.idle() => {
                self.view.stream = !self.view.stream;
            }
            25 if self.view.idle() => {
                self.view.animations = !self.view.animations;
            }
            23 if self.view.adjustable() => {
                self.view.control = !self.view.control;
                self.sync_edit_hint();
            }
            24 => {
                self.action(Action::ClearAnnotations);
                return;
            }
            _ => return,
        }
        self.sync_config();
        self.redraw();
    }

    unsafe fn key(&mut self, key: u16, l: isize) -> bool {
        let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
        if self.view.preview.is_some() {
            match key {
                VK_ESCAPE => self.action(Action::ClosePicture),
                VK_LEFT => self.action(Action::PrevPicture),
                VK_RIGHT => self.action(Action::NextPicture),
                _ => {}
            }
            return true;
        }
        match key {
            VK_C if ctrl => {
                if GetFocus() != self.edit {
                    if let Some(selected) = self.view.selected_text() {
                        self.notice(if clipboard(self.hwnd, &selected) {
                            "已复制选中文字"
                        } else {
                            "无法写入剪贴板"
                        });
                        return true;
                    }
                }
                return false;
            }
            VK_ESCAPE if self.recorder.is_some() => {
                self.stop_recording(false);
                self.layout();
            }
            VK_ESCAPE if self.view.can_stop() => self.stop_task(),
            VK_ESCAPE if self.view.clear_selection() => {
                SetFocus(self.edit);
                self.redraw();
            }
            VK_M if ctrl => self.action(Action::Mic),
            VK_RETURN if GetKeyState(VK_SHIFT as i32) >= 0 => {
                if self.recorder.is_some() {
                    self.stop_recording(true);
                    self.layout();
                    return true;
                }
                self.layout();
                let ctx = ImmGetContext(self.edit);
                if !ctx.is_null() {
                    let composing = ImmGetCompositionStringW(ctx, GCS_COMPSTR, null_mut(), 0) > 0;
                    ImmReleaseContext(self.edit, ctx);
                    if composing {
                        return false;
                    }
                }
                if (self.view.idle() || self.view.can_steer()) && (l & (1 << 30)) == 0 {
                    self.action(Action::Submit);
                }
            }
            VK_A if ctrl => {
                SendMessageW(self.edit, EM_SETSEL, 0, -1);
            }
            VK_N if ctrl => self.action(Action::New),
            VK_PRIOR | VK_NEXT if !self.view.turns.is_empty() => {
                let h = (self.view.input().1 - 120).max(64);
                self.view.page(if key == VK_PRIOR { h } else { -h });
                self.redraw();
            }
            _ => return false,
        }
        true
    }
}

thread_local! { static WINDOW: RefCell<Option<Window>> = const { RefCell::new(None) }; }
fn with_window<T>(f: impl FnOnce(&mut Window) -> T) -> Option<T> {
    WINDOW.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_DESTROY => {
            with_window(|app| {
                if app.recorder.is_some() {
                    app.stop_recording(false);
                }
            });
            PostQuitMessage(0);
            return 0;
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_GETMINMAXINFO => {
            let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.;
            (*(l as *mut MINMAXINFO)).ptMinTrackSize = POINT {
                x: (434. * scale) as i32,
                y: (480. * scale) as i32,
            };
            return 0;
        }
        WM_DPICHANGED => {
            let rc = *(l as *const RECT);
            SetWindowPos(
                hwnd,
                null_mut(),
                rc.left,
                rc.top,
                rc.right - rc.left,
                rc.bottom - rc.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            with_window(|app| app.update_dpi());
            return 0;
        }
        WM_COMMAND if w & 0xffff == EDIT_ID && w >> 16 == EN_CHANGE as usize => {
            PostMessageW(hwnd, INPUT, 0, 0);
            return 0;
        }
        WM_COMMAND if w & 0xffff == EDIT_ID && w >> 16 == EN_SETFOCUS as usize => {
            with_window(|app| {
                if app.view.clear_selection() {
                    app.redraw();
                }
            });
            return 0;
        }
        WM_CTLCOLOREDIT => {
            SetTextColor(w as HDC, canvas::color(canvas::INK));
            SetBkColor(w as HDC, 0xffffff);
            return GetStockObject(WHITE_BRUSH) as isize;
        }
        WM_ERASEBKGND => return 1,
        MENU => {
            let stats = w != 0;
            if let Some((menu, pt)) = with_window(|app| app.menu(stats)) {
                let flags = if stats {
                    TPM_RIGHTALIGN | TPM_TOPALIGN
                } else {
                    TPM_LEFTALIGN | TPM_BOTTOMALIGN
                };
                let picked = TrackPopupMenu(
                    menu,
                    flags | TPM_RETURNCMD | TPM_NONOTIFY,
                    pt.x,
                    pt.y,
                    0,
                    hwnd,
                    null(),
                );
                DestroyMenu(menu);
                with_window(|app| app.choice(picked));
            }
            return 0;
        }
        WM_CAPTURECHANGED => {
            with_window(|app| {
                app.selecting = None;
            });
            return 0;
        }
        WM_LBUTTONDBLCLK => {
            with_window(|app| {
                let x = (l as i16 as f32 / app.scale).round() as i32;
                let y = ((l >> 16) as i16 as f32 / app.scale).round() as i32;
                if app.view.hit(x, y).is_none() && app.view.select_word_at(x, y) {
                    app.redraw();
                }
            });
            return 0;
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE => {
            with_window(|app| {
                let x = (l as i16 as f32 / app.scale).round() as i32;
                let y = ((l >> 16) as i16 as f32 / app.scale).round() as i32;
                let hit = app.view.hit(x, y);
                if msg == WM_MOUSEMOVE {
                    if let Some(anchor) = app.selecting {
                        let vp = app.view.history_viewport();
                        if y < vp.1 + 12 {
                            app.view.page(24);
                        } else if y > vp.1 + vp.3 - 12 {
                            app.view.page(-24);
                        }
                        if let Some(pos) = app.view.hit_text(x, y) {
                            app.view.selection = Some((anchor, pos));
                        }
                        SetCursor(LoadCursorW(null_mut(), IDC_IBEAM));
                        app.redraw();
                        return;
                    }
                    if app.view.hover != hit {
                        app.view.hover = hit;
                        app.redraw();
                    }
                    if hit.is_some() {
                        SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                    } else if app.view.over_text(x, y) {
                        SetCursor(LoadCursorW(null_mut(), IDC_IBEAM));
                    } else {
                        SetCursor(LoadCursorW(null_mut(), IDC_ARROW));
                    }
                } else if msg == WM_LBUTTONDOWN {
                    app.pressed = hit;
                    if hit.is_none() {
                        if app.view.input().contains(x, y) {
                            if app.view.clear_selection() {
                                app.redraw();
                            }
                            SetFocus(app.edit);
                        } else if app.view.over_text(x, y) {
                            if let Some(anchor) = app.view.hit_text(x, y) {
                                app.selecting = Some(anchor);
                                app.view.selection = Some((anchor, anchor));
                                SetCapture(hwnd);
                                SetFocus(hwnd);
                                app.redraw();
                            }
                        } else if app.view.clear_selection() {
                            app.redraw();
                        }
                    }
                } else {
                    if app.selecting.take().is_some() {
                        ReleaseCapture();
                        if let Some((a, b)) = app.view.selection {
                            if a == b {
                                app.view.selection = None;
                                SetFocus(app.edit);
                            }
                        }
                        app.redraw();
                    }
                    if let Some(a) = app.pressed.take() {
                        if hit == Some(a) {
                            app.action(a);
                        }
                    }
                }
            });
            return 0;
        }
        _ => {}
    }
    if let Some(Some(v)) = with_window(|app| {
        match msg {
            WM_PAINT if w != 0 => app.paint(w as HDC),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                app.paint(dc);
                EndPaint(hwnd, &ps);
            }
            WM_PRINTCLIENT => app.paint(w as HDC),
            WM_SIZE | INPUT => app.layout(),
            WM_SETFOCUS if app.view.preview.is_none() && app.view.selection.is_none() => {
                SetFocus(app.edit);
            }
            WM_MOUSEWHEEL => {
                app.view.page((w >> 16) as i16 as i32 * 3 / 4);
                app.redraw();
            }
            UPDATE => app.received(),
            WM_TIMER => {
                if w == NOTICE {
                    KillTimer(hwnd, NOTICE);
                    app.view.error.clear();
                } else if w == MIC_TIMER {
                    let done = app.recorder.as_ref().is_some_and(mic::Recorder::is_finished);
                    if done {
                        app.stop_recording(true);
                        app.layout();
                    } else if let Some(rec) = &app.recorder {
                        app.view.mic_level = rec.level();
                    }
                }
                app.redraw();
            }
            _ => return None,
        }
        Some(0)
    }) {
        return v;
    }
    DefWindowProcW(hwnd, msg, w, l)
}

unsafe fn run() {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let mutex = CreateMutexW(null(), 0, w!("Local\\GSH.Local.Desktop.v1"));
    if !mutex.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
        let other = FindWindowW(CLASS, null());
        if !other.is_null() {
            if IsIconic(other) != 0 {
                ShowWindowAsync(other, SW_RESTORE);
            }
            SetForegroundWindow(other);
        }
        CloseHandle(mutex);
        return;
    }
    let mut token = 0;
    let startup = GdiplusStartupInput {
        GdiplusVersion: 1,
        ..Default::default()
    };
    if GdiplusStartup(&mut token, &startup, null_mut()) != 0 {
        return;
    }
    let instance = GetModuleHandleW(null());
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
        hIcon: LoadIconW(instance, std::ptr::without_provenance::<u16>(1)),
        lpszClassName: CLASS,
        ..Default::default()
    };
    RegisterClassW(&wc);
    let mut area = RECT::default();
    SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut area as *mut RECT).cast(), 0);
    let scale = GetDpiForSystem() as f32 / 96.;
    let width = ((1016. * scale) as i32).min((area.right - area.left) * 9 / 10);
    let height = ((779. * scale) as i32).min((area.bottom - area.top) * 9 / 10);
    let hwnd = CreateWindowExW(
        0,
        CLASS,
        w!("GSH · 本地助手"),
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
        (area.left + area.right - width) / 2,
        (area.top + area.bottom - height) / 2,
        width,
        height,
        null_mut(),
        null_mut(),
        instance,
        null(),
    );
    if hwnd.is_null() {
        MessageBoxW(null_mut(), w!("无法创建 GSH 窗口。"), w!("GSH"), MB_ICONERROR);
        return;
    }
    let app = Window::new(hwnd);
    let edit = app.edit;
    WINDOW.with(|s| *s.borrow_mut() = Some(app));
    ShowWindow(hwnd, SW_SHOWNORMAL);
    UpdateWindow(hwnd);
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
        if msg.message == WM_KEYDOWN
            && (msg.hwnd == edit || msg.hwnd == hwnd)
            && with_window(|app| app.key(msg.wParam as u16, msg.lParam)) == Some(true)
        {
            continue;
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    if !mutex.is_null() {
        CloseHandle(mutex);
    }
    if let Some(app) = WINDOW.with(|s| s.borrow_mut().take()) {
        DeleteObject(app.font);
        drop(app);
    }
    GdiplusShutdown(token);
}

fn main() {
    unsafe {
        run();
    }
}
