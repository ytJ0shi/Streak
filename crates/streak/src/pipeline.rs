//! Capture -> encode -> replay buffer pipeline and its (re)start logic.

use anyhow::{Context, Result, bail};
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

/// Stream layout of the replay buffer: video (index 0) plus the audio streams once audio runs.
#[derive(Default)]
pub struct Streams {
    video: Option<StreamInfo>,
    audio: Vec<StreamInfo>,
}

pub type SharedStreams = Arc<Mutex<Streams>>;

impl Streams {
    fn publish(&self, buffer: &ReplayBuffer) {
        let mut v: Vec<StreamInfo> = self.video.iter().cloned().collect();
        v.extend(self.audio.iter().cloned());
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
}

pub struct Pipeline {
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
            gpu,
            cap_cfg,
            Box::new(enc.surface_pool()),
            Box::new(move |f| handle.submit(f)),
            hud,
        )?;
        Ok(Pipeline {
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
        self.session.stop();
        let s = self.enc.finish();
        match s {
            Ok(s) => Ok(s),
            Err(e) => bail!("encoder finish: {e:#}"),
        }
    }
}
