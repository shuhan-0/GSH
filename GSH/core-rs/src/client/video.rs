use super::*;

#[path = "../../../rgb_delta.rs"]
mod delta;

#[derive(Debug, Clone)]
pub struct VideoSample {
    pub connection: u64,
    pub epoch: u64,
    pub version: u64,
    pub timestamp_ms: u64,
    pub image_id: String,
    pub size: [f64; 2],
    pub pixels: [f64; 4],
    pub extent: [u32; 2],
    pub rgb: Vec<u8>,
}

impl VideoSample {
    pub fn same_view(&self, other: &Self) -> bool {
        self.connection == other.connection && self.epoch == other.epoch
            && self.size == other.size && self.extent == other.extent && self.pixels == other.pixels
    }
    /// Encode only on demand, e.g. when the user opens a saved step.
    pub fn preview_png(&self) -> Option<Vec<u8>> {
        let [w, h] = self.extent;
        let mut bytes = Vec::new();
        let mut enc = png::Encoder::new(&mut bytes, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().ok()?.write_image_data(&self.rgb).ok()?;
        Some(bytes)
    }
}

// Only the in-process consumer can use a video sample as its tool image.
// The asynchronous pump never changes the coordinate anchor by itself.
pub(super) struct Observations {
    pub(super) tracking: AtomicBool,
    feed: VideoFeed,
    latest: Mutex<Option<(Option<[f64; 4]>, u32, Arc<VideoSample>)>>,
    ready: Condvar,
    pinned: Mutex<Option<Arc<VideoSample>>>,
    started: AtomicBool,
    failed: AtomicBool,
}
impl Observations {
    pub(super) fn new(feed: VideoFeed) -> Self {
        Self {
            tracking: AtomicBool::new(false),
            feed,
            latest: Mutex::default(),
            ready: Condvar::new(),
            pinned: Mutex::default(),
            started: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        }
    }
    pub(super) fn start(&self) {
        self.started.store(true, Ordering::Release);
    }
    pub(super) fn stop(&self) {
        self.failed.store(true, Ordering::Release);
        *self.latest.lock().unwrap() = None;
        self.ready.notify_all();
    }
    pub(super) fn get(&self, id: &str) -> Option<Arc<VideoSample>> {
        self.pinned
            .lock()
            .unwrap()
            .as_ref()
            .filter(|s| s.image_id == id)
            .cloned()
    }
    pub(super) fn acquire(
        &self,
        c: &Connection,
        cancel: &AtomicBool,
        after: Option<(u64, u64)>,
    ) -> Option<CallOutput> {
        self.acquire_view(c, cancel, after, false)
    }
    fn acquire_view(
        &self,
        c: &Connection,
        cancel: &AtomicBool,
        after: Option<(u64, u64)>,
        fixed_only: bool,
    ) -> Option<CallOutput> {
        if self.failed.load(Ordering::Acquire) || !(self.feed.enabled)() {
            return None;
        }
        let edge = (self.feed.max_edge)().clamp(128, 960);
        let crop = {
            let t = c.tail.lock().unwrap();
            if !t.live || t.overview_pending {
                return None;
            }
            t.rect
        };
        let state = c.read(json!({"op":"status"}), cancel).ok()?;
        if state["active"] != true || state["suspended"] == true {
            return None;
        }
        if fixed_only && (state["foreground"] != true || state["hiddenCenterCursor"] != true) {
            return None;
        }
        let epoch = state["captureEpoch"].as_u64()?;
        let version = state["vision"]["version"].as_u64()?;
        let fresh = |s: &VideoSample| {
            s.epoch == epoch
                && s.version >= version
                && after
                    .is_none_or(|(previous, sent)| s.version > previous && s.timestamp_ms >= sent)
        };
        let sample = if !self.started.load(Ordering::Acquire) {
            // Before publishing a new connection there is no pump yet.
            let mut request = json!({"op":"videoNext","session":c.session,
                "since":0,"waitMs":100,"maxEdge":edge,"rect":crop});
            if c.video_delta {
                request["delta"] = json!(delta::FORMAT);
            }
            let r = c.channel.call(request, cancel).ok()?;
            let first = Arc::new(parse(c.id, &r.json, r.png?, None)?);
            *self.latest.lock().unwrap() = Some((crop, edge, first.clone()));
            first
        } else {
            // A change may still be waiting for the next 10 Hz presentation.
            // Never wait for a new version on a static window.
            let (latest, _) = self
                .ready
                .wait_timeout_while(
                    self.latest.lock().unwrap(),
                    Duration::from_millis(115),
                    |slot| {
                        !self.failed.load(Ordering::Acquire)
                            && !cancel.load(Ordering::Relaxed)
                            && slot
                                .as_ref()
                                .is_none_or(|(r, e, s)| *r != crop || *e != edge || !fresh(s))
                    },
                )
                .ok()?;
            let (r, e, frame) = latest.as_ref()?;
            if *r != crop || *e != edge {
                return None;
            }
            frame.clone()
        };
        if !fresh(&sample) || cancelled(cancel, Some(&c.abort)) {
            return None;
        }
        let mut tail = c.tail.lock().unwrap();
        if tail.rect != crop || !tail.live || tail.overview_pending {
            return None;
        }
        tail.bind_video(CapturedFrame {
            image_id: sample.image_id.clone(),
            version: sample.version,
            capture_epoch: sample.epoch,
            image_size: sample.extent,
            size: sample.size,
            pixels: sample.pixels,
            png: vec![],
        });
        let mut data = json!({"imageID":sample.image_id,"imageSize":sample.extent,
            "size":sample.size,"pixels":sample.pixels,"video":true});
        if state["hiddenCenterCursor"] == true {
            data["hiddenCenterCursor"] = json!(true);
        }
        *self.pinned.lock().unwrap() = Some(sample);
        c.needs_view.store(false, Ordering::Relaxed);
        Some(CallOutput::from_value(data))
    }
}

pub(super) fn bind(c: &Connection, expected: &VideoSample, cancel: &AtomicBool) -> bool {
    let Some(stream) = &c.observations else { return false };
    let Some(view) = stream.acquire(c, cancel, None) else { return false };
    view.data["imageID"].as_str().and_then(|id| stream.get(id)).is_some_and(|s|
        s.same_view(expected) && s.version >= expected.version && s.rgb == expected.rgb)
}

impl GshClient {
    /// Wait on the existing subscription. Never resample, pin coordinates
    /// or deliver a frame from a replacement window or a different crop.
    pub fn video_after(&self, previous: &VideoSample, since_ms: u64, timeout: Duration,
        cancel: &AtomicBool, steer: &AtomicBool) -> Option<Arc<VideoSample>> {
        let c = self.current_conn()?;
        let stream = c.observations.as_ref()?;
        let start = Instant::now();
        let mut latest = stream.latest.lock().ok()?;
        loop {
            if cancelled(cancel, Some(&c.abort)) || steer.load(Ordering::Acquire)
                || stream.failed.load(Ordering::Acquire) || !(stream.feed.enabled)() {
                return None;
            }
            let (_, _, sample) = latest.as_ref()?;
            if !sample.same_view(previous) {return None;}
            if sample.version > previous.version && sample.timestamp_ms >= since_ms {
                return Some(sample.clone());
            }
            let remaining = timeout.checked_sub(start.elapsed())?;
            latest = stream.ready.wait_timeout(latest, remaining.min(Duration::from_millis(20))).ok()?.0;
        }
    }

    pub fn live_video(&self) -> Option<Arc<VideoSample>> {
        let c = self.current_conn()?;
        if c.page_session.lock().unwrap().is_some() {return None;}
        let stream = c.observations.as_ref()?;
        if stream.failed.load(Ordering::Acquire) || !(stream.feed.enabled)() {return None;}
        let frame = stream.latest.lock().ok()?.as_ref()?.2.clone();
        Some(frame)
    }
    /// Pin the RGB coordinate anchor only for an active fixed-cursor view.
    /// The live feed alone cannot authorize or rebind a camera movement.
    pub fn fixed_view(&self, cancel: &AtomicBool) -> Option<Arc<VideoSample>> {
        let c = self.current_conn()?;
        if !WINDOWS || c.desktop || c.background_only || !c.system_input
            || c.input.lock().unwrap().held()
        {
            return None;
        }
        let stream = c.observations.as_ref()?;
        let view = stream.acquire_view(&c, cancel, None, true)?;
        stream.get(view.data["imageID"].as_str()?)
    }
}

pub(super) fn observation(c: &Connection, cancel: &AtomicBool) -> Result<CallOutput, CoreError> {
    if let Some(frame) = c
        .observations
        .as_ref()
        .and_then(|o| o.acquire(c, cancel, None))
    {
        return Ok(frame);
    }
    sample_conn(c, cancel, true)
}

#[derive(Clone)]
pub struct VideoFeed {
    pub enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Return false on an encoding failure to resume the PNG subscription.
    pub push: Arc<dyn Fn(VideoSample) -> bool + Send + Sync>,
    pub fallback: Arc<dyn Fn(u64) + Send + Sync>,
    pub max_edge: Arc<dyn Fn() -> u32 + Send + Sync>,
}

pub(super) fn supported(status: &Value) -> bool {
    status["features"]
        .as_array()
        .is_some_and(|v| v.iter().any(|s| s == "video-rgb.v1"))
}

fn parse(
    connection: u64,
    data: &Value,
    rgb: Vec<u8>,
    base: Option<&VideoSample>,
) -> Option<VideoSample> {
    let extent: [u32; 2] = serde_json::from_value(data["imageSize"].clone()).ok()?;
    let rgb = match data["encoding"].as_str()? {
        "rgb24" => rgb,
        delta::FORMAT => {
            let b = base?;
            if b.connection != connection
                || data["baseImageID"] != b.image_id
                || b.epoch != data["captureEpoch"].as_u64()?
                || b.version >= data["version"].as_u64()?
                || b.extent != extent
                || b.size != parse_f64_2(&data["size"])?
                || b.pixels != parse_f64_4(&data["pixels"])?
            {
                return None;
            }
            delta::decode(extent, &b.rgb, &rgb)?
        }
        _ => return None,
    };
    if !extent.iter().all(|n| (1..=1024).contains(n))
        || rgb.len() != (3 * extent[0] * extent[1]) as usize
    {
        return None;
    }
    Some(VideoSample {
        connection,
        epoch: data["captureEpoch"].as_u64()?,
        version: data["version"].as_u64()?,
        timestamp_ms: data["timestampMs"].as_u64()?,
        image_id: data["imageID"].as_str()?.to_owned(),
        size: parse_f64_2(&data["size"])?,
        pixels: parse_f64_4(&data["pixels"])?,
        extent,
        rgb,
    })
}

#[test]
fn a_patch_needs_the_exact_previous_image_and_viewport() {
    let mut header = json!({"captureEpoch":3, "version":10, "timestampMs":50, "imageID":"a",
        "imageSize":[65,67], "size":[640,480], "pixels":[1,2,65,67], "encoding":"rgb24"});
    let base = parse(1, &header, vec![32; 65 * 67 * 3], None).unwrap();
    let mut next = base.rgb.clone();
    next[6] = 0;
    header["version"] = json!(11);
    header["imageID"] = json!("b");
    header["baseImageID"] = json!("a");
    header["encoding"] = json!(delta::FORMAT);
    let patch = delta::encode(base.extent, &base.rgb, &next).unwrap();
    let read = |meta: &Value| parse(1, meta, patch.clone(), Some(&base));
    assert_eq!(read(&header).unwrap().rgb, next);
    assert!(parse(2, &header, patch.clone(), Some(&base)).is_none());
    assert!(parse(1, &header, patch.clone(), None).is_none());
    for (key, v) in [
        ("version", json!(10)),
        ("captureEpoch", json!(4)),
        ("baseImageID", json!("lost")),
        ("pixels", json!([2, 2, 65, 67])),
        ("imageSize", json!([67, 65])),
        ("size", json!([640, 481])),
    ] {
        let mut bad = header.clone();
        bad[key] = v;
        assert!(read(&bad).is_none(), "{key}");
    }
    header["encoding"] = json!("rgb24");
    assert_eq!(parse(1, &header, next.clone(), None).unwrap().rgb, next);
}

// This path never takes the sampling lease, writes the action coordinate
// anchor, or waits for a model. At most one read is in flight per connection.
pub(super) fn pump(c: &Connection, feed: &VideoFeed, current: impl Fn() -> bool) -> bool {
    let mut since = 0;
    let mut crop = None;
    let mut edge = 0;
    if let Some(obs) = &c.observations {
        if let Some((r, e, s)) = obs.latest.lock().unwrap().as_ref() {
            since = s.version;
            crop = *r;
            edge = *e;
        }
    }
    while !c.abort.load(Ordering::Relaxed) && current() {
        if !(feed.enabled)() {
            since = 0;
            let _ = sleep_until_cancel(200, &c.abort, None);
            continue;
        }
        let want = (feed.max_edge)().clamp(128, 960);
        let Ok(tail) = c.tail.try_lock() else {
            let _ = sleep_until_cancel(10, &c.abort, None);
            continue;
        };
        if tail.rect != crop || edge != want {
            since = 0;
            crop = tail.rect;
            edge = want;
        }
        drop(tail);
        let mut req =
            json!({"op":"videoNext","session":c.session,"since":since,"waitMs":500,"maxEdge":edge});
        if c.observations
            .as_ref()
            .is_some_and(|o| o.tracking.load(Ordering::Relaxed))
        {
            req["motionFeedback"] = json!(true);
        }
        if let Some(rect) = crop {
            req["rect"] = json!(rect);
        }
        let base = c
            .observations
            .as_ref()
            .filter(|_| c.video_delta)
            .and_then(|obs| {
                req["delta"] = json!(delta::FORMAT);
                let slot = obs.latest.lock().unwrap();
                let (r, e, s) = slot.as_ref()?;
                if *r != crop || *e != edge || s.version != since {
                    return None;
                }
                req["baseImageID"] = json!(s.image_id);
                Some(s.clone())
            });
        let result = c.channel.call(req, &c.abort);
        if c.abort.load(Ordering::Relaxed) || !current() {
            break;
        }
        let reply = match result {
            Ok(r) => r,
            Err(e) if matches!(e.code.as_str(), "suspended" | "capture_changed") => {
                since = 0;
                let _ = sleep_until_cancel(250, &c.abort, None);
                continue;
            }
            Err(_) => return false,
        };
        let Some(rgb) = reply.png else {
            if reply.json["bytes"] == 0 && reply.json["version"] == since {
                continue;
            }
            return false;
        };
        let Some(sample) = parse(c.id, &reply.json, rgb, base.as_deref()) else {
            if base.is_some() && reply.json["encoding"] == delta::FORMAT {
                // Request a full frame even if the source is now static.
                since = 0;
                continue;
            }
            return false;
        };
        if sample.version <= since {
            return false;
        }
        if c.tail.try_lock().is_ok_and(|t| t.rect == crop)
            && (feed.enabled)()
            && edge == (feed.max_edge)().clamp(128, 960)
        {
            since = sample.version;
            if let Some(obs) = &c.observations {
                *obs.latest.lock().unwrap() = Some((crop, edge, Arc::new(sample.clone())));
                obs.ready.notify_all();
            }
            if !(feed.push)(sample) {
                return false;
            }
        }
    }
    true
}
