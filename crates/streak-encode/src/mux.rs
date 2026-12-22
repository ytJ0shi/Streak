//! MP4 muxing of already-encoded packets (used when saving a clip from the replay buffer).
use anyhow::{Context, Result, anyhow, bail};
use rsmpeg::avcodec::{AVCodecParameters, AVPacket};
use rsmpeg::avformat::AVFormatContextOutput;
use rsmpeg::avutil::AVDictionary;
use rsmpeg::ffi;
use std::collections::HashMap;
use std::ffi::CString;
use std::path::Path;
use streak_core::packet::{LayerPlacement, MediaKind, Packet, Rational, StreamInfo};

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

/// Time base of layer tracks in the file: fine enough to squeeze the pre-roll into the first ticks.
const LAYER_TB: Rational = Rational { num: 1, den: 90_000 };
/// A layer keyframe this close before time zero starts the layer track (see `ReplayBuffer`).
const LAYER_PREROLL_MAX_US: i64 = 2_000_000;

/// The main video stream: the first video stream that is not an overlay layer.
fn is_main_video(s: &StreamInfo) -> bool {
    s.kind == MediaKind::Video && s.layer.is_none()
}

/// Packets of one layer stream as (index into `packets`, pts in [`LAYER_TB`]).
///
/// Starts at the last keyframe at or before `t0` (its GOP covers `t0`), else at the first later
/// one. Packets before `t0` are only needed for decoding, so they are squeezed into the first ticks
/// of the file; all others keep their true time.
fn layer_times(packets: &[Packet], stream: u32, t0: i64) -> Vec<(usize, i64)> {
    let own = || {
        packets
            .iter()
            .enumerate()
            .filter(|(_, p)| p.stream == stream)
    };
    if !own().any(|(_, p)| p.ts_us >= t0) {
        return Vec::new();
    }
    let start = own()
        .filter(|(_, p)| p.keyframe && p.ts_us <= t0 && t0 - p.ts_us <= LAYER_PREROLL_MAX_US)
        .last()
        .or_else(|| own().find(|(_, p)| p.keyframe && p.ts_us >= t0))
        .map(|(i, _)| i);
    let Some(start) = start else {
        return Vec::new();
    };
    let mut prev = -1;
    own()
        .filter(|(i, _)| *i >= start)
        .map(|(i, p)| {
            let t = if p.ts_us < t0 {
                prev + 1
            } else {
                us_to_tb(p.ts_us - t0, LAYER_TB).max(prev + 1)
            };
            prev = t;
            (i, t)
        })
        .collect()
}

/// The MP4 `comment` tag telling the editor where the layer belongs.
fn layer_comment(l: &LayerPlacement) -> String {
    // `{:?}` of a finite f64 is valid JSON and always has a decimal point.
    format!(
        "{{\"streak_layer\":{{\"v\":1,\"x\":{:?},\"y\":{:?},\"w\":{:?},\"h\":{:?}}}}}",
        l.x, l.y, l.w, l.h
    )
}

/// A packet selected for writing, with rebased timestamps (in the stream's own time base).
struct Out<'a> {
    pkt: &'a Packet,
    out_stream: usize,
    pts: i64,
    dts: i64,
    duration: i64,
    time_base: Rational,
}

/// Write `packets` of `streams` into an MP4 file at `path` (`+faststart`, HEVC tagged `hvc1`).
///
/// Streams are aligned on the shared `ts_us` timeline: time zero is the `ts_us` of the first video
/// keyframe (video packets before it are dropped, other streams' packets before it are dropped), and
/// every stream keeps its own packet spacing but is shifted so that the packet at `ts_us == T0`
/// lands at 0. Overlay layers ([`StreamInfo::layer`]) never define time zero; see [`layer_times`] for
/// how they are placed. A layer without packets gets no track. Packets must be in decode order per stream. Works for video-only and for any number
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

    // Common start: ts_us of the first keyframe of the main video stream (or the earliest packet if audio only).
    let first_video = streams.iter().find(|s| is_main_video(s));
    let t0 = match first_video {
        Some(v) => packets
            .iter()
            .find(|p| p.stream == v.index && p.keyframe)
            .map(|p| p.ts_us)
            .ok_or_else(|| anyhow!("no video keyframe in the packet list"))?,
        None => packets
            .iter()
            .filter(|p| {
                by_index
                    .get(&p.stream)
                    .is_none_or(|&i| streams[i].layer.is_none())
            })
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
        if s.layer.is_some() || p.ts_us < t0 {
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
            duration: p.duration,
            time_base: s.time_base,
        });
    }
    if selected.is_empty() {
        bail!("no packets left after alignment");
    }
    // Output streams: all but layers without packets, in the given order.
    let mut out_streams: Vec<&StreamInfo> = Vec::with_capacity(streams.len());
    let mut out_of: Vec<usize> = vec![0; streams.len()];
    let mut layers: Vec<Out> = Vec::new();
    for (si, s) in streams.iter().enumerate() {
        if s.layer.is_some() {
            let times = layer_times(packets, s.index, t0);
            if times.is_empty() {
                continue;
            }
            // Layer encoders have no B-frames, so dts == pts.
            layers.extend(times.into_iter().map(|(i, t)| {
                let p = &packets[i];
                let d = tb_to_us(p.duration, s.time_base) as i64;
                Out {
                    pkt: p,
                    out_stream: out_streams.len(),
                    pts: t,
                    dts: t,
                    duration: if p.ts_us < t0 {
                        1
                    } else {
                        us_to_tb(d, LAYER_TB).max(1)
                    },
                    time_base: LAYER_TB,
                }
            }));
        }
        out_of[si] = out_streams.len();
        out_streams.push(s);
    }
    for o in &mut selected {
        o.out_stream = out_of[o.out_stream];
    }
    let has_layer = !layers.is_empty();
    selected.append(&mut layers);
    // Interleave by decode time; stable, so per-stream order is preserved.
    selected.sort_by_key(|o| tb_to_us(o.dts, o.time_base));

    let cpath = CString::new(
        path.to_str()
            .ok_or_else(|| anyhow!("non-UTF-8 output path"))?,
    )?;
    let mut out = AVFormatContextOutput::create(&cpath)
        .with_context(|| format!("create {}", path.display()))?;
    for &s in &out_streams {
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
            let tb = if s.layer.is_some() {
                LAYER_TB
            } else {
                s.time_base
            };
            (*p).time_base = ffi::AVRational {
                num: tb.num,
                den: tb.den,
            };
            // With a layer in the file the main video must be the one players pick.
            if has_layer && is_main_video(s) {
                (*p).disposition |= ffi::AV_DISPOSITION_DEFAULT as i32;
            }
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
    if let Some(l) = out_streams.iter().find_map(|s| s.layer.as_ref()) {
        let comment = CString::new(layer_comment(l))?;
        // SAFETY: av_dict_set copies both strings into the context's metadata dictionary.
        unsafe {
            let ctx = out.as_mut_ptr();
            ffi::av_dict_set(
                &mut (*ctx).metadata,
                c"comment".as_ptr(),
                comment.as_ptr(),
                0,
            );
        }
    }
    add_chapters(&mut out, chapters, t0, tb_to_us_end(&selected))?;
    let mut opts = Some(AVDictionary::new(c"movflags", c"+faststart", 0));
    out.write_header(&mut opts).context("write_header")?;

    let out_tbs: Vec<ffi::AVRational> = out.streams().iter().map(|s| s.time_base).collect();
    for o in &selected {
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
            (*p).duration = o.duration;
            (*p).stream_index = o.out_stream as i32;
            if o.pkt.keyframe {
                (*p).flags |= ffi::AV_PKT_FLAG_KEY as i32;
            }
        }
        pkt.rescale_ts(
            ffi::AVRational {
                num: o.time_base.num,
                den: o.time_base.den,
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
fn tb_to_us_end(selected: &[Out]) -> i64 {
    selected
        .iter()
        .map(|o| tb_to_us(o.dts + o.duration, o.time_base) as i64)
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

    fn info(index: u32, layer: bool) -> StreamInfo {
        StreamInfo {
            index,
            kind: MediaKind::Video,
            // Written without extradata or bitstream parsing, so dummy payloads work.
            codec_name: "mpeg4".into(),
            time_base: Rational { num: 1, den: 60 },
            extradata: bytes::Bytes::new(),
            bit_rate: 1_000_000,
            width: 64,
            height: 64,
            frame_rate: Rational { num: 60, den: 1 },
            sample_rate: 0,
            channels: 0,
            title: layer.then(|| "Overlay".into()),
            layer: layer.then_some(LayerPlacement {
                x: 12.5,
                y: 0.0,
                w: 64.0,
                h: 32.0,
            }),
        }
    }

    /// `n` frames of `stream` at 60 fps from `start_us`, keyframe every `gop` frames.
    fn frames(stream: u32, start_us: i64, n: i64, gop: i64) -> Vec<Packet> {
        (0..n)
            .map(|i| Packet {
                stream,
                pts: 1000 + i,
                dts: 1000 + i,
                duration: 1,
                ts_us: start_us + i * 1_000_000 / 60,
                keyframe: i % gop == 0,
                data: bytes::Bytes::from(vec![i as u8; 32]),
            })
            .collect()
    }

    struct ReadBack {
        /// (default disposition, title, packet times in seconds) per stream.
        streams: Vec<(bool, Option<String>, Vec<f64>)>,
        comment: Option<String>,
    }

    fn write_and_read(streams: &[StreamInfo], packets: &[Packet]) -> ReadBack {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "streak-mux-test-{}-{}.mp4",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        write_mp4(&path, streams, packets).unwrap();
        let cpath = CString::new(path.to_str().unwrap()).unwrap();
        let mut input = rsmpeg::avformat::AVFormatContextInput::open(&cpath).unwrap();
        let get = |d: *const ffi::AVDictionary, k: &std::ffi::CStr| {
            // SAFETY: the dictionary belongs to the open input; the entry value is copied at once.
            unsafe {
                let e = ffi::av_dict_get(d, k.as_ptr(), std::ptr::null(), 0);
                (!e.is_null()).then(|| {
                    std::ffi::CStr::from_ptr((*e).value)
                        .to_string_lossy()
                        .into_owned()
                })
            }
        };
        let mut out: Vec<(bool, Option<String>, Vec<f64>)> = input
            .streams()
            .iter()
            .map(|s| {
                let meta = s.metadata().map_or(std::ptr::null(), |m| m.as_ptr());
                (
                    s.disposition & ffi::AV_DISPOSITION_DEFAULT as i32 != 0,
                    get(meta, c"handler_name"),
                    Vec::new(),
                )
            })
            .collect();
        let comment = get(
            input.metadata().map_or(std::ptr::null(), |m| m.as_ptr()),
            c"comment",
        );
        let tbs: Vec<f64> = input
            .streams()
            .iter()
            .map(|s| f64::from(s.time_base.num) / f64::from(s.time_base.den))
            .collect();
        while let Some(p) = input.read_packet().unwrap() {
            let i = p.stream_index as usize;
            out[i].2.push(p.pts as f64 * tbs[i]);
        }
        drop(input);
        let _ = std::fs::remove_file(&path);
        ReadBack {
            streams: out,
            comment,
        }
    }

    #[test]
    fn layer_covering_the_start_begins_at_zero() {
        // Main starts at 1 s; the layer keyframe 250 ms earlier covers it.
        let mut p = frames(0, 1_000_000, 60, 60);
        p.extend(frames(100, 750_000, 75, 30));
        let r = write_and_read(&[info(0, false), info(100, true)], &p);
        assert_eq!(r.streams.len(), 2);
        assert!(r.streams[0].0 && !r.streams[1].0, "dispositions");
        assert_eq!(r.streams[1].1.as_deref(), Some("Overlay"));
        assert_eq!(
            r.comment.as_deref(),
            Some(r#"{"streak_layer":{"v":1,"x":12.5,"y":0.0,"w":64.0,"h":32.0}}"#)
        );
        assert_eq!(r.streams[0].2[0], 0.0);
        let l = &r.streams[1].2;
        assert_eq!(l.len(), 75, "all packets from the keyframe on");
        assert_eq!(l[0], 0.0);
        assert!(l.windows(2).all(|w| w[1] > w[0]), "strictly monotonic");
        // 15 pre-roll frames squeezed into the first ticks, the rest at their true time.
        assert!(l[14] < 0.001);
        assert!(l[15].abs() < 0.001 && (l[16] - 1.0 / 60.0).abs() < 0.001);
        assert!((l[74] - 59.0 / 60.0).abs() < 0.001);
    }

    #[test]
    fn late_layer_keeps_its_start_offset() {
        let mut p = frames(0, 1_000_000, 120, 120);
        p.extend(frames(100, 2_000_000, 60, 30));
        let r = write_and_read(&[info(0, false), info(100, true)], &p);
        let l = &r.streams[1].2;
        assert!((l[0] - 1.0).abs() < 0.001, "{}", l[0]);
        assert!((l[59] - (1.0 + 59.0 / 60.0)).abs() < 0.001, "{}", l[59]);
        assert_eq!(r.streams[0].2[0], 0.0, "the layer does not move time zero");
    }

    #[test]
    fn layer_without_usable_packets_is_skipped() {
        let mut p = frames(0, 5_000_000, 60, 60);
        // Ended before the clip.
        p.extend(frames(100, 1_000_000, 60, 30));
        let r = write_and_read(&[info(0, false), info(100, true)], &p);
        assert_eq!(r.streams.len(), 1);
        assert_eq!(r.comment, None);
    }
}
