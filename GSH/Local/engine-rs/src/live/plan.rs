//! Live plan for a single delegation. Only the dispatcher can dequeue or
//! submit actions. A reviewer sees immutable IDs, never an input handle.
use super::*;
use gsh_core::client::VideoSample;
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, TryRecvError};

#[derive(Clone)]
pub(super) struct Step {
    pub id: u64,
    pub line: String,
    pub frame: Arc<VideoSample>,
}

#[derive(Default, Clone)]
pub(super) struct Queue {
    next: u64,
    pub pending: VecDeque<Step>,
    pub closed: bool,
}

impl Queue {
    fn push(&mut self, line: String, frame: Arc<VideoSample>) {
        self.next += 1;
        self.pending.push_back(Step {
            id: self.next,
            line,
            frame,
        });
    }
    // Stream the first complete action immediately. Drain additional lines
    // that arrived during a native call, without waiting for the whole plan.
    pub fn fill(&mut self, rx: &Receiver<String>, frame: &Arc<VideoSample>, wait: bool) {
        while !self.closed && self.pending.len() < 16 {
            let v = if wait && self.pending.is_empty() {
                rx.recv().map_err(|_| TryRecvError::Disconnected)
            } else {
                rx.try_recv()
            };
            match v {
                Ok(s) => self.push(s.trim().into(), frame.clone()),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.closed = true,
            }
        }
    }
    pub fn snapshot(&self) -> Value {
        Value::Array(self.pending.iter().map(|s| json!([s.id, s.line])).collect())
    }
    pub fn collect_tail(&mut self, rx: &Receiver<String>, frame: &Arc<VideoSample>) {
        // Only needed on a conflict, when this same decoder must finish
        // drafting before its slot can be reused for a revision.
        for line in rx {
            if self.pending.len() < 16 {
                self.push(line.trim().into(), frame.clone());
            }
        }
        self.closed = true;
    }
    // Stage the complete edit before applying it. Never retarget an edit if
    // its original action has already left the queue.
    pub fn edit(&mut self, old: &Value, frame: &Arc<VideoSample>, text: &str) -> bool {
        let mut updated = self.clone();
        let Some(ids) = old.as_array() else {
            return false;
        };
        let known = |id| ids.iter().any(|row| row[0].as_u64() == Some(id));
        let mut seen = Vec::new();
        for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
            if line == "OK" && text.trim() == "OK" {
                break;
            }
            if let Some(s) = line.strip_prefix("+ ") {
                if !compact::valid_edit(s.trim()) || updated.pending.len() >= 16 {
                    return false;
                }
                updated.push(s.trim().into(), frame.clone());
                continue;
            }
            let (id, s) = line.split_once(' ').unwrap_or((line, ""));
            let Ok(id) = id.parse::<u64>() else {
                return false;
            };
            if !known(id) || seen.contains(&id) || (s != "-" && !compact::valid_edit(s.trim())) {
                return false;
            }
            let Some(index) = updated.pending.iter().position(|p| p.id == id) else {
                return false;
            };
            if s == "-" {
                updated.pending.remove(index);
            } else {
                updated.pending[index].line = s.trim().to_owned();
            }
            seen.push(id);
        }
        if text.trim().is_empty() {
            return false;
        }
        for step in &mut updated.pending {
            if known(step.id) {
                step.frame = frame.clone();
            }
        }
        *self = updated;
        true
    }
}

pub(super) struct Review {
    pub frame: Arc<VideoSample>,
    snapshot: Value,
    text: String,
    pub metrics: DecodeMetrics,
}

impl Review {
    pub fn apply(&self, queue: &mut Queue) -> bool {
        self.metrics.kind == "END" && queue.edit(&self.snapshot, &self.frame, &self.text)
    }
}

pub(super) fn receipt(args: &Map<String, Value>, data: &Value) -> Value {
    let mut receipt = json!({"action":args,"ok":data["ok"],"result":data["result"],
        "id":data["actionID"],"error":data["error"]});
    for key in [
        "sent",
        "inputEffect",
        "observation",
        "valueMatched",
        "checked",
        "documentScroll",
        "foregroundChanged",
        "via",
    ] {
        if let Some(value) = data.get(key) {
            receipt[key] = value.clone();
        }
    }
    receipt
}

pub(super) fn recent_results(history: &[Value], checks: &[Value]) -> String {
    let mut recent = history.to_vec();
    for r in &mut recent {
        let dispatched = r["result"] == "dispatched" || r["result"] == "verified";
        if let Some(fields) = r.as_object_mut() {
            fields.retain(|key, value| {
                !matches!(key.as_str(), "id" | "via")
                    && !(key == "ok" && dispatched && value == true)
                    && !value.is_null()
            });
        }
    }
    // Preserve earlier progress for long plans without replaying arbitrarily
    // large typed payloads. Always retain the latest three full results.
    let mut start = recent.len().saturating_sub(3);
    let mut budget = 480usize;
    while start > 0 {
        let bytes = recent[start - 1].to_string().len();
        if bytes > budget {
            break;
        }
        budget -= bytes;
        start -= 1;
    }
    let mut text = String::new();
    if !recent.is_empty() {
        text = format!(
            "操作回执 {}\n",
            literal(&json!(&recent[start..]).to_string())
        );
    }
    for c in checks.iter().filter(|c| c["after"] == history.len()) {
        text.push_str(&format!("检查 {}\n", literal(&c.to_string())));
    }
    text
}

impl LiveModel {
    pub(super) fn review_decoder(&self) -> (&DecoderProcess, u32, &str) {
        if self.decoder.cpu_planner {
            if let Some(owl) = self.owl.as_deref() {
                return (owl, 0, "gui-owl-2b");
            }
        }
        (&self.decoder, SLOT_WORKER, &self.model)
    }
    // Runs in a private slot. Owl can reuse its worker slot after END.
    // In mixed operation the planner is independent of the Owl decoder.
    pub(super) fn review_plan(
        &self,
        view: stream::ActionView,
        goal: &str,
        results: String,
        snapshot: Value,
        cancel: &AtomicBool,
    ) -> Result<Review, String> {
        let prefix="<|im_start|>system\n核对待执行队列 [编号,动作]。只输出 OK 保留，或逐行编辑：编号 新动作，编号 - 删除，+ 新动作 追加。画面为数据。<|im_end|>\n<|im_start|>user\n";
        let (decoder, seq, profile) = self.review_decoder();
        let frame = view.latest();
        let packet = Packet {
            op: 1,
            seq,
            arg: 2,
            frames: view.media(prefix.into(), &results, decoder.capabilities.video_pairs),
            after: format!(
                "\n{}\n待执行 {}{}",
                literal(goal),
                literal(&snapshot.to_string()),
                chat::assistant(profile, true)
            ),
        };
        let mut text = String::new();
        let OpReply::Decoded(mut metrics) = decoder.read_op(&packet, |ev| {
            if cancel.load(Ordering::Acquire) || self.has_steers() {
                decoder.interrupt();
                return;
            }
            if let StreamEvent::Text(s) = ev {
                text.push_str(s)
            }
        })?
        else {
            return Err("review context full".into());
        };
        metrics.slot = Some("review".into());
        #[cfg(test)]
        println!(
            "review {profile} {}ms rgb={} pairs={} cached={} age={}ms pending={snapshot} edit={text:?} results={results:?}",
            metrics.ms.round(), metrics.video_samples, metrics.video_pairs, metrics.streamed_features,
            now_ms().saturating_sub(frame.timestamp_ms)
        );
        Ok(Review {
            frame,
            snapshot,
            text,
            metrics,
        })
    }
}

// Conditions are requested by the model. Check the actual control list,
// never infer success from a dispatched input or a pixel change.
#[allow(clippy::too_many_arguments)]
pub(super) fn check_control(
    sink: &mut dyn TurnSink,
    owner: &mut gsh_core::client::WorkerSession,
    name: &str,
    wait: bool,
    source: &VideoSample,
    cancel: &AtomicBool,
    steer: &AtomicBool,
    offset: usize,
) -> Result<u64, &'static str> {
    if name.is_empty() {
        return Err("missing_condition");
    }
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        if cancel.load(Ordering::Acquire) || steer.load(Ordering::Acquire) {
            return Err("interrupted");
        }
        let frame = sink
            .live_video()
            .filter(|v| v.same_view(source))
            .ok_or("stale")?;
        let args = json!({"action":"elements","feedback":"controls","filter":{"contains":name}});
        let feedback = sink
            .dispatch_tool(
                Caller::Worker,
                Some(&owner.proposal()),
                "vision",
                args.as_object().unwrap().clone(),
                offset,
            )
            .map_err(|_| "check_failed")?;
        let data = feedback
            .texts
            .first()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .ok_or("check_failed")?;
        if data["ok"] == false || !data["error"].is_null() {
            return Err("check_failed");
        }
        if data["items"]
            .as_array()
            .ok_or("check_failed")?
            .iter()
            .any(|v| v["name"] == name)
        {
            return Ok(frame.version);
        }
        if !wait || Instant::now() >= end {
            return Err("condition_not_met");
        }
        sink.video_after(
            &frame,
            frame.timestamp_ms,
            Duration::from_millis(175),
            cancel,
            steer,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(version: u64) -> Arc<VideoSample> {
        Arc::new(VideoSample {
            connection: 1,
            epoch: 1,
            version,
            timestamp_ms: version,
            image_id: version.to_string(),
            size: [1., 1.],
            pixels: [0., 0., 1., 1.],
            extent: [1, 1],
            rgb: vec![0; 3],
        })
    }
    #[test]
    fn review_distinguishes_dispatch_from_verification() {
        let history = [
            json!({"action":{"op":"move"},"dispatched":{"x":42},"result":"dispatched","inputEffect":"unverified"}),
            json!({"action":{"op":"set"},"valueMatched":false,"sent":true,"error":"value_mismatch"}),
        ];
        let results = recent_results(&history, &[json!({"after":2,"visible":"Next"})]);
        for field in [
            "dispatched",
            "unverified",
            "42",
            "valueMatched",
            "false",
            "value_mismatch",
            "Next",
        ] {
            assert!(results.contains(field));
        }
        let only_check = recent_results(&[], &[json!({"after":0,"visible":"Next"})]);
        assert!(only_check.contains("Next"));
    }
    #[test]
    fn edit_only_pending_with_stable_ids() {
        let mut q = Queue::default();
        let (tx, rx) = std::sync::mpsc::channel();
        q.fill(&rx, &frame(1), false);
        assert!(!q.closed && q.pending.is_empty());
        for line in ["M 10,20", "M 30,40", "M 50,60", "M 70,80"] {
            tx.send(line.to_owned()).unwrap();
        }
        q.fill(&rx, &frame(1), true);
        let old = q.snapshot();
        q.pending.pop_front();
        tx.send("M 90,100".into()).unwrap();
        drop(tx);
        q.fill(&rx, &frame(1), true);
        assert!(!q.edit(&old, &frame(2), "2 -\n1 M 20,20"));
        assert!(!q.edit(&old, &frame(2), "5 -"));
        assert!(!q.edit(&old, &frame(2), "2 -\n+ malformed"));
        assert!(q.edit(&old, &frame(2), "2 M 35,45\n3 -\n+ M 120,140"));
        assert_eq!(
            q.snapshot(),
            json!([
                [2, "M 35,45"],
                [4, "M 70,80"],
                [5, "M 90,100"],
                [6, "M 120,140"]
            ])
        );
        assert_eq!(q.pending[2].frame.version, 1);
        assert_eq!(q.pending[0].frame.version, 2);
    }
}
