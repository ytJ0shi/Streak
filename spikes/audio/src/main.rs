//! Spike B: per-app audio tracks via WASAPI process loopback, "Rest" track, mic, master, timing.
mod proc;
mod sources;
mod timeline;
mod verify;

use anyhow::{Result, bail};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sources::{Config, Manager, RestMode, TrackCfg};
use timeline::{SR, qpc_100ns};

const TRACKS: [&str; 3] = ["game", "discord", "music"];

struct Tone {
    freq: u32,
    track: Option<&'static str>, // None => unmapped (Rest)
    launch_at: f64,              // seconds relative to recording start (negative = before)
    dur: f64,
}

fn scenario(name: &str) -> Result<(Vec<Tone>, RestMode)> {
    let t = |freq, track, launch_at, dur| Tone {
        freq,
        track,
        launch_at,
        dur,
    };
    Ok(match name {
        // 3 mapped + 2 rest + mic = 6 captures
        "include" => (
            vec![
                t(440, Some("game"), -3.0, 60.0),
                t(660, Some("discord"), -3.0, 60.0),
                t(880, Some("music"), -3.0, 60.0),
                t(1000, None, -3.0, 60.0),
                t(1200, None, -3.0, 60.0),
            ],
            RestMode::Include,
        ),
        // sessions appearing/disappearing in Rest while recording
        "dynamic" => (
            vec![
                t(440, Some("game"), -3.0, 60.0),
                t(660, Some("discord"), -3.0, 60.0),
                t(880, Some("music"), -3.0, 60.0),
                t(1000, None, -3.0, 60.0),
                t(1200, None, 5.0, 8.0),
                t(1400, None, -3.0, 9.0),
            ],
            RestMode::Include,
        ),
        // 3 mapped + 5 rest + mic = 9 captures
        "stress" => (
            vec![
                t(440, Some("game"), -3.0, 60.0),
                t(660, Some("discord"), -3.0, 60.0),
                t(880, Some("music"), -3.0, 60.0),
                t(1000, None, -3.0, 60.0),
                t(1200, None, -3.0, 60.0),
                t(1400, None, -3.0, 60.0),
                t(1600, None, -3.0, 60.0),
                t(1800, None, -3.0, 60.0),
            ],
            RestMode::Include,
        ),
        // alternative: one EXCLUDE client, exactly one mapped app
        "exclude" => (
            vec![
                t(440, Some("game"), -3.0, 60.0),
                t(660, None, -3.0, 60.0),
                t(880, None, -3.0, 60.0),
                t(1000, None, -3.0, 60.0),
            ],
            RestMode::Exclude,
        ),
        _ => bail!("unknown scenario {name}"),
    })
}

fn ffplay_path() -> std::path::PathBuf {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    root.join("third_party/ffmpeg-n8.1-latest-win64-lgpl-shared-8.1/bin/ffplay.exe")
}

fn spawn_tone(freq: u32, dur: f64) -> Result<std::process::Child> {
    Ok(std::process::Command::new(ffplay_path())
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
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?)
}

fn run_test(name: &str, secs: u64) -> Result<bool> {
    let (tones, rest_mode) = scenario(name)?;
    let mut tracks: Vec<TrackCfg> = TRACKS
        .iter()
        .map(|n| TrackCfg {
            name: n.to_string(),
            exes: vec![],
            pids: vec![],
        })
        .collect();
    if rest_mode == RestMode::Exclude {
        tracks.retain(|t| t.name == "game");
    }
    let cfg = Arc::new(Mutex::new(Config { tracks, rest_mode }));

    let mut children: Vec<std::process::Child> = Vec::new();
    let mut pending: Vec<&Tone> = Vec::new();
    for tone in &tones {
        if tone.launch_at < 0.0 {
            let c = spawn_tone(tone.freq, tone.dur)?;
            if let Some(tr) = tone.track {
                cfg.lock()
                    .unwrap()
                    .tracks
                    .iter_mut()
                    .find(|t| t.name == tr)
                    .unwrap()
                    .pids
                    .push(c.id());
            }
            println!(
                "launched sine {} Hz pid {} -> {}",
                tone.freq,
                c.id(),
                tone.track.unwrap_or("REST")
            );
            children.push(c);
        } else {
            pending.push(tone);
        }
    }
    std::thread::sleep(Duration::from_secs(3)); // let ffplay start

    let t0 = qpc_100ns();
    let session = Arc::new(sources::Session::new(t0));
    let mgr = Manager::start(cfg.clone(), session.clone());
    let cpu0 = verify::cpu_times();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        let el = start.elapsed().as_secs_f64();
        pending.retain(|tone| {
            if el >= tone.launch_at {
                if let Ok(c) = spawn_tone(tone.freq, tone.dur) {
                    if let Some(tr) = tone.track {
                        cfg.lock()
                            .unwrap()
                            .tracks
                            .iter_mut()
                            .find(|t| t.name == tr)
                            .unwrap()
                            .pids
                            .push(c.id());
                    }
                    println!(
                        "[t={el:.1}s] launched sine {} Hz pid {} -> {}",
                        tone.freq,
                        c.id(),
                        tone.track.unwrap_or("REST")
                    );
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
    let cpu1 = verify::cpu_times();
    let (ws, peak) = verify::working_set();
    mgr.stop();
    for mut c in children {
        let _ = c.kill();
        let _ = c.wait();
    }
    let cpu_pct = (cpu1 - cpu0) / wall * 100.0;
    println!(
        "\n== resource: CPU {cpu_pct:.2} % of one core avg over {wall:.1}s, working set {:.1} MB (peak {:.1} MB)",
        ws, peak
    );

    println!(
        "manager scan: {} scans, avg {:.1} ms",
        sources::SCAN_N.load(std::sync::atomic::Ordering::Relaxed),
        sources::SCAN_US.load(std::sync::atomic::Ordering::Relaxed) as f64
            / 1000.0
            / sources::SCAN_N
                .load(std::sync::atomic::Ordering::Relaxed)
                .max(1) as f64
    );
    let n_frames = (secs * SR) as usize;
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("out");
    std::fs::create_dir_all(&out)?;
    session.report_streams();
    let ok = verify::check(name, &session, &tones, n_frames, &out)?;
    Ok(ok)
}

fn run_real(args: &[String], secs: u64) -> Result<()> {
    let mut tracks: Vec<TrackCfg> = Vec::new();
    let mut rest_mode = RestMode::Include;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--map" => {
                let (n, v) = args[i + 1]
                    .split_once('=')
                    .ok_or_else(|| anyhow::anyhow!("--map name=exe1,exe2"))?;
                tracks.push(TrackCfg {
                    name: n.into(),
                    exes: v.split(',').map(|s| s.to_lowercase()).collect(),
                    pids: vec![],
                });
                i += 2;
            }
            "--rest-exclude" => {
                rest_mode = RestMode::Exclude;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let cfg = Arc::new(Mutex::new(Config { tracks, rest_mode }));
    let t0 = qpc_100ns();
    let session = Arc::new(sources::Session::new(t0));
    let mgr = Manager::start(cfg, session.clone());
    std::thread::sleep(Duration::from_secs(secs));
    mgr.stop();
    session.report_streams();
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("out");
    std::fs::create_dir_all(&out)?;
    verify::write_all(&session, "real", (secs * SR) as usize, &out)?;
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let secs = args
        .iter()
        .position(|a| a == "--secs")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(20u64);
    match args.first().map(String::as_str) {
        Some("test") => {
            let name = args.get(1).map(String::as_str).unwrap_or("include");
            let ok = run_test(name, secs)?;
            println!("\nRESULT {name}: {}", if ok { "PASS" } else { "FAIL" });
            if !ok {
                std::process::exit(1);
            }
        }
        Some("run") => run_real(&args[1..], secs)?,
        _ => println!(
            "usage: spike-audio test <include|dynamic|stress|exclude> [--secs N]\n       spike-audio run --map game=cs2.exe --map discord=Discord.exe --map music=Spotify.exe,AppleMusic.exe [--rest-exclude] [--secs N]"
        ),
    }
    Ok(())
}
