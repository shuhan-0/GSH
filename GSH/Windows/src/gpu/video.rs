//! Demand-driven WGC video. Only one pending request, one GPU read and one
//! bounded writer. Poll the GPU fence and keep conversion off the event loop.
use super::*;
use crate::{eye::Eye, image, reply, uid, write_reply};
use anyhow::Context;
use serde_json::{json, Value};
use std::{
    sync::mpsc::{sync_channel, SyncSender},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;

#[path = "../../../rgb_delta.rs"]
mod delta;

const EDGE: u32 = 960;
const PERIOD: Duration = Duration::from_millis(100);

fn dimensions([_, _, w, h]: Rect, limit: u32) -> Result<Size> {
    ensure!((128..=EDGE).contains(&limit), "invalid_edge");
    let edge = w.max(h).max(limit);
    let scale = |v| (v * limit + edge / 2) / edge;
    let size = [scale(w), scale(h)];
    ensure!(size[0].min(size[1]) >= 64, "video_size_unsupported");
    Ok(size)
}

struct Request {
    period: Duration,
    base: Option<String>,
    epoch: u64,
    id: u64,
    since: u64,
    until: Instant,
    pixels: Rect,
    size: Size,
    reading: Option<(Value, Instant)>,
}

#[derive(Default)]
pub(crate) struct Video {
    pending: Option<Request>,
    available: Option<Instant>,
    sampler: Option<Sampler>,
}

impl Video {
    pub fn next(&mut self, id: u64, q: &Value, eye: &Eye) -> Result<()> {
        ensure!(self.pending.is_none(), "wait_in_progress");
        let since = q["since"].as_u64().unwrap_or(0);
        let wait = q["waitMs"].as_u64().unwrap_or(1000);
        ensure!(wait <= 3000 && since <= eye.version(), "invalid_event_wait");
        let pixels = image::region(&q["rect"], eye.size().context("suspended")?)?;
        self.pending = Some(Request {
            period: if q["motionFeedback"] == true { Duration::from_millis(16) } else { PERIOD },
            base: (q["delta"] == delta::FORMAT)
                .then(|| q["baseImageID"].as_str().unwrap_or("").to_owned()),
            epoch: eye.epoch,
            id,
            since,
            until: Instant::now() + Duration::from_millis(wait),
            pixels,
            size: dimensions(pixels, u32::try_from(q["maxEdge"].as_u64().unwrap_or(480))?)?,
            reading: None,
        });
        Ok(())
    }

    pub fn reset(&mut self) {
        if let Some(request) = self.pending.take() {
            reply(request.id, Err(anyhow::anyhow!("capture_changed")));
        }
        self.available = None;
        self.sampler = None;
    }

    pub fn tick(&mut self, gpu: &Gpu, eye: &mut Eye) -> Duration {
        let Some(mut request) = self.pending.take() else {
            if self
                .available
                .is_some_and(|due| due.elapsed() > Duration::from_secs(5))
            {
                self.reset();
            }
            return Duration::MAX;
        };
        let id = request.id;
        match self.advance(&mut request, gpu, eye) {
            Ok(Some(wake)) => {
                self.pending = Some(request);
                return wake;
            }
            Ok(None) => (),
            Err(e) => {
                self.sampler = None;
                reply(id, Err(e));
            }
        }
        Duration::MAX
    }

    fn advance(&mut self, req: &mut Request, gpu: &Gpu, eye: &mut Eye) -> Result<Option<Duration>> {
        ensure!(req.epoch == eye.epoch, "capture_changed");
        let now = Instant::now();
        if req.reading.is_none() {
            let due = self.available.unwrap_or(now);
            let changed = eye.version() > req.since;
            if !changed || now < due {
                if now >= req.until {
                    reply(req.id, Ok(json!({"version":req.since,"bytes":0})));
                    return Ok(None);
                }
                // A WGC callback also wakes the loop before this deadline.
                let wake = if changed {
                    due.min(req.until)
                } else {
                    req.until
                };
                return Ok(Some(wake.saturating_duration_since(now)));
            }
            if self.sampler.is_none() {
                self.sampler = Some(Sampler::new(gpu)?);
            }
            let (mut info, surface) = eye.video_source().context("suspended")?;
            self.sampler
                .as_ref()
                .unwrap()
                .submit(gpu, surface, req.pixels, req.size);
            eye.readbacks += 1;
            info["pixels"] = json!(req.pixels);
            info["imageSize"] = json!(req.size);
            info["imageID"] = json!(uid());
            req.reading = Some((info, Instant::now()));
            self.available = Some(now + req.period);
        }
        let sampler = self.sampler.as_ref().unwrap();
        if let Some(data) = sampler.poll(gpu, req.size)? {
            let (info, _) = req.reading.take().unwrap();
            sampler
                .writer
                .try_send((req.id, info, data, req.size, req.base.take()))
                .map_err(|_| anyhow::anyhow!("busy"))?;
            return Ok(None);
        }
        ensure!(
            req.reading.as_ref().unwrap().1.elapsed() < Duration::from_secs(1),
            "video_read_timeout"
        );
        Ok(Some(Duration::from_millis(2)))
    }
}

type Output = (u64, Value, Vec<u8>, Size, Option<String>);

#[derive(Default)]
struct Writer {
    previous: Option<(Value, Vec<u8>)>,
}

impl Writer {
    fn frame(
        &mut self,
        info: &mut Value,
        size: Size,
        rgb: Vec<u8>,
        base: Option<String>,
    ) -> Vec<u8> {
        info["encoding"] = json!("rgb24");
        let patch = base.as_deref().and_then(|id| {
            let (prev, bytes) = self.previous.as_ref()?;
            if id.is_empty()
                || prev["imageID"] != id
                || ["session", "captureEpoch", "pixels", "imageSize", "size"]
                    .iter()
                    .any(|k| prev[*k] != info[*k])
            {
                return None;
            }
            let data = delta::encode(size, bytes, &rgb)?;
            info["encoding"] = json!(delta::FORMAT);
            info["baseImageID"] = json!(id);
            Some(data)
        });
        info["bytes"] = json!(patch.as_ref().map_or(rgb.len(), Vec::len));
        if let Some(data) = patch {
            self.previous = Some((info.clone(), rgb));
            data
        } else {
            self.previous = base.map(|_| (info.clone(), rgb.clone()));
            rgb
        }
    }
}

struct Sampler {
    shader: ID3D11ComputeShader,
    output: ID3D11Buffer,
    view: ID3D11UnorderedAccessView,
    staging: ID3D11Buffer,
    writer: SyncSender<Output>,
}

impl Sampler {
    fn new(gpu: &Gpu) -> Result<Self> {
        let dev = &gpu.dev;
        let shader = Gpu::compute_shader(dev, include_bytes!("video.hlsl"), s!("preview"))?;
        let output = Gpu::buffer(
            dev,
            D3D11_BUFFER_DESC {
                ByteWidth: EDGE * EDGE * 4,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: 4,
                ..Default::default()
            },
        )?;
        let staging = Gpu::buffer(
            dev,
            D3D11_BUFFER_DESC {
                ByteWidth: EDGE * EDGE * 4,
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            },
        )?;
        let mut view = None;
        unsafe {
            dev.CreateUnorderedAccessView(&output, None, Some(&mut view))?;
        }
        let (writer, rx) = sync_channel::<Output>(1);
        thread::Builder::new()
            .name("video-output".into())
            .spawn(move || {
                let mut frames = Writer::default();
                while let Ok((id, mut info, bytes, size, base)) = rx.recv() {
                    let mut rgb = Vec::with_capacity(bytes.len() / 4 * 3);
                    for pixel in bytes.chunks_exact(4) {
                        rgb.extend_from_slice(&pixel[..3]);
                    }
                    let data = frames.frame(&mut info, size, rgb, base);
                    write_reply(id, Ok(info), &data);
                }
            })?;
        Ok(Self {
            shader,
            output,
            view: view.unwrap(),
            staging,
            writer,
        })
    }

    fn submit(&self, gpu: &Gpu, src: &Surface, pixels: Rect, [w, h]: Size) {
        let mut params = [[0u32; 4]; 11];
        params[0] = [w, h, 0, 0];
        params[1] = pixels;
        let c = &gpu.ctx;
        unsafe {
            c.UpdateSubresource(&gpu.params, 0, None, params.as_ptr().cast(), 0, 0);
            c.CSSetShader(&self.shader, None);
            c.CSSetConstantBuffers(0, Some(&[Some(gpu.params.clone())]));
            c.CSSetUnorderedAccessViews(0, 1, Some(&Some(self.view.clone())), None);
            c.CSSetShaderResources(0, Some(&[Some(src.view.clone())]));
            c.Dispatch(w.div_ceil(16), h.div_ceil(16), 1);
            c.CSSetShaderResources(0, Some(&[None]));
            c.CSSetUnorderedAccessViews(0, 1, Some(&None), None);
            let active = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: w * h * 4,
                bottom: 1,
                back: 1,
            };
            c.CopySubresourceRegion(&self.staging, 0, 0, 0, 0, &self.output, 0, Some(&active));
            c.Flush();
        }
    }

    fn poll(&self, gpu: &Gpu, [w, h]: Size) -> Result<Option<Vec<u8>>> {
        let c = &gpu.ctx;
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            if let Err(e) = c.Map(
                &self.staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut map),
            ) {
                if e.code() == DXGI_ERROR_WAS_STILL_DRAWING {
                    return Ok(None);
                }
                return Err(e.into());
            }
            let data = slice::from_raw_parts(map.pData.cast::<u8>(), (w * h * 4) as usize).to_vec();
            c.Unmap(&self.staging, 0);
            Ok(Some(data))
        }
    }
}

#[test]
fn delta_only_reuses_matching_video_baseline() {
    let mut writer = Writer::default();
    let frame = |id: &str| {
        json!({"session":"test","captureEpoch":1,"pixels":[0,0,127,93],
        "imageSize":[127,93],"size":[127,93],"imageID":id})
    };
    let mut info = frame("a");
    let base = writer.frame(
        &mut info,
        [127, 93],
        vec![0; 127 * 93 * 3],
        Some(String::new()),
    );
    assert_eq!(info["encoding"], "rgb24");
    let mut changed = base.clone();
    changed[88] = 5;
    info = frame("b");
    let patch = writer.frame(&mut info, [127, 93], changed.clone(), Some("a".into()));
    assert_eq!(info["encoding"], delta::FORMAT);
    assert_eq!(delta::decode([127, 93], &base, &patch).unwrap(), changed);
    info = frame("c");
    assert_eq!(
        writer.frame(&mut info, [127, 93], changed.clone(), Some("a".into())),
        changed
    );
    info = frame("d");
    info["captureEpoch"] = json!(2);
    assert_eq!(
        writer.frame(&mut info, [127, 93], changed.clone(), Some("c".into())),
        changed
    );
}

#[test]
fn preview_shader_compiles_without_a_device() {
    Gpu::bytecode(include_bytes!("video.hlsl"), s!("preview")).unwrap();
}

#[test]
fn video_limits_keep_aspect_and_preserve_small_regions() {
    assert_eq!(dimensions([0, 0, 2560, 1440], 480).unwrap(), [480, 270]);
    assert_eq!(dimensions([0, 0, 2560, 1440], 960).unwrap(), [960, 540]);
    assert_eq!(dimensions([100, 10, 540, 960], 480).unwrap(), [270, 480]);
    assert_eq!(dimensions([0, 0, 80, 70], 480).unwrap(), [80, 70]);
    assert!(dimensions([0, 0, 4000, 120], 480).is_err());
    assert!(dimensions([0, 0, 2560, 1440], 961).is_err());
}
