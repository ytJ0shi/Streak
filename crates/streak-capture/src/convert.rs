//! GPU BGRA -> NV12 (+ optional scale) with `ID3D11VideoProcessor`.
use anyhow::{Context, Result, anyhow};
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_RATIONAL;
use windows::core::Interface;

/// Upper bound for cached views before the caches are flushed (pool textures are recycled, so this
/// is only a safety net).
const MAX_CACHED_VIEWS: usize = 64;

pub(crate) struct Converter {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    en: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    in_views: HashMap<usize, ID3D11VideoProcessorInputView>,
    out_views: HashMap<(usize, u32), ID3D11VideoProcessorOutputView>,
}

impl Converter {
    /// `src`/`dst` are pixel sizes; output is BT.709 limited range, input is treated as full-range RGB.
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src: (u32, u32),
        dst: (u32, u32),
        fps: u32,
    ) -> Result<Self> {
        // SAFETY: D3D11 video COM calls with valid descriptors; objects are reference counted.
        unsafe {
            let vdev: ID3D11VideoDevice = device
                .cast()
                .context("ID3D11VideoDevice (no VIDEO_SUPPORT?)")?;
            let vctx: ID3D11VideoContext = context.cast()?;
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
            let en = vdev
                .CreateVideoProcessorEnumerator(&desc)
                .context("CreateVideoProcessorEnumerator")?;
            let vp = vdev
                .CreateVideoProcessor(&en, 0)
                .context("CreateVideoProcessor")?;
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
            // Bitfield: bit2 = YCbCr_Matrix (1 = BT.709), bit4 = Nominal_Range (1 = 16-235). Input: RGB full range (0).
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

    /// Convert `src` (BGRA) into slice `dst_index` of `dst` (NV12).
    pub fn convert(
        &mut self,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        dst_index: u32,
    ) -> Result<()> {
        if self.in_views.len() > MAX_CACHED_VIEWS {
            self.in_views.clear();
        }
        if self.out_views.len() > MAX_CACHED_VIEWS {
            self.out_views.clear();
        }
        // SAFETY: views are created from live textures and cached together with a ref to them, so the
        // raw-pointer cache keys cannot be recycled while an entry exists.
        unsafe {
            let sk = src.as_raw() as usize;
            if !self.in_views.contains_key(&sk) {
                let mut d = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                d.Anonymous.Texture2D = D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                };
                let mut v = None;
                self.vdev
                    .CreateVideoProcessorInputView(src, &self.en, &d, Some(&mut v))
                    .context("CreateVideoProcessorInputView")?;
                self.in_views
                    .insert(sk, v.ok_or_else(|| anyhow!("no input view"))?);
            }
            let dk = (dst.as_raw() as usize, dst_index);
            if !self.out_views.contains_key(&dk) {
                let mut d = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
                    ..Default::default()
                };
                d.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_VPOV {
                    MipSlice: 0,
                    FirstArraySlice: dst_index,
                    ArraySize: 1,
                };
                let mut v = None;
                self.vdev
                    .CreateVideoProcessorOutputView(dst, &self.en, &d, Some(&mut v))
                    .context("CreateVideoProcessorOutputView")?;
                self.out_views
                    .insert(dk, v.ok_or_else(|| anyhow!("no output view"))?);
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
            // pInputSurface is ManuallyDrop in the FFI struct; release our clone explicitly.
            ManuallyDrop::drop(&mut stream.pInputSurface);
            r.context("VideoProcessorBlt")?;
            Ok(())
        }
    }
}
