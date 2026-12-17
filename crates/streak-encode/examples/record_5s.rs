//! Capture 5 s of monitor 0 -> HEVC (AMF) -> collect packets -> MP4, then verify with ffprobe.
//!
//! Run with the FFmpeg DLLs on PATH:
//! `$env:PATH = "$PWD\third_party\ffmpeg-n8.1-latest-win64-lgpl-shared-8.1\bin;$env:PATH"; cargo run --release -p streak-encode --example record_5s`
use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use streak_capture::{CaptureConfig, CaptureSession, GpuContext, enumerate_monitors};
use streak_encode::{EncoderConfig, VideoEncoder, mux};

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();
    let monitors = enumerate_monitors()?;
    for m in &monitors {
        println!(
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
    let cap_cfg = CaptureConfig {
        monitor: 0,
        fps: 60,
        output_size: Some((1920, 1080)),
        ..Default::default()
    };
    let monitor = &monitors[cap_cfg.monitor];
    let (w, h) = cap_cfg.resolved_output_size(monitor);

    let gpu = Arc::new(GpuContext::for_monitor(monitor)?);
    let packets = Arc::new(Mutex::new(Vec::new()));
    let sink_packets = packets.clone();
    let mut enc = VideoEncoder::new(
        &gpu.device,
        EncoderConfig {
            width: w,
            height: h,
            fps: cap_cfg.fps,
            ..Default::default()
        },
        Box::new(move |p| sink_packets.lock().unwrap().push(p)),
    )?;
    let info = enc.stream_info();
    let handle = enc.handle();
    let mut session = CaptureSession::start_with(
        gpu,
        cap_cfg,
        Box::new(enc.surface_pool()),
        Box::new(move |f| handle.submit(f)),
    )?;

    std::thread::sleep(Duration::from_secs(5));
    session.stop();
    let cap = session.stats();
    let stats = enc.finish()?;
    println!("capture: {cap:?}\nencoder: {stats:?}");
    if let Some(e) = session.error() {
        bail!("capture error: {e}");
    }

    let out: PathBuf = ["out", "record_5s.mp4"].iter().collect();
    std::fs::create_dir_all("out")?;
    let packets = packets.lock().unwrap();
    mux::write_mp4(&out, &[info], &packets).context("write_mp4")?;
    println!("wrote {} ({} packets)", out.display(), packets.len());

    // ffprobe from third_party (workspace root = two levels above this crate)
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let ffprobe = root.join("third_party/ffmpeg-n8.1-latest-win64-lgpl-shared-8.1/bin/ffprobe.exe");
    let o = Command::new(ffprobe)
        .args(["-v", "error", "-count_frames", "-select_streams", "v:0"])
        .args([
            "-show_entries",
            "stream=codec_name,codec_tag_string,width,height,r_frame_rate,nb_read_frames,duration",
        ])
        .args(["-of", "default=nw=1"])
        .arg(&out)
        .output()
        .context("run ffprobe")?;
    println!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    Ok(())
}
