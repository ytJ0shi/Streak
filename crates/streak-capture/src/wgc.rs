//! Windows Graphics Capture of one monitor on OUR device (`windows-capture` cannot take an external device).
use crate::monitors::MonitorInfo;
use anyhow::{Context, Result};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{IInspectable, Interface};

struct Latest {
    _frame: Direct3D11CaptureFrame, // keeps the WGC pool buffer alive while the texture is in use
    tex: ID3D11Texture2D,
    fresh: bool,
}

#[derive(Default)]
pub(crate) struct WgcCounters {
    pub arrived: AtomicU64,
    /// Captured frames replaced before the pacing clock consumed them.
    pub superseded: AtomicU64,
}

/// Latest captured texture (+ whether it is new since the previous call to [`Wgc::take`]).
pub(crate) struct Taken {
    pub tex: ID3D11Texture2D,
    pub fresh: bool,
}

pub(crate) struct Wgc {
    slot: Arc<Mutex<Option<Latest>>>,
    pub counters: Arc<WgcCounters>,
    /// Set when the capture item closes (monitor unplugged, mode change that invalidates the item, ...).
    pub closed: Arc<AtomicBool>,
    pub border_disabled: bool,
    pub size: (u32, u32),
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    d3d_dev: IDirect3DDevice,
}

// SAFETY: the pool/session/device are agile (free-threaded) WinRT objects; they are only moved between
// threads, never used concurrently except through their own thread-safe methods.
unsafe impl Send for Wgc {}

impl Wgc {
    pub fn start(
        device: &ID3D11Device,
        monitor: &MonitorInfo,
        cursor: bool,
        border: bool,
    ) -> Result<Self> {
        // SAFETY: WinRT/DXGI interop calls with valid interface pointers.
        unsafe {
            let dxgi: IDXGIDevice = device.cast()?;
            let d3d_dev: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let interop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop
                .CreateForMonitor(monitor.hmonitor())
                .context("CreateForMonitor")?;
            let sz = item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &d3d_dev,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                4,
                sz,
            )
            .context("CreateFreeThreaded")?;
            let slot: Arc<Mutex<Option<Latest>>> = Arc::new(Mutex::new(None));
            let counters = Arc::new(WgcCounters::default());
            let closed = Arc::new(AtomicBool::new(false));
            {
                let slot = slot.clone();
                let counters = counters.clone();
                pool.FrameArrived(
                    &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
                        move |p, _| {
                            let Some(p) = p.as_ref() else { return Ok(()) };
                            let frame = p.TryGetNextFrame()?;
                            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
                            let tex: ID3D11Texture2D = access.GetInterface()?;
                            counters.arrived.fetch_add(1, Ordering::Relaxed);
                            // A poisoned lock only means another callback panicked; the data is still a valid Option.
                            let mut g = slot.lock().unwrap_or_else(|e| e.into_inner());
                            if matches!(&*g, Some(l) if l.fresh) {
                                counters.superseded.fetch_add(1, Ordering::Relaxed);
                            }
                            *g = Some(Latest {
                                _frame: frame,
                                tex,
                                fresh: true,
                            });
                            Ok(())
                        },
                    ),
                )?;
            }
            {
                let closed = closed.clone();
                item.Closed(
                    &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                        closed.store(true, Ordering::Release);
                        Ok(())
                    }),
                )?;
            }
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsCursorCaptureEnabled(cursor);
            let mut border_disabled = false;
            if !border {
                border_disabled = session.SetIsBorderRequired(false).is_ok();
                if !border_disabled {
                    tracing::warn!("could not disable the WGC capture border");
                }
            }
            // Win11 24H2+: lift the default capture rate cap (best effort, ignored on older builds).
            let _ = session.SetMinUpdateInterval(std::time::Duration::from_millis(1).into());
            session.StartCapture().context("StartCapture")?;
            Ok(Self {
                slot,
                counters,
                closed,
                border_disabled,
                size: (sz.Width.max(0) as u32, sz.Height.max(0) as u32),
                pool,
                session,
                d3d_dev,
            })
        }
    }

    /// Latest texture, if any frame has arrived yet.
    pub fn take(&self) -> Option<Taken> {
        let mut g = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let l = g.as_mut()?;
        let fresh = std::mem::replace(&mut l.fresh, false);
        Some(Taken {
            tex: l.tex.clone(),
            fresh,
        })
    }

    /// Resize the frame pool after the monitor's resolution changed.
    pub fn recreate(&mut self, size: (u32, u32)) -> Result<()> {
        let sz = windows::Graphics::SizeInt32 {
            Width: size.0 as i32,
            Height: size.1 as i32,
        };
        self.pool
            .Recreate(
                &self.d3d_dev,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                4,
                sz,
            )
            .context("Recreate frame pool")?;
        self.size = size;
        Ok(())
    }
}

impl Drop for Wgc {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
