//! GPU probe: copies only the elimination-counter ROI of a frame into a small staging texture and
//! reads that back (a few KB, a few Hz). Full frames are never read back. The readback is
//! non-blocking and double-buffered: each call maps the copy issued by the *previous* call.
use super::{HudLayout, read_elim_counter};
use crate::GpuContext;
use anyhow::{Context, Result};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
use windows::core::Interface;

/// Result of one probe call: the counter value read from the frame passed to an earlier call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HudSample {
    /// Counter value, `None` when no counter was readable in that frame.
    pub value: Option<u32>,
    /// Timestamp the caller gave for the frame this value was read from.
    pub ts_us: i64,
}

struct Staging {
    w: u32,
    h: u32,
    layout: HudLayout,
    slots: [ID3D11Texture2D; 2],
    /// Slot the next copy goes to.
    cur: usize,
    /// Copy waiting to be read: (slot, frame timestamp).
    pending: Option<(usize, i64)>,
}

pub struct HudProbe {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    mt: Option<ID3D11Multithread>,
    hud_scale: f32,
    staging: Option<Staging>,
}

impl HudProbe {
    pub fn new(gpu: &GpuContext) -> Self {
        Self {
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            mt: gpu.device.cast().ok(),
            hud_scale: 1.0,
            staging: None,
        }
    }

    /// Fortnite HUD Scale setting as a factor (1.0 = default).
    pub fn set_hud_scale(&mut self, scale: f32) {
        if (scale - self.hud_scale).abs() > f32::EPSILON {
            self.hud_scale = scale;
            self.staging = None;
        }
    }

    /// Drops any copy still waiting to be read (call when sampling resumes after a pause).
    pub fn reset(&mut self) {
        if let Some(s) = &mut self.staging {
            s.pending = None;
        }
    }

    /// Issues a copy of the counter ROI of `frame` (captured at `ts_us`) and returns the result of the
    /// copy issued by the previous call. Never blocks: `Ok(None)` means no result is available yet
    /// (first call, or the GPU has not finished the previous copy; then no new copy is issued either).
    pub fn sample(&mut self, frame: &ID3D11Texture2D, ts_us: i64) -> Result<Option<HudSample>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid out-pointer.
        unsafe { frame.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Ok(None);
        }
        let stale = !matches!(&self.staging, Some(s) if s.w == desc.Width && s.h == desc.Height);
        if stale {
            let layout = HudLayout::new(desc.Width, desc.Height, self.hud_scale);
            let sdesc = D3D11_TEXTURE2D_DESC {
                Width: layout.roi.w,
                Height: layout.roi.h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let make = || -> Result<ID3D11Texture2D> {
                let mut tex = None;
                // SAFETY: valid descriptor and out-pointer.
                unsafe { self.device.CreateTexture2D(&sdesc, None, Some(&mut tex)) }
                    .context("create HUD staging texture")?;
                tex.context("no staging texture")
            };
            let slots = [make()?, make()?];
            self.staging = Some(Staging {
                w: desc.Width,
                h: desc.Height,
                layout,
                slots,
                cur: 0,
                pending: None,
            });
        }
        let st = self.staging.as_mut().unwrap();
        let roi = st.layout.roi;
        let src_box = D3D11_BOX {
            left: roi.x,
            top: roi.y,
            front: 0,
            right: roi.x + roi.w,
            bottom: roi.y + roi.h,
            back: 1,
        };
        if let Some(mt) = &self.mt {
            // SAFETY: Enter/Leave pair around the copy+map sequence on the shared immediate context.
            unsafe { mt.Enter() };
        }
        let result = (|| -> Result<Option<HudSample>> {
            let mut out = None;
            if let Some((slot, pts)) = st.pending {
                let tex = &st.slots[slot];
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                // SAFETY: the texture belongs to `self.device`; DO_NOT_WAIT never blocks.
                let r = unsafe {
                    self.context.Map(
                        tex,
                        0,
                        D3D11_MAP_READ,
                        D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                        Some(&mut mapped),
                    )
                };
                match r {
                    Ok(()) => {
                        let len =
                            mapped.RowPitch as usize * (roi.h as usize - 1) + roi.w as usize * 4;
                        // SAFETY: mapped region covers `len` bytes; only read while mapped.
                        let bytes =
                            unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, len) };
                        let value = read_elim_counter(bytes, roi.w, roi.h, mapped.RowPitch);
                        // SAFETY: matches the Map above.
                        unsafe { self.context.Unmap(tex, 0) };
                        st.pending = None;
                        out = Some(HudSample { value, ts_us: pts });
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(None),
                    Err(e) => {
                        st.pending = None;
                        return Err(e).context("map HUD staging texture");
                    }
                }
            }
            let dst = &st.slots[st.cur];
            // SAFETY: both resources belong to `self.device`; the box lies inside the frame (clamped
            // in HudLayout).
            unsafe {
                self.context
                    .CopySubresourceRegion(dst, 0, 0, 0, 0, frame, 0, Some(&src_box));
            }
            st.pending = Some((st.cur, ts_us));
            st.cur ^= 1;
            Ok(out)
        })();
        if let Some(mt) = &self.mt {
            // SAFETY: matches the Enter above.
            unsafe { mt.Leave() };
        }
        result
    }
}
