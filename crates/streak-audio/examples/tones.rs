//! End-to-end check: ffplay sine tones (as renamed copies of ffplay.exe so exe matching is exercised)
//! feed the mapped tracks and "Rest"; verifies per-track separation (Goertzel), continuity (exactly
//! 48000 frames/s on every track, equal lengths, contiguous indices) and reports CPU / RAM / latency.
//!
//! `cargo run --release -p streak-audio --example tones -- [--secs 20]`
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use streak_audio::{
    AudioCapture, AudioChunk, AudioConfig, CHUNK_FRAMES, SAMPLE_RATE, Track, now_us,
};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

const SR: usize = SAMPLE_RATE as usize;

struct Tone {
    freq: u32,
    /// None = unmapped (lands in System)
    track: Option<Track>,
    launch_at: f64,
    dur: f64,
}

fn cpu_secs() -> f64 {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: plain out-parameters.
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
    }
    let v = |f: FILETIME| (((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64) as f64 / 1e7;
    v(k) + v(u)
}

fn working_set_mb() -> (f64, f64) {
    let mut m = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: plain out-parameter.
    unsafe {
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb);
    }
    (
        m.WorkingSetSize as f64 / 1048576.0,
        m.PeakWorkingSetSize as f64 / 1048576.0,
    )
}

fn goertzel(x: &[f32], freq: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / SR as f64;
    let c = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &v in x {
        let s = v as f64 + c * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let (re, im) = (s1 - s2 * w.cos(), s2 * w.sin());
    2.0 * (re * re + im * im).sqrt() / x.len() as f64
}

fn tone_exe(root: &Path, bin: &Path, track: Option<Track>) -> Result<PathBuf> {
    let name = match track {
        Some(Track::Game) => "tone-game.exe",
        Some(Track::Discord) => "tone-discord.exe",
        Some(Track::Music) => "tone-music.exe",
        _ => return Ok(bin.join("ffplay.exe")),
    };
    let dir = root.join("target").join("tones");
    std::fs::create_dir_all(&dir)?;
    let dst = dir.join(name);
    std::fs::copy(bin.join("ffplay.exe"), &dst).context("copying ffplay.exe")?;
    Ok(dst)
}

fn spawn_tone(exe: &Path, bin: &Path, freq: u32, dur: f64) -> Result<Child> {
    let path = format!(
        "{};{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    Ok(Command::new(exe)
        .env("PATH", path)
        .args([
            "-nodisp",
            "-autoexit",
            "-loglevel",
            "quiet",
            "-af",
            "volume=0.4",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg(format!("sine=frequency={freq}:duration={dur}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?)
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init()
        .ok();
    let args: Vec<String> = std::env::args().collect();
    let secs: usize = args
        .iter()
        .position(|a| a == "--secs")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let bin = root.join("third_party/ffmpeg-n8.1-latest-win64-lgpl-shared-8.1/bin");
    if !bin.join("ffplay.exe").exists() {
        bail!("ffplay.exe not found in {}", bin.display());
    }
    let tones = [
        Tone {
            freq: 440,
            track: Some(Track::Game),
            launch_at: -3.0,
            dur: 120.0,
        },
        Tone {
            freq: 660,
            track: Some(Track::Discord),
            launch_at: -3.0,
            dur: 120.0,
        },
        Tone {
            freq: 880,
            track: Some(Track::Music),
            launch_at: -3.0,
            dur: 120.0,
        },
        Tone {
            freq: 1000,
            track: None,
            launch_at: -3.0,
            dur: 120.0,
        },
        Tone {
            freq: 1200,
            track: None,
            launch_at: -3.0,
            dur: 120.0,
        },
        // appears and disappears while recording
        Tone {
            freq: 1400,
            track: None,
            launch_at: 5.0,
            dur: 8.0,
        },
    ];
    let mut children = Vec::new();
    let mut pending: Vec<&Tone> = Vec::new();
    for t in &tones {
        if t.launch_at < 0.0 {
            children.push(spawn_tone(
                &tone_exe(&root, &bin, t.track)?,
                &bin,
                t.freq,
                t.dur,
            )?);
        } else {
            pending.push(t);
        }
    }
    std::thread::sleep(Duration::from_secs(3));

    let cfg = AudioConfig {
        game_apps: vec!["TONE-GAME.exe".into()],
        discord_apps: vec!["tone-discord.exe".into()],
        music_apps: vec!["tone-music.exe".into()],
        ..AudioConfig::default()
    };
    let chunks: Arc<Mutex<Vec<AudioChunk>>> = Arc::default();
    let lat: Arc<Mutex<Vec<i64>>> = Arc::default();
    let (c2, l2) = (chunks.clone(), lat.clone());
    let cpu0 = cpu_secs();
    let start = Instant::now();
    let cap = AudioCapture::start(&cfg, move |c| {
        if c.track == Track::Master {
            // delay between the end of the chunk and its delivery
            let end = c.ts_us + (CHUNK_FRAMES as i64 * 1_000_000 / SR as i64);
            if let Ok(mut l) = l2.lock() {
                l.push(now_us() - end);
            }
        }
        if let Ok(mut v) = c2.lock() {
            v.push(c);
        }
    })?;
    while start.elapsed() < Duration::from_secs(secs as u64) {
        let el = start.elapsed().as_secs_f64();
        pending.retain(|t| {
            if el >= t.launch_at {
                if let Ok(exe) = tone_exe(&root, &bin, t.track)
                    && let Ok(c) = spawn_tone(&exe, &bin, t.freq, t.dur)
                {
                    println!("[t={el:.1}s] launched {} Hz (Rest)", t.freq);
                    children.push(c);
                }
                false
            } else {
                true
            }
        });
        std::thread::sleep(Duration::from_millis(50));
    }
    let wall = start.elapsed().as_secs_f64();
    let cpu = (cpu_secs() - cpu0) / wall * 100.0;
    let (ws, peak) = working_set_mb();
    let stats = cap.stats();
    let t_stop_call = cap_t(&cap);
    cap.stop();
    let t_end = now_us();
    for mut c in children {
        let _ = c.kill();
        let _ = c.wait();
    }
    println!(
        "CPU {cpu:.2} % of one core (whole process, {wall:.1} s), working set {ws:.1} MB (peak {peak:.1} MB; includes the {}-chunk test recording)",
        chunks.lock().map(|v| v.len()).unwrap_or(0)
    );
    println!(
        "scans: {} avg {:.2} ms",
        stats.scans,
        stats.scan_avg_us as f64 / 1000.0
    );
    for t in Track::ALL {
        let s = stats.track(t);
        println!(
            "{:<8} sources {} silence_frames {} drift_corr {} late_dropped {}",
            t.title(),
            s.active_sources,
            s.silence_frames,
            s.drift_corrections,
            s.late_dropped_frames
        );
    }

    let chunks = chunks.lock().map_err(|_| anyhow::anyhow!("poisoned"))?;
    let l = lat.lock().map_err(|_| anyhow::anyhow!("poisoned"))?;
    let (lmin, lmax) = (
        l.iter().min().copied().unwrap_or(0),
        l.iter().max().copied().unwrap_or(0),
    );
    println!(
        "delivery latency after chunk end: min {:.0} ms avg {:.0} ms max {:.0} ms",
        lmin as f64 / 1e3,
        l.iter().sum::<i64>() as f64 / 1e3 / l.len().max(1) as f64,
        lmax as f64 / 1e3
    );

    let mut ok = true;
    let mut per: Vec<(Track, Vec<f32>)> = Vec::new();
    for t in Track::ALL {
        let mut data = Vec::new();
        let mut expect = 0u64;
        let mut ts_ok = true;
        for c in chunks.iter().filter(|c| c.track == t) {
            if c.sample_index != expect || c.samples.len() != CHUNK_FRAMES * 2 {
                ts_ok = false;
            }
            if c.ts_us != cap_ts(&chunks, c.sample_index) {
                ts_ok = false;
            }
            expect += CHUNK_FRAMES as u64;
            data.extend_from_slice(&c.samples);
        }
        let frames = data.len() / 2;
        println!(
            "{:<8} frames {frames} ({:.4} s) contiguous+aligned ts: {ts_ok}",
            t.title(),
            frames as f64 / SR as f64
        );
        ok &= ts_ok;
        per.push((t, data));
    }
    let n = per[0].1.len();
    let equal = per.iter().all(|(_, d)| d.len() == n);
    let (lo, hi) = (
        (t_stop_call * SR as i64 / 1_000_000) as usize,
        (t_end_rel(t_end, &chunks) * SR as i64 / 1_000_000) as usize,
    );
    let near = (n / 2) + CHUNK_FRAMES >= lo && (n / 2) <= hi + CHUNK_FRAMES;
    println!(
        "all tracks equal length: {equal}; frames {} within wall-clock [{lo}, {hi}] (stop flushes to 'now'): {near}",
        n / 2
    );
    println!(
        "=> {:.3} frames/s over {:.2} s",
        (n / 2) as f64 / (hi as f64 / SR as f64),
        hi as f64 / SR as f64
    );
    ok &= equal && near;

    // separation: 1 s windows, 2 s settle after launch, 0.2 amplitude means present
    let secs_avail = (n / 2) / SR;
    for (t, data) in &per {
        if *t == Track::Mic {
            let lr = data.as_chunks::<2>().0.iter().all(|f| f[0] == f[1]);
            println!("Mic L==R: {lr}");
            ok &= lr;
            continue;
        }
        let mono: Vec<f32> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|f| (f[0] + f[1]) * 0.5)
            .collect();
        println!("-- {}", t.title());
        for tone in &tones {
            let owner = tone.track.unwrap_or(Track::System);
            let expected_here = *t == Track::Master || *t == owner;
            let mut line = String::new();
            let (mut missing, mut leaks) = (0, 0);
            for w in 0..secs_avail {
                let a = goertzel(&mono[w * SR..(w + 1) * SR], tone.freq as f64);
                let (ws, we) = (w as f64, (w + 1) as f64);
                let must =
                    expected_here && ws >= tone.launch_at + 2.0 && we <= tone.launch_at + tone.dur;
                let must_not =
                    !expected_here || we <= tone.launch_at || ws >= tone.launch_at + tone.dur + 2.0;
                line.push(if a > 0.01 {
                    '#'
                } else if a < 0.002 {
                    '.'
                } else {
                    '?'
                });
                missing += (must && a <= 0.01) as u32;
                leaks += (must_not && a >= 0.01) as u32;
            }
            // real apps on the dev machine may leak into System; tolerate isolated windows only
            let fail = missing > 0 || leaks > 3;
            println!(
                "   {:>5} Hz {} {line} {}",
                tone.freq,
                if expected_here { "EXPECT" } else { "absent" },
                if fail { "FAIL" } else { "ok" }
            );
            ok &= !fail;
        }
    }
    println!("\nRESULT: {}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        std::process::exit(1);
    }
    Ok(())
}

/// Expected `ts_us` of a chunk: first chunk's timestamp plus index/48 kHz.
fn cap_t(c: &AudioCapture) -> i64 {
    now_us() - c.t0_us()
}

/// Elapsed timeline time at `t_end` (the first chunk's ts is t0).
fn t_end_rel(t_end: i64, chunks: &[AudioChunk]) -> i64 {
    t_end - chunks.first().map_or(0, |f| f.ts_us)
}

fn cap_ts(chunks: &[AudioChunk], index: u64) -> i64 {
    chunks.first().map_or(0, |f| f.ts_us) + (index as u128 * 1_000_000 / SR as u128) as i64
}
