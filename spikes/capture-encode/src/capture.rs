//! Windows Graphics Capture of a monitor on OUR D3D11 device (the `windows-capture` crate cannot
//! take an external device, so we use the `windows` crate directly).
use crate::d3d::Gpu;
use anyhow::{Context, Result};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{IInspectable, Interface};

pub struct Latest {
    pub frame: Direct3D11CaptureFrame, // keeps the pool buffer alive while we use it
    pub tex: ID3D11Texture2D,
    pub fresh: bool,
}

#[derive(Default)]
pub struct CaptureStats {
    pub arrived: AtomicU64,
    /// captured frames replaced before the pacing clock consumed them
    pub superseded: AtomicU64,
}

pub struct Capture {
    pub slot: Arc<Mutex<Option<Latest>>>,
    pub stats: Arc<CaptureStats>,
    pub border_disabled: bool,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
}

impl Capture {
    pub fn start(gpu: &Gpu, cursor: bool, border: bool) -> Result<Self> {
        unsafe {
            let dxgi: IDXGIDevice = gpu.device.cast()?;
            let d3d_dev: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let interop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop
                .CreateForMonitor(gpu.monitor)
                .context("CreateForMonitor")?;
            let size = item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &d3d_dev,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                4,
                size,
            )?;
            let slot: Arc<Mutex<Option<Latest>>> = Arc::new(Mutex::new(None));
            let stats = Arc::new(CaptureStats::default());
            {
                let slot = slot.clone();
                let stats = stats.clone();
                pool.FrameArrived(
                    &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
                        move |p, _| {
                            let Some(p) = p.as_ref() else { return Ok(()) };
                            let frame = p.TryGetNextFrame()?;
                            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
                            let tex: ID3D11Texture2D = access.GetInterface()?;
                            stats.arrived.fetch_add(1, Ordering::Relaxed);
                            let mut g = slot.lock().unwrap();
                            if matches!(&*g, Some(l) if l.fresh) {
                                stats.superseded.fetch_add(1, Ordering::Relaxed);
                            }
                            *g = Some(Latest {
                                frame,
                                tex,
                                fresh: true,
                            });
                            Ok(())
                        },
                    ),
                )?;
            }
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsCursorCaptureEnabled(cursor);
            let mut border_disabled = false;
            if !border {
                border_disabled = session.SetIsBorderRequired(false).is_ok();
            }
            // Win11 24H2+: remove the default capture rate cap (request ~1000 Hz max)
            let _ = session.SetMinUpdateInterval(std::time::Duration::from_millis(1).into());
            session.StartCapture()?;
            Ok(Self {
                slot,
                stats,
                border_disabled,
                pool,
                session,
            })
        }
    }

    /// Latest texture (+ whether it is new since the last call).
    pub fn take(&self) -> Option<(Direct3D11CaptureFrame, ID3D11Texture2D, bool)> {
        let mut g = self.slot.lock().unwrap();
        let l = g.as_mut()?;
        let fresh = l.fresh;
        l.fresh = false;
        Some((l.frame.clone(), l.tex.clone(), fresh))
    }

    pub fn stop(&self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
