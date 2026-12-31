use crate::{
    gpu::{Gpu, Rect, Size, Surface},
    image, reply, uid,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
struct Mark {
    surface: Rc<Surface>,
    version: u64,
    frame: u64,
    timestamp_ms: u64,
}

struct Watch {
    id: String,
    pixels: Rect,
    min_delta: u32,
    until: Instant,
    first: bool,
    reserved: u64,
    cursor: u64,
    history: VecDeque<Value>,
    saved: Option<(Value, Vec<u8>)>,
    waiter: Option<(u64, u64, Instant)>,
    period: Duration,
    next: Instant,
    trailing: Option<Value>,
    merged: u64,
}

impl Watch {
    fn push(&mut self, mut event: Value, now: Instant) {
        self.cursor += 1;
        event["cursor"] = json!(self.cursor);
        if self.history.len() == 128 {
            self.history.pop_front();
        }
        self.history.push_back(event);
        self.next = now + self.period;
    }
    fn respond(&self, since: u64, id: u64) {
        let events: Vec<_> = self
            .history
            .iter()
            .filter(|e| e["cursor"].as_u64().unwrap() > since)
            .collect();
        reply(
            id,
            Ok(
                json!({"subscription":self.id,"cursor":self.cursor,"events":events,
            "gap":self.cursor-since>self.history.len() as u64,"merged":self.merged,
            "remainingMs":self.until.saturating_duration_since(Instant::now()).as_millis(),
            "state":if self.saved.is_some(){"ready"}else{"listening"},
            "version":self.saved.as_ref().map(|v|&v.0["version"])}),
            ),
        );
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some((id, ..)) = self.waiter.take() {
            reply(id, Err(anyhow::anyhow!("expired")))
        }
    }
}

pub struct Eye {
    pub session: String,
    current: Option<Mark>,
    pinned: Option<Mark>,
    pub epoch: u64,
    pub seq: u64,
    frame: u64,
    version: u64,
    last_change: Option<Rect>,
    events: VecDeque<Value>,
    watches: Vec<Watch>,
    pub readbacks: u64,
}

impl Eye {
    pub fn new() -> Self {
        Self {
            session: uid(),
            current: None,
            pinned: None,
            epoch: 1,
            seq: 0,
            frame: 0,
            version: 0,
            last_change: None,
            events: VecDeque::new(),
            watches: vec![],
            readbacks: 0,
        }
    }
    pub fn size(&self) -> Option<Size> {
        self.current.as_ref().map(|m| m.surface.size)
    }
    pub fn video_source(&self) -> Option<(Value, &Surface)> {
        let mark = self.current.as_ref()?;
        let mut info = self.info(mark);
        info["timestampMs"] = json!(mark.timestamp_ms);
        Some((info, &mark.surface))
    }
    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn clear(&mut self) {
        if self.current.take().is_some() {
            self.epoch += 1;
            self.pinned = None;
            self.last_change = None;
            self.watches.clear();
        }
    }
    pub fn status(&mut self) -> Value {
        self.pinned = self.current.clone();
        json!({"session":self.session,"frame":self.frame,"size":self.size(),"seq":self.seq,"captureEpoch":self.epoch,
            "content":self.version,"lastChange":self.last_change,"vision":{"version":self.version,"subscriptions":self.watches.len(),
            "readbacks":self.readbacks,"backend":"WGC/D3D11"}})
    }
    fn info(&self, m: &Mark) -> Value {
        json!({"version":m.version,"session":self.session,"captureEpoch":self.epoch,
            "content":m.version,"frame":m.frame,"revision":m.version,"size":m.surface.size,"geometry":self.epoch})
    }
    pub fn event(&mut self, mut event: Value) {
        self.seq += 1;
        event["seq"] = json!(self.seq);
        if self.events.len() == 256 {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }
    pub fn events(&self, q: &Value) -> Result<Value> {
        let since = q["since"].as_u64().unwrap_or(0);
        ensure!(since <= self.seq, "invalid_cursor");
        let events: Vec<_> = self
            .events
            .iter()
            .filter(|e| e["seq"].as_u64().unwrap() > since)
            .collect();
        Ok(json!({"seq":self.seq,"gap":self.seq-since>self.events.len() as u64,"events":events}))
    }
    pub fn update(
        &mut self,
        gpu: &mut Gpu,
        tex: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        size: Size,
    ) -> Result<()> {
        self.frame += 1;
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        if self.size().is_some_and(|s| s != size) {
            self.clear()
        }
        let regions: Vec<_> = self
            .watches
            .iter()
            .map(|s| (s.pixels, s.min_delta))
            .collect();
        let Some(change) = gpu.compare(
            tex,
            size,
            self.current.as_ref().map(|m| &m.surface),
            &regions,
        )?
        else {
            return Ok(());
        };
        self.version += 1;
        self.last_change = Some(change.pixels);
        let mark = Mark {
            surface: change.surface,
            frame: self.frame,
            version: self.version,
            timestamp_ms,
        };
        let info = self.info(&mark);
        let mut event = info.clone();
        event["kind"] = json!("change");
        event["pixels"] = json!(change.pixels);
        self.event(event.clone());
        let now = Instant::now();
        for (i, s) in self.watches.iter_mut().enumerate() {
            if (change.hits >> i) & 1 == 0 || s.saved.is_some() || s.until <= now {
                continue;
            }
            if s.first {
                s.saved = Some((info.clone(), gpu.read(&mark.surface, s.pixels)?));
                self.readbacks += 1;
            }
            if s.next <= now {
                s.push(event.clone(), now)
            } else if s.trailing.replace(event.clone()).is_some() {
                s.merged += 1
            }
        }
        self.current = Some(mark);
        Ok(())
    }
    pub fn tick(&mut self) -> Duration {
        let now = Instant::now();
        self.watches.retain(|s| s.until > now);
        let mut wake = now + Duration::from_millis(250);
        for s in &mut self.watches {
            wake = wake.min(s.until);
            if s.trailing.is_some() {
                if now >= s.next {
                    let event = s.trailing.take().unwrap();
                    s.push(event, now)
                } else {
                    wake = wake.min(s.next)
                }
            }
            if let Some((id, since, until)) = s.waiter {
                if s.cursor > since || now >= until {
                    s.waiter = None;
                    s.respond(since, id)
                } else {
                    wake = wake.min(until)
                }
            }
        }
        wake.saturating_duration_since(now)
    }
    pub fn subscribe(&mut self, q: &Value) -> Result<Value> {
        let pixels = image::region(&q["rect"], self.size().context("suspended")?)?;
        let first = match q["policy"].as_str().unwrap_or("first") {
            "events" => false,
            "first" => true,
            _ => bail!("invalid_policy"),
        };
        let min_delta = if q["minDelta"].is_null() {
            1
        } else {
            q["minDelta"].as_u64().context("invalid_delta")?
        };
        let ttl = q["ttl"].as_f64().unwrap_or(30.);
        let hz = q["hz"].as_f64().unwrap_or(0.);
        ensure!((1..=255).contains(&min_delta), "invalid_delta");
        ensure!(
            (1.0..=300.).contains(&ttl) && (hz == 0. || (!first && (1.0..=60.).contains(&hz))),
            "invalid_policy"
        );
        let reserved = if first {
            4 * pixels[2] as u64 * pixels[3] as u64
        } else {
            0
        };
        ensure!(
            self.watches.len() < 8
                && self.watches.iter().map(|s| s.reserved).sum::<u64>() + reserved
                    <= 128 * 1024 * 1024,
            "budget_exceeded"
        );
        let id = uid();
        let now = Instant::now();
        self.watches.push(Watch {
            id: id.clone(),
            pixels,
            min_delta: min_delta as u32,
            until: now + Duration::from_secs_f64(ttl),
            first,
            reserved,
            cursor: 0,
            history: VecDeque::new(),
            saved: None,
            waiter: None,
            period: if hz == 0. {
                Duration::ZERO
            } else {
                Duration::from_secs_f64(1. / hz)
            },
            next: now,
            trailing: None,
            merged: 0,
        });
        Ok(
            json!({"subscription":id,"baseline":self.version,"pixels":pixels,"reservedBytes":reserved,"cursor":0,"minDelta":min_delta}),
        )
    }
    fn find(&mut self, q: &Value) -> Result<&mut Watch> {
        self.watches
            .iter_mut()
            .find(|s| q["subscription"] == s.id)
            .context("expired")
    }
    pub fn next(&mut self, id: u64, q: &Value) -> Result<()> {
        let s = self.find(q)?;
        let since = q["since"].as_u64().unwrap_or(0);
        let wait = q["waitMs"].as_u64().unwrap_or(0);
        ensure!(since <= s.cursor && wait <= 3000, "invalid_event_wait");
        ensure!(s.waiter.is_none(), "wait_in_progress");
        if wait == 0 || since < s.cursor {
            s.respond(since, id)
        } else {
            s.waiter = Some((id, since, Instant::now() + Duration::from_millis(wait)))
        }
        Ok(())
    }
    pub fn unsubscribe(&mut self, q: &Value) -> Result<Value> {
        let index = self
            .watches
            .iter()
            .position(|s| q["subscription"] == s.id)
            .context("expired")?;
        self.watches.remove(index);
        Ok(json!({"released":true}))
    }

    pub fn read(&mut self, gpu: &Gpu, q: &Value) -> Result<(Value, Vec<u8>, Size, u32)> {
        let edge = q["maxEdge"].as_u64().unwrap_or(0);
        ensure!(edge <= 16384, "invalid_edge");
        let (mut info, pixels, data) = if !q["subscription"].is_null() {
            let s = self.find(q)?;
            let (info, bytes) = s.saved.as_ref().context("not_ready")?;
            ensure!(
                q["version"].is_null() || q["version"] == info["version"],
                "expired"
            );
            let [x, y, w, h] = s.pixels;
            let clip = if q["rect"].is_null() {
                s.pixels
            } else {
                image::region(&q["rect"], serde_json::from_value(info["size"].clone())?)?
            };
            let [l, t, a, b] = clip;
            ensure!(
                l >= x && t >= y && l + a <= x + w && t + b <= y + h,
                "outside_subscription"
            );
            let mut cropped = Vec::with_capacity((a * b * 4) as usize);
            for row in t - y..t - y + b {
                let start = 4 * (row * w + l - x) as usize;
                cropped.extend_from_slice(&bytes[start..start + 4 * a as usize]);
            }
            (info.clone(), clip, cropped)
        } else {
            let m = self
                .current
                .iter()
                .chain(self.pinned.iter())
                .find(|m| q["version"].is_null() || q["version"] == m.version)
                .context("expired")?;
            let pixels = image::region(&q["rect"], m.surface.size)?;
            self.readbacks += 1;
            (self.info(m), pixels, gpu.read(&m.surface, pixels)?)
        };
        info["pixels"] = json!(pixels);
        info["imageID"] = json!(uid());
        Ok((info, data, [pixels[2], pixels[3]], edge as u32))
    }
}
