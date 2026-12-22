//! Capture -> encode -> replay buffer pipeline and its (re)start logic.

use crate::overlay_layer::{self, LayerEnv, OverlayLayer};
use anyhow::{Context, Result, bail};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use streak_capture::{
    CaptureConfig, CaptureSession, CaptureStats, GpuContext, HudHook, MonitorInfo,
    enumerate_monitors,
};
use streak_core::buffer::ReplayBuffer;
use streak_core::config::{Config, EncoderChoice, VideoCodec as CfgCodec};
use streak_core::packet::{Packet, Rational, StreamInfo};
use streak_encode::{
    EncoderConfig, EncoderPref, EncoderStats, VideoCodec, VideoEncoder, encoder_candidates,
};

/// Last packet pushed into the buffer, used to keep pts continuous across pipeline restarts.
#[derive(Default)]
pub struct Continuity {
    last: Option<(i64, i64)>, // (pts, ts_us)
}

pub type SharedContinuity = Arc<Mutex<Continuity>>;

/// Stream layout of the replay buffer: video (index 0), the audio streams once audio runs, then
/// overlay layers.
#[derive(Default)]
pub struct Streams {
    video: Option<StreamInfo>,
    audio: Vec<StreamInfo>,
    layers: Vec<StreamInfo>,
}

pub type SharedStreams = Arc<Mutex<Streams>>;

impl Streams {
    fn publish(&self, buffer: &ReplayBuffer) {
        let mut v: Vec<StreamInfo> = self.video.iter().cloned().collect();
        v.extend(self.audio.iter().cloned());
        v.extend(self.layers.iter().cloned());
        buffer.set_streams(v);
    }

    pub fn set_video(&mut self, info: StreamInfo, buffer: &ReplayBuffer) {
        self.video = Some(info);
        self.publish(buffer);
    }

    pub fn set_audio(&mut self, infos: Vec<StreamInfo>, buffer: &ReplayBuffer) {
        self.audio = infos;
        self.publish(buffer);
    }

    pub fn add_layer(&mut self, info: StreamInfo, buffer: &ReplayBuffer) {
        self.layers.push(info);
        self.publish(buffer);
    }

    /// Forgets layers (except `active`) whose packets have all left the buffer.
    pub fn prune_layers(&mut self, active: Option<u32>, buffer: &ReplayBuffer) {
        let before = self.layers.len();
        self.layers
            .retain(|l| Some(l.index) == active || buffer.has_packets(l.index));
        if self.layers.len() != before {
            self.publish(buffer);
        }
    }
}

pub struct Pipeline {
    /// KeyFraps overlay layer; `None` only if its thread could not be started.
    layer: Option<OverlayLayer>,
    session: CaptureSession,
    enc: VideoEncoder,
    /// GDI device name of the captured monitor (for toast placement).
    pub monitor_name: String,
    /// Output size in pixels.
    pub size: (u32, u32),
    /// Active encoder, e.g. "NVENC HEVC".
    pub encoder_label: String,
}

/// Picks the configured monitor (falling back to primary) and logs all monitors.
fn pick_monitor(cfg: &Config) -> Result<MonitorInfo> {
    let monitors = enumerate_monitors().context("enumerating monitors")?;
    for m in &monitors {
        tracing::info!(
            "monitor {}: {} {}x{} @ {} Hz{} [{}]",
            m.index,
            m.name,
            m.width,
            m.height,
            m.refresh_hz,
            if m.primary { " (primary)" } else { "" },
            m.adapter_name
        );
    }
    if let Some(m) = monitors.iter().find(|m| m.index == cfg.monitor as usize) {
        return Ok(m.clone());
    }
    tracing::warn!("monitor {} not found, falling back to primary", cfg.monitor);
    monitors
        .iter()
        .find(|m| m.primary)
        .or(monitors.first())
        .cloned()
        .context("no monitors found")
}

fn map_codec(c: CfgCodec) -> VideoCodec {
    match c {
        CfgCodec::Hevc => VideoCodec::Hevc,
        CfgCodec::H264 => VideoCodec::H264,
        CfgCodec::Av1 => VideoCodec::Av1,
    }
}

fn us_to_tb(us: i64, tb: Rational) -> i64 {
    (i128::from(us) * i128::from(tb.den) / (1_000_000 * i128::from(tb.num.max(1)))) as i64
}

/// True if clips can contain packets of both streams without re-initialising the muxer.
pub fn compatible(a: &StreamInfo, b: &StreamInfo) -> bool {
    a.codec_name == b.codec_name
        && a.width == b.width
        && a.height == b.height
        && a.frame_rate == b.frame_rate
        && a.time_base == b.time_base
}

impl Pipeline {
    pub fn start(
        cfg: &Config,
        buffer: &Arc<ReplayBuffer>,
        cont: &SharedContinuity,
        streams: &SharedStreams,
        hud: Option<HudHook>,
    ) -> Result<Pipeline> {
        let layer_name = overlay_layer::MAPPING_NAME;
        Self::start_with_layer(cfg, buffer, cont, streams, hud, layer_name)
    }

    /// [`Pipeline::start`] with the overlay layer's shared memory name (tests use their own).
    fn start_with_layer(
        cfg: &Config,
        buffer: &Arc<ReplayBuffer>,
        cont: &SharedContinuity,
        streams: &SharedStreams,
        hud: Option<HudHook>,
        layer_name: &str,
    ) -> Result<Pipeline> {
        let monitor = pick_monitor(cfg)?;
        let (w, h) = cfg.resolution.target_size(monitor.width, monitor.height);
        let kbps = cfg.video_bitrate_kbps(w, h, cfg.fps);
        tracing::info!(
            "pipeline: monitor {} ({}x{}) -> {w}x{h} @ {} fps, {:?}, {kbps} kbit/s",
            monitor.index,
            monitor.width,
            monitor.height,
            cfg.fps,
            cfg.codec
        );
        let cap_cfg = CaptureConfig {
            monitor: monitor.index,
            fps: cfg.fps,
            output_size: Some((w, h)),
            cursor: cfg.capture_cursor,
            ..Default::default()
        };
        let gpu = Arc::new(GpuContext::for_monitor(&monitor)?);

        let tb: Arc<OnceLock<Rational>> = Arc::new(OnceLock::new());
        let sink_buffer = buffer.clone();
        let sink_cont = cont.clone();
        let sink_tb = tb.clone();
        let main_ts_us = Arc::new(AtomicI64::new(0));
        let sink_ts_us = main_ts_us.clone();
        let mut offset: Option<i64> = None;
        let pref = match cfg.encoder {
            EncoderChoice::Auto => EncoderPref::Auto,
            EncoderChoice::Amf => EncoderPref::Amf,
            EncoderChoice::Nvenc => EncoderPref::Nvenc,
            EncoderChoice::Mf => EncoderPref::Mf,
        };
        let candidates = encoder_candidates(pref, gpu.vendor, map_codec(cfg.codec));
        let mut enc = VideoEncoder::new_auto(
            &gpu.device,
            EncoderConfig {
                codec: map_codec(cfg.codec),
                width: w,
                height: h,
                fps: cfg.fps,
                bitrate_bps: i64::from(kbps) * 1000,
                gop_secs: 2.0,
                ..Default::default()
            },
            &candidates,
            Box::new(move |mut p: Packet| {
                let mut c = sink_cont.lock().unwrap_or_else(|e| e.into_inner());
                let off = *offset.get_or_insert_with(|| match (c.last, sink_tb.get()) {
                    (Some((lpts, lts)), Some(&tb)) => {
                        lpts + us_to_tb(p.ts_us - lts, tb).max(1) - p.pts.min(p.dts)
                    }
                    _ => 0,
                });
                p.pts += off;
                p.dts += off;
                c.last = Some((p.pts, p.ts_us));
                drop(c);
                sink_ts_us.store(p.ts_us, Ordering::Release);
                sink_buffer.push(p);
            }),
        )?;
        let info = enc.stream_info();
        let _ = tb.set(info.time_base);

        // Keep old content only if clips stay valid; otherwise start fresh.
        let old = buffer.streams();
        if old.first().is_some_and(|o| !compatible(o, &info)) {
            tracing::warn!("encoder settings changed, clearing replay buffer");
            buffer.clear();
            streams
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .layers
                .clear();
            *cont.lock().unwrap_or_else(|e| e.into_inner()) = Continuity::default();
        }
        streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_video(info.clone(), buffer);

        let enc_label = enc.label().to_string();
        tracing::info!("encoder: {enc_label}");
        let handle = enc.handle();
        let session = CaptureSession::start_with_hud(
            gpu.clone(),
            cap_cfg,
            Box::new(enc.surface_pool()),
            Box::new(move |f| handle.submit(f)),
            hud,
        )?;
        // The overlay layer is optional: failing to start it never affects the recording.
        let layer = OverlayLayer::start(
            layer_name,
            LayerEnv {
                gpu,
                buffer: buffer.clone(),
                streams: streams.clone(),
                monitor: monitor.name.clone(),
                output: (w, h),
                fps: cfg.fps,
                codec: map_codec(cfg.codec),
                candidates,
                main_ts_us,
            },
        )
        .inspect_err(|e| tracing::warn!("overlay layer: {e:#}"))
        .ok();
        Ok(Pipeline {
            layer,
            session,
            enc,
            monitor_name: monitor.name.clone(),
            size: (w, h),
            encoder_label: enc_label,
        })
    }

    /// Error that ended the pipeline, if any.
    pub fn failure(&self) -> Option<String> {
        if let Some(e) = self.session.device_removed() {
            return Some(e);
        }
        if let Some(e) = self.session.error() {
            return Some(format!("capture: {e}"));
        }
        if let Some(e) = self.enc.error() {
            return Some(format!("encoder: {e}"));
        }
        if !self.session.is_running() {
            return Some("capture thread stopped".into());
        }
        None
    }

    pub fn stats(&self) -> (CaptureStats, EncoderStats) {
        (self.session.stats(), self.enc.stats())
    }

    pub fn shutdown(mut self) -> Result<EncoderStats> {
        self.layer = None;
        self.session.stop();
        let s = self.enc.finish();
        match s {
            Ok(s) => Ok(s),
            Err(e) => bail!("encoder finish: {e:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay_layer::fake::FakeProducer;
    use std::sync::atomic::{AtomicBool, AtomicU64};
    use std::time::Duration;
    use streak_capture::clock;
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};

    const OW: u32 = 480;
    const OH: u32 = 270;

    /// Semi-transparent panel, a moving disc and 1 px "text" (premultiplied BGRA).
    fn picture(n: u64) -> Vec<u8> {
        let mut out = vec![0u8; (OW * OH * 4) as usize];
        let cx = 40 + (n * 3 % u64::from(OW - 80)) as i64;
        for y in 0..i64::from(OH) {
            for x in 0..i64::from(OW) {
                let mut px = [60u8, 30, 20, 128];
                if (x - cx).pow(2) + (y - 190).pow(2) < 35 * 35 {
                    px = [0, 140, 200, 200];
                }
                // Glyph-like 5x7 blocks built from single pixels, three lines.
                let line = (y - 20) / 30;
                let (gx, gy) = ((x - 20).rem_euclid(9), (y - 20).rem_euclid(30));
                let glyph = (x - 20) / 9 + 31 * line;
                if (0..3).contains(&line)
                    && (20..OW as i64 - 20).contains(&x)
                    && y >= 20
                    && gx < 5
                    && gy < 7
                    && ((glyph * 2654435761) >> ((gy * 5 + gx) % 31)) & 1 == 1
                {
                    px = [255, 255, 255, 255];
                }
                if x < 4 || y < 4 || x >= i64::from(OW) - 4 || y >= i64::from(OH) - 4 {
                    px = [0, 255, 0, 255];
                }
                let i = ((y * i64::from(OW) + x) * 4) as usize;
                out[i..i + 4].copy_from_slice(&px);
            }
        }
        out
    }

    fn thread_cpu_100ns() -> u64 {
        let (mut c, mut e, mut k, mut u) = Default::default();
        // SAFETY: pseudo-handle of the current thread and valid out-parameters.
        let _ = unsafe { GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u) };
        let v = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        v(k) + v(u)
    }

    struct Fake {
        alive: AtomicBool,
        stop: AtomicBool,
        animate: AtomicBool,
        x: AtomicU64,
        cpu: AtomicU64,
    }

    /// CPU of this process minus the fake producer, in percent of one core.
    fn measure(fake: &Fake, secs: u64) -> f64 {
        let sample = || {
            (
                crate::sys::process_cpu_100ns(),
                fake.cpu.load(Ordering::Relaxed),
                clock::now_us(),
            )
        };
        let a = sample();
        std::thread::sleep(Duration::from_secs(secs));
        let b = sample();
        ((b.0 - a.0) as f64 - (b.1 - a.1) as f64) / 10.0 / (b.2 - a.2) as f64 * 100.0
    }

    fn save(buffer: &ReplayBuffer, path: &std::path::Path) {
        let mut clip = buffer.snapshot(Duration::from_secs(6)).unwrap();
        crate::trim_to_common_end(&mut clip);
        for s in &clip.streams {
            let n = clip.packets.iter().filter(|p| p.stream == s.index).count();
            println!(
                "  stream {} {}x{} layer={:?}: {n} packets",
                s.index, s.width, s.height, s.layer
            );
        }
        streak_encode::mux::write_mp4(path, &clip.streams, &clip.packets).unwrap();
        println!("wrote {}", path.display());
    }

    /// Real capture + encoders with a fake KeyFraps. Needs a hardware encoder and a desktop:
    /// `STREAK_LAYER_TEST_DIR=<dir> cargo test --release -p streak layer_end_to_end -- --ignored --nocapture`
    #[test]
    #[ignore = "uses the GPU and records the primary monitor"]
    fn layer_end_to_end() {
        let dir = std::path::PathBuf::from(
            std::env::var_os("STREAK_LAYER_TEST_DIR").unwrap_or_else(|| "out".into()),
        );
        std::fs::create_dir_all(&dir).unwrap();
        let monitor = enumerate_monitors()
            .unwrap()
            .into_iter()
            .find(|m| m.primary)
            .unwrap();
        let cfg = Config {
            monitor: monitor.index as u32,
            fps: 60,
            ..Config::default()
        };

        let producer = FakeProducer::new();
        let name = producer.name.clone();
        let fake = Arc::new(Fake {
            alive: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            animate: AtomicBool::new(true),
            x: AtomicU64::new(100),
            cpu: AtomicU64::new(0),
        });
        let (mx, my) = (monitor.x, monitor.y);
        let f = fake.clone();
        let thread = std::thread::spawn(move || {
            let mut n = 0u64;
            let mut at = 0;
            while !f.stop.load(Ordering::Relaxed) {
                if f.alive.load(Ordering::Relaxed) {
                    // SAFETY: no arguments, cannot fail.
                    let now = unsafe { GetTickCount64() };
                    producer.beat(now);
                    // KeyFraps hides its window only while the consumer heartbeat is fresh.
                    let beat = producer.consumer_beat();
                    producer.set_flags(beat != 0 && now.saturating_sub(beat) < 3000, true);
                    let x = f.x.load(Ordering::Relaxed);
                    if n == 0 || at != x || f.animate.load(Ordering::Relaxed) {
                        n += 1;
                        at = x;
                        producer.publish(n, mx + x as i32, my + 120, OW, OH, &picture(n));
                    }
                }
                f.cpu.store(thread_cpu_100ns(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(16));
            }
            producer.consumer_beat()
        });

        let buffer = Arc::new(ReplayBuffer::new(Duration::from_secs(20), 1 << 30));
        let cont = SharedContinuity::default();
        let streams = SharedStreams::default();
        let pipe = Pipeline::start_with_layer(&cfg, &buffer, &cont, &streams, None, &name).unwrap();
        std::thread::sleep(Duration::from_secs(3));
        println!("CPU layer off: {:.2} % of one core", measure(&fake, 10));
        fake.alive.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(4));
        println!(
            "CPU layer on, overlay changing at 60 Hz: {:.2} %",
            measure(&fake, 10)
        );
        fake.animate.store(false, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(1));
        println!("CPU layer on, overlay static: {:.2} %", measure(&fake, 10));
        fake.animate.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(7));
        save(&buffer, &dir.join("layer-test.mp4"));
        // Move the overlay: a new layer that starts in the middle of the clip.
        fake.x.store(700, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(3));
        save(&buffer, &dir.join("layer-test-moved.mp4"));
        println!("capture/encoder: {:?}", pipe.stats());
        assert_eq!(pipe.failure(), None);
        pipe.shutdown().unwrap();
        fake.stop.store(true, Ordering::Relaxed);
        assert_eq!(thread.join().unwrap(), 0, "heartbeat withdrawn on stop");
    }

    /// Records the running KeyFraps (Streak mode on) on the primary monitor for a few seconds:
    /// `STREAK_LAYER_TEST_DIR=<dir> cargo test --release -p streak layer_from_keyfraps -- --ignored --nocapture`
    #[test]
    #[ignore = "uses the GPU, records the primary monitor and needs KeyFraps in Streak mode"]
    fn layer_from_keyfraps() {
        let dir = std::path::PathBuf::from(
            std::env::var_os("STREAK_LAYER_TEST_DIR").unwrap_or_else(|| "out".into()),
        );
        std::fs::create_dir_all(&dir).unwrap();
        let monitor = enumerate_monitors()
            .unwrap()
            .into_iter()
            .find(|m| m.primary)
            .unwrap();
        let cfg = Config {
            monitor: monitor.index as u32,
            ..Config::default()
        };
        let buffer = Arc::new(ReplayBuffer::new(Duration::from_secs(20), 1 << 30));
        let streams = SharedStreams::default();
        let pipe =
            Pipeline::start(&cfg, &buffer, &SharedContinuity::default(), &streams, None).unwrap();
        std::thread::sleep(Duration::from_secs(14));
        save(&buffer, &dir.join("layer-keyfraps.mp4"));
        assert_eq!(pipe.failure(), None);
        pipe.shutdown().unwrap();
        assert!(buffer.streams().iter().any(|s| s.layer.is_some()));
    }
}
