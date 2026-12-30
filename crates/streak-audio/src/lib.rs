//! Audio capture for Streak: six aligned tracks (Master, Game, Discord, Music, Mic, System) of
//! 48 kHz stereo `f32`, delivered as fixed 1024-frame [`AudioChunk`]s on a shared QPC timeline.
//!
//! * Game/Discord/Music: WASAPI process loopback (INCLUDE tree) of the root processes of the configured
//!   executables, re-resolved every ~2 s; several roots per track are summed.
//! * System ("Rest"): one INCLUDE capture per top-most audio-session process not covered by a mapped
//!   track, driven by session notifications plus a cheap periodic rescan. Apps in `system_exclude`
//!   (and any process above them) are left out.
//! * Mic: default or named capture device, or a named playback device through loopback; mono and centred (L = R): the active channel (`mic_channel`), else the average, times `mic_gain_db`.
//! * Master: sum of all five with a soft limiter above 0.9.
//!
//! Every track is gap-free: silence fills gaps, and per-source drift is held within a few ms by
//! dropping/duplicating single frames. `ts_us` uses the same clock as `streak-capture`.
//! Configuration is read once at [`AudioCapture::start`].

mod clock;
mod engine;
mod manager;
mod procs;
mod source;
pub mod timeline;

pub use clock::now_us;
pub use streak_core::audio::{AudioChunk, CHANNELS, SAMPLE_RATE, Track};
pub use streak_core::config::AudioConfig;
pub use timeline::CHUNK_FRAMES;

use anyhow::{Context, Result};
use engine::{SRC_TRACKS, Shared, Sink, emit_loop};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, TrySendError, sync_channel};
use std::thread::JoinHandle;

/// Counters for one track.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrackStats {
    /// Capture sources currently feeding the track (Master: total of all).
    pub active_sources: u32,
    /// Frames of silence inserted for gaps in sources.
    pub silence_frames: u64,
    /// Single-frame drop/duplicate corrections applied.
    pub drift_corrections: u64,
    /// Frames that arrived too late to be placed.
    pub late_dropped_frames: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioStats {
    /// Indexed like [`Track::ALL`].
    pub tracks: [TrackStats; 6],
    /// Complete chunk sets (one chunk per track) delivered.
    pub chunks_emitted: u64,
    /// Chunk sets the channel consumer was too slow for (only for [`AudioCapture::start_channel`]).
    pub chunks_dropped: u64,
    /// Source-resolution scans run and their mean duration in microseconds.
    pub scans: u64,
    pub scan_avg_us: u64,
}

impl AudioStats {
    pub fn track(&self, t: Track) -> &TrackStats {
        &self.tracks[Track::ALL.iter().position(|x| *x == t).unwrap_or(0)]
    }
}

/// Running capture. Stops (and flushes up to "now") on [`stop`](Self::stop) or drop.
pub struct AudioCapture {
    shared: Arc<Shared>,
    dropped: Arc<AtomicU64>,
    stop_sources: Arc<AtomicBool>,
    stop_emit: Arc<AtomicBool>,
    manager: Option<JoinHandle<()>>,
    emitter: Option<JoinHandle<()>>,
}

impl AudioCapture {
    /// Starts capturing and calls `sink` from the emitter thread for every chunk: six per chunk
    /// number in [`Track::ALL`] order, all with the same `sample_index`/`ts_us`. `sink` should return
    /// quickly.
    pub fn start(cfg: &AudioConfig, sink: impl FnMut(AudioChunk) + Send + 'static) -> Result<Self> {
        Self::start_inner(cfg, Box::new(sink), Arc::new(AtomicU64::new(0)))
    }

    /// Like [`start`](Self::start) but delivers into a bounded channel (about 20 s of chunks); chunks
    /// are dropped and counted in [`AudioStats::chunks_dropped`] if the receiver falls behind.
    pub fn start_channel(cfg: &AudioConfig) -> Result<(Self, Receiver<AudioChunk>)> {
        let (tx, rx) = sync_channel(6 * 1024);
        let dropped = Arc::new(AtomicU64::new(0));
        let d2 = dropped.clone();
        let sink = move |c: AudioChunk| {
            // A whole chunk set is lost if its Master chunk is lost; count per Master chunk.
            let master = c.track == Track::Master;
            match tx.try_send(c) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) if master => {
                    d2.fetch_add(1, Relaxed);
                }
                Err(_) => {}
            }
        };
        let cap = Self::start_inner(cfg, Box::new(sink), dropped)?;
        Ok((cap, rx))
    }

    fn start_inner(cfg: &AudioConfig, sink: Sink, dropped: Arc<AtomicU64>) -> Result<Self> {
        let mut cfg = cfg.clone();
        cfg.validate();
        let shared = Arc::new(Shared::new());
        let stop_sources = Arc::new(AtomicBool::new(false));
        let stop_emit = Arc::new(AtomicBool::new(false));
        let emitter = {
            let (s, st) = (shared.clone(), stop_emit.clone());
            std::thread::Builder::new()
                .name("audio-emit".into())
                .spawn(move || emit_loop(s, sink, st))
                .context("spawning audio emitter")?
        };
        let manager = {
            let (s, st) = (shared.clone(), stop_sources.clone());
            std::thread::Builder::new()
                .name("audio-manager".into())
                .spawn(move || manager::run(cfg, s, st))
                .context("spawning audio manager")?
        };
        tracing::info!("audio capture started (t0 = {} us)", shared.t0_us);
        Ok(Self {
            shared,
            dropped,
            stop_sources,
            stop_emit,
            manager: Some(manager),
            emitter: Some(emitter),
        })
    }

    /// QPC microseconds of sample 0 (`ts_us` of the first chunk).
    pub fn t0_us(&self) -> i64 {
        self.shared.t0_us
    }

    pub fn stats(&self) -> AudioStats {
        let s = &self.shared;
        let mut out = AudioStats::default();
        for (i, t) in SRC_TRACKS.iter().enumerate() {
            let c = &s.counters[i];
            let ts = TrackStats {
                active_sources: c.active.load(Relaxed),
                silence_frames: c.silence_frames.load(Relaxed),
                drift_corrections: c.drift_corrections.load(Relaxed),
                late_dropped_frames: c.late_dropped_frames.load(Relaxed),
            };
            let pos = Track::ALL.iter().position(|x| x == t).unwrap_or(0);
            out.tracks[pos] = ts;
            let m = &mut out.tracks[0];
            m.active_sources += ts.active_sources;
            m.silence_frames += ts.silence_frames;
            m.drift_corrections += ts.drift_corrections;
            m.late_dropped_frames += ts.late_dropped_frames;
        }
        out.chunks_emitted = s.chunks_emitted.load(Relaxed);
        out.chunks_dropped = self.dropped.load(Relaxed);
        out.scans = s.scans.load(Relaxed);
        out.scan_avg_us = s.scan_us.load(Relaxed).checked_div(out.scans).unwrap_or(0);
        out
    }

    /// Stops all captures, flushes the tail and joins the threads.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop_sources.store(true, Relaxed);
        if let Some(m) = self.manager.take() {
            let _ = m.join();
        }
        self.stop_emit.store(true, Relaxed);
        if let Some(e) = self.emitter.take() {
            let _ = e.join();
        }
        tracing::info!("audio capture stopped");
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.shutdown();
    }
}
