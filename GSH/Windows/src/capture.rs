use anyhow::{anyhow, ensure, Result};
use std::sync::mpsc::Sender;
use windows::{
    core::{factory, IInspectable, Interface},
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Graphics::Direct3D11::ID3D11Texture2D,
        System::WinRT::{
            Direct3D11::IDirect3DDxgiInterfaceAccess,
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
};

use crate::{
    desktop::{hwnd, monitor, Source},
    gpu::Size,
    Message,
};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

pub struct Capture {
    item: GraphicsCaptureItem,
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    device: IDirect3DDevice,
    size: SizeInt32,
    events: Sender<Message>,
}

pub enum Frame {
    Empty,
    Resize,
    Ready(Direct3D11CaptureFrame, ID3D11Texture2D, Size),
}

impl Capture {
    fn create_pool(
        item: &GraphicsCaptureItem,
        device: &IDirect3DDevice,
        size: SizeInt32,
        events: Sender<Message>,
    ) -> Result<(Direct3D11CaptureFramePool, GraphicsCaptureSession)> {
        validate(size)?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(device, FORMAT, 2, size)?;
        let session = pool.CreateCaptureSession(item)?;
        session.SetIsCursorCaptureEnabled(false)?;
        pool.FrameArrived(
            &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                let _ = events.send(Message::Frame);
                Ok(())
            }),
        )?;
        session.StartCapture()?;
        Ok((pool, session))
    }

    pub fn start(source: Source, device: &IDirect3DDevice, tx: Sender<Message>) -> Result<Self> {
        let supported = GraphicsCaptureSession::IsSupported()
            .map_err(|_| anyhow!("capture_unavailable"))?;
        ensure!(supported, "capture_unavailable");
        let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()?;
        let item: GraphicsCaptureItem = unsafe {
            match source {
                Source::Window(w) => interop.CreateForWindow(hwnd(w.id))?,
                Source::Display(id) => interop.CreateForMonitor(monitor(id))?,
            }
        };
        let size = item.Size()?;
        let events = tx.clone();
        item.Closed(
            &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                let _ = tx.send(Message::Closed);
                Ok(())
            }),
        )?;
        let (pool, session) = Self::create_pool(&item, device, size, events.clone())?;
        Ok(Self {
            item,
            session,
            pool,
            device: device.clone(),
            size,
            events,
        })
    }

    pub fn frame(&mut self) -> Result<Frame> {
        let frame = match self.pool.TryGetNextFrame() {
            Ok(f) => f,
            // The runtime returns a null frame if the pool was drained on resize.
            Err(e) if e.code().is_ok() => return Ok(Frame::Empty),
            Err(e) => return Err(e.into()),
        };
        let size = frame.ContentSize()?;
        if size.Width < 1 || size.Height < 1 {
            frame.Close()?;
            return Ok(Frame::Resize);
        }
        // A static window can deliver exactly one frame at its new size.
        // If it fits, use the valid top-left content immediately. Only a
        // growing surface can be truncated and needs a new first frame.
        if size.Width > self.size.Width || size.Height > self.size.Height {
            frame.Close()?;
            self.session.Close()?;
            self.pool.Close()?;
            (self.pool, self.session) =
                Self::create_pool(&self.item, &self.device, size, self.events.clone())?;
            self.size = size;
            return Ok(Frame::Resize);
        }
        let surface: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture = unsafe { surface.GetInterface()? };
        Ok(Frame::Ready(
            frame,
            texture,
            [size.Width as u32, size.Height as u32],
        ))
    }
}

fn validate(size: SizeInt32) -> Result<()> {
    ensure!(
        size.Width > 0
            && size.Height > 0
            && i64::from(size.Width) * i64::from(size.Height) <= 33_554_432,
        "invalid_capture_size"
    );
    Ok(())
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
