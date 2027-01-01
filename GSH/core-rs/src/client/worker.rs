use super::*;

// Host capabilities, never accepted from model-generated arguments. A new
// delegation must invalidate even a ticket for the same slot and generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Owner {
    session: u64,
    slot: u32,
    generation: u64,
}

#[derive(Clone)]
pub struct WorkerSubmission {
    owner: Owner,
    sequence: u64,
    connection: Option<u64>,
    frame: Option<Arc<VideoSample>>,
}

pub struct WorkerSession {
    client: Arc<GshClient>,
    owner: Owner,
    sequence: u64,
}

pub(super) struct ActiveWorker {
    owner: Owner,
    submitted: u64,
    yielded: bool,
    last_input: Option<Value>,
    unresolved: Vec<Value>,
}

impl Connection {
    pub(super) fn begin_progress(
        &self,
        step: usize,
        op: &str,
        more: bool,
    ) -> Result<(), CoreError> {
        let mut st = self.sync.0.lock().unwrap();
        st.check_input()?;
        if st.worker.is_some() {
            st.progress = Some(json!({"step":step,"op":op,"more":more}));
        }
        Ok(())
    }

    pub(super) fn complete_progress(&self, step: usize, result: Option<&Value>) {
        let mut st = self.sync.0.lock().unwrap();
        let Some(progress) = st.progress.as_mut().filter(|p| p["step"] == step) else {
            return;
        };
        if let Some(result) = result {
            progress["lastActionID"] = result["actionID"].clone();
            progress["lastResult"] = result["result"].clone();
            progress["error"] = result["error"].clone();
        }
    }

    pub(super) fn admit_input(&self) -> Result<(), CoreError> {
        self.sync.0.lock().unwrap().check_input()
    }

    // Record the boundary *before* posting an indivisible event. Only the
    // uncommitted suffix can be retired. Waits/hover are interruptible.
    pub(super) fn begin_event(
        &self,
        step: usize,
        op: &str,
        more: bool,
        state: &actions::State,
        last: Option<&Value>,
    ) -> Result<(), CoreError> {
        let mut st = self.sync.0.lock().unwrap();
        st.check_input()?;
        if st.worker.is_some() {
            st.progress = Some(json!({
                "step":step, "op":op, "more":more, "input":state.snapshot(),
                "lastActionID":last.and_then(|r| r.get("actionID")),
                "lastResult":last.and_then(|r| r.get("result")),
            }));
        }
        Ok(())
    }

    pub(super) fn wait_input(&self, ms: u64, cancel: &AtomicBool) -> Result<(), CoreError> {
        let start = Instant::now();
        loop {
            if cancelled(cancel, Some(&self.abort)) {
                return Err(CoreError::new("aborted"));
            }
            self.admit_input()?;
            let left = Duration::from_millis(ms).saturating_sub(start.elapsed());
            if left.is_zero() {
                return Ok(());
            }
            thread::sleep(left.min(Duration::from_millis(15)));
        }
    }
}

impl SyncState {
    pub(super) fn check_input(&self) -> Result<(), CoreError> {
        if self.input_stop.load(Ordering::Acquire) {
            return Err(CoreError::new("aborted"));
        }
        if self
            .steering
            .as_ref()
            .is_some_and(|s| s.load(Ordering::Acquire))
        {
            return Err(CoreError::new("user_steered"));
        }
        if self.retiring {
            return Err(CoreError::new(if self.worker.is_some() {
                "handover"
            } else {
                "owner_dropped"
            }));
        }
        Ok(())
    }

    pub(super) fn admit(&mut self, submission: Option<&WorkerSubmission>) -> Result<(), CoreError> {
        match (&mut self.worker, submission) {
            (None, None) => Ok(()),
            (Some(active), Some(s)) if active.owner == s.owner && !active.yielded => {
                if s.sequence <= active.submitted {
                    return Err(CoreError::new("duplicate_submission"));
                }
                active.submitted = s.sequence;
                Ok(())
            }
            _ => Err(CoreError::new("stale_owner")),
        }
    }
}

impl GshClient {
    pub fn start_worker(self: &Arc<Self>, slot: u32) -> Result<WorkerSession, CoreError> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut st = self.sync.0.lock().unwrap();
        if st.busy || st.worker.is_some() {
            return Err(CoreError::new("busy"));
        }
        let owner = Owner {
            session: NEXT.fetch_add(1, Ordering::Relaxed),
            slot,
            generation: 0,
        };
        st.worker = Some(ActiveWorker {
            owner,
            submitted: 0,
            yielded: false,
            last_input: None,
            unresolved: Vec::new(),
        });
        Ok(WorkerSession {
            client: self.clone(),
            owner,
            sequence: 0,
        })
    }

    pub(super) fn record_input(
        &self,
        s: &WorkerSubmission,
        result: &Result<CallOutput, CoreError>,
    ) {
        let mut receipt = json!({"owner":s.owner.slot, "generation":s.owner.generation,
            "sequence":s.sequence,"connection":s.connection});
        match result {
            Ok(out) => {
                for key in [
                    "ok",
                    "actionID",
                    "result",
                    "done",
                    "sent",
                    "error",
                    "partial",
                    "inherited",
                    "nextStep",
                    "step",
                    "released",
                    "releaseError",
                ] {
                    if let Some(value) = out.data.get(key) {
                        receipt[key] = value.clone();
                    }
                }
            }
            Err(e) => receipt["error"] = json!(e.code),
        }
        if let Some(active) = &mut self.sync.0.lock().unwrap().worker {
            if receipt["actionID"].is_string()
                && (receipt["error"].is_string() && receipt["error"] != "handover"
                    || receipt["result"] == "pending"
                    || receipt["result"] == "unknown")
            {
                let action_id = receipt["actionID"].clone();
                active.unresolved.retain(|old| old["actionID"] != action_id);
                active.unresolved.push(receipt.clone());
            }
            active.last_input = Some(receipt);
        }
    }
}

impl WorkerSubmission {
    /// A host-only ticket. The caller consumes video separately and must
    /// bind each subsequent spatial action to the image it actually saw.
    pub fn on_video(mut self, frame: Arc<VideoSample>) -> Self {
        self.frame = Some(frame);
        self
    }

    pub(super) fn frame(&self) -> Option<&VideoSample> {
        self.frame.as_deref()
    }
    pub(super) fn matches_source(&self, connection: Option<&Connection>) -> bool {
        self.connection == connection.map(|c| c.id)
    }
}

/// A read-only cursor for one in-flight batch. The primary cursor stays
/// bound to the executor's original observation until normal tool feedback.
pub struct WorkerWatch {
    connection: Arc<Connection>,
    owner: Owner,
    sequence: u64,
    tail: TailState,
}

impl WorkerWatch {
    fn active(&self, st: &SyncState) -> bool {
        st.busy
            && st.progress.is_some()
            && st.check_input().is_ok()
            && st
                .worker
                .as_ref()
                .is_some_and(|w| w.owner == self.owner && w.submitted == self.sequence)
    }

    pub fn changed(&mut self, cancel: &AtomicBool) -> Result<Option<(Value, Vec<u8>)>, CoreError> {
        let c = &self.connection;
        if !self.active(&c.sync.0.lock().unwrap()) || c.abort.load(Ordering::Acquire) {
            return Ok(None);
        }
        let (input_stop, steering) = {
            let st = c.sync.0.lock().unwrap();
            (Arc::clone(&st.input_stop), st.steering.clone())
        };
        let mut stops: Vec<&AtomicBool> = vec![c.abort.as_ref(), input_stop.as_ref()];
        if let Some(flag) = steering.as_deref() {
            stops.push(flag);
        }
        let sample = self
            .tail
            .sample_with_stops(&c.channel, &c.session, false, cancel, &stops)?;
        let Some(png) = sample.png else {
            return Ok(None);
        };
        let st = c.sync.0.lock().unwrap();
        if !self.active(&st) {
            return Ok(None);
        }
        let mut progress = st.progress.clone().unwrap();
        progress["imageID"] = json!(sample.image_id);
        progress["imageSize"] = json!(sample.image_size);
        progress["version"] = json!(self.tail.raw.as_ref().map(|f| f.version));
        Ok(Some((progress, png)))
    }

    /// Linearizes against begin_event. A late decision never changes a
    /// finished batch, or interrupts a newer one with the same slot.
    pub fn request_handover(&self) -> bool {
        let mut st = self.connection.sync.0.lock().unwrap();
        if !self.active(&st) || self.connection.abort.load(Ordering::Acquire) {
            return false;
        }
        st.worker.as_mut().unwrap().yielded = true;
        st.retiring = true;
        true
    }
}

impl WorkerSession {
    pub fn watch(&self, ticket: &WorkerSubmission) -> Option<WorkerWatch> {
        if ticket.owner != self.owner {
            return None;
        }
        let connection = self.client.current_conn()?;
        if !ticket.matches_source(Some(&connection)) {
            return None;
        }
        let tail = {
            let current = connection.tail.lock().unwrap();
            current.point_checkpoint(&current.raw.as_ref()?.image_id)?
        };
        Some(WorkerWatch {
            connection,
            owner: self.owner,
            sequence: ticket.sequence,
            tail,
        })
    }

    pub fn proposal(&mut self) -> WorkerSubmission {
        self.sequence += 1;
        let connection = self.client.current_conn();
        WorkerSubmission {
            owner: self.owner,
            sequence: self.sequence,
            connection: connection.map(|c| c.id),
            frame: None,
        }
    }

    // No new ticket can be minted while &mut self is borrowed. Invalidate
    // queued old writers under the very lock used for call admission, then
    // drain the already admitted call, including its cancellation/cleanup.
    pub fn handover(&mut self, slot: u32) -> Result<Value, CoreError> {
        let (mu, cv) = &*self.client.sync;
        let mut st = mu.lock().unwrap();
        let active = st
            .worker
            .as_mut()
            .filter(|w| w.owner == self.owner)
            .ok_or_else(|| CoreError::new("stale_owner"))?;
        self.owner.generation += 1;
        self.owner.slot = slot;
        active.owner = self.owner;
        active.yielded = false;
        st.retiring = st.busy;
        let deadline = Instant::now() + Duration::from_secs(20);
        while st.busy {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(CoreError::new("handover_timeout"));
            }
            let (next, timed_out) = cv.wait_timeout(st, left).unwrap();
            st = next;
            if timed_out.timed_out() && st.busy {
                return Err(CoreError::new("handover_timeout"));
            }
        }
        drop(st);
        self.reconcile()
    }

    pub fn reconcile(&self) -> Result<Value, CoreError> {
        let (last, mut unresolved) = {
            let st = self.client.sync.0.lock().unwrap();
            if st.busy {
                return Err(CoreError::new("busy"));
            }
            let active = st
                .worker
                .as_ref()
                .filter(|w| w.owner == self.owner)
                .ok_or_else(|| CoreError::new("stale_owner"))?;
            (
                active.last_input.clone().unwrap_or(Value::Null),
                active.unresolved.clone(),
            )
        };
        let mut state = json!({"owner":self.owner.slot,"generation":self.owner.generation});
        if let Some(c) = self.client.current_conn() {
            state["connection"] = json!(c.id);
            state["input"] = actions::reconcile(&c);
            for receipt in &mut unresolved {
                if receipt["connection"] != c.id {
                    // The action belongs to a retired connection. Its helper
                    // can no longer be queried, so preserve the uncertainty
                    // instead of silently dropping it during reconciliation.
                    receipt["nativeResult"] = json!("unknown");
                    continue;
                }
                let q = json!({"op":"receipt","action_id":receipt["actionID"]});
                receipt["nativeResult"] = c
                    .read(q, &AtomicBool::new(false))
                    .map(|r| r["result"].clone())
                    .unwrap_or(json!("unknown"));
            }
        } else {
            for receipt in &mut unresolved {
                receipt["nativeResult"] = json!("unknown");
            }
        }
        let keep: std::collections::HashSet<String> = unresolved
            .iter()
            .filter(|receipt| matches!(receipt["nativeResult"].as_str(), Some("unknown" | "pending")))
            .filter_map(|receipt| receipt["actionID"].as_str().map(str::to_owned))
            .collect();
        {
            let mut st = self.client.sync.0.lock().unwrap();
            if let Some(active) = st.worker.as_mut().filter(|w| w.owner == self.owner) {
                active.unresolved.retain(|receipt| {
                    receipt["actionID"].as_str().is_some_and(|id| keep.contains(id))
                });
            }
        }
        state["lastInput"] = last;
        state["receiptChecks"] = Value::Array(unresolved);
        Ok(state)
    }
}

impl Drop for WorkerSession {
    fn drop(&mut self) {
        let mut st = self.client.sync.0.lock().unwrap();
        if st.worker.as_ref().is_some_and(|w| w.owner == self.owner) {
            st.retiring = st.busy;
            st.worker = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handover_drains_accepted_work_and_attributes_the_receipt_to_the_old_owner() {
        let client = Arc::new(GshClient::new(ClientConfig::default()));
        let mut worker = client.start_worker(1).unwrap();
        let old = worker.proposal();
        {
            let mut st = client.sync.0.lock().unwrap();
            st.admit(Some(&old)).unwrap();
            st.busy = true;
        }
        let guard = BusyGuard(&client.sync);
        let transfer = thread::spawn(move || worker.handover(4).unwrap());
        // The old generation is revoked while its one accepted call drains.
        let deadline = Instant::now() + Duration::from_secs(3);
        while client
            .sync
            .0
            .lock()
            .unwrap()
            .worker
            .as_ref()
            .unwrap()
            .owner
            .slot
            != 4
        {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(!transfer.is_finished());
        client.record_input(
            &old,
            &Ok(CallOutput::from_value(json!({
                "sent":null,"actionID":"pending-1","error":"timeout"
            }))),
        );
        drop(guard);
        let state = transfer.join().unwrap();
        assert_eq!(state["owner"], 4);
        assert_eq!(state["lastInput"]["owner"], 1);
        assert_eq!(state["receiptChecks"][0]["actionID"], "pending-1");
        assert!(state["lastInput"]["sent"].is_null());
    }

    #[test]
    fn reject_retired_connection_even_without_an_image() {
        let client = Arc::new(GshClient::new(ClientConfig::default()));
        let mut worker = client.start_worker(1).unwrap();
        let mut delayed = worker.proposal();
        delayed.connection = Some(17);
        let submit = || client.call_with_worker(
            "screen", json!({"op":"key","key":"Enter"}), &AtomicBool::new(false), Some(&delayed)
        );
        let rejected = submit().unwrap();
        assert_eq!(rejected.data["error"], "stale_connection");
        assert_eq!(rejected.data["sent"], false);
        assert!(worker.reconcile().unwrap()["lastInput"].is_null());
        assert_eq!(submit().unwrap_err().code, "duplicate_submission");
    }

    #[test]
    fn rejects_replays_queued_calls_and_reused_slots() {
        let client = Arc::new(GshClient::new(ClientConfig::default()));
        let mut worker = client.start_worker(1).unwrap();
        let first = worker.proposal();
        let queued = worker.proposal();
        let call = |s: Option<&WorkerSubmission>| {
            client
                .call_with_worker("screen", json!({"op":"key","key":"Enter"}), &AtomicBool::new(false), s)
                .unwrap_err()
                .code
        };
        assert_eq!(call(None), "stale_owner");
        assert_eq!(call(Some(&first)), "connect_first");
        assert_eq!(call(Some(&first)), "duplicate_submission");
        let status = worker.handover(4).unwrap();
        assert_eq!(status["lastInput"]["error"], "connect_first");
        assert_eq!(status["lastInput"]["generation"], 0);
        assert_eq!(status["owner"], 4);
        worker.handover(1).unwrap();
        assert_eq!(call(Some(&queued)), "stale_owner");
        assert_eq!(call(Some(&worker.proposal())), "connect_first");
        drop(worker);
        assert_eq!(call(None), "connect_first");
        let _next = client.start_worker(1).unwrap();
        assert_eq!(call(Some(&queued)), "stale_owner");
    }
}
