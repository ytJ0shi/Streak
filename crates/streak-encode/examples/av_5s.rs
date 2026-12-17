//! 5 s of screen capture (HEVC/AMF) + 6 synthetic AAC tracks -> ReplayBuffer -> MP4, verified with ffprobe/ffmpeg.
//!
//! `$env:PATH = "$PWD\third_party\ffmpeg-n8.1-latest-win64-lgpl-shared-8.1\bin;$env:PATH"; cargo run --release -p streak-encode --example av_5s`
use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use streak_capture::clock::now_us;
use streak_capture::{CaptureConfig, CaptureSession, GpuContext, enumerate_monitors};
use streak_core::audio::{AudioChunk, SAMPLE_RATE, Track};
use streak_core::buffer::ReplayBuffer;
use streak_encode::{AudioEncoder, EncoderConfig, VideoEncoder, mux};

const TONES_HZ: [f64; 6] = [300.0, 500.0, 700.0, 900.0, 1100.0, 1300.0];

fn goertzel(x: &[f32], hz: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * hz / SAMPLE_RATE as f64;
    let c = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &v in x {
        let s = v as f64 + c * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let p = s1 * s1 + s2 * s2 - c * s1 * s2;
    p.sqrt() / x.len() as f64 * 2.0
}

#[allow(clippy::needless_range_loop)]
fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bin = root.join("third_party/ffmpeg-n8.1-latest-win64-lgpl-shared-8.1/bin");
    let ffprobe = bin.join("ffprobe.exe");
    let ffmpeg = bin.join("ffmpeg.exe");

    let monitors = enumerate_monitors()?;
    let cap_cfg = CaptureConfig {
        monitor: 0,
        fps: 60,
        output_size: Some((1920, 1080)),
        ..Default::default()
    };
    let (w, h) = cap_cfg.resolved_output_size(&monitors[cap_cfg.monitor]);
    let gpu = Arc::new(GpuContext::for_monitor(&monitors[cap_cfg.monitor])?);

    let buffer = Arc::new(ReplayBuffer::new(Duration::from_secs(30), 256 << 20));
    let b = buffer.clone();
    let mut venc = VideoEncoder::new(
        &gpu.device,
        EncoderConfig {
            width: w,
            height: h,
            fps: cap_cfg.fps,
            ..Default::default()
        },
        Box::new(move |p| b.push(p)),
    )?;
    let b = buffer.clone();
    let aenc = AudioEncoder::new_all(Box::new(move |p| b.push(p)))?;
    let mut streams = vec![venc.stream_info()];
    streams.extend(aenc.stream_infos());
    buffer.set_streams(streams);

    // Synthetic "streak-audio": 6 tracks, real-time cadence, QPC-aligned timestamps.
    let stop = Arc::new(AtomicBool::new(false));
    let ah = aenc.handle();
    let t_stop = stop.clone();
    let gen_thread = std::thread::spawn(move || {
        let t_start = now_us();
        let mut n: u64 = 0;
        while !t_stop.load(Ordering::Relaxed) {
            let idx = n * 1024;
            let ts_us = t_start + (idx as i128 * 1_000_000 / SAMPLE_RATE as i128) as i64;
            let ready = ts_us + 21_333; // a chunk exists once its last sample has been "captured"
            while now_us() < ready {
                std::thread::sleep(Duration::from_millis(1));
            }
            for (i, &track) in Track::ALL.iter().enumerate() {
                let mut samples = Vec::with_capacity(2048);
                for k in 0..1024u64 {
                    let t = (idx + k) as f64 / SAMPLE_RATE as f64;
                    let v = (0.3 * (2.0 * std::f64::consts::PI * TONES_HZ[i] * t).sin()) as f32;
                    samples.push(v);
                    samples.push(v);
                }
                ah.submit(AudioChunk {
                    track,
                    sample_index: idx,
                    ts_us,
                    samples,
                });
            }
            n += 1;
        }
    });

    let handle = venc.handle();
    let mut session = CaptureSession::start_with(
        gpu,
        cap_cfg,
        Box::new(venc.surface_pool()),
        Box::new(move |f| handle.submit(f)),
    )?;
    let cpu0 = process_cpu();
    std::thread::sleep(Duration::from_secs(5));
    session.stop();
    stop.store(true, Ordering::Relaxed);
    gen_thread.join().ok();
    let busy = aenc.busy_time();
    let dropped = aenc.handle().dropped();
    let cpu = process_cpu() - cpu0;
    venc.finish()?;
    aenc.finish()?;
    println!(
        "audio encode busy: {busy:?} over ~5 s (6 tracks, one thread), dropped chunks: {dropped}; process CPU incl. capture+video+synth: {cpu:?}"
    );

    let clip = buffer
        .snapshot(Duration::from_secs(30))
        .context("no clip")?;
    let out: PathBuf = ["out", "av_5s.mp4"].iter().collect();
    std::fs::create_dir_all("out")?;
    mux::write_mp4(&out, &clip.streams, &clip.packets)?;
    println!("wrote {} ({} packets)", out.display(), clip.packets.len());

    // Stream layout, titles, durations, start times.
    let o = Command::new(&ffprobe)
        .args(["-v", "error", "-show_entries"])
        .arg("stream=index,codec_name,codec_type,start_time,duration:stream_tags=title,language:stream_disposition=default")
        .args(["-of", "compact"])
        .arg(&out)
        .output()?;
    let txt = String::from_utf8_lossy(&o.stdout).to_string();
    print!("{txt}");
    let mut starts = vec![];
    let mut durs = vec![];
    for line in txt.lines().filter(|l| l.starts_with("stream|")) {
        let f = |k: &str| {
            line.split('|')
                .find_map(|p| p.strip_prefix(k))
                .and_then(|v| v.parse::<f64>().ok())
        };
        starts.push(f("start_time=").unwrap_or(f64::NAN));
        durs.push(f("duration=").unwrap_or(f64::NAN));
    }
    if starts.len() != 7 {
        bail!("expected 7 streams, got {}", starts.len());
    }
    let mut ok = true;
    for i in 1..7 {
        let d_start = (starts[i] - starts[0]).abs() * 1000.0;
        let d_dur = (durs[i] - durs[0]).abs() * 1000.0;
        let pass = d_start < 25.0 && d_dur < 21.4 + 10.0;
        ok &= pass;
        println!(
            "stream {i}: start delta {d_start:.1} ms, duration delta {d_dur:.1} ms {}",
            if pass { "OK" } else { "FAIL" }
        );
    }

    // Decode each audio stream and check tone.
    for i in 0..6 {
        let o = Command::new(&ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(&out)
            .args([
                "-map",
                &format!("0:a:{i}"),
                "-f",
                "f32le",
                "-ac",
                "2",
                "-ar",
                "48000",
                "-",
            ])
            .output()?;
        let raw: Vec<f32> = o
            .stdout
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        let left: Vec<f32> = raw.as_chunks::<2>().0.iter().map(|s| s[0]).collect();
        let mid = &left[left.len() / 4..left.len() * 3 / 4];
        let own = goertzel(mid, TONES_HZ[i]);
        let other = (0..6)
            .filter(|&j| j != i)
            .map(|j| goertzel(mid, TONES_HZ[j]))
            .fold(0.0, f64::max);
        let pass = own > 0.25 && other < 0.02;
        ok &= pass;
        println!(
            "audio {i} ({}): {} samples, tone {} Hz amp {own:.3}, max other tone {other:.4} {}",
            Track::ALL[i].title(),
            left.len(),
            TONES_HZ[i],
            if pass { "OK" } else { "FAIL" }
        );
    }
    if !ok {
        bail!("verification failed");
    }
    println!("ALL OK");
    Ok(())
}

/// Total CPU time (user+kernel) of this process.
fn process_cpu() -> Duration {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: out-parameters on the current-process pseudo handle.
    let _ = unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) * 100;
    Duration::from_nanos(t(k) + t(u))
}
