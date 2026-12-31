//! Private stdio codec for opt-in video subscriptions. Separate process so
//! missing media components or a stuck driver cannot stop the tool server.
use anyhow::{ensure, Context, Result};
use std::{
    io::{self, Read, Write},
    mem::ManuallyDrop,
    ptr::null_mut,
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, GUID},
    Win32::{Media::MediaFoundation::*, System::Com::*},
};

fn nv12(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0; w * h * 3 / 2];
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let i = y * w + x;
            let (mut r, mut g, mut b) = (0, 0, 0);
            for j in [i, i + 1, i + w, i + w + 1] {
                let p = &src[j * 3..];
                let (a, c, d) = (p[0] as i32, p[1] as i32, p[2] as i32);
                out[j] = (((66 * a + 129 * c + 25 * d + 128) >> 8) + 16) as u8;
                r += a;
                g += c;
                b += d;
            }
            let k = w * h + y / 2 * w + x;
            out[k] = (((-38 * r - 74 * g + 112 * b + 512) >> 10) + 128) as u8;
            out[k + 1] = (((112 * r - 94 * g - 18 * b + 512) >> 10) + 128) as u8;
        }
    }
    out
}

unsafe fn media(subtype: &GUID, w: u32, h: u32) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64)?;
    t.SetUINT64(&MF_MT_FRAME_RATE, 10 << 32 | 1)?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    if *subtype == MFVideoFormat_AV1 {
        t.SetUINT32(&MF_MT_AVG_BITRATE, (w * h * 3).clamp(300000, 3000000))?;
    }
    Ok(t)
}

unsafe fn sample(size: u32, bytes: Option<&[u8]>) -> Result<IMFSample> {
    let s = MFCreateSample()?;
    let buf = MFCreateMemoryBuffer(size)?;
    if let Some(b) = bytes {
        ensure!(b.len() == size as usize);
        let mut ptr = null_mut();
        buf.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(b.as_ptr(), ptr, b.len());
        buf.Unlock()?;
        buf.SetCurrentLength(size)?;
    }
    s.AddBuffer(&buf)?;
    Ok(s)
}

unsafe fn encode(w: u32, h: u32) -> Result<()> {
    let fmt = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_AV1,
    };
    let mut list = null_mut();
    let mut count = 0;
    MFTEnumEx(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE,
        None,
        Some(&fmt),
        &mut list,
        &mut count,
    )?;
    ensure!(count > 0 && !list.is_null(), "AV1 unavailable");
    let items = std::slice::from_raw_parts_mut(list, count as usize);
    let activation = items[0].take();
    for item in items {
        drop(item.take())
    }
    CoTaskMemFree(Some(list.cast()));
    let activation = activation.context("no activation")?;
    let enc: IMFTransform = activation.ActivateObject()?;
    let attrs = enc.GetAttributes()?;
    attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
    let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
    enc.SetOutputType(0, &media(&MFVideoFormat_AV1, w, h)?, 0)
        .context("output")?;
    enc.SetInputType(0, &media(&MFVideoFormat_NV12, w, h)?, 0)
        .context("input")?;
    let events: IMFMediaEventGenerator = enc.cast()?;
    let info = enc.GetOutputStreamInfo(0)?;
    enc.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
    enc.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut rgb = vec![0; (w * h * 3) as usize];
    let mut ready = 0;
    let mut index = 0i64;
    while input.read_exact(&mut rgb).is_ok() {
        let frame = nv12(&rgb, w as usize, h as usize);
        let s = sample(frame.len() as u32, Some(&frame))?;
        s.SetSampleTime(index * 1_000_000)?;
        s.SetSampleDuration(1_000_000)?;
        let mut sent = false;
        let start = Instant::now();
        loop {
            if !sent && ready > 0 {
                enc.ProcessInput(0, &s, 0).context("input sample")?;
                sent = true;
                ready -= 1;
            }
            ensure!(
                start.elapsed() < Duration::from_millis(800),
                "encoder stalled at {index} sent={sent} ready={ready}"
            );
            let ev = match events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Ok(ev) => ev,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            ev.GetStatus()?.ok()?;
            let kind = ev.GetType()? as i32;
            if kind == METransformNeedInput.0 {
                ready += 1;
            }
            if kind != METransformHaveOutput.0 {
                continue;
            }
            ensure!(sent);
            let mut out = MFT_OUTPUT_DATA_BUFFER::default();
            if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                out.pSample = ManuallyDrop::new(Some(sample(info.cbSize.max(w * h * 3), None)?));
            }
            let result = enc.ProcessOutput(0, std::slice::from_mut(&mut out), &mut 0);
            ManuallyDrop::drop(&mut out.pEvents);
            let encoded = ManuallyDrop::take(&mut out.pSample);
            result.context("output sample")?;
            let encoded = encoded.context("no sample")?;
            let key = encoded
                .GetUINT32(&MFSampleExtension_CleanPoint)
                .unwrap_or(0)
                != 0;
            let buf = encoded.ConvertToContiguousBuffer()?;
            let mut ptr = null_mut();
            let mut len = 0;
            buf.Lock(&mut ptr, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            buf.Unlock()?;
            ensure!(len > 0);
            output.write_all(&len.to_le_bytes())?;
            output.write_all(&[u8::from(key)])?;
            output.write_all(&data)?;
            output.flush()?;
            index += 1;
            break;
        }
    }
    let _ = enc.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
    activation.ShutdownObject()?;
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let w = args.next().context("width")?.parse()?;
    let h = args.next().context("height")?.parse()?;
    for n in [w, h] {
        ensure!((64..=960).contains(&n) && n % 2 == 0);
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let result = encode(w, h);
        MFShutdown()?;
        CoUninitialize();
        result
    }
}
