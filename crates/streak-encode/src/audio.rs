//! AAC-LC encoding of the six audio tracks on one shared worker thread.
//!
//! Timing model: input frame `i` of a track covers samples `[1024*i, 1024*(i+1))` (pts = sample index,
//! time base 1/48000). FFmpeg's `aac` encoder has 1024 samples of priming delay (`initial_padding`) and
//! reports the first packet with `pts = -1024`; in general a packet's `pts` is the timeline position of
//! the PCM it *decodes to* (decoder output delay already compensated, no edit list needed). Each packet
//! therefore gets `ts_us` = capture time of sample `pts`, taken from the chunk anchors (extrapolated
//! backwards by `1024 / 48000` for the priming packet). The muxer shifts every stream so that the packet
//! at the first video keyframe's `ts_us` lands at 0, which keeps A/V alignment exact.
use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use rsmpeg::avcodec::{AVCodec, AVCodecContext};
use rsmpeg::avutil::{AVDictionary, AVFrame};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use streak_core::audio::{AudioChunk, CHANNELS, SAMPLE_RATE, Track};
use streak_core::packet::{MediaKind, Packet, Rational, StreamInfo};

use crate::PacketSink;

/// One AAC frame.
pub const FRAME_SIZE: usize = 1024;
pub const DEFAULT_BITRATE_BPS: i64 = 160_000;
const QUEUE_DEPTH: usize = 1024;

fn sample_to_us(delta_samples: i64) -> i64 {
    (delta_samples as i128 * 1_000_000 / SAMPLE_RATE as i128) as i64
}

struct TrackEnc {
    track: Track,
    ctx: AVCodecContext,
    info: StreamInfo,
    /// Samples (interleaved) not yet forming a full frame, with the index/time of the first of them.
    pending: Vec<f32>,
    pending_idx: u64,
    pending_ts: i64,
    next_idx: Option<u64>,
    /// pts -> ts_us of frames sent to the encoder.
    ts_by_pts: HashMap<i64, i64>,
    first: Option<(i64, i64)>,
}
// SAFETY: created on one thread, then used exclusively by the audio worker thread.
unsafe impl Send for TrackEnc {}

impl TrackEnc {
    fn open(track: Track, bitrate_bps: i64) -> Result<Self> {
        let codec =
            AVCodec::find_encoder_by_name(c"aac").ok_or_else(|| anyhow!("aac encoder missing"))?;
        let mut ctx = AVCodecContext::new(&codec);
        // SAFETY: plain field writes before avcodec_open2.
        unsafe {
            let p = ctx.as_mut_ptr();
            (*p).sample_fmt = ffi::AV_SAMPLE_FMT_FLTP;
            (*p).sample_rate = SAMPLE_RATE as i32;
            ffi::av_channel_layout_default(&mut (*p).ch_layout, CHANNELS as i32);
            (*p).time_base = ffi::AVRational {
                num: 1,
                den: SAMPLE_RATE as i32,
            };
            (*p).bit_rate = bitrate_bps;
            (*p).profile = ffi::AV_PROFILE_AAC_LOW as i32;
            (*p).flags |= ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
        }
        ctx.open(Some(AVDictionary::new(c"aac_coder", c"twoloop", 0)))
            .context("open aac encoder")?;
        let extradata = unsafe {
            let p = ctx.as_mut_ptr();
            if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
                bail!("aac encoder produced no AudioSpecificConfig");
            }
            Bytes::copy_from_slice(std::slice::from_raw_parts(
                (*p).extradata,
                (*p).extradata_size as usize,
            ))
        };
        let info = StreamInfo {
            index: track.stream_index(),
            kind: MediaKind::Audio,
            codec_name: "aac".into(),
            time_base: Rational {
                num: 1,
                den: SAMPLE_RATE as i32,
            },
            extradata,
            bit_rate: bitrate_bps,
            width: 0,
            height: 0,
            frame_rate: Rational { num: 0, den: 1 },
            sample_rate: SAMPLE_RATE,
            channels: CHANNELS,
            title: Some(track.title().to_string()),
            layer: None,
        };
        Ok(Self {
            track,
            ctx,
            info,
            pending: Vec::new(),
            pending_idx: 0,
            pending_ts: 0,
            next_idx: None,
            ts_by_pts: HashMap::new(),
            first: None,
        })
    }

    fn push(&mut self, chunk: &AudioChunk, sink: &mut PacketSink) -> Result<()> {
        if self.next_idx != Some(chunk.sample_index) {
            if let Some(n) = self.next_idx {
                tracing::warn!(
                    "{:?}: audio discontinuity (expected {n}, got {})",
                    self.track,
                    chunk.sample_index
                );
            }
            // (Re)anchor; any partial frame is dropped.
            self.pending.clear();
        }
        if self.pending.is_empty() {
            self.pending_idx = chunk.sample_index;
            self.pending_ts = chunk.ts_us;
        }
        self.next_idx = Some(chunk.sample_index + (chunk.samples.len() / CHANNELS as usize) as u64);
        self.pending.extend_from_slice(&chunk.samples);
        let frame_len = FRAME_SIZE * CHANNELS as usize;
        let mut off = 0;
        while self.pending.len() - off >= frame_len {
            self.encode_frame(off, sink)?;
            off += frame_len;
            self.pending_idx += FRAME_SIZE as u64;
            self.pending_ts += sample_to_us(FRAME_SIZE as i64);
        }
        self.pending.drain(..off);
        Ok(())
    }

    fn encode_frame(&mut self, off: usize, sink: &mut PacketSink) -> Result<()> {
        let mut frame = AVFrame::new();
        // SAFETY: fields set before get_buffer; planes are `FRAME_SIZE` f32 each (fltp, stereo).
        unsafe {
            let f = frame.as_mut_ptr();
            (*f).nb_samples = FRAME_SIZE as i32;
            (*f).format = ffi::AV_SAMPLE_FMT_FLTP;
            (*f).sample_rate = SAMPLE_RATE as i32;
            ffi::av_channel_layout_default(&mut (*f).ch_layout, CHANNELS as i32);
        }
        frame.get_buffer(0).context("audio frame buffer")?;
        let src = &self.pending[off..off + FRAME_SIZE * CHANNELS as usize];
        // SAFETY: get_buffer allocated two planes of FRAME_SIZE f32.
        unsafe {
            let f = frame.as_mut_ptr();
            let l = std::slice::from_raw_parts_mut((*f).data[0] as *mut f32, FRAME_SIZE);
            let r = std::slice::from_raw_parts_mut((*f).data[1] as *mut f32, FRAME_SIZE);
            for (i, s) in src.as_chunks::<2>().0.iter().enumerate() {
                l[i] = s[0];
                r[i] = s[1];
            }
            (*f).pts = self.pending_idx as i64;
        }
        let pts = self.pending_idx as i64;
        self.first.get_or_insert((pts, self.pending_ts));
        self.ts_by_pts.insert(pts, self.pending_ts);
        loop {
            match self.ctx.send_frame(Some(&frame)) {
                Ok(()) => break,
                Err(RsmpegError::SendFrameAgainError) => self.drain(sink)?,
                Err(e) => bail!("aac send_frame: {e}"),
            }
        }
        self.drain(sink)
    }

    fn drain(&mut self, sink: &mut PacketSink) -> Result<()> {
        loop {
            match self.ctx.receive_packet() {
                Ok(pkt) => {
                    // SAFETY: data/size describe the packet's own buffer.
                    let data = if pkt.data.is_null() || pkt.size <= 0 {
                        Bytes::new()
                    } else {
                        Bytes::copy_from_slice(unsafe {
                            std::slice::from_raw_parts(pkt.data, pkt.size as usize)
                        })
                    };
                    let ts_us = self.ts_by_pts.remove(&pkt.pts).unwrap_or_else(|| {
                        // Priming packet (pts < first input pts) or unknown: extrapolate from the first frame.
                        self.first
                            .map_or(0, |(p0, t0)| t0 + sample_to_us(pkt.pts - p0))
                    });
                    // Keep the map small if the encoder reports pts we never see again.
                    if self.ts_by_pts.len() > 64 {
                        let keep = pkt.pts - 16 * FRAME_SIZE as i64;
                        self.ts_by_pts.retain(|k, _| *k >= keep);
                    }
                    sink(Packet {
                        stream: self.info.index,
                        pts: pkt.pts,
                        dts: pkt.dts,
                        duration: if pkt.duration > 0 {
                            pkt.duration
                        } else {
                            FRAME_SIZE as i64
                        },
                        ts_us,
                        keyframe: true,
                        data,
                    });
                }
                Err(RsmpegError::EncoderDrainError) | Err(RsmpegError::EncoderFlushedError) => {
                    return Ok(());
                }
                Err(e) => bail!("aac receive_packet: {e}"),
            }
        }
    }

    fn flush(&mut self, sink: &mut PacketSink) -> Result<()> {
        match self.ctx.send_frame(None) {
            Ok(()) | Err(RsmpegError::EncoderFlushedError) => {}
            Err(e) => bail!("aac flush: {e}"),
        }
        self.drain(sink)
    }
}

/// Cloneable, thread-safe feeder for [`AudioEncoder`].
#[derive(Clone)]
pub struct AudioHandle {
    tx: SyncSender<Option<AudioChunk>>,
    dropped: Arc<AtomicU64>,
}

impl AudioHandle {
    /// Queue a chunk; never blocks. If the queue is full the chunk is dropped and counted.
    pub fn submit(&self, chunk: AudioChunk) {
        match self.tx.try_send(Some(chunk)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// Chunks dropped because the encoder fell behind.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// AAC-LC encoder for several tracks, one shared worker thread.
pub struct AudioEncoder {
    handle: AudioHandle,
    infos: Vec<StreamInfo>,
    thread: Option<JoinHandle<Result<()>>>,
    error: Arc<Mutex<Option<String>>>,
    cpu_ns: Arc<AtomicU64>,
}

impl AudioEncoder {
    /// Encoder for all six tracks at 160 kbps each.
    pub fn new_all(sink: PacketSink) -> Result<Self> {
        Self::new(&Track::ALL, DEFAULT_BITRATE_BPS, sink)
    }

    /// `bitrate_bps` is per track. `sink` runs on the worker thread for every packet (all tracks).
    pub fn new(tracks: &[Track], bitrate_bps: i64, mut sink: PacketSink) -> Result<Self> {
        let mut encs: HashMap<Track, TrackEnc> = HashMap::new();
        let mut infos = Vec::new();
        for &t in tracks {
            let e = TrackEnc::open(t, bitrate_bps)?;
            infos.push(e.info.clone());
            encs.insert(t, e);
        }
        let (tx, rx): (_, Receiver<Option<AudioChunk>>) = sync_channel(QUEUE_DEPTH);
        let error = Arc::new(Mutex::new(None));
        let t_error = error.clone();
        let cpu_ns = Arc::new(AtomicU64::new(0));
        let t_cpu = cpu_ns.clone();
        let thread = std::thread::Builder::new()
            .name("streak-aac".into())
            .spawn(move || {
                let r = (|| -> Result<()> {
                    let mut failed: Option<anyhow::Error> = None;
                    while let Ok(Some(chunk)) = rx.recv() {
                        if failed.is_some() {
                            continue;
                        }
                        let t0 = std::time::Instant::now();
                        if let Some(e) = encs.get_mut(&chunk.track)
                            && let Err(err) = e.push(&chunk, &mut sink)
                        {
                            failed = Some(err);
                        }
                        t_cpu.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    }
                    if let Some(e) = failed {
                        return Err(e);
                    }
                    for e in encs.values_mut() {
                        e.flush(&mut sink)?;
                    }
                    Ok(())
                })();
                if let Err(e) = &r {
                    tracing::error!("audio encoder thread failed: {e:#}");
                    *t_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{e:#}"));
                }
                r
            })
            .context("spawn audio encoder thread")?;
        Ok(Self {
            handle: AudioHandle {
                tx,
                dropped: Arc::new(AtomicU64::new(0)),
            },
            infos,
            thread: Some(thread),
            error,
            cpu_ns,
        })
    }

    /// Stream description of one track (codec "aac", AudioSpecificConfig extradata, title).
    pub fn stream_info(&self, track: Track) -> Option<StreamInfo> {
        self.infos
            .iter()
            .find(|i| i.index == track.stream_index())
            .cloned()
    }

    /// Stream descriptions of all encoded tracks.
    pub fn stream_infos(&self) -> Vec<StreamInfo> {
        self.infos.clone()
    }

    pub fn handle(&self) -> AudioHandle {
        self.handle.clone()
    }

    /// Busy time of the worker thread spent encoding so far.
    pub fn busy_time(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(self.cpu_ns.load(Ordering::Relaxed))
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Encode everything queued, flush all encoders and join the thread.
    pub fn finish(mut self) -> Result<()> {
        // Blocking send so the stop marker is never lost.
        let _ = self.handle.tx.send(None);
        if let Some(t) = self.thread.take() {
            t.join().map_err(|_| anyhow!("audio thread panicked"))??;
        }
        Ok(())
    }
}

impl Drop for AudioEncoder {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = self.handle.tx.send(None);
            let _ = t.join();
        }
    }
}
