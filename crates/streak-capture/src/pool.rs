//! NV12 output surfaces: the hand-off between capture/conversion and the consumer (encoder).
use anyhow::{Context, Result};
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;

/// A writable NV12 texture slice. `lease` keeps the underlying pool entry alive and returns it to the
/// pool when dropped (for the encoder's pool it is the `AVFrame`).
pub struct Surface {
    pub texture: ID3D11Texture2D,
    pub array_index: u32,
    pub lease: Box<dyn Any + Send>,
}

/// Source of NV12 render-target surfaces. Implemented by the encoder (FFmpeg D3D11VA frame pool) so that
/// capture converts straight into encoder-owned textures, and by [`Nv12Pool`] for standalone use.
pub trait SurfacePool: Send {
    /// Next free surface, or `None` when the consumer is saturated (the frame is then dropped).
    fn acquire(&mut self) -> Option<Surface>;
}

/// One paced NV12 frame on the capture device.
pub struct Nv12Frame {
    pub texture: ID3D11Texture2D,
    /// Slice of `texture` that holds the frame (0 for non-array textures).
    pub array_index: u32,
    /// Tick time on the shared QPC timeline in microseconds (see [`crate::clock::now_us`]).
    pub ts_us: i64,
    /// Constant-fps tick number since capture start. Gaps mean dropped ticks.
    pub index: u64,
    pub width: u32,
    pub height: u32,
    lease: Box<dyn Any + Send>,
}

impl Nv12Frame {
    pub(crate) fn new(s: Surface, ts_us: i64, index: u64, width: u32, height: u32) -> Self {
        Self {
            texture: s.texture,
            array_index: s.array_index,
            ts_us,
            index,
            width,
            height,
            lease: s.lease,
        }
    }
    /// Take the pool lease (e.g. the encoder downcasts it back to its `AVFrame`).
    pub fn into_lease(self) -> Box<dyn Any + Send> {
        self.lease
    }
}

struct Slot {
    texture: ID3D11Texture2D,
    busy: Arc<AtomicBool>,
}

struct SlotLease(Arc<AtomicBool>);
impl Drop for SlotLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Fixed ring of NV12 textures. Used by `CaptureSession::start` when no encoder pool is supplied.
pub struct Nv12Pool {
    slots: Vec<Slot>,
}

impl Nv12Pool {
    pub fn new(device: &ID3D11Device, width: u32, height: u32, count: usize) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..Default::default()
        };
        let mut slots = Vec::with_capacity(count);
        for _ in 0..count {
            let mut tex = None;
            // SAFETY: valid desc and out pointer.
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
                .context("CreateTexture2D NV12")?;
            slots.push(Slot {
                texture: tex.context("no texture returned")?,
                busy: Arc::new(AtomicBool::new(false)),
            });
        }
        Ok(Self { slots })
    }
}

impl SurfacePool for Nv12Pool {
    fn acquire(&mut self) -> Option<Surface> {
        let s = self
            .slots
            .iter()
            .find(|s| !s.busy.swap(true, Ordering::AcqRel))?;
        Some(Surface {
            texture: s.texture.clone(),
            array_index: 0,
            lease: Box::new(SlotLease(s.busy.clone())),
        })
    }
}
