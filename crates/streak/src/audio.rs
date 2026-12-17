//! Audio capture -> AAC encode -> replay buffer pipeline. Independent of the video pipeline.

use crate::pipeline::SharedStreams;
use anyhow::{Context, Result};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use streak_audio::{AudioCapture, AudioStats};
use streak_core::audio::{SAMPLE_RATE, Track};
use streak_core::buffer::ReplayBuffer;
use streak_core::config::Config;
use streak_core::packet::Packet;
use streak_encode::AudioEncoder;

/// Capture counts as stalled if no chunk set was emitted for this long.
const STALL_AFTER: Duration = Duration::from_secs(3);
/// AAC frame length in samples, the minimum pts step between sessions.
const FRAME: i64 = 1024;

/// Last packet (pts, ts_us) per audio stream, to keep pts continuous across restarts.
#[derive(Default)]
pub struct AudioContinuity {
    last: [Option<(i64, i64)>; 7],
}

pub type SharedAudioContinuity = Arc<Mutex<AudioContinuity>>;

fn us_to_samples(us: i64) -> i64 {
    (i128::from(us) * i128::from(SAMPLE_RATE) / 1_000_000) as i64
}

pub struct AudioPipeline {
    capture: AudioCapture,
    enc: AudioEncoder,
    last_emitted: u64,
    last_progress: Instant,
}

impl AudioPipeline {
    pub fn start(
        cfg: &Config,
        buffer: &Arc<ReplayBuffer>,
        streams: &SharedStreams,
        cont: &SharedAudioContinuity,
    ) -> Result<Self> {
        let sink_buffer = buffer.clone();
        let sink_cont = cont.clone();
        let mut offsets: [Option<i64>; 7] = [None; 7];
        let enc = AudioEncoder::new(
            &Track::ALL,
            i64::from(cfg.audio.bitrate_kbps) * 1000,
            Box::new(move |mut p: Packet| {
                let i = (p.stream as usize).min(6);
                let mut c = sink_cont.lock().unwrap_or_else(|e| e.into_inner());
                let off = *offsets[i].get_or_insert_with(|| match c.last[i] {
                    Some((lpts, lts)) => {
                        lpts + us_to_samples(p.ts_us - lts).max(FRAME) - p.pts.min(p.dts)
                    }
                    None => 0,
                });
                p.pts += off;
                p.dts += off;
                c.last[i] = Some((p.pts, p.ts_us));
                drop(c);
                sink_buffer.push(p);
            }),
        )
        .context("creating AAC encoder")?;
        let handle = enc.handle();
        let capture = AudioCapture::start(&cfg.audio, move |chunk| handle.submit(chunk))
            .context("starting audio capture")?;
        streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_audio(enc.stream_infos(), buffer);
        Ok(Self {
            capture,
            enc,
            last_emitted: 0,
            last_progress: Instant::now(),
        })
    }

    /// Error that ended the pipeline, if any (encoder failure or a capture that stopped emitting).
    pub fn failure(&mut self) -> Option<String> {
        if let Some(e) = self.enc.error() {
            return Some(format!("encoder: {e}"));
        }
        let n = self.capture.stats().chunks_emitted;
        if n != self.last_emitted {
            self.last_emitted = n;
            self.last_progress = Instant::now();
        } else if self.last_progress.elapsed() > STALL_AFTER {
            return Some("capture stalled".into());
        }
        None
    }

    /// Capture counters, AAC busy time, chunks dropped by the encoder queue.
    pub fn stats(&self) -> (AudioStats, Duration, u64) {
        (
            self.capture.stats(),
            self.enc.busy_time(),
            self.enc.handle().dropped(),
        )
    }

    /// Stops capture (flushing its tail) and then the encoder.
    pub fn shutdown(self) -> Result<()> {
        self.capture.stop();
        self.enc.finish()
    }
}
