//! Shared D3D11 device + GPU BGRA->NV12 (+scale) conversion via ID3D11VideoProcessor.
use anyhow::{Context, Result, anyhow};
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::core::Interface;

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub monitor: HMONITOR,
    pub adapter_name: String,
    pub monitor_size: (u32, u32),
}

/// Create THE one D3D11 device (BGRA + VIDEO support) on the adapter that drives the primary monitor.
pub fn create_gpu() -> Result<Gpu> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let d = output.GetDesc()?;
                let r = d.DesktopCoordinates;
                if !(r.left == 0 && r.top == 0) {
                    continue; // primary monitor sits at the desktop origin
                }
                let adesc = adapter.GetDesc1()?;
                let name = String::from_utf16_lossy(&adesc.Description)
                    .trim_end_matches('\0')
                    .to_string();
                let mut device = None;
                let mut context = None;
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .context("D3D11CreateDevice")?;
                let device = device.ok_or_else(|| anyhow!("no device"))?;
                let mt: ID3D11Multithread = device.cast()?;
                let _ = mt.SetMultithreadProtected(true);
                return Ok(Gpu {
                    device,
                    context: context.ok_or_else(|| anyhow!("no context"))?,
                    monitor: d.Monitor,
                    adapter_name: name,
                    monitor_size: ((r.right - r.left) as u32, (r.bottom - r.top) as u32),
                });
            }
        }
    }
    Err(anyhow!("primary monitor not found"))
}

/// BGRA (WGC texture) -> NV12 (FFmpeg pool texture slice), scaling in the same pass.
pub struct Converter {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    en: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    in_views: HashMap<usize, ID3D11VideoProcessorInputView>,
    out_views: HashMap<(usize, u32), ID3D11VideoProcessorOutputView>,
}

impl Converter {
    pub fn new(gpu: &Gpu, src: (u32, u32), dst: (u32, u32), fps: u32) -> Result<Self> {
        unsafe {
            let vdev: ID3D11VideoDevice = gpu.device.cast()?;
            let vctx: ID3D11VideoContext = gpu.context.cast()?;
            let rate = DXGI_RATIONAL {
                Numerator: fps,
                Denominator: 1,
            };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: src.0,
                InputHeight: src.1,
                OutputFrameRate: rate,
                OutputWidth: dst.0,
                OutputHeight: dst.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let en = vdev.CreateVideoProcessorEnumerator(&desc)?;
            let vp = vdev.CreateVideoProcessor(&en, 0)?;
            let sr = RECT {
                left: 0,
                top: 0,
                right: src.0 as i32,
                bottom: src.1 as i32,
            };
            let dr = RECT {
                left: 0,
                top: 0,
                right: dst.0 as i32,
                bottom: dst.1 as i32,
            };
            vctx.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&sr));
            vctx.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&dr));
            vctx.VideoProcessorSetOutputTargetRect(&vp, true, Some(&dr));
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            // Input: full-range RGB. Output: BT.709, limited (16-235) range.
            let in_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | (1 << 4),
            };
            vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &in_cs);
            vctx.VideoProcessorSetOutputColorSpace(&vp, &out_cs);
            Ok(Self {
                vdev,
                vctx,
                en,
                vp,
                in_views: HashMap::new(),
                out_views: HashMap::new(),
            })
        }
    }

    pub fn convert(
        &mut self,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        dst_index: u32,
    ) -> Result<()> {
        unsafe {
            let sk = src.as_raw() as usize;
            if !self.in_views.contains_key(&sk) {
                let mut d = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC::default();
                d.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
                d.Anonymous.Texture2D = D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                };
                let mut v = None;
                self.vdev
                    .CreateVideoProcessorInputView(src, &self.en, &d, Some(&mut v))?;
                self.in_views
                    .insert(sk, v.ok_or_else(|| anyhow!("in view"))?);
            }
            let dk = (dst.as_raw() as usize, dst_index);
            if !self.out_views.contains_key(&dk) {
                let mut d = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC::default();
                d.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2DARRAY;
                d.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_VPOV {
                    MipSlice: 0,
                    FirstArraySlice: dst_index,
                    ArraySize: 1,
                };
                let mut v = None;
                self.vdev
                    .CreateVideoProcessorOutputView(dst, &self.en, &d, Some(&mut v))?;
                self.out_views
                    .insert(dk, v.ok_or_else(|| anyhow!("out view"))?);
            }
            let in_view = self.in_views[&sk].clone();
            let out_view = &self.out_views[&dk];
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(in_view)),
                ..Default::default()
            };
            let r =
                self.vctx
                    .VideoProcessorBlt(&self.vp, out_view, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            r?;
            Ok(())
        }
    }
}
