//! FFmpeg helpers for the library: header probe and single-frame JPEG thumbnails (software decode).

use anyhow::{Context, Result, anyhow};
use rsmpeg::avcodec::{AVCodec, AVCodecContext};
use rsmpeg::avformat::{AVFormatContextInput, AVInputFormat};
use rsmpeg::avutil::AVFrame;
use rsmpeg::ffi;
use rsmpeg::swscale::SwsContext;
use std::ffi::CString;
use std::path::Path;

#[derive(Debug, Clone, Copy, Default)]
pub struct Probe {
    pub duration_s: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
}

/// Opens a user clip with the mov/mp4 demuxer only: probing would let a file in the clips folder pick any
/// demuxer. Every in-process open of a clip goes through here.
pub(crate) fn open_clip(path: &Path) -> Result<AVFormatContextInput> {
    let c = CString::new(path.to_string_lossy().as_bytes())?;
    let mov = AVInputFormat::find(c"mov").context("mov demuxer missing")?;
    AVFormatContextInput::builder()
        .url(&c)
        .format(&mov)
        .open()
        .map_err(|e| anyhow!("open {}: {e}", path.display()))
}

/// The game track. A KeyFraps layer is a later video stream and must never be picked, which
/// `find_best_stream` could do.
fn first_video(ctx: &AVFormatContextInput) -> Result<usize> {
    ctx.streams()
        .iter()
        .position(|s| s.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO)
        .context("no video stream")
}

/// Reads container headers only.
pub fn probe(path: &Path) -> Result<Probe> {
    let ctx = open_clip(path)?;
    let idx = first_video(&ctx)?;
    let s = &ctx.streams()[idx];
    let par = s.codecpar();
    let r = s.avg_frame_rate;
    let fps = if r.den > 0 {
        f64::from(r.num) / f64::from(r.den)
    } else {
        0.0
    };
    let dur = if ctx.duration > 0 {
        ctx.duration as f64 / f64::from(ffi::AV_TIME_BASE)
    } else {
        0.0
    };
    Ok(Probe {
        duration_s: dur,
        width: par.width.max(0) as u32,
        height: par.height.max(0) as u32,
        fps,
    })
}

/// Decodes the first frame at/after `at_s` (keyframe-granular) and writes a JPEG of width 320.
pub fn thumbnail(path: &Path, at_s: f64, out: &Path) -> Result<()> {
    let mut ctx = open_clip(path)?;
    let idx = first_video(&ctx)?;
    let dec = AVCodec::find_decoder(ctx.streams()[idx].codecpar().codec_id)
        .context("no video decoder")?;
    let mut dctx = AVCodecContext::new(&dec);
    dctx.apply_codecpar(&ctx.streams()[idx].codecpar())?;
    dctx.open(None)?;
    let dur = ctx.duration as f64 / f64::from(ffi::AV_TIME_BASE);
    let at = if dur > 0.0 { at_s.min(dur * 0.9) } else { 0.0 };
    if at > 0.0 {
        let tb = ctx.streams()[idx].time_base;
        let ts = (at * f64::from(tb.den) / f64::from(tb.num.max(1))) as i64;
        let _ = ctx.seek(idx as i32, ts, ffi::AVSEEK_FLAG_BACKWARD as i32);
    }
    let mut src: Option<AVFrame> = None;
    'outer: while let Some(pkt) = ctx.read_packet()? {
        if pkt.stream_index as usize != idx {
            continue;
        }
        dctx.send_packet(Some(&pkt))?;
        match dctx.receive_frame() {
            Ok(f) => {
                src = Some(f);
                break 'outer;
            }
            Err(rsmpeg::error::RsmpegError::DecoderDrainError)
            | Err(rsmpeg::error::RsmpegError::DecoderFlushedError) => {}
            Err(e) => return Err(e.into()),
        }
    }
    let src = src.context("no frame decoded")?;
    let (sw, sh) = (src.width, src.height);
    let dw = 320;
    let dh = (((i64::from(dw) * i64::from(sh) / i64::from(sw.max(1))) as i32) & !1).max(2);
    let mut sws = SwsContext::get_context(
        sw,
        sh,
        src.format,
        dw,
        dh,
        ffi::AV_PIX_FMT_YUVJ420P,
        ffi::SWS_BILINEAR,
        None,
        None,
        None,
    )
    .context("sws context")?;
    let mut dst = AVFrame::new();
    dst.set_format(ffi::AV_PIX_FMT_YUVJ420P);
    dst.set_width(dw);
    dst.set_height(dh);
    dst.alloc_buffer()?;
    sws.scale_frame(&src, 0, sh, &mut dst)?;
    dst.set_pts(0);

    let enc = AVCodec::find_encoder(ffi::AV_CODEC_ID_MJPEG).context("mjpeg encoder missing")?;
    let mut ectx = AVCodecContext::new(&enc);
    // SAFETY: plain field writes on a freshly allocated, unopened codec context.
    unsafe {
        let p = ectx.as_mut_ptr();
        (*p).width = dw;
        (*p).height = dh;
        (*p).pix_fmt = ffi::AV_PIX_FMT_YUVJ420P;
        (*p).time_base = ffi::AVRational { num: 1, den: 25 };
        (*p).flags |= ffi::AV_CODEC_FLAG_QSCALE as i32;
        (*p).global_quality = 3 * ffi::FF_QP2LAMBDA as i32;
    }
    ectx.open(None)?;
    ectx.send_frame(Some(&dst))?;
    ectx.send_frame(None)?;
    let pkt = ectx.receive_packet()?;
    // SAFETY: packet data/size describe a valid buffer owned by `pkt`.
    let bytes = unsafe { std::slice::from_raw_parts(pkt.data, pkt.size as usize) };
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = out.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_mp4_content_opens() {
        let dir = std::env::temp_dir().join(format!("streak-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Both are named .mp4; only the first one is.
        for (name, format, ok) in [("real.mp4", "mp4", true), ("mkv.mp4", "matroska", false)] {
            let file = dir.join(name);
            let status = crate::ff::command()
                .args(["-v", "error", "-f", "lavfi", "-i", "color=s=64x64:d=0.2"])
                .args(["-c:v", "mpeg4", "-f", format])
                .arg(&file)
                .status()
                .unwrap();
            assert!(status.success(), "{name}");
            assert_eq!(open_clip(&file).is_ok(), ok, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
