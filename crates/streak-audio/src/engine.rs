//! Shared state between source threads and the emitter, and the emitter loop that cuts the summed
//! tracks into aligned fixed-size chunks.

use crate::clock::now_us;
use crate::timeline::{Accum, CHUNK_FRAMES, SR, soft_clip, ts_us_for};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use streak_core::audio::{AudioChunk, Track};

/// Tracks that sources feed directly (Master is derived).
pub(crate) const SRC_TRACKS: [Track; 5] = [
    Track::Game,
    Track::Discord,
    Track::Music,
    Track::Mic,
    Track::System,
];

pub(crate) fn src_index(t: Track) -> Option<usize> {
    SRC_TRACKS.iter().position(|x| *x == t)
}

/// Delay between capture time and delivery; gives slower sources time to deliver their packets.
pub(crate) const LATENCY_FRAMES: i128 = (SR * 80 / 1000) as i128;
/// Accumulation ring size per track (about 2.7 s).
const RING_FRAMES: usize = 1 << 17;

#[derive(Default)]
pub(crate) struct TrackCounters {
    pub active: AtomicU32,
    pub silence_frames: AtomicU64,
    pub drift_corrections: AtomicU64,
    pub late_dropped_frames: AtomicU64,
}

pub(crate) struct Shared {
    pub t0_us: i64,
    pub accum: [Mutex<Accum>; 5],
    pub counters: [TrackCounters; 5],
    pub chunks_emitted: AtomicU64,
    pub scans: AtomicU64,
    pub scan_us: AtomicU64,
}

impl Shared {
    pub fn new() -> Self {
        Self {
            t0_us: now_us(),
            accum: std::array::from_fn(|_| Mutex::new(Accum::new(RING_FRAMES))),
            counters: Default::default(),
            chunks_emitted: AtomicU64::new(0),
            scans: AtomicU64::new(0),
            scan_us: AtomicU64::new(0),
        }
    }

    /// Current time as a frame index on the timeline.
    pub fn now_frame(&self) -> i128 {
        (now_us() - self.t0_us) as i128 * SR as i128 / 1_000_000
    }

    /// Frame index for a QPC timestamp in 100 ns units.
    pub fn frame_of_qpc_100ns(&self, ts: u64) -> i128 {
        (ts as i128 - self.t0_us as i128 * 10) * SR as i128 / 10_000_000
    }

    pub fn add(&self, idx: usize, start: u64, data: &[f32]) {
        let late = self.accum[idx]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .add_at(start, data);
        if late > 0 {
            self.counters[idx]
                .late_dropped_frames
                .fetch_add(late, Relaxed);
        }
    }
}

pub(crate) type Sink = Box<dyn FnMut(AudioChunk) + Send>;

fn emit_chunk(shared: &Shared, n: u64, sink: &mut Sink) {
    let mut parts: Vec<Vec<f32>> = Vec::with_capacity(5);
    for a in &shared.accum {
        parts.push(
            a.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .drain(CHUNK_FRAMES),
        );
    }
    let index = n * CHUNK_FRAMES as u64;
    let ts_us = ts_us_for(shared.t0_us, index);
    let mut master = vec![0f32; CHUNK_FRAMES * 2];
    for p in &parts {
        for (m, s) in master.iter_mut().zip(p) {
            *m += *s;
        }
    }
    for m in &mut master {
        *m = soft_clip(*m);
    }
    sink(AudioChunk {
        track: Track::Master,
        sample_index: index,
        ts_us,
        samples: master,
    });
    for (t, mut p) in SRC_TRACKS.into_iter().zip(parts) {
        for s in &mut p {
            *s = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        sink(AudioChunk {
            track: t,
            sample_index: index,
            ts_us,
            samples: p,
        });
    }
    shared.chunks_emitted.fetch_add(1, Relaxed);
}

/// Emits every complete chunk older than the latency; on stop flushes up to "now" (missing data = silence).
pub(crate) fn emit_loop(shared: Arc<Shared>, mut sink: Sink, stop: Arc<AtomicBool>) {
    let mut next_chunk = 0u64;
    loop {
        let stopping = stop.load(Relaxed);
        let frontier = shared.now_frame() - if stopping { 0 } else { LATENCY_FRAMES };
        while ((next_chunk + 1) * CHUNK_FRAMES as u64) as i128 <= frontier {
            emit_chunk(&shared, next_chunk, &mut sink);
            next_chunk += 1;
        }
        if stopping {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
