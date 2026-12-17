//! Pure timeline logic (no OS calls): per-source placement with gap handling and drift correction,
//! the per-track accumulation ring, and the master limiter.

use streak_core::audio::SAMPLE_RATE;

pub const SR: u64 = SAMPLE_RATE as u64;
/// Frames per emitted chunk (AAC frame size).
pub const CHUNK_FRAMES: usize = 1024;
/// A timestamp jump larger than this (20 ms) is treated as a gap, not jitter.
pub const GAP_FRAMES: i128 = (SR / 50) as i128;
/// Smoothed offset beyond which one frame is dropped/duplicated per packet (2 ms, well inside +-5 ms).
pub const DRIFT_TRIGGER: f64 = (SR / 500) as f64;
/// Smoothing factor for the timestamp-vs-position offset (per packet, ~10 ms packets).
const EMA_ALPHA: f64 = 0.02;
/// If a packet ends this far (500 ms) behind its arrival time the stream stalled silently; re-anchor.
pub const LAG_FRAMES: i128 = (SR / 2) as i128;

/// Result of placing one captured packet on the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Placement {
    /// Absolute frame (since t0) of the first frame to write.
    pub start: u64,
    /// Frames to cut off the front of the packet (it begins before t0).
    pub skip_front: usize,
    /// +1: duplicate one frame (source ran slow), -1: drop one frame (source ran fast), 0: none.
    pub adjust: i8,
    /// Frames of silence the jump to `start` left behind.
    pub silence_frames: u64,
}

/// Maps a source's packets onto the shared timeline so the source is gap-free and stays within a few
/// ms of its expected position.
#[derive(Debug, Default)]
pub struct SourceClock {
    next: Option<u64>,
    ema: f64,
}

impl SourceClock {
    pub fn new() -> Self {
        Self::default()
    }

    /// Frame index where the next packet is expected.
    pub fn next(&self) -> Option<u64> {
        self.next
    }

    /// `ts_pos`: device timestamp of the packet in frames since t0 (may be negative);
    /// `arrival_pos`: time the packet was read, same unit; `ts_error`: device flagged the timestamp invalid.
    pub fn place(
        &mut self,
        ts_pos: i128,
        frames: usize,
        arrival_pos: i128,
        ts_error: bool,
    ) -> Placement {
        let n = frames as i128;
        let mut silence: i128 = 0;
        let mut adjust = 0i8;
        let mut start: i128 = match self.next {
            None => ts_pos,
            Some(next) => {
                let next = next as i128;
                let diff = if ts_error { 0 } else { ts_pos - next };
                if diff.abs() > GAP_FRAMES {
                    silence = diff.max(0);
                    self.ema = 0.0;
                    ts_pos
                } else {
                    self.ema += EMA_ALPHA * (diff as f64 - self.ema);
                    if self.ema > DRIFT_TRIGGER {
                        adjust = 1;
                        self.ema -= 1.0;
                    } else if self.ema < -DRIFT_TRIGGER && frames > 1 {
                        adjust = -1;
                        self.ema += 1.0;
                    }
                    next
                }
            }
        };
        // Stall guard: a packet that ends long before "now" means the source skipped time silently.
        if arrival_pos - (start + n) > LAG_FRAMES {
            let new_start = arrival_pos - n;
            let expected = self.next.map_or(start, i128::from);
            silence = (new_start - expected).max(0);
            start = new_start;
            adjust = 0;
            self.ema = 0.0;
        }
        let mut skip = 0usize;
        if start < 0 {
            skip = ((-start) as usize).min(frames);
            start = 0;
        }
        let written = frames as i128 - skip as i128 + adjust as i128;
        self.next = Some((start + written.max(0)) as u64);
        Placement {
            start: start as u64,
            skip_front: skip,
            adjust,
            silence_frames: silence.max(0) as u64,
        }
    }
}

/// Applies a [`Placement::adjust`] to interleaved stereo samples: duplicates the last frame or drops it.
pub fn apply_adjust(stereo: &mut Vec<f32>, adjust: i8) {
    match adjust {
        1 if stereo.len() >= 2 => {
            let l = stereo.len();
            let (a, b) = (stereo[l - 2], stereo[l - 1]);
            stereo.extend([a, b]);
        }
        -1 if stereo.len() >= 4 => stereo.truncate(stereo.len() - 2),
        _ => {}
    }
}

/// Ring of summed interleaved stereo samples indexed by absolute frame. Sources add into it, the
/// emitter drains fixed chunks from the front.
pub struct Accum {
    ring: Vec<f32>,
    cap: usize,
    base: u64,
}

impl Accum {
    /// `cap_frames` bounds how far ahead/behind data may be written (frames).
    pub fn new(cap_frames: usize) -> Self {
        Self {
            ring: vec![0.0; cap_frames * 2],
            cap: cap_frames,
            base: 0,
        }
    }

    /// First frame not yet drained.
    pub fn base(&self) -> u64 {
        self.base
    }

    /// Adds interleaved stereo `data` at frame `start`. Frames before `base` (too late) or beyond the
    /// ring are discarded; returns how many were discarded.
    pub fn add_at(&mut self, start: u64, data: &[f32]) -> u64 {
        let mut dropped = 0u64;
        for (i, f) in data.as_chunks::<2>().0.iter().enumerate() {
            let abs = start + i as u64;
            if abs < self.base || abs >= self.base + self.cap as u64 {
                dropped += 1;
                continue;
            }
            let idx = (abs % self.cap as u64) as usize * 2;
            self.ring[idx] += f[0];
            self.ring[idx + 1] += f[1];
        }
        dropped
    }

    /// Removes and returns the next `frames` frames (zeroing their slots).
    pub fn drain(&mut self, frames: usize) -> Vec<f32> {
        let frames = frames.min(self.cap);
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let idx = ((self.base + i as u64) % self.cap as u64) as usize * 2;
            out.push(self.ring[idx]);
            out.push(self.ring[idx + 1]);
            self.ring[idx] = 0.0;
            self.ring[idx + 1] = 0.0;
        }
        self.base += frames as u64;
        out
    }
}

const KNEE: f32 = 0.9;

/// Transparent below 0.9, smoothly approaches +-1.0 above (no wrap-around, no hard edge).
pub fn soft_clip(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let a = x.abs();
    if a <= KNEE {
        return x;
    }
    let y = KNEE + (1.0 - KNEE) * ((a - KNEE) / (1.0 - KNEE)).tanh();
    y.copysign(x)
}

/// Timestamp of sample `index` given the timeline origin.
pub fn ts_us_for(t0_us: i64, index: u64) -> i64 {
    t0_us + (index as u128 * 1_000_000 / SR as u128) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    const PKT: usize = 480; // 10 ms

    #[test]
    fn contiguous_stream_needs_no_correction() {
        let mut c = SourceClock::new();
        let mut pos = 1000i128;
        for _ in 0..1000 {
            let p = c.place(pos, PKT, pos + PKT as i128, false);
            assert_eq!(p.adjust, 0);
            assert_eq!(p.silence_frames, 0);
            pos += PKT as i128;
        }
        assert_eq!(c.next(), Some(1000 + 1000 * PKT as u64));
    }

    #[test]
    fn jitter_is_absorbed() {
        let mut c = SourceClock::new();
        let mut pos = 0i128;
        let mut corr = 0;
        for i in 0..3000 {
            // +-3 ms alternating jitter on the timestamps
            let jit = if i == 0 {
                0
            } else if i % 2 == 0 {
                144
            } else {
                -144
            };
            let p = c.place((pos + jit).max(0), PKT, pos + PKT as i128, false);
            corr += (p.adjust != 0) as u32;
            assert_eq!(p.silence_frames, 0);
            pos += PKT as i128;
        }
        assert_eq!(corr, 0);
    }

    fn drift_run(ppm: f64) -> (i128, u32) {
        // device clock deviates from QPC by `ppm`: timestamps advance faster (ppm>0) than frames counted.
        let mut c = SourceClock::new();
        let mut t = 0f64; // real time in frames
        let mut worst = 0i128;
        let mut corr = 0;
        for _ in 0..30_000 {
            // 300 s
            let ts = t as i128;
            let p = c.place(ts, PKT, ts + PKT as i128, false);
            corr += (p.adjust != 0) as u32;
            t += PKT as f64 * (1.0 + ppm * 1e-6);
            let after = t as i128;
            let next = c.next().unwrap() as i128;
            worst = worst.max((after - next).abs());
        }
        (worst, corr)
    }

    #[test]
    fn drift_stays_within_5ms() {
        for ppm in [-200.0, -5.0, 5.0, 50.0, 200.0] {
            let (worst, corr) = drift_run(ppm);
            assert!(
                worst <= (SR / 200) as i128,
                "ppm {ppm}: worst offset {worst} frames"
            );
            if ppm.abs() >= 50.0 {
                assert!(corr > 0, "ppm {ppm}: no corrections");
            }
        }
    }

    #[test]
    fn gap_inserts_silence() {
        let mut c = SourceClock::new();
        c.place(0, PKT, PKT as i128, false);
        let p = c.place(PKT as i128 + 4800, PKT, 10_000, false); // 100 ms hole
        assert_eq!(p.silence_frames, 4800);
        assert_eq!(p.start, PKT as u64 + 4800);
    }

    #[test]
    fn stall_guard_reanchors_to_arrival() {
        let mut c = SourceClock::new();
        c.place(0, PKT, PKT as i128, false);
        // contiguous timestamps but the packet only arrives 2 s later (source went silent)
        let p = c.place(PKT as i128, PKT, 96_000, false);
        assert_eq!(p.start, 96_000 - PKT as u64);
        assert!(p.silence_frames > 90_000);
    }

    #[test]
    fn negative_start_is_trimmed() {
        let mut c = SourceClock::new();
        let p = c.place(-100, PKT, 400, false);
        assert_eq!((p.start, p.skip_front), (0, 100));
        assert_eq!(c.next(), Some(380));
    }

    #[test]
    fn adjust_dup_and_drop() {
        let mut v = vec![1.0, 2.0, 3.0, 4.0];
        apply_adjust(&mut v, 1);
        assert_eq!(v, vec![1.0, 2.0, 3.0, 4.0, 3.0, 4.0]);
        apply_adjust(&mut v, -1);
        apply_adjust(&mut v, -1);
        assert_eq!(v, vec![1.0, 2.0]);
        apply_adjust(&mut v, -1); // never empties a packet
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn accum_sums_wraps_and_drops_late() {
        let mut a = Accum::new(8);
        assert_eq!(a.add_at(0, &[1.0, 1.0, 2.0, 2.0]), 0);
        assert_eq!(a.add_at(1, &[3.0, 3.0]), 0);
        assert_eq!(a.drain(3), vec![1.0, 1.0, 5.0, 5.0, 0.0, 0.0]);
        // wrap around the ring
        for round in 0..5u64 {
            let s = 3 + round * 4;
            assert_eq!(a.add_at(s, &[1.0; 8]), 0);
            assert_eq!(a.drain(4), vec![1.0; 8]);
        }
        // late (before base) and too far ahead are dropped
        let base = a.base();
        assert_eq!(a.add_at(base - 1, &[1.0, 1.0, 1.0, 1.0]), 1);
        assert_eq!(a.add_at(base + 7, &[1.0; 4]), 1);
    }

    #[test]
    fn soft_clip_transparent_and_bounded() {
        for x in [-0.9f32, -0.5, 0.0, 0.3, 0.9] {
            assert_eq!(soft_clip(x), x);
        }
        for x in [0.95f32, 1.5, 10.0, 1000.0] {
            let y = soft_clip(x);
            assert!(y > 0.9 && y <= 1.0, "{x} -> {y}");
            assert_eq!(soft_clip(-x), -y);
        }
        assert!(soft_clip(1.0) < soft_clip(2.0));
        assert_eq!(soft_clip(f32::NAN), 0.0);
    }

    #[test]
    fn timestamps_do_not_accumulate_error() {
        assert_eq!(ts_us_for(1_000, 48_000), 1_001_000);
        assert_eq!(ts_us_for(0, 1024 * 3), 64_000);
    }
}
