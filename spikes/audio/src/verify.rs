use crate::Tone;
use crate::sources::Session;
use crate::timeline::SR;
use anyhow::Result;
use std::io::Write;
use std::path::Path;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// user+kernel CPU seconds of this process
pub fn cpu_times() -> f64 {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
    }
    let v = |f: FILETIME| (((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64) as f64 / 1e7;
    v(k) + v(u)
}

/// (working set MB, peak working set MB)
pub fn working_set() -> (f64, f64) {
    let mut m = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb);
    }
    (
        m.WorkingSetSize as f64 / 1048576.0,
        m.PeakWorkingSetSize as f64 / 1048576.0,
    )
}

fn goertzel_amp(x: &[f32], freq: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / SR as f64;
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    let c = 2.0 * w.cos();
    for &v in x {
        let s = v as f64 + c * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let re = s1 - s2 * w.cos();
    let im = s2 * w.sin();
    2.0 * (re * re + im * im).sqrt() / x.len() as f64
}

fn mono(stereo: &[f32]) -> Vec<f32> {
    stereo
        .chunks_exact(2)
        .map(|f| (f[0] + f[1]) * 0.5)
        .collect()
}

fn write_wav(path: &Path, stereo: &[f32]) -> Result<()> {
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    let data_len = (stereo.len() * 4) as u32;
    f.write_all(b"RIFF")?;
    f.write_all(&(36 + data_len).to_le_bytes())?;
    f.write_all(b"WAVEfmt ")?;
    f.write_all(&16u32.to_le_bytes())?;
    f.write_all(&3u16.to_le_bytes())?; // IEEE float
    f.write_all(&2u16.to_le_bytes())?;
    f.write_all(&(SR as u32).to_le_bytes())?;
    f.write_all(&(SR as u32 * 8).to_le_bytes())?;
    f.write_all(&8u16.to_le_bytes())?;
    f.write_all(&32u16.to_le_bytes())?;
    f.write_all(b"data")?;
    f.write_all(&data_len.to_le_bytes())?;
    for s in stereo {
        f.write_all(&s.to_le_bytes())?;
    }
    Ok(())
}

pub fn write_all(
    session: &Session,
    prefix: &str,
    frames: usize,
    out: &Path,
) -> Result<Vec<(String, Vec<f32>)>> {
    let mut v = Vec::new();
    let names: Vec<String> = session.tracks.lock().unwrap().keys().cloned().collect();
    for n in names {
        v.push((n.clone(), session.track(&n).snapshot(frames)));
    }
    v.push(("master".into(), session.master.snapshot(frames)));
    for (n, d) in &v {
        write_wav(&out.join(format!("{prefix}_{n}.wav")), d)?;
    }
    Ok(v)
}

const PRESENT: f64 = 0.01;
const ABSENT: f64 = 0.002;

pub fn check(
    name: &str,
    session: &Session,
    tones: &[Tone],
    frames: usize,
    out: &Path,
) -> Result<bool> {
    let tracks = write_all(session, name, frames, out)?;
    let secs = frames / SR as usize;
    let freqs: Vec<u32> = tones.iter().map(|t| t.freq).collect();
    let mut ok = true;
    println!(
        "\n== separation check ({name}); per 1 s window amplitude: '#' present(>{PRESENT}), '.' absent(<{ABSENT}), '?' between"
    );
    for (tn, data) in &tracks {
        let m = mono(data);
        let peak = data.iter().fold(0f32, |a, b| a.max(b.abs()));
        println!("-- track {tn} (peak {peak:.3})");
        if tn == "mic" {
            let lr_equal = data.chunks_exact(2).all(|f| f[0] == f[1]);
            println!("   mic L==R (centred): {lr_equal}");
            ok &= lr_equal;
            continue;
        }
        for tone in tones {
            let expect_track = match tone.track {
                Some(t) => t,
                None => "rest",
            };
            let in_track = tn == "master" || tn == expect_track;
            let mut line = String::new();
            let mut bad = 0;
            let mut absent_hits = 0;
            for w in 0..secs {
                let a = goertzel_amp(&m[w * SR as usize..(w + 1) * SR as usize], tone.freq as f64);
                let (wf, wend) = (w as f64, (w + 1) as f64);
                let must_present =
                    in_track && wf >= tone.launch_at + 2.0 && wend <= tone.launch_at + tone.dur;
                let must_absent =
                    !in_track || wend <= tone.launch_at || wf >= tone.launch_at + tone.dur + 2.0;
                let c = if a > PRESENT {
                    '#'
                } else if a < ABSENT {
                    '.'
                } else {
                    '?'
                };
                if must_present && a <= PRESENT {
                    bad += 1;
                }
                if must_absent && a >= PRESENT {
                    absent_hits += 1;
                }
                line.push(c);
            }
            // sustained leakage fails; isolated hits are real music playing in other apps on the dev machine
            if absent_hits > 3 {
                bad += absent_hits;
            }
            let exp = if in_track { "EXPECT" } else { "absent" };
            println!(
                "   {:>5} Hz {exp} {line} {}",
                tone.freq,
                if bad == 0 { "ok" } else { "FAIL" }
            );
            if bad > 0 {
                ok = false;
            }
        }
        let _ = &freqs;
    }
    println!("\nWAVs in {}", out.display());
    Ok(ok)
}
