use super::*;
use gsh_core::client::VideoSample;
use std::collections::VecDeque;

pub(super) const MEDIA_VIDEO: u32 = 2;
const MEDIA_VIDEO_DETAIL: u32 = 3;
pub(super) const MEDIA_VIDEO_PAIR: u32 = 4;

impl MediaFrame {
    pub(super) fn is_video(&self) -> bool {
        matches!(
            self.kind,
            MEDIA_VIDEO | MEDIA_VIDEO_DETAIL | MEDIA_VIDEO_PAIR
        )
    }
}

// No decoder work on the WGC subscription thread. A slow consumer always
// takes a bounded interval ending at the latest presentation timestamp.
#[derive(Default)]
pub(super) struct VideoWindow(VecDeque<Arc<VideoSample>>);

impl VideoWindow {
    fn push(&mut self, sample: VideoSample) -> bool {
        self.push_shared(Arc::new(sample))
    }

    fn push_shared(&mut self, sample: Arc<VideoSample>) -> bool {
        if let Some(old) = self.0.back() {
            if sample.connection < old.connection {
                return false;
            }
            if sample.connection != old.connection
                || sample.epoch != old.epoch
                || sample.pixels != old.pixels
                || sample.size != old.size
                || sample.extent != old.extent
            {
                self.0.clear();
            } else if sample.version <= old.version || sample.timestamp_ms < old.timestamp_ms {
                return false;
            }
        }
        while self.0.len() >= 10
            || self
                .0
                .front()
                .is_some_and(|f| f.timestamp_ms + 900 < sample.timestamp_ms)
        {
            self.0.pop_front();
        }
        self.0.push_back(sample);
        true
    }

    pub(super) fn retire_through(&mut self, ms: u64) {
        self.0.retain(|f| f.timestamp_ms > ms);
    }

    pub(super) fn latest_id(&self) -> Option<&str> {
        self.0.back().map(|s| s.image_id.as_str())
    }

    pub(super) fn observation(&self, pairs: bool) -> Option<VideoClip> {
        if pairs {
            let recent = self.ending_at(self.0.back()?.clone(), true);
            if recent.0.len() == 4 {
                return Some(recent);
            }
        }
        self.clip()
    }

    // Pin the worker's exact input. A newer sample arriving during routing
    // belongs to the next decision, never to the current input ticket.
    pub(super) fn ending_at(&self, end: Arc<VideoSample>, long: bool) -> VideoClip {
        // Two temporal patches cost the same visual budget as two stills.
        let mut frames = vec![end.clone()];
        for s in self.0.iter().rev() {
            let last = frames.last().unwrap();
            if s.version >= last.version || s.timestamp_ms >= last.timestamp_ms {
                continue;
            }
            if !s.same_view(&end) || end.timestamp_ms - s.timestamp_ms > 400 {
                break;
            }
            if s.rgb != last.rgb {
                frames.push(s.clone());
                if frames.len() >= if long { 4 } else { 2 } {
                    break;
                }
            }
        }
        if frames.len() == 3 {
            frames.pop();
        }
        frames.reverse();
        VideoClip(frames)
    }

    pub(super) fn clip(&self) -> Option<VideoClip> {
        let end = self.0.back()?;
        let mut frames = vec![end.clone()];
        let mut index = self.0.len() - 1;
        while index > 0 && frames.len() < 3 {
            let last = frames.last().unwrap();
            // Prefer spacing, but retain a brief excursion even when the
            // pixels have already returned to their earlier state.
            let mut different = None;
            for i in (0..index).rev() {
                let f = &self.0[i];
                if f.rgb != last.rgb {
                    different = Some(i);
                }
                if last.timestamp_ms - f.timestamp_ms >= 180 && different.is_some() {
                    break;
                }
            }
            index = match different {
                Some(i) => i,
                None => break,
            };
            frames.push(self.0[index].clone());
        }
        frames.reverse();
        Some(VideoClip(frames))
    }
}

#[derive(Clone, Debug)]
pub(super) struct VideoClip(Vec<Arc<VideoSample>>);

// Pin the live edge at dispatch, not the (possibly much older) model ticket.
// Keep it even if the native call outlives the subscription's ring buffer.
pub(super) struct DispatchVideo {
    before: VideoClip,
    start_ms: u64,
}

#[derive(Clone)]
pub(super) struct ActionView {
    before: VideoClip,
    after: VideoClip,
    elapsed_ms: u64,
}

impl VideoWindow {
    pub(super) fn dispatch(&self, sample: Arc<VideoSample>, start_ms: u64) -> DispatchVideo {
        DispatchVideo {
            before: self.ending_at(sample, false),
            start_ms,
        }
    }
}

impl DispatchVideo {
    pub(super) fn edge(&self) -> &Arc<VideoSample> {
        self.before.0.last().unwrap()
    }

    pub(super) fn start_ms(&self) -> u64 {
        self.start_ms
    }

    pub(super) fn newer(&self, end: &VideoSample) -> bool {
        let prev = self.edge();
        prev.same_view(end)
            && end.version > prev.version
            && end.timestamp_ms > prev.timestamp_ms
            && end.timestamp_ms >= self.start_ms
    }

    pub(super) fn observe(
        &self,
        window: &VideoWindow,
        end: Arc<VideoSample>,
    ) -> Option<ActionView> {
        if !self.newer(&end) {
            return None;
        }
        let elapsed_ms = end.timestamp_ms - self.start_ms;
        let mut after = window.ending_at(end, false);
        after.0.retain(|s| self.newer(s));
        Some(ActionView {
            before: self.before.clone(),
            after,
            elapsed_ms,
        })
    }
}

impl ActionView {
    pub(super) fn latest(&self) -> Arc<VideoSample> {
        self.after.0.last().unwrap().clone()
    }

    // Never merge across an input. Two independently sampled temporal
    // patches keep both endpoints visible, even for a tiny UI change.
    pub(super) fn media(&self, prefix: String, receipts: &str, pairs: bool) -> Vec<MediaFrame> {
        let mut frames = self
            .before
            .model_media(format!("{prefix}上次操作前：\n"), pairs);
        frames.extend(self.after.model_media(
            format!("\n{receipts}当前画面（调用开始后 +{}ms）：\n", self.elapsed_ms),
            pairs,
        ));
        frames
    }
}

// A temporal patch collapses two samples into a single visual token grid.
// Keep abrupt cuts as independent observations. Use only signal difference,
// never content labels, coordinates or inferred targets. Bound the work for
// full resolution inputs and sample complete RGB triplets.
fn continuous(a: &VideoSample, b: &VideoSample) -> bool {
    if !a.same_view(b) || a.timestamp_ms >= b.timestamp_ms || b.timestamp_ms - a.timestamp_ms > 400
    {
        return false;
    }
    // The unchanged background must not mask a switch inside a pane.
    // Compare mean absolute signal change in each tile, with a quarter
    // of the RGB range as the discontinuity budget.
    let [w, h] = a.extent.map(|v| v as usize);
    if w == 0 || h == 0 || a.rgb.len() != 3 * w * h || b.rgb.len() != a.rgb.len() {
        return false;
    }
    let mut diffs = [0u32; 64];
    let mut counts = [0u32; 64];
    for y in (0..h).step_by(h.div_ceil(64)) {
        for x in (0..w).step_by(w.div_ceil(64)) {
            let i = (y * w + x) * 3;
            let tile = (8 * y / h) * 8 + 8 * x / w;
            for j in i..i + 3 {
                diffs[tile] += a.rgb[j].abs_diff(b.rgb[j]) as u32;
            }
            counts[tile] += 3;
        }
    }
    (0..64).all(|i| counts[i] == 0 || diffs[i] < 64 * counts[i])
}

impl VideoClip {
    #[cfg(windows)]
    pub(super) fn write_rgb(&self, pipe: &mut impl Write) -> std::io::Result<()> {
        let frames = match self.0.as_slice() {
            [a, b] if !continuous(a, b) => &self.0[1..],
            all => all,
        };
        pipe.write_all(&(frames.len() as u32).to_le_bytes())?;
        for sample in frames {
            for n in sample.extent {
                pipe.write_all(&n.to_le_bytes())?;
            }
            pipe.write_all(&sample.rgb)?;
        }
        Ok(())
    }

    pub(super) fn single(sample: Arc<VideoSample>) -> Self {
        Self(vec![sample])
    }

    // A tool result describes a specific state. Earlier frames (including
    // presses and hover effects) still belong to the live history.
    pub(super) fn current(&self, prefix: String) -> Vec<MediaFrame> {
        VideoClip(vec![self.0.last().unwrap().clone()]).media(prefix)
    }
    // The decoder can spend the screenshot budget on one stationary
    // observation. A moving clip always keeps its original time samples.
    pub(super) fn detail_if_still(&self, frames: &mut [MediaFrame]) {
        if self.0.len() == 1 {
            if let Some(frame) = frames.iter_mut().find(|f| f.is_video()) {
                frame.kind = MEDIA_VIDEO_DETAIL;
            }
        }
    }

    pub(super) fn meta(&self) -> LiveFrame {
        let f = self.0.last().unwrap();
        LiveFrame {
            source: format!("video-{}", f.connection),
            version: f.version,
            image_size: Some(f.extent),
            image_id: f.image_id.clone(),
            timestamp_ms: f.timestamp_ms,
            ..Default::default()
        }
    }
    pub(super) fn handoff(self) -> HandoffFrame {
        HandoffFrame {
            video: Some(self.clone()),
            ..HandoffFrame::from_live(self.meta())
        }
    }

    // Qwen3-VL projectors group adjacent RGB samples in pairs. Text
    // between the two bitmaps silently turns them back into still images.
    pub(super) fn model_media(&self, prefix: String, pairs: bool) -> Vec<MediaFrame> {
        if !pairs || self.0.len() < 2 {
            return self.media(prefix);
        }
        let mut frames = self.media(prefix.clone());
        let start = self.0[0].timestamp_ms;
        let offset = frames.len() % 2;
        for i in (offset..frames.len()).step_by(2) {
            let a = &self.0[i];
            let b = &self.0[i + 1];
            if !continuous(a, b) {
                continue;
            }
            let seconds = ((a.timestamp_ms - start) + (b.timestamp_ms - start)) as f64 / 2000.;
            frames[i].text = format!(
                "{}<{seconds:.3} seconds>",
                if i == 0 { &prefix } else { "\n" }
            );
            frames[i + 1].text.clear();
            frames[i].kind = MEDIA_VIDEO_PAIR;
            frames[i + 1].kind = MEDIA_VIDEO_PAIR;
        }
        frames
    }
    pub(super) fn media(&self, prefix: String) -> Vec<MediaFrame> {
        let start = self.0[0].timestamp_ms;
        self.0
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let mut media = Vec::with_capacity(8 + f.rgb.len());
                for n in f.extent {
                    media.extend(n.to_le_bytes());
                }
                media.extend_from_slice(&f.rgb);
                let time = (f.timestamp_ms - start) as f64 / 1000.;
                let text = if self.0.len() == 1 {
                    prefix.clone()
                } else if i == 0 {
                    format!("{prefix}Video: [0.000s]")
                } else {
                    format!("\n[{time:.3}s]")
                };
                MediaFrame {
                    kind: MEDIA_VIDEO,
                    text,
                    media,
                }
            })
            .collect()
    }

    pub(super) fn replace(&self, packet: &mut Packet) {
        // A tool's overview/detail pair belongs to the receipt. Keep both
        // and label the fresher observation separately during verification.
        if !packet.frames.iter().any(MediaFrame::is_video) {
            if let Some(i) = packet
                .frames
                .iter()
                .rposition(|f| f.kind == MEDIA_IMAGE && !f.media.is_empty())
            {
                packet
                    .frames
                    .splice(i + 1..i + 1, self.media(",latest:".into()));
                return;
            }
        }
        if let Some(i) = packet
            .frames
            .iter()
            .position(|f| f.is_video() || f.kind == MEDIA_IMAGE && f.media.is_empty())
        {
            let mut prefix = packet.frames[i].text.clone();
            if packet.frames[i].is_video() {
                if let Some(bare) = prefix.strip_suffix("Video: [0.000s]") {
                    prefix.truncate(bare.len());
                }
            }
            let end = i + packet.frames[i..]
                .iter()
                .take_while(|f| f.is_video())
                .count()
                .max(1);
            packet.frames.splice(i..end, self.media(prefix));
        } else {
            // With a spoken update the tool closure precedes the first audio
            // entry, otherwise it lives in the final text suffix.
            let text = packet
                .frames
                .first_mut()
                .map(|f| &mut f.text)
                .unwrap_or(&mut packet.after);
            if let Some(end) = text.find("}<tool_response|>") {
                let mut prefix = text.drain(..end).collect::<String>();
                if !prefix.ends_with('{') {
                    prefix.push(',');
                }
                prefix.push_str("image:");
                packet.frames.splice(0..0, self.media(prefix));
            } else {
                packet
                    .frames
                    .extend(self.media(format!("{}{TURN_SEP}{OPEN_USER_HEADER}", packet.after)));
                packet.after = MODEL_START.into();
            }
        }
    }

    pub(super) fn unchanged(&self, packet: &Packet) -> bool {
        let mut old = packet.frames.iter().rev().filter(|p| p.is_video());
        self.0.iter().rev().all(|last| {
            old.next().is_some_and(|p| {
                p.media.get(8..) == Some(last.rgb.as_slice())
                    && p.media[..4] == last.extent[0].to_le_bytes()
                    && p.media[4..8] == last.extent[1].to_le_bytes()
            })
        })
    }
}

impl LiveModel {
    // A receipt pins the exact sample used for coordinates. The stream may
    // already be ahead by the time the tool returns. Never roll it back.
    pub(crate) fn observe_receipt(
        &self,
        client: &GshClient,
        data: &Value,
    ) -> Option<Arc<VideoSample>> {
        let id = data["imageID"].as_str()?;
        if data["video"] != true {
            self.mark_screen_observed(id);
            return None;
        }
        let sample = client.video_observation(id)?;
        let mut st = self.state.lock().unwrap();
        st.video.push_shared(sample.clone());
        st.latest_live_frame = None;
        st.last_screen_png = None;
        Some(sample)
    }

    pub(crate) fn video_edge(&self) -> u32 {
        self.video_edge.load(Ordering::Acquire)
    }

    // Only the local engine assigns a video budget to a requested view.
    // A new level never retroactively changes the last tool screenshot.
    pub(crate) fn video_level(&self, level: u64) {
        let edge = match level {
            1 => 320,
            2 => 480,
            3 => 960,
            _ => return,
        };
        if self.video_edge.swap(edge, Ordering::AcqRel) != edge {
            self.state.lock().unwrap().video = VideoWindow::default();
        }
    }

    pub(crate) fn end_video(&self, connection: u64) {
        let mut state = self.state.lock().unwrap();
        if state
            .video
            .0
            .back()
            .is_some_and(|f| f.connection == connection)
        {
            state.video = VideoWindow::default();
        }
    }

    pub(super) fn take_unseen_video(&self) -> Option<VideoClip> {
        let mut st = self.state.lock().unwrap();
        let clip = st.video.clip()?;
        let key = clip.meta().key();
        if st.last_consumed_frame_key.as_ref() == Some(&key) {
            return None;
        }
        st.last_consumed_frame_key = Some(key);
        Some(clip)
    }

    pub(crate) fn observe_video(&self, sample: VideoSample) -> bool {
        let mut st = self.state.lock().unwrap();
        if sample.timestamp_ms <= st.last_tool_image_ms || !st.video.push(sample) {
            return false;
        }
        st.latest_live_frame = None;
        #[cfg(windows)]
        if let Some(pipe) = self
            .owl
            .as_ref()
            .and_then(|o| o.vision_pipe.as_ref())
            .or(self.decoder.vision_pipe.as_ref())
        {
            let end = st.video.0.back().unwrap().clone();
            pipe.offer(st.video.ending_at(end, false));
        }
        true
    }

    pub(crate) fn push_recording(&self, id: u64, offset: usize, pcm: &[i16]) -> bool {
        if !self.capabilities.audio_stream || pcm.is_empty() || offset + pcm.len() > 480000 {
            return false;
        }
        let _spec = self.spec_lock.lock().unwrap();
        if self.active_respond.load(Ordering::Acquire) {
            return false;
        }
        let prior = self.state.lock().unwrap().recording;
        if offset != 0 && prior != Some((id, offset))
            || prior.is_some_and(|(active, _)| active > id)
        {
            return false;
        }
        let packet = Packet {
            op: 12,
            seq: 0,
            arg: u32::from(offset != 0),
            frames: vec![MediaFrame {
                kind: MEDIA_AUDIO_BUF,
                text: String::new(),
                media: pcm.iter().flat_map(|s| s.to_le_bytes()).collect(),
            }],
            after: String::new(),
        };
        let ok = matches!(self.decoder.simple_op(&packet), Ok(OpReply::Audio(true)));
        self.state.lock().unwrap().recording = ok.then_some((id, offset + pcm.len()));
        ok
    }

    pub(crate) fn cancel_recording(&self, id: u64) {
        let _spec = self.spec_lock.lock().unwrap();
        let mut st = self.state.lock().unwrap();
        if st.recording.is_some_and(|(active, _)| active == id)
            && !self.active_respond.load(Ordering::Acquire)
        {
            st.recording = None;
            drop(st);
            let _ = self.decoder.simple_op(&Packet {
                op: 12,
                seq: 0,
                arg: 2,
                frames: vec![],
                after: String::new(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(v: u64) -> VideoSample {
        VideoSample {
            version: v,
            connection: 1,
            epoch: 1,
            timestamp_ms: v * 100,
            image_id: v.to_string(),
            size: [320., 240.],
            pixels: [0., 0., 320., 240.],
            extent: [2, 2],
            rgb: vec![v as u8; 12],
        }
    }
    #[test]
    fn action_video_retains_both_sides_without_crossing_the_dispatch() {
        let mut w = VideoWindow::default();
        for v in 1..=3 {
            w.push(sample(v));
        }
        let input = w.dispatch(Arc::new(sample(3)), 450);
        for v in 4..=16 {
            w.push(sample(v));
        }
        assert!(!input.newer(&sample(4)));
        assert!(!input.newer(&VideoSample {
            epoch: 2,
            ..sample(5)
        }));
        let view = input.observe(&w, Arc::new(sample(16))).unwrap();
        let frames = view.media("task".into(), "receipt", true);
        assert_eq!(
            frames.iter().map(|f| f.media[8]).collect::<Vec<_>>(),
            [2, 3, 15, 16]
        );
        assert!(frames.iter().all(|f| f.kind == MEDIA_VIDEO_PAIR));
        assert!(frames[2].text.contains("receipt"));
        assert!(frames[1].text.is_empty() && frames[3].text.is_empty());
        let mut w = VideoWindow::default();
        w.push(sample(4));
        let view = input.observe(&w, Arc::new(sample(5))).unwrap();
        let frames = view.media("task".into(), "receipt", false);
        assert_eq!(
            frames.iter().map(|f| f.media[8]).collect::<Vec<_>>(),
            [2, 3, 5]
        );
        assert!(frames.iter().all(|f| f.kind == MEDIA_VIDEO));
    }
    #[test]
    fn temporal_pair_ends_at_ticket_without_interleaved_text() {
        let mut window = VideoWindow::default();
        for i in 1..=4 {
            window.push(sample(i));
        }
        let clip = window.ending_at(Arc::new(sample(3)), true);
        let frames = clip.model_media("user".into(), true);
        assert_eq!(frames[0].text, "user<0.050 seconds>");
        assert_eq!(frames[1].text, "");
        assert_eq!(
            frames.iter().map(|f| f.media[8]).collect::<Vec<_>>(),
            [2, 3]
        );
        assert!(frames.iter().all(|f| f.kind == MEDIA_VIDEO_PAIR));
        let old = clip.model_media("user".into(), false);
        assert_eq!(old[1].text, "\n[0.100s]");
        assert!(old.iter().all(|f| f.kind == MEDIA_VIDEO));
        let rolling = window
            .ending_at(Arc::new(sample(4)), true)
            .model_media("user".into(), true);
        assert_eq!(
            rolling.iter().map(|f| f.media[8]).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(rolling[2].text, "\n<0.250 seconds>");
        assert_eq!(rolling[3].text, "");
        let replaced = VideoSample {
            epoch: 2,
            ..sample(5)
        };
        assert_eq!(window.ending_at(Arc::new(replaced), true).0.len(), 1);
        assert_eq!(window.ending_at(Arc::new(sample(12)), true).0.len(), 1);
    }

    #[test]
    #[ignore = "local Qwen and GUI-Owl projectors; no desktop"]
    fn video_order_with_identical_endpoints() {
        let exe = PathBuf::from(env::var_os("GSH_TEST_DECODER").unwrap());
        let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../build/models");
        let gray = [128, 128, 128];
        let red = ([240, 0, 0], "red");
        let blue = ([0, 0, 240], "blue");
        let green = ([0, 240, 0], "green");
        let yellow = ([240, 240, 0], "yellow");
        let mut failures = vec![];
        for profile in ["gui-owl-2b", "qwen3.5-4b"] {
            let decoder = DecoderProcess::spawn(&exe, profile, &models, 4096, 1024, None).unwrap();
            assert!(decoder.capabilities.video_pairs);
            for ((a, expected), (b, other)) in
                [(red, blue), (blue, red), (green, yellow), (yellow, green)]
            {
                let mut window = VideoWindow::default();
                for (i, color) in [gray, a, b, gray].iter().enumerate() {
                    window.push(VideoSample {
                        extent: [480, 300],
                        size: [480., 300.],
                        pixels: [0., 0., 480., 300.],
                        rgb: color.repeat(480 * 300),
                        ..sample(i as u64 + 1)
                    });
                }
                let clip = window.ending_at(window.0.back().unwrap().clone(), true);
                let held = VideoClip(
                    [a, a, b, b]
                        .iter()
                        .zip(&clip.0)
                        .map(|(rgb, s)| {
                            Arc::new(VideoSample {
                                rgb: rgb.repeat(480 * 300),
                                ..(**s).clone()
                            })
                        })
                        .collect(),
                );
                let local = VideoClip(
                    clip.0
                        .iter()
                        .map(|s| {
                            let mut f = (**s).clone();
                            for (i, px) in f.rgb.chunks_exact_mut(3).enumerate() {
                                if !(120..360).contains(&(i % 480))
                                    || !(75..225).contains(&(i / 480))
                                {
                                    px.copy_from_slice(&gray);
                                }
                            }
                            Arc::new(f)
                        })
                        .collect(),
                );
                let choices = if a == red.0 || a == blue.0 {
                    "red or blue"
                } else {
                    "green or yellow"
                };
                for (mode, view) in [("cut", clip), ("held", held), ("local", local)] {
                    #[cfg(windows)]
                    if let Some(pipe) = &decoder.vision_pipe {
                        for pair in view.0.chunks_exact(2) {
                            if !continuous(&pair[0], &pair[1]) {
                                pipe.replay(VideoClip::single(pair[0].clone()));
                            }
                            pipe.replay(VideoClip(pair.to_vec()));
                        }
                    }
                    let packet = Packet {
                        op: 1,
                        seq: 0,
                        arg: 2,
                        frames: view.model_media("<|im_start|>user\n".into(), true),
                        after: format!(
                            "\nWhich color appeared first, {choices}? Answer with one word.{}",
                            chat::assistant(profile, true)
                        ),
                    };
                    let mut answer = String::new();
                    let reply = decoder
                        .read_op(&packet, |e| {
                            if let StreamEvent::Text(s) = e {
                                answer.push_str(s);
                            }
                        })
                        .unwrap();
                    let OpReply::Decoded(m) = reply else {
                        panic!("no decode")
                    };
                    println!("order {profile} {mode} expected={expected} then={other} answer={answer:?} samples={} pairs={} streamed={} tokens={}",m.video_samples,m.video_pairs,m.streamed_features,m.input_tokens);
                    #[cfg(windows)]
                    if decoder.vision_pipe.is_some() {
                        assert_eq!(m.streamed_features, m.video_samples - m.video_pairs);
                    }
                    if m.kind != "END"
                        || answer.trim().trim_end_matches('.').to_lowercase() != expected
                    {
                        failures.push((profile, mode, expected));
                    }
                }
            }
            decoder.close();
        }
        assert!(failures.is_empty(), "{failures:?}");
    }

    #[test]
    fn detailed_still_can_be_replaced_by_a_live_clip_without_duplicating_the_picture() {
        let mut window = VideoWindow::default();
        window.push(sample(1));
        let still = window.clip().unwrap();
        let mut p = Packet {
            op: 2,
            seq: 1,
            arg: 0,
            frames: still.media("user".into()),
            after: "goal".into(),
        };
        still.detail_if_still(&mut p.frames);
        assert_eq!(p.frames[0].kind, MEDIA_VIDEO_DETAIL);
        assert!(still.unchanged(&p));
        window.push(sample(2));
        let motion = window.clip().unwrap();
        motion.replace(&mut p);
        motion.detail_if_still(&mut p.frames);
        assert_eq!(p.frames.len(), 2);
        assert!(p.frames.iter().all(|f| f.kind == MEDIA_VIDEO));
        assert!(motion.unchanged(&p));
    }

    #[test]
    fn newest_interval_preserves_time_geometry_and_audio() {
        let mut window = VideoWindow::default();
        for i in 1..=80 {
            assert!(window.push(sample(i)));
        }
        assert!(!window.push(sample(79)));
        assert!(window.0.len() <= 10);
        let video = window.clip().unwrap();
        let mut p = Packet {
            op: 2,
            seq: 0,
            arg: 0,
            frames: vec![
                MediaFrame {
                    kind: MEDIA_IMAGE,
                    text: "receipt".into(),
                    media: vec![],
                },
                MediaFrame {
                    kind: MEDIA_AUDIO_BUF,
                    text: String::new(),
                    media: vec![42],
                },
            ],
            after: "end".into(),
        };
        video.replace(&mut p);
        video.replace(&mut p);
        assert_eq!(p.frames.len(), 4);
        assert_eq!(p.frames[0].text, "receiptVideo: [0.000s]");
        assert_eq!(p.frames[2].text, "\n[0.400s]");
        assert_eq!(p.frames[2].media[8], 80);
        assert_eq!(p.frames[3].media, [42]);
        assert!(video.unchanged(&p));
        assert!(window.push(VideoSample {
            epoch: 2,
            ..sample(81)
        }));
        assert_eq!(window.0.len(), 1);
        window.retire_through(8100);
        assert!(window.clip().is_none());
    }

    #[test]
    fn short_return_motion_survives_verification_with_detailed_receipt() {
        let mut window = VideoWindow::default();
        window.push(sample(1));
        let mut p = observation_packet(
            SLOT_WORKER,
            &ToolFeedback {
                images: vec![vec![4], vec![5]],
                ..Default::default()
            },
            true,
            "vision",
            &[],
            "",
        );
        window.clip().unwrap().replace(&mut p);
        window.push(sample(2));
        window.push(VideoSample {
            rgb: sample(1).rgb,
            ..sample(3)
        });
        let clip = window.clip().unwrap();
        assert_eq!(window.latest_id(), Some("3"));
        assert!(!clip.unchanged(&p));
        clip.replace(&mut p);
        assert_eq!(p.frames[0].media, [4]);
        assert_eq!(p.frames[1].media, [5]);
        assert_eq!(
            p.frames[2..].iter().map(|f| f.media[8]).collect::<Vec<_>>(),
            [1, 2, 1]
        );
        assert!(clip.unchanged(&p));
    }

    #[test]
    fn video_preserves_tool_closure_before_spoken_steering() {
        let mut window = VideoWindow::default();
        window.push(sample(1));
        let clip = window.clip().unwrap();
        let result = ToolFeedback {
            texts: vec![r#"{"sent":true}"#.to_owned()],
            ..Default::default()
        };
        let steer = SteerItem {
            text: String::new(),
            audio_wav: Some(vec![1, 2]),
            at: 0,
        };
        let mut p = observation_packet(SLOT_MAIN, &result, true, "screen", &[steer], "");
        clip.replace(&mut p);
        assert!(p.frames[0].text.contains("sent:true"));
        assert!(p.frames[1].text.starts_with("}<tool_response|>"));
        assert_eq!(p.frames[1].media, [1, 2]);
        assert_eq!(p.frames[0].kind, MEDIA_VIDEO);
    }
}
