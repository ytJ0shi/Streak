//! One capture thread per audio source (process-tree loopback or microphone).

use crate::engine::{Shared, src_index};
use crate::timeline::{SR, SourceClock, apply_adjust};
use anyhow::{Context, Result, bail};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use streak_core::audio::Track;
use streak_core::config::MicChannel;
use wasapi::{
    AudioClient, Device, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat,
    initialize_mta,
};

#[derive(Debug, Clone)]
pub(crate) enum SourceKind {
    /// INCLUDE capture of a process tree.
    Process { pid: u32 },
    /// Capture device by friendly name, or the default capture device.
    Mic {
        device: Option<String>,
        channel: MicChannel,
        gain_db: f32,
    },
}

pub(crate) struct SourceHandle {
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl SourceHandle {
    pub fn request_stop(&self) {
        self.stop.store(true, Relaxed);
    }
    pub fn is_done(&self) -> bool {
        self.done.load(Relaxed)
    }
    pub fn join(&mut self) {
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub(crate) fn spawn(kind: SourceKind, track: Track, shared: Arc<Shared>) -> Result<SourceHandle> {
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let (s2, d2) = (stop.clone(), done.clone());
    let join = std::thread::Builder::new()
        .name(format!("audio-{}", track.title()))
        .spawn(move || {
            if let Err(e) = run(&kind, track, &shared, &s2) {
                tracing::warn!("audio source {kind:?} ({}) ended: {e:#}", track.title());
            }
            d2.store(true, Relaxed);
        })
        .context("spawning audio source thread")?;
    Ok(SourceHandle {
        stop,
        done,
        join: Some(join),
    })
}

/// Counts an active source for the track while alive.
struct ActiveGuard<'a>(&'a Shared, usize);
impl<'a> ActiveGuard<'a> {
    fn new(s: &'a Shared, idx: usize) -> Self {
        s.counters[idx].active.fetch_add(1, Relaxed);
        Self(s, idx)
    }
}
impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.counters[self.1].active.fetch_sub(1, Relaxed);
    }
}

fn find_capture_device(en: &DeviceEnumerator, name: &str) -> Result<Device> {
    let coll = en.get_device_collection(Direction::Capture)?;
    let want = name.to_lowercase();
    let mut partial = None;
    for d in &coll {
        let Ok(d) = d else { continue };
        let Ok(n) = d.get_friendlyname() else {
            continue;
        };
        let n = n.to_lowercase();
        if n == want {
            return Ok(d);
        }
        if partial.is_none() && n.contains(&want) {
            partial = Some(d);
        }
    }
    partial.with_context(|| format!("capture device '{name}' not found"))
}

fn run(kind: &SourceKind, track: Track, shared: &Shared, stop: &AtomicBool) -> Result<()> {
    let _ = initialize_mta().ok();
    let Some(idx) = src_index(track) else {
        bail!("not a source track")
    };
    let mic = matches!(kind, SourceKind::Mic { .. });
    let mut watch: Option<(DeviceEnumerator, String)> = None;
    let (mut client, channels) = match kind {
        SourceKind::Process { pid } => (
            AudioClient::new_application_loopback_client(*pid, true)?,
            2usize,
        ),
        SourceKind::Mic { device, .. } => {
            let en = DeviceEnumerator::new()?;
            let dev = match device {
                Some(n) => find_capture_device(&en, n)?,
                None => en.get_default_device(Direction::Capture)?,
            };
            if device.is_none() {
                watch = Some((en, dev.get_id()?));
            }
            let c = dev.get_iaudioclient()?;
            let native = c.get_mixformat()?.get_nchannels() as usize;
            tracing::info!(
                "mic '{}' ({native} ch)",
                dev.get_friendlyname().unwrap_or_default()
            );
            (c, if native == 1 { 1 } else { 2 })
        }
    };
    // Process loopback has no mix format: ask for 48 kHz f32 and let the engine convert.
    let fmt = WaveFormat::new(32, 32, SampleType::Float, SR as usize, channels, None);
    let block = fmt.get_blockalign() as usize;
    let period = if mic {
        client.get_device_period()?.0
    } else {
        0
    };
    client.initialize_client(
        &fmt,
        Direction::Capture,
        StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: period,
        },
        None,
    )?;
    let ev = client.set_get_eventhandle()?;
    let cap = client.get_audiocaptureclient()?;
    client.start_stream()?;
    let _active = ActiveGuard::new(shared, idx);

    let counters = &shared.counters[idx];
    let mut clock = SourceClock::new();
    let mut buf = vec![0u8; block * SR as usize / 2];
    let mut stereo: Vec<f32> = Vec::with_capacity(SR as usize / 10);
    let mut last_watch = Instant::now();
    let (mic_channel, mic_gain) = match kind {
        SourceKind::Mic {
            channel, gain_db, ..
        } => (*channel, 10f32.powf(*gain_db / 20.0)),
        SourceKind::Process { .. } => (MicChannel::Mix, 1.0),
    };
    let mut pick = MicPicker::new();
    while !stop.load(Relaxed) {
        let _ = ev.wait_for_event(50); // timeouts are normal for silent process streams
        if let Some((en, id)) = &watch
            && last_watch.elapsed() > Duration::from_secs(2)
        {
            last_watch = Instant::now();
            if let Ok(d) = en.get_default_device(Direction::Capture)
                && d.get_id().is_ok_and(|now| now != *id)
            {
                tracing::info!("default capture device changed; restarting mic");
                break;
            }
        }
        loop {
            let n = cap.get_next_packet_size()?.unwrap_or(0) as usize;
            if n == 0 {
                break;
            }
            if buf.len() < n * block {
                buf.resize(n * block, 0);
            }
            let (frames, info) = cap.read_from_device(&mut buf[..n * block])?;
            let frames = frames as usize;
            if frames == 0 {
                continue;
            }
            stereo.clear();
            for fr in buf[..frames * block].chunks_exact(block) {
                let l = f32::from_le_bytes([fr[0], fr[1], fr[2], fr[3]]);
                if channels == 2 {
                    let r = f32::from_le_bytes([fr[4], fr[5], fr[6], fr[7]]);
                    if mic {
                        let m = (pick.sample(mic_channel, l, r) * mic_gain).clamp(-1.0, 1.0);
                        stereo.extend([m, m]);
                    } else {
                        stereo.extend([l, r]);
                    }
                } else {
                    let m = if mic {
                        (l * mic_gain).clamp(-1.0, 1.0)
                    } else {
                        l
                    };
                    stereo.extend([m, m]);
                }
            }
            let ts_pos = shared.frame_of_qpc_100ns(info.timestamp);
            let pl = clock.place(
                ts_pos,
                frames,
                shared.now_frame(),
                info.flags.timestamp_error,
            );
            if pl.silence_frames > 0 {
                counters
                    .silence_frames
                    .fetch_add(pl.silence_frames, Relaxed);
                tracing::debug!(
                    "{}: {} frames of silence inserted",
                    track.title(),
                    pl.silence_frames
                );
            }
            if pl.adjust != 0 {
                let c = counters.drift_corrections.fetch_add(1, Relaxed) + 1;
                tracing::debug!(
                    "{}: drift correction {:+} frame (total {c})",
                    track.title(),
                    pl.adjust
                );
            }
            if pl.skip_front * 2 >= stereo.len() {
                continue;
            }
            stereo.drain(..pl.skip_front * 2);
            apply_adjust(&mut stereo, pl.adjust);
            shared.add(idx, pl.start, &stereo);
        }
    }
    let _ = client.stop_stream();
    Ok(())
}

/// Chooses the active channel of a stereo microphone device (an audio interface with the mic on
/// input 1 delivers silence on the right channel; averaging would cost 6 dB).
struct MicPicker {
    el: f32,
    er: f32,
}

impl MicPicker {
    /// Smoothing per sample at 48 kHz: time constant about 2 s.
    const ALPHA: f32 = 1.0 / (2.0 * 48_000.0);
    /// Energy ratio (power, 12 dB) above which one channel counts as the only active one.
    const DOMINANCE: f32 = 16.0;

    fn new() -> Self {
        Self { el: 0.0, er: 0.0 }
    }

    fn sample(&mut self, mode: MicChannel, l: f32, r: f32) -> f32 {
        self.el += (l * l - self.el) * Self::ALPHA;
        self.er += (r * r - self.er) * Self::ALPHA;
        match mode {
            MicChannel::Left => l,
            MicChannel::Right => r,
            MicChannel::Mix => (l + r) * 0.5,
            MicChannel::Auto => {
                if self.el > self.er * Self::DOMINANCE {
                    l
                } else if self.er > self.el * Self::DOMINANCE {
                    r
                } else {
                    (l + r) * 0.5
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_follows_the_active_channel() {
        let mut p = MicPicker::new();
        let mut last = 0.0;
        for i in 0..48_000 {
            let l = if i % 2 == 0 { 0.1 } else { -0.1 };
            last = p.sample(MicChannel::Auto, l, 0.0);
        }
        assert!(
            (last.abs() - 0.1).abs() < 1e-6,
            "left kept at full level, got {last}"
        );
        assert_eq!(p.sample(MicChannel::Mix, 0.2, 0.0), 0.1);
        assert_eq!(p.sample(MicChannel::Right, 0.2, 0.4), 0.4);
    }
}
