//! Offline HUD scan: `cargo run -p streak-capture --example hud_scan --release -- <clip.mp4> [hud_scale] [width height]`
//!
//! Spawns ffmpeg (child process) to crop the elimination-counter ROI at 4 fps as raw BGRA and runs the
//! reader + debounce on it. Set STREAK_FFMPEG to override the ffmpeg.exe path.
use std::io::Read;
use std::process::{Command, Stdio};
use streak_capture::hud::{ElimCounter, HudLayout, read_elim_counter};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let clip = args
        .first()
        .ok_or_else(|| anyhow::anyhow!("usage: hud_scan <clip.mp4> [hud_scale] [width height]"))?;
    let scale: f32 = args.get(1).map(|s| s.parse()).transpose()?.unwrap_or(1.0);
    let (fw, fh): (u32, u32) = match (args.get(2), args.get(3)) {
        (Some(w), Some(h)) => (w.parse()?, h.parse()?),
        _ => (1920, 1080),
    };
    let mut roi = HudLayout::new(fw, fh, scale).roi;
    // Validation aid: HUD_ROW=1 scans the "players left" row instead (36 px lower at 1080p).
    if let Ok(r) = std::env::var("HUD_ROW") {
        roi.y += (r.parse::<f32>()? * 36.0 * fh as f32 / 1080.0 * scale) as u32;
    }
    let ffmpeg = std::env::var("STREAK_FFMPEG").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../third_party/ffmpeg-n8.1-latest-win64-lgpl-shared-8.1/bin/ffmpeg.exe"
        )
        .to_string()
    });
    let fps = 4.0;
    let mut child = Command::new(ffmpeg)
        .args(["-v", "error", "-i", clip, "-vf"])
        .arg(format!(
            "fps={fps},crop={}:{}:{}:{}",
            roi.w, roi.h, roi.x, roi.y
        ))
        .args(["-f", "rawvideo", "-pix_fmt", "bgra", "-"])
        .stdout(Stdio::piped())
        .spawn()?;
    let mut out = child.stdout.take().unwrap();
    let frame_len = (roi.w * roi.h * 4) as usize;
    let mut buf = vec![0u8; frame_len];
    let mut counter = ElimCounter::new();
    let (mut n, mut unreadable, mut last): (u32, u32, Option<u32>) = (0, 0, None);
    println!("roi {roi:?} ({} bytes/sample)", frame_len);
    while out.read_exact(&mut buf).is_ok() {
        let t = n as f32 / fps;
        n += 1;
        let v = read_elim_counter(&buf, roi.w, roi.h, roi.w * 4);
        if v.is_none() {
            unreadable += 1;
            if std::env::var("HUD_VERBOSE").is_ok() {
                println!("t={t:.2}s unreadable");
            }
        }
        if let Some(c) = v {
            if v != last {
                println!("t={t:.2}s counter={c}");
            }
            last = v;
        }
        if let Some(k) = counter.on_sample(v) {
            println!(
                "t={t:.2}s KILL +{k} (now {})",
                counter.baseline().unwrap_or(0)
            );
        }
    }
    child.wait()?;
    println!("{n} samples, {unreadable} unreadable");
    Ok(())
}
