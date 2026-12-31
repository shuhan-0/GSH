pub(crate) mod video;

use anyhow::{bail, ensure, Result};
use std::{rc::Rc, slice};
use windows::{
    core::{s, Interface, PCSTR},
    Graphics::DirectX::Direct3D11::IDirect3DDevice,
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::{Fxc::D3DCompile, *},
            Direct3D11::*,
            Dxgi::{Common::*, IDXGIDevice},
        },
        System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice,
    },
};

pub type Rect = [u32; 4]; // left, top, width, height
pub type Size = [u32; 2];
pub struct Surface {
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    pub size: Size,
}
pub struct Change {
    pub surface: Rc<Surface>,
    pub pixels: Rect,
    pub hits: u32,
}

pub struct Gpu {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    pub capture_device: IDirect3DDevice,
    shader: ID3D11ComputeShader,
    params: ID3D11Buffer,
    result: ID3D11Buffer,
    view: ID3D11UnorderedAccessView,
    read: ID3D11Buffer,
    spare: Option<Rc<Surface>>,
}

fn description([w, h]: Size, staging: bool) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: if staging {
            D3D11_USAGE_STAGING
        } else {
            D3D11_USAGE_DEFAULT
        },
        BindFlags: if staging {
            0
        } else {
            D3D11_BIND_SHADER_RESOURCE.0 as u32
        },
        CPUAccessFlags: if staging {
            D3D11_CPU_ACCESS_READ.0 as u32
        } else {
            0
        },
        ..Default::default()
    }
}

impl Gpu {
    fn bytecode(code: &[u8], entry: PCSTR) -> Result<ID3DBlob> {
        unsafe {
            let (mut blob, mut errors) = (None, None);
            if let Err(e) = D3DCompile(
                code.as_ptr().cast(),
                code.len(),
                PCSTR::null(),
                None,
                None,
                entry,
                s!("cs_5_0"),
                0,
                0,
                &mut blob,
                Some(&mut errors),
            ) {
                if let Some(log) = errors {
                    eprintln!(
                        "{}",
                        String::from_utf8_lossy(slice::from_raw_parts(
                            log.GetBufferPointer().cast(),
                            log.GetBufferSize()
                        ))
                    );
                }
                bail!("shader_compile_failed {e}");
            }
            Ok(blob.unwrap())
        }
    }

    fn compute_shader(
        dev: &ID3D11Device,
        code: &[u8],
        entry: PCSTR,
    ) -> Result<ID3D11ComputeShader> {
        let blob = Self::bytecode(code, entry)?;
        let mut shader = None;
        unsafe {
            dev.CreateComputeShader(
                slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()),
                None,
                Some(&mut shader),
            )?;
            Ok(shader.unwrap())
        }
    }

    fn buffer(dev: &ID3D11Device, d: D3D11_BUFFER_DESC) -> Result<ID3D11Buffer> {
        let mut b = None;
        unsafe {
            dev.CreateBuffer(&d, None, Some(&mut b))?;
        }
        Ok(b.unwrap())
    }

    // All immediate-context operations, frame acquisition and texture lifetimes
    // belong to the same thread. Encoding uses owned CPU memory on another thread.
    pub fn new() -> Result<Self> {
        unsafe {
            let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )?;
            let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
            let capture_device =
                CreateDirect3D11DeviceFromDXGIDevice(&dev.cast::<IDXGIDevice>()?)?.cast()?;
            let shader = Self::compute_shader(&dev, include_bytes!("compare.hlsl"), s!("compare"))?;
            let buffer = |d| Self::buffer(&dev, d);
            let params = buffer(D3D11_BUFFER_DESC {
                ByteWidth: 11 * 16,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            })?;
            let result = buffer(D3D11_BUFFER_DESC {
                ByteWidth: 20,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: 4,
                ..Default::default()
            })?;
            let read = buffer(D3D11_BUFFER_DESC {
                ByteWidth: 20,
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            })?;
            let mut view = None;
            dev.CreateUnorderedAccessView(&result, None, Some(&mut view))?;
            Ok(Self {
                dev,
                ctx,
                capture_device,
                shader,
                params,
                result,
                view: view.unwrap(),
                read,
                spare: None,
            })
        }
    }

    fn texture(&self, size: Size, staging: bool) -> Result<ID3D11Texture2D> {
        ensure!(
            size[0] > 0 && size[1] > 0 && size[0] as u64 * size[1] as u64 <= 33_554_432,
            "invalid_capture_size"
        );
        let mut tex = None;
        unsafe {
            self.dev
                .CreateTexture2D(&description(size, staging), None, Some(&mut tex))?;
        }
        Ok(tex.unwrap())
    }

    /// Keep the version handed to the client alive until its next status query.
    /// A pinned surface is never recycled into the next capture buffer.
    pub fn compare(
        &mut self,
        src: &ID3D11Texture2D,
        size: Size,
        old: Option<&Rc<Surface>>,
        regions: &[(Rect, u32)],
    ) -> Result<Option<Change>> {
        let [w, h] = size;
        unsafe {
            let current = match self.spare.take() {
                Some(s) if s.size == size && Rc::strong_count(&s) == 1 => s,
                _ => {
                    let texture = self.texture(size, false)?;
                    let mut view = None;
                    self.dev
                        .CreateShaderResourceView(&texture, None, Some(&mut view))?;
                    Rc::new(Surface {
                        texture,
                        view: view.unwrap(),
                        size,
                    })
                }
            };
            let area = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: w,
                bottom: h,
                back: 1,
            };
            self.ctx
                .CopySubresourceRegion(&current.texture, 0, 0, 0, 0, src, 0, Some(&area));
            let Some(old) = old.filter(|s| s.size == size) else {
                return Ok(Some(Change {
                    surface: current,
                    pixels: [0, 0, w, h],
                    hits: 0,
                }));
            };
            let mut params = [[0u32; 4]; 11];
            params[0] = [w, h, regions.len() as u32, 0];
            for (i, &([x, y, a, b], threshold)) in regions.iter().enumerate() {
                params[i + 1] = [x, y, x + a, y + b];
                params[9 + i / 4][i % 4] = threshold;
            }
            let c = &self.ctx;
            c.UpdateSubresource(&self.params, 0, None, params.as_ptr().cast(), 0, 0);
            c.ClearUnorderedAccessViewUint(&self.view, &[0; 4]);
            c.CSSetShader(&self.shader, None);
            c.CSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            c.CSSetUnorderedAccessViews(0, 1, Some(&Some(self.view.clone())), None);
            c.CSSetShaderResources(
                0,
                Some(&[Some(current.view.clone()), Some(old.view.clone())]),
            );
            c.Dispatch(w.div_ceil(16), h.div_ceil(16), 1);
            c.CSSetShaderResources(0, Some(&[None, None]));
            c.CSSetUnorderedAccessViews(0, 1, Some(&None), None);
            c.CopyResource(&self.read, &self.result);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            c.Map(&self.read, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let [l, t, r, b, hits] = mapped.pData.cast::<[u32; 5]>().read_unaligned();
            c.Unmap(&self.read, 0);
            if r == 0 {
                self.spare = Some(current);
                return Ok(None);
            }
            self.spare = Some(old.clone());
            let (x, y) = (w - l, h - t);
            Ok(Some(Change {
                surface: current,
                pixels: [x, y, r - x, b - y],
                hits,
            }))
        }
    }

    pub fn read(&self, src: &Surface, [x, y, w, h]: Rect) -> Result<Vec<u8>> {
        ensure!(x + w <= src.size[0] && y + h <= src.size[1], "invalid_rect");
        let tex = self.texture([w, h], true)?;
        let area = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + w,
            bottom: y + h,
            back: 1,
        };
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        unsafe {
            self.ctx
                .CopySubresourceRegion(&tex, 0, 0, 0, 0, &src.texture, 0, Some(&area));
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&tex, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            for row in 0..h {
                let bytes = map
                    .pData
                    .cast::<u8>()
                    .add(row as usize * map.RowPitch as usize);
                data.extend_from_slice(slice::from_raw_parts(bytes, w as usize * 4));
            }
            self.ctx.Unmap(&tex, 0);
        }
        Ok(data)
    }
}
