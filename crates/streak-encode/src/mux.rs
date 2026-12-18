//! MP4 muxing of already-encoded packets (used when saving a clip from the replay buffer).
use anyhow::{Context, Result, anyhow, bail};
use rsmpeg::avcodec::{AVCodecParameters, AVPacket};
use rsmpeg::avformat::AVFormatContextOutput;
use rsmpeg::avutil::AVDictionary;
use rsmpeg::ffi;
use std::collections::HashMap;
use std::ffi::CString;
use std::path::Path;
use streak_core::packet::{MediaKind, Packet, Rational, StreamInfo};

const TAG_HVC1: u32 = u32::from_le_bytes(*b"hvc1");

/// Convert microseconds to ticks of `tb`.
fn us_to_tb(us: i64, tb: Rational) -> i64 {
    let num = us as i128 * tb.den as i128;
    let den = 1_000_000i128 * tb.num as i128;
    ((num + if num >= 0 { den / 2 } else { -den / 2 }) / den) as i64
}

/// Timestamp of a packet in microseconds, relative to the packet's own time base.
fn tb_to_us(ts: i64, tb: Rational) -> i128 {
    ts as i128 * 1_000_000 * tb.num as i128 / tb.den as i128
}

/// A packet selected for writing, with rebased timestamps (in the stream's own time base).
struct Out<'a> {
    pkt: &'a Packet,
    out_stream: usize,
    pts: i64,
    dts: i64,
}

/// Write `packets` of `streams` into an MP4 file at `path` (`+faststart`, HEVC tagged `hvc1`).
///
/// Streams are aligned on the shared `ts_us` timeline: time zero is the `ts_us` of the first video
/// keyframe (video packets before it are dropped, other streams' packets before it are dropped), and
/// every stream keeps its own packet spacing but is shifted so that the packet at `ts_us == T0`
/// lands at 0. Packets must be in decode order per stream. Works for video-only and for any number
/// of additional (e.g. AAC) streams.
pub fn write_mp4(path: &Path, streams: &[StreamInfo], packets: &[Packet]) -> Result<()> {
    write_mp4_chapters(path, streams, packets, &[])
}

/// A chapter at an absolute `ts_us` (same timeline as the packets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chapter {
    pub ts_us: i64,
    pub title: String,
}

/// [`write_mp4`] plus MP4 chapters (one per entry; entries before the clip start are dropped).
pub fn write_mp4_chapters(
    path: &Path,
    streams: &[StreamInfo],
    packets: &[Packet],
    chapters: &[Chapter],
) -> Result<()> {
    let r = write_mp4_inner(path, streams, packets, chapters);
    if r.is_err() {
        let _ = std::fs::remove_file(path);
    }
    r
}

fn write_mp4_inner(
    path: &Path,
    streams: &[StreamInfo],
    packets: &[Packet],
    chapters: &[Chapter],
) -> Result<()> {
    if streams.is_empty() {
        bail!("no streams to write");
    }
    let by_index: HashMap<u32, usize> = streams
        .iter()
        .enumerate()
        .map(|(i, s)| (s.index, i))
        .collect();
    if by_index.len() != streams.len() {
        bail!("duplicate stream indices");
    }
    for s in streams {
        if s.time_base.num <= 0 || s.time_base.den <= 0 {
            bail!("stream {} has an invalid time base", s.index);
        }
    }

    // Common start: ts_us of the first keyframe of the first video stream (or the earliest packet if audio only).
    let first_video = streams.iter().find(|s| s.kind == MediaKind::Video);
    let t0 = match first_video {
        Some(v) => packets
            .iter()
            .find(|p| p.stream == v.index && p.keyframe)
            .map(|p| p.ts_us)
            .ok_or_else(|| anyhow!("no video keyframe in the packet list"))?,
        None => packets
            .iter()
            .map(|p| p.ts_us)
            .min()
            .ok_or_else(|| anyhow!("no packets"))?,
    };

    // Select packets and compute the per-stream shift from the first retained packet of each stream.
    let mut shift: Vec<Option<i64>> = vec![None; streams.len()];
    let mut seen_key: Vec<bool> = vec![false; streams.len()];
    let mut selected: Vec<Out> = Vec::with_capacity(packets.len());
    for p in packets {
        let Some(&si) = by_index.get(&p.stream) else {
            continue;
        };
        let s = &streams[si];
        if p.ts_us < t0 {
            continue;
        }
        if s.kind == MediaKind::Video && !seen_key[si] {
            if !p.keyframe {
                continue;
            }
            seen_key[si] = true;
        }
        let sh = *shift[si].get_or_insert_with(|| p.pts - us_to_tb(p.ts_us - t0, s.time_base));
        selected.push(Out {
            pkt: p,
            out_stream: si,
            pts: p.pts - sh,
            dts: p.dts - sh,
        });
    }
    if selected.is_empty() {
        bail!("no packets left after alignment");
    }
    // Interleave by decode time; stable, so per-stream order is preserved.
    selected.sort_by_key(|o| tb_to_us(o.dts, streams[o.out_stream].time_base));

    let cpath = CString::new(
        path.to_str()
            .ok_or_else(|| anyhow!("non-UTF-8 output path"))?,
    )?;
    let mut out = AVFormatContextOutput::create(&cpath)
        .with_context(|| format!("create {}", path.display()))?;
    for s in streams {
        let par = build_codecpar(s)?;
        let mut st = out.new_stream();
        st.set_codecpar(par);
        if let Some(title) = &s.title {
            let t = CString::new(title.as_str())?;
            st.set_metadata(Some(AVDictionary::new(c"title", &t, 0).set(
                c"handler_name",
                &t,
                0,
            )));
        }
        // SAFETY: plain field writes on the stream we own, before write_header.
        unsafe {
            let p = st.as_mut_ptr();
            (*p).time_base = ffi::AVRational {
                num: s.time_base.num,
                den: s.time_base.den,
            };
            if s.kind == MediaKind::Video && s.frame_rate.num > 0 && s.frame_rate.den > 0 {
                let fr = ffi::AVRational {
                    num: s.frame_rate.num,
                    den: s.frame_rate.den,
                };
                (*p).avg_frame_rate = fr;
                (*p).r_frame_rate = fr;
            }
        }
    }
    add_chapters(&mut out, chapters, t0, tb_to_us_end(&selected, streams))?;
    let mut opts = Some(AVDictionary::new(c"movflags", c"+faststart", 0));
    out.write_header(&mut opts).context("write_header")?;

    let out_tbs: Vec<ffi::AVRational> = out.streams().iter().map(|s| s.time_base).collect();
    for o in &selected {
        let s = &streams[o.out_stream];
        let mut pkt = AVPacket::new();
        let size = o.pkt.data.len();
        // SAFETY: av_new_packet allocates `size` bytes (+padding) which we then fill; fields are plain integers.
        unsafe {
            let ret = ffi::av_new_packet(pkt.as_mut_ptr(), size as i32);
            if ret < 0 {
                bail!("av_new_packet failed: {ret}");
            }
            std::ptr::copy_nonoverlapping(o.pkt.data.as_ptr(), (*pkt.as_mut_ptr()).data, size);
            let p = pkt.as_mut_ptr();
            (*p).pts = o.pts;
            (*p).dts = o.dts;
            (*p).duration = o.pkt.duration;
            (*p).stream_index = o.out_stream as i32;
            if o.pkt.keyframe {
                (*p).flags |= ffi::AV_PKT_FLAG_KEY as i32;
            }
        }
        pkt.rescale_ts(
            ffi::AVRational {
                num: s.time_base.num,
                den: s.time_base.den,
            },
            out_tbs[o.out_stream],
        );
        out.interleaved_write_frame(&mut pkt)
            .context("write packet")?;
    }
    out.write_trailer().context("write_trailer")?;
    Ok(())
}

/// End of the clip in microseconds relative to nothing: the largest dts+duration among selected packets.
fn tb_to_us_end(selected: &[Out], streams: &[StreamInfo]) -> i64 {
    selected
        .iter()
        .map(|o| tb_to_us(o.dts + o.pkt.duration, streams[o.out_stream].time_base) as i64)
        .max()
        .unwrap_or(0)
}

/// Adds chapters (millisecond time base, relative to `t0`) before `write_header`.
fn add_chapters(
    out: &mut AVFormatContextOutput,
    chapters: &[Chapter],
    t0: i64,
    end_us: i64,
) -> Result<()> {
    let mut list: Vec<&Chapter> = chapters.iter().filter(|c| c.ts_us >= t0).collect();
    list.sort_by_key(|c| c.ts_us);
    let end_ms = (end_us / 1000).max(1);
    // (start_ms, title). MP4 players treat the first chapter as starting at 0, so when the first real
    // marker is later, an untitled chapter 0 keeps the marker at its real time.
    let mut items: Vec<(i64, &str)> = list
        .iter()
        .map(|c| ((c.ts_us - t0) / 1000, c.title.as_str()))
        .collect();
    if items.first().is_some_and(|(t, _)| *t > 0) {
        items.insert(0, (0, ""));
    }
    for (i, (start, title)) in items.iter().enumerate() {
        let start = *start;
        let end = items.get(i + 1).map_or(end_ms, |n| n.0).max(start + 1);
        let title = CString::new(*title)?;
        // SAFETY: the chapter is allocated with av_mallocz and owned by the format context afterwards
        // (freed by avformat_free_context); `chapters`/`nb_chapters` are updated via av_dynarray_add.
        unsafe {
            let ctx = out.as_mut_ptr();
            let ch =
                ffi::av_mallocz(std::mem::size_of::<ffi::AVChapter>()).cast::<ffi::AVChapter>();
            if ch.is_null() {
                bail!("out of memory allocating chapter");
            }
            (*ch).id = i as i64;
            (*ch).time_base = ffi::AVRational { num: 1, den: 1000 };
            (*ch).start = start;
            (*ch).end = end;
            ffi::av_dict_set(&mut (*ch).metadata, c"title".as_ptr(), title.as_ptr(), 0);
            let mut n = (*ctx).nb_chapters as i32;
            ffi::av_dynarray_add(
                std::ptr::addr_of_mut!((*ctx).chapters).cast(),
                &mut n,
                ch.cast(),
            );
            (*ctx).nb_chapters = n as u32;
        }
    }
    Ok(())
}

fn build_codecpar(s: &StreamInfo) -> Result<AVCodecParameters> {
    let name = CString::new(s.codec_name.as_str())?;
    let mut par = AVCodecParameters::new();
    // SAFETY: `par` is a freshly allocated AVCodecParameters; extradata is allocated with av_mallocz (+padding)
    // so that avcodec_parameters_free can release it.
    unsafe {
        let desc = ffi::avcodec_descriptor_get_by_name(name.as_ptr());
        if desc.is_null() {
            bail!("unknown codec '{}'", s.codec_name);
        }
        let p = par.as_mut_ptr();
        (*p).codec_id = (*desc).id;
        (*p).bit_rate = s.bit_rate;
        match s.kind {
            MediaKind::Video => {
                (*p).codec_type = ffi::AVMEDIA_TYPE_VIDEO;
                (*p).width = s.width as i32;
                (*p).height = s.height as i32;
                (*p).format = ffi::AV_PIX_FMT_YUV420P;
                (*p).color_range = ffi::AVCOL_RANGE_MPEG;
                (*p).color_space = ffi::AVCOL_SPC_BT709;
                (*p).color_primaries = ffi::AVCOL_PRI_BT709;
                (*p).color_trc = ffi::AVCOL_TRC_BT709;
                if s.codec_name == "hevc" {
                    (*p).codec_tag = TAG_HVC1;
                }
            }
            MediaKind::Audio => {
                (*p).codec_type = ffi::AVMEDIA_TYPE_AUDIO;
                (*p).sample_rate = s.sample_rate as i32;
                (*p).format = ffi::AV_SAMPLE_FMT_FLTP;
                if s.codec_name == "aac" {
                    (*p).frame_size = 1024;
                    (*p).profile = ffi::AV_PROFILE_AAC_LOW as i32;
                }
                ffi::av_channel_layout_default(&mut (*p).ch_layout, s.channels as i32);
            }
        }
        if !s.extradata.is_empty() {
            let n = s.extradata.len();
            let buf = ffi::av_mallocz(n + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize) as *mut u8;
            if buf.is_null() {
                bail!("out of memory (extradata)");
            }
            std::ptr::copy_nonoverlapping(s.extradata.as_ptr(), buf, n);
            (*p).extradata = buf;
            (*p).extradata_size = n as i32;
        }
    }
    Ok(par)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_conversion() {
        let tb = Rational { num: 1, den: 60 };
        assert_eq!(us_to_tb(1_000_000, tb), 60);
        assert_eq!(us_to_tb(-16_667, tb), -1);
        assert_eq!(tb_to_us(60, tb), 1_000_000);
    }
}
