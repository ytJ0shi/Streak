//! FFmpeg (rsmpeg) AMF encoder fed with D3D11 NV12 textures through an AVHWDeviceContext that wraps OUR device.
use anyhow::{Context, Result, anyhow, bail};
use rsmpeg::avcodec::{AVCodec, AVCodecContext};
use rsmpeg::avformat::AVFormatContextOutput;
use rsmpeg::avutil::{AVDictionary, AVFrame, AVHWDeviceContext, AVHWFramesContext};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use std::ffi::{CString, c_void};
use std::sync::mpsc::Receiver;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, ID3D11Device,
};
use windows::core::Interface;

/// Mirrors AVD3D11VADeviceContext (libavutil/hwcontext_d3d11va.h, FFmpeg 8.1); rusty_ffmpeg doesn't bind it.
#[repr(C)]
struct D3d11vaDeviceContext {
    device: *mut c_void,
    device_context: *mut c_void,
    video_device: *mut c_void,
    video_context: *mut c_void,
    lock: *mut c_void,
    unlock: *mut c_void,
    lock_ctx: *mut c_void,
    bind_flags: u32,
    misc_flags: u32,
}
/// Mirrors AVD3D11VAFramesContext.
#[repr(C)]
struct D3d11vaFramesContext {
    texture: *mut c_void,
    bind_flags: u32,
    misc_flags: u32,
    texture_infos: *mut c_void,
}

pub struct EncConfig {
    pub codec: String,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub bitrate: i64,
    pub rc: String,
    pub quality: String,
    pub usage: String,
    pub out_path: String,
}

pub struct Encoder {
    pub frames: AVHWFramesContext,
    ctx: AVCodecContext,
    out: AVFormatContextOutput,
}

pub struct EncResult {
    pub packets: u64,
    pub bytes: u64,
    pub keyframes: u64,
}

/// Frames carry refcounted D3D11 texture slices; moving them to the encoder thread is fine.
pub struct SendFrame(pub AVFrame);
unsafe impl Send for SendFrame {}
struct SendEnc(Encoder);
unsafe impl Send for SendEnc {}

impl Encoder {
    pub fn new(device: &ID3D11Device, c: &EncConfig) -> Result<Self> {
        unsafe {
            // 1. AVHWDeviceContext (D3D11VA) wrapping our device
            let mut dev = AVHWDeviceContext::alloc(ffi::AV_HWDEVICE_TYPE_D3D11VA);
            let dctx = dev.data as *mut ffi::AVHWDeviceContext;
            let hw = (*dctx).hwctx as *mut D3d11vaDeviceContext;
            (*hw).device = device.clone().into_raw(); // ref owned by FFmpeg, released on free
            dev.init().context("av_hwdevice_ctx_init")?;

            // 2. AVHWFramesContext (NV12 textures, array pool)
            let mut frames = dev.hwframe_ctx_alloc();
            {
                let d = frames.data();
                d.format = ffi::AV_PIX_FMT_D3D11;
                d.sw_format = ffi::AV_PIX_FMT_NV12;
                d.width = c.width;
                d.height = c.height;
                d.initial_pool_size = 0; // 0 = dynamic pool of single textures (array NV12 textures fail with E_INVALIDARG here)
                let fh = d.hwctx as *mut D3d11vaFramesContext;
                (*fh).bind_flags =
                    (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
            }
            frames.init().context("av_hwframe_ctx_init")?;

            // 3. encoder
            let codec = AVCodec::find_encoder_by_name(&CString::new(c.codec.clone())?)
                .ok_or_else(|| anyhow!("encoder {} not found", c.codec))?;
            let mut ctx = AVCodecContext::new(&codec);
            let p = ctx.as_mut_ptr();
            (*p).width = c.width;
            (*p).height = c.height;
            (*p).pix_fmt = ffi::AV_PIX_FMT_D3D11;
            (*p).time_base = ffi::AVRational { num: 1, den: c.fps };
            (*p).framerate = ffi::AVRational { num: c.fps, den: 1 };
            (*p).gop_size = c.fps * 2;
            (*p).max_b_frames = 0;
            (*p).bit_rate = c.bitrate;
            (*p).rc_max_rate = c.bitrate * 3 / 2;
            (*p).rc_buffer_size = (c.bitrate * 2) as i32;
            (*p).color_range = ffi::AVCOL_RANGE_MPEG;
            (*p).colorspace = ffi::AVCOL_SPC_BT709;
            (*p).color_primaries = ffi::AVCOL_PRI_BT709;
            (*p).color_trc = ffi::AVCOL_TRC_BT709;
            (*p).flags |= ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
            ctx.set_hw_frames_ctx(frames.clone());
            let mut opts = AVDictionary::new(c"usage", &CString::new(c.usage.clone())?, 0)
                .set(c"quality", &CString::new(c.quality.clone())?, 0)
                .set(c"rc", &CString::new(c.rc.clone())?, 0);
            if c.codec == "h264_amf" {
                opts = opts.set(c"profile", c"high", 0);
            }
            ctx.open(Some(opts)).context("avcodec_open2")?;

            // 4. MP4 muxer
            let path = CString::new(c.out_path.clone())?;
            let mut out = AVFormatContextOutput::create(&path).context("open output")?;
            {
                let mut st = out.new_stream();
                st.set_codecpar(ctx.extract_codecpar());
                (*st.as_mut_ptr()).time_base = (*p).time_base;
            }
            out.write_header(&mut None).context("write_header")?;
            Ok(Self { frames, ctx, out })
        }
    }
}

/// Get an empty NV12 frame from the pool: data[0] = ID3D11Texture2D*, data[1] = array slice.
pub fn alloc_frame(
    pool: &mut AVHWFramesContext,
    w: i32,
    h: i32,
) -> Result<(AVFrame, *mut c_void, u32)> {
    let mut f = AVFrame::new();
    unsafe {
        let p = f.as_mut_ptr();
        (*p).width = w;
        (*p).height = h;
        (*p).format = ffi::AV_PIX_FMT_D3D11 as i32;
    }
    pool.get_buffer(&mut f)?;
    let tex = f.data[0] as *mut c_void;
    let idx = f.data[1] as usize as u32;
    Ok((f, tex, idx))
}

/// Runs on the encoder thread: send frames, drain packets, mux, flush.
pub fn run(enc: Encoder, rx: Receiver<SendFrame>) -> std::thread::JoinHandle<Result<EncResult>> {
    let enc = SendEnc(enc);
    std::thread::spawn(move || {
        let SendEnc(mut enc) = enc;
        let mut res = EncResult {
            packets: 0,
            bytes: 0,
            keyframes: 0,
        };
        let tb_enc = unsafe { (*enc.ctx.as_mut_ptr()).time_base };
        let tb_out = enc.out.streams()[0].time_base;
        let drain = |enc: &mut Encoder, res: &mut EncResult| -> Result<()> {
            loop {
                match enc.ctx.receive_packet() {
                    Ok(mut pkt) => {
                        res.packets += 1;
                        res.bytes += pkt.size as u64;
                        if pkt.flags & ffi::AV_PKT_FLAG_KEY as i32 != 0 {
                            res.keyframes += 1;
                        }
                        pkt.set_stream_index(0);
                        pkt.rescale_ts(tb_enc, tb_out);
                        enc.out.interleaved_write_frame(&mut pkt)?;
                    }
                    Err(RsmpegError::EncoderDrainError) | Err(RsmpegError::EncoderFlushedError) => {
                        return Ok(());
                    }
                    Err(e) => bail!("receive_packet: {e}"),
                }
            }
        };
        while let Ok(SendFrame(f)) = rx.recv() {
            loop {
                match enc.ctx.send_frame(Some(&f)) {
                    Ok(()) => break,
                    Err(RsmpegError::SendFrameAgainError) => drain(&mut enc, &mut res)?,
                    Err(e) => bail!("send_frame: {e}"),
                }
            }
            drain(&mut enc, &mut res)?;
        }
        enc.ctx.send_frame(None)?;
        loop {
            drain(&mut enc, &mut res)?;
            // after flush receive_packet returns EncoderFlushedError -> drain returns Ok; stop when nothing more
            match enc.ctx.receive_packet() {
                Err(RsmpegError::EncoderFlushedError) | Err(RsmpegError::EncoderDrainError) => {
                    break;
                }
                Ok(mut pkt) => {
                    res.packets += 1;
                    res.bytes += pkt.size as u64;
                    pkt.set_stream_index(0);
                    pkt.rescale_ts(tb_enc, tb_out);
                    enc.out.interleaved_write_frame(&mut pkt)?;
                }
                Err(e) => bail!("flush: {e}"),
            }
        }
        enc.out.write_trailer()?;
        Ok(res)
    })
}
