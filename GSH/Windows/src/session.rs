use crate::{
    audio::AudioLoopback,
    capture::{Capture, Frame},
    desktop::{self, Source, Window},
    eye::Eye,
    gpu::Gpu,
    image, input,
    overlay::Overlay,
    reply, uid, write_reply, Message,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};

pub struct Session {
    pub eye: Eye,
    tx: Sender<Message>,
    source: Source,
    capture: Capture,
    gpu: Gpu,
    encodes: u32,
    token: String,
    client: String,
    paired: bool,
    granted: bool,
    pin: Option<Window>,
    last: Option<Window>,
    action_seq: u64,
    worker: input::Worker,
    pending: Option<(String, Arc<AtomicBool>)>,
    receipts: VecDeque<(String, Value)>,
    overlay: Option<Overlay>,
    audio: Option<AudioLoopback>,
    allow_audio: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some((_, stop)) = &self.pending {
            stop.store(true, Ordering::Release);
        }
        self.worker.reset();
    }
}

impl Session {
    pub fn open(
        spec: &str,
        token: &str,
        tx: Sender<Message>,
        rx: &Receiver<Message>,
        allow_audio: bool,
    ) -> Result<Self> {
        ensure!(token.len() >= 16 && token.len() <= 100, "invalid_token");
        let source = Source::parse(spec.strip_prefix("--source=").context("invalid_source")?)?;
        let gpu = Gpu::new()?;
        let capture = Capture::start(source, &gpu.capture_device, tx.clone())?;
        let mut session = Self {
            eye: Eye::new(),
            tx: tx.clone(),
            source,
            capture,
            gpu,
            encodes: 0,
            token: token.into(),
            client: uid(),
            paired: false,
            granted: false,
            pin: source.window(),
            last: None,
            action_seq: 0,
            worker: input::worker(tx),
            pending: None,
            receipts: VecDeque::new(),
            overlay: None,
            audio: None,
            allow_audio,
        };
        let deadline = Instant::now() + Duration::from_millis(7500);
        while session.eye.size().is_none() {
            ensure!(Instant::now() < deadline, "first_frame_timeout");
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Message::Frame) => session.frame()?,
                Ok(Message::Closed) => bail!("source_unavailable"),
                _ => bail!("first_frame_timeout"),
            }
        }
        Ok(session)
    }
    fn frame(&mut self) -> Result<()> {
        match self.capture.frame()? {
            Frame::Empty => (),
            Frame::Resize => self.suspend(),
            Frame::Ready(f, texture, size) => {
                if self.source.window().is_some_and(|w| w.minimized()) {
                    self.suspend()
                } else {
                    if self.eye.size().is_some_and(|old| old != size) {
                        self.suspend();
                    }
                    self.eye.update(&mut self.gpu, &texture, size)?
                }
                f.Close()?;
            }
        }
        Ok(())
    }
    pub fn serve(&mut self, rx: Receiver<Message>) -> Result<()> {
        loop {
            let timeout = self.eye.tick();
            match rx.recv_timeout(timeout) {
                Ok(Message::Closed) | Err(RecvTimeoutError::Disconnected) => {
                    self.suspend();
                    if self.pending.is_some() {
                        let deadline = Instant::now() + Duration::from_millis(150);
                        while Instant::now() < deadline {
                            match rx
                                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                            {
                                Ok(Message::Input(_)) | Err(_) => break,
                                _ => (),
                            }
                        }
                    }
                    break;
                }
                Ok(Message::Input(done)) => self.complete(done),
                Ok(Message::Frame) => self.frame()?,
                Ok(Message::Encoded) => self.encodes -= 1,
                Ok(Message::Request(id, q)) => {
                    if let Some(w) = self.source.window() {
                        w.check()?;
                        if w.minimized() {
                            self.suspend()
                        }
                    }
                    match self.handle(id, &q) {
                        Ok(None) => (),
                        Ok(Some(result)) => reply(id, Ok(result)),
                        Err(e) => reply(id, Err(e)),
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(w) = self.source.window() {
                        w.check()?;
                        if w.minimized() {
                            self.suspend()
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn suspend(&mut self) {
        if let Some((_, stop)) = &self.pending {
            stop.store(true, Ordering::Release)
        }
        if self.eye.size().is_some() {
            self.worker.reset();
        }
        if let Some(overlay) = &mut self.overlay {
            overlay.clear();
        }
        self.eye.clear();
        self.last = None;
    }
    fn complete(&mut self, done: input::Done) {
        self.pending = None;
        let mut result = done.result;
        if done.op != "ax" {
            if let Ok(value) = &mut result {
                value["action_id"] = json!(done.action);
                self.action_seq += 1;
                self.eye
                    .event(json!({"kind":format!("dispatch.{}",done.op),"action_id":done.action}));
                if self.eye.size().is_some() {
                    self.last = Some(done.target);
                }
            }
            let receipt = match &result {
                Ok(v) => v.clone(),
                Err(e) => json!({"result":"unknown","error":e.to_string()}),
            };
            if self.receipts.len() == 256 {
                self.receipts.pop_front();
            }
            self.receipts.push_back((done.action, receipt));
        }
        reply(done.id, result)
    }

    fn control(&self) -> Value {
        json!({"granted":self.granted,"window":self.pin.map(|w|w.id),"desktop":self.source.window().is_none(),
            "foreground":self.pin.map(Window::foreground),
            "autoTarget":self.pin.is_none(),"axTrusted":true,"scope":"background","untilDisconnect":true})
    }
    fn selected(&self, id: u64) -> Result<Window> {
        let win = Window::from_id(id.try_into()?)?;
        match self.source {
            Source::Window(w) => ensure!(win == w, "window_not_shared"),
            Source::Display(_) => ensure!(
                win.on_screen() && desktop::intersects(win.bounds()?, self.source.bounds()?),
                "window_off_display"
            ),
        }
        Ok(win)
    }
    fn handle(&mut self, id: u64, q: &Value) -> Result<Option<Value>> {
        let op = q["op"].as_str().context("invalid_op")?;
        let desktop = self.source.window().is_none();
        let suspended = self.eye.size().is_none();
        ensure!(
            q["session"] == self.eye.session || (op == "status" && q["session"].is_null()),
            "session_changed"
        );
        if op == "status" {
            let mut info = self.eye.status();
            let mut features = vec!["pair.v1","vision.v1","desktop.v1","event-wait.v1","hand.v1","annotate.v1"];
            if !desktop {
                features.push("input.v1");
            }
            if self.allow_audio {
                features.push("audio.v1");
            }
            info.as_object_mut().unwrap().extend(json!({"active":!suspended,"suspended":suspended,"desktop":desktop,
                "foreground":self.pin.map(Window::foreground),
                "api":"0.7","mode":"window","features":features,
                "actionSeq":self.action_seq,"backgroundPointer":"window-message","audio":self.audio.is_some()}).as_object().unwrap().clone());
            return Ok(Some(info));
        }
        if matches!(op, "visual-pair" | "visual-check" | "visual-forget") {
            ensure!(q["token"] == self.token, "pair_mismatch");
            if op == "visual-pair" {
                self.paired = true;
            }
            if op == "visual-forget" {
                self.paired = false;
                self.granted = false;
                if let Some((_, stop)) = &self.pending {
                    stop.store(true, Ordering::Release);
                }
                self.overlay = None;
                self.worker.reset();
                self.audio = None;
                return Ok(Some(json!({"forgotten":true})));
            }
            ensure!(self.paired, "pair_expired_or_busy");
            return Ok(Some(
                json!({"granted":true,"desktop":desktop,"client":self.client,"captureEpoch":self.eye.epoch,
                "window":self.pin.map(|w|w.id),"suspended":suspended,"axTrusted":true,"windowControl":true,
                "exactForeground":self.pin.map(Window::exact_foreground),
                "controlScope":if self.granted{Some("background")}else{None}}),
            ));
        }
        ensure!(self.paired, "pair_required");
        // Always allow clearing annotations or turning off audio even while suspended (minimized).
        if op == "annotate" && q["clear"] == true && q["marks"].as_array().is_none_or(Vec::is_empty)
        {
            if let Some(overlay) = &mut self.overlay {
                let _ = overlay.handle(q);
            }
            return Ok(Some(
                json!({"annotated": false, "count": 0, "cleared": true}),
            ));
        }
        if op == "action-fx" && q["clear"] == true {
            if let Some(overlay) = &mut self.overlay {
                overlay.clear();
            }
            return Ok(Some(json!({"ok": true, "cleared": true})));
        }
        if op == "audio" && q["enable"] == true {
            ensure!(self.allow_audio, "audio_disabled");
        }
        if op == "audio" && (q["enable"] == false || (self.audio.is_none() && q["enable"] != true))
        {
            self.audio = None;
            return Ok(Some(json!({"enabled": false})));
        }
        ensure!(!suspended, "suspended");
        ensure!(
            q["captureEpoch"].is_null() || q["captureEpoch"] == self.eye.epoch,
            "capture_changed"
        );
        let answer = match op {
            "events" => self.eye.events(q)?,
            "subscribe" => self.eye.subscribe(q)?,
            "unsubscribe" => self.eye.unsubscribe(q)?,
            "next" => {
                self.eye.next(id, q)?;
                return Ok(None);
            }
            "windows" => {
                let Source::Display(display) = self.source else {
                    bail!("display_required")
                };
                let mut result = desktop::catalog(None, Some(display))?;
                if q["catalog"] != true {
                    result["windows"]
                        .as_array_mut()
                        .unwrap()
                        .retain(|w| w["onDisplay"] == true);
                }
                result
            }
            "image" => {
                ensure!(self.encodes < 2, "busy");
                let (mut info, data, size, edge) = self.eye.read(&self.gpu, q)?;
                self.encodes += 1;
                let tx = self.tx.clone();
                thread::spawn(move || {
                    match image::encode(data, size, edge) {
                        Ok((png, dimensions)) => {
                            info["bytes"] = json!(png.len());
                            info["encoding"] = json!("png");
                            info["imageSize"] = json!(dimensions);
                            write_reply(id, Ok(info), &png);
                        }
                        Err(e) => reply(id, Err(e)),
                    }
                    let _ = tx.send(Message::Encoded);
                });
                return Ok(None);
            }
            "request" => {
                ensure!(self.pending.is_none(), "hand_busy");
                ensure!(q["client"] == self.client, "client_mismatch");
                ensure!(q["scope"] == "background", "foreground_unavailable");
                self.pin = if q["window"].is_null() {
                    self.source.window()
                } else {
                    Some(self.selected(q["window"].as_u64().context("invalid_window")?)?)
                };
                self.last = None;
                self.granted = true;
                self.control()
            }
            "hand-status" => {
                ensure!(q["client"] == self.client, "client_mismatch");
                self.control()
            }
            "receipt" => {
                let action = q["action_id"].as_str().context("action_id_required")?;
                if self.pending.as_ref().is_some_and(|(a, _)| a == action) {
                    json!({"result":"pending"})
                } else {
                    self.receipts
                        .iter()
                        .find(|(a, _)| a == action)
                        .context("receipt_missing")?
                        .1
                        .clone()
                }
            }
            "flow-stop" => {
                ensure!(q["client"] == self.client, "client_mismatch");
                let (_, stop) = self
                    .pending
                    .as_ref()
                    .filter(|(a, _)| q["action_id"] == *a)
                    .context("flow_missing")?;
                stop.store(true, Ordering::Release);
                json!({"stopping":true})
            }
            "annotate" => {
                if self.overlay.is_none() {
                    self.overlay = Some(Overlay::spawn(self.source)?);
                }
                match self.overlay.as_mut().unwrap().handle(q) {
                    Ok(v) => v,
                    Err(e) if e.to_string() == "overlay_closed" => {
                        self.overlay = Some(Overlay::spawn(self.source)?);
                        self.overlay.as_mut().unwrap().handle(q)?
                    }
                    Err(e) => return Err(e),
                }
            }
            "action-fx" => {
                if self.overlay.is_none() {
                    self.overlay = Some(Overlay::spawn(self.source)?);
                }
                match self.overlay.as_mut().unwrap().play_fx(q) {
                    Ok(v) => v,
                    Err(e) if e.to_string() == "overlay_closed" => {
                        self.overlay = Some(Overlay::spawn(self.source)?);
                        self.overlay.as_mut().unwrap().play_fx(q)?
                    }
                    Err(e) => return Err(e),
                }
            }
            "audio" => {
                if self.audio.is_none() {
                    self.audio = Some(AudioLoopback::start()?);
                }
                let since = q["since"].as_u64().unwrap_or(0);
                self.audio.as_ref().unwrap().pull(since)?
            }
            "ax" | "press" | "set" | "reveal" | "center" | "click" | "move" | "scroll" | "type"
            | "key" | "flow" | "input" => {
                ensure!(self.pending.is_none(), "hand_busy");
                if op == "input" {
                    ensure!(self.source.window().is_some(), "single_window_required");
                    ensure!(q["captureEpoch"] == self.eye.epoch, "capture_changed");
                }
                if op != "ax" {
                    ensure!(
                        self.granted && q["client"] == self.client,
                        "control_required"
                    );
                }
                let action = q["action_id"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(uid);
                ensure!(
                    !action.is_empty() && action.len() <= 128,
                    "invalid_action_id"
                );
                ensure!(
                    !self.receipts.iter().any(|(a, _)| a == &action),
                    "duplicate_action"
                );
                let version = q
                    .get("expectedVersion")
                    .map(|v| {
                        let expected = v.as_u64().context("stale_image")?;
                        ensure!(
                            expected == self.eye.dispatch_version.load(Ordering::Acquire),
                            "stale_image"
                        );
                        Ok::<_, anyhow::Error>((expected, self.eye.dispatch_version.clone()))
                    })
                    .transpose()?;
                let (target, point) = input::target(self.source, self.pin, self.last, q)?;
                let stop = Arc::new(AtomicBool::new(false));
                self.worker
                    .send(input::Work {
                        id,
                        op: op.into(),
                        action: action.clone(),
                        target,
                        version,
                        point,
                        q: q.clone(),
                        stop: stop.clone(),
                    })
                    .map_err(|_| anyhow::anyhow!("input_unavailable"))?;
                self.pending = Some((action, stop));
                return Ok(None);
            }
            _ => bail!("unsupported_operation"),
        };
        Ok(Some(answer))
    }
}
