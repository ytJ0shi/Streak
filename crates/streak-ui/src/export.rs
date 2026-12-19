//! Export: size-targeted Discord/YouTube re-encodes and stream-copy "Original" cuts via a bundled
//! `ffmpeg.exe` child process, with progress, cancel and estimates.

use crate::{editor, ff, library, media};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager, State};

const MB: f64 = 1_000_000.0;
const AUDIO_KBPS: f64 = 128.0;
const YT_AUDIO_KBPS: f64 = 192.0;

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum Preset {
    Discord,
    DiscordNitro,
    Youtube,
    Original,
}

impl Preset {
    fn suffix(self) -> &'static str {
        match self {
            Self::Discord => "discord",
            Self::DiscordNitro => "discordNitro",
            Self::Youtube => "youtube",
            Self::Original => "original",
        }
    }
    fn limit_bytes(self) -> Option<f64> {
        match self {
            Self::Discord => Some(20.0 * MB),
            Self::DiscordNitro => Some(50.0 * MB),
            _ => None,
        }
    }
}

#[derive(Deserialize, Clone, Debug)]
pub struct ReqTrack {
    pub index: u32,
    pub gain: f64,
    pub muted: bool,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ExportRequest {
    pub name: String,
    pub in_s: f64,
    pub out_s: f64,
    pub preset: Preset,
    pub tracks: Vec<ReqTrack>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ExportEstimate {
    pub size_bytes: u64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub video_kbps: u32,
    pub codec: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ProgressEv {
    job_id: String,
    progress: f64,
    eta_s: f64,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct DoneEv {
    job_id: String,
    path: String,
    size_bytes: u64,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ErrEv {
    job_id: String,
    message: String,
}

#[derive(Default)]
pub struct Job {
    cancelled: AtomicBool,
    child: Mutex<Option<Child>>,
}

impl Job {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(c) = self
            .child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            let _ = c.kill();
        }
    }
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
pub struct Exports {
    jobs: Mutex<HashMap<String, Arc<Job>>>,
    next: AtomicU64,
}

/// Video plan shared by the estimate and the encoder command line.
#[derive(Debug, Clone)]
struct Plan {
    width: u32,
    height: u32,
    fps: f64,
    video_kbps: u32,
    h265: bool,
    copy: bool,
}

struct Source {
    probe: media::Probe,
    file_bytes: u64,
    n_audio: usize,
}

fn even(v: f64) -> u32 {
    ((v.round() as u32) & !1).max(2)
}

fn plan(req: &ExportRequest, src: &Source) -> Plan {
    let dur = (req.out_s - req.in_s).max(0.1);
    let p = &src.probe;
    let (w, h, fps) = (p.width.max(2), p.height.max(2), p.fps);
    match req.preset {
        Preset::Original => Plan {
            width: w,
            height: h,
            fps,
            video_kbps: (src.file_bytes as f64 * 8.0 / p.duration_s.max(0.1) / 1000.0) as u32,
            h265: false,
            copy: true,
        },
        Preset::Youtube => {
            let src_kbps = src.file_bytes as f64 * 8.0 / p.duration_s.max(0.1) / 1000.0;
            Plan {
                width: w,
                height: h,
                fps,
                video_kbps: (src_kbps * 1.5).clamp(2000.0, 60_000.0) as u32,
                h265: true,
                copy: false,
            }
        }
        Preset::Discord | Preset::DiscordNitro => {
            let limit = req.preset.limit_bytes().unwrap_or(20.0 * MB);
            let kbps = (limit * 8.0 * 0.92 / dur / 1000.0 - AUDIO_KBPS).max(100.0);
            let target_h = if kbps < 1000.0 {
                480
            } else if kbps < 2500.0 {
                720
            } else {
                h
            };
            let th = target_h.min(h);
            let tw = if th == h {
                w
            } else {
                even(f64::from(w) * f64::from(th) / f64::from(h))
            };
            let fps = if kbps < 1200.0 && fps > 30.5 {
                30.0
            } else {
                fps
            };
            Plan {
                width: tw,
                height: th,
                fps,
                video_kbps: kbps as u32,
                h265: false,
                copy: false,
            }
        }
    }
}

fn source(clips: &Path, name: &str) -> Result<Source, String> {
    library::valid_name(name)?;
    let path = clips.join(name);
    let probe = media::probe(&path).map_err(|e| format!("{e:#}"))?;
    let file_bytes = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
    let (n_audio, _) = editor::stream_info(&path).map_err(|e| format!("{e:#}"))?;
    Ok(Source {
        probe,
        file_bytes,
        n_audio,
    })
}

fn validate(req: &mut ExportRequest, src: &Source) -> Result<(), String> {
    if !req.in_s.is_finite() || !req.out_s.is_finite() {
        return Err("invalid selection".into());
    }
    let d = src.probe.duration_s;
    req.in_s = req.in_s.clamp(0.0, d);
    req.out_s = req.out_s.clamp(0.0, d);
    if req.out_s - req.in_s < 0.1 {
        return Err("selection is too short".into());
    }
    Ok(())
}

fn estimate_for(clips: &Path, req: &ExportRequest) -> Result<ExportEstimate, String> {
    let mut req = req.clone();
    let src = source(clips, &req.name)?;
    validate(&mut req, &src)?;
    let pl = plan(&req, &src);
    let dur = req.out_s - req.in_s;
    let size = match req.preset {
        Preset::Original => src.file_bytes as f64 * dur / src.probe.duration_s.max(0.1),
        Preset::Youtube => (f64::from(pl.video_kbps) + YT_AUDIO_KBPS) * 125.0 * dur,
        _ => (f64::from(pl.video_kbps) + AUDIO_KBPS) * 125.0 * dur,
    };
    Ok(ExportEstimate {
        size_bytes: size as u64,
        width: pl.width,
        height: pl.height,
        fps: pl.fps,
        video_kbps: pl.video_kbps,
        codec: if pl.copy {
            "copy".into()
        } else if pl.h265 {
            "hevc".into()
        } else {
            "h264".into()
        },
    })
}

/// Audio filter graph ending in `[a]`, or `None` for no audio.
fn audio_graph(tracks: &[ReqTrack], n_audio: usize) -> Option<String> {
    let get = |i: u32| {
        tracks
            .iter()
            .find(|t| t.index == i)
            .map_or((1.0, false), |t| (t.gain.clamp(0.0, 2.0), t.muted))
    };
    if n_audio == 0 {
        return None;
    }
    let others: Vec<(u32, f64)> = (1..n_audio as u32)
        .filter_map(|i| {
            let (g, m) = get(i);
            (!m).then_some((i, g))
        })
        .collect();
    let untouched = (1..n_audio as u32).all(|i| {
        let (g, m) = get(i);
        !m && (g - 1.0).abs() < 1e-3
    });
    if untouched {
        let (g, m) = get(0);
        return (!m).then(|| format!("[0:a:0]volume={g:.4}[a]"));
    }
    if others.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = others
        .iter()
        .map(|(i, g)| format!("[0:a:{i}]volume={g:.4}[v{i}]"))
        .collect();
    let ins: String = others.iter().map(|(i, _)| format!("[v{i}]")).collect();
    parts.push(format!(
        "{ins}amix=inputs={}:normalize=0:duration=longest,alimiter=limit=0.97[a]",
        others.len()
    ));
    Some(parts.join(";"))
}

fn os(s: impl Into<OsString>) -> OsString {
    s.into()
}

#[allow(clippy::too_many_arguments)]
fn build_args(
    clip: &Path,
    out: &Path,
    req: &ExportRequest,
    src: &Source,
    pl: &Plan,
    video_kbps: u32,
    enc: &str,
    hw: bool,
) -> Vec<OsString> {
    let dur = req.out_s - req.in_s;
    let mut a: Vec<OsString> = ["-v", "error", "-progress", "pipe:1", "-nostats"]
        .map(os)
        .into();
    if pl.copy {
        a.extend(
            [
                "-ss".into(),
                format!("{:.3}", req.in_s),
                "-to".into(),
                format!("{:.3}", req.out_s),
                "-protocol_whitelist".into(),
                "file".into(),
                "-f".into(),
                "mov".into(),
                "-i".into(),
            ]
            .map(os),
        );
        a.push(clip.into());
        a.extend(
            [
                "-map",
                "0",
                "-c",
                "copy",
                "-map_chapters",
                "0",
                "-avoid_negative_ts",
                "make_zero",
                "-movflags",
                "+faststart",
            ]
            .map(os),
        );
        a.push(out.into());
        return a;
    }
    if hw {
        a.extend(["-hwaccel", "d3d11va"].map(os));
    }
    a.extend(
        [
            "-ss".into(),
            format!("{:.3}", req.in_s),
            "-protocol_whitelist".into(),
            "file".into(),
            "-f".into(),
            "mov".into(),
            "-i".into(),
        ]
        .map(os),
    );
    a.push(clip.into());
    a.extend(["-t".into(), format!("{dur:.3}")].map(os));
    let mut vf = String::from("[0:v:0]");
    if pl.height != src.probe.height {
        vf += &format!("scale={}:{},", pl.width, pl.height);
    }
    if (pl.fps - src.probe.fps).abs() > 0.01 {
        vf += &format!("fps={},", pl.fps);
    }
    vf += "format=nv12[v]";
    let audio = audio_graph(&req.tracks, src.n_audio);
    let graph = match &audio {
        Some(g) => format!("{vf};{g}"),
        None => vf,
    };
    a.extend(["-filter_complex".into(), graph, "-map".into(), "[v]".into()].map(os));
    if audio.is_some() {
        a.extend(["-map", "[a]", "-c:a", "aac"].map(os));
        let k = if pl.h265 { YT_AUDIO_KBPS } else { AUDIO_KBPS };
        a.extend(["-b:a".into(), format!("{k}k"), "-ac".into(), "2".into()].map(os));
    }
    let k = video_kbps;
    let maxk = (f64::from(k) * 1.2) as u32;
    a.extend(["-c:v", enc].map(os));
    if enc.ends_with("_nvenc") {
        a.extend(
            [
                "-preset".into(),
                "p5".into(),
                "-rc".into(),
                "vbr".into(),
                "-b:v".into(),
                format!("{k}k"),
                "-maxrate".into(),
                format!("{maxk}k"),
                "-bufsize".into(),
                format!("{}k", maxk * 2),
            ]
            .map(os),
        );
    } else if enc.ends_with("_amf") {
        a.extend(
            [
                "-usage".into(),
                "transcoding".into(),
                "-quality".into(),
                "quality".into(),
                "-rc".into(),
                "vbr_peak".into(),
                "-b:v".into(),
                format!("{k}k"),
                "-maxrate".into(),
                format!("{maxk}k"),
                "-bufsize".into(),
                format!("{}k", maxk * 2),
            ]
            .map(os),
        );
    } else {
        a.extend(["-b:v".into(), format!("{k}k")].map(os));
    }
    if pl.h265 {
        a.extend(["-tag:v", "hvc1"].map(os));
    }
    a.extend(
        [
            "-g".into(),
            format!("{}", (pl.fps * 2.0) as u32),
            "-movflags".into(),
            "+faststart".into(),
        ]
        .map(os),
    );
    a.push(out.into());
    a
}

enum RunErr {
    Cancelled,
    Failed(String),
}

/// Runs ffmpeg, feeding `on_p` with 0..1 progress parsed from `-progress pipe:1`.
fn run_ffmpeg(
    args: &[OsString],
    dur: f64,
    job: &Job,
    on_p: &mut dyn FnMut(f64),
) -> Result<(), RunErr> {
    let mut child = ff::command()
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| RunErr::Failed(format!("cannot start ffmpeg: {e}")))?;
    let stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    *job.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
    if job.is_cancelled() {
        job.cancel();
    }
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.take(64 * 1024).read_to_string(&mut s);
        }
        s
    });
    if let Some(o) = stdout {
        for line in BufReader::new(o).lines().map_while(Result::ok) {
            if let Some(v) = line.strip_prefix("out_time_us=")
                && let Ok(us) = v.trim().parse::<f64>()
            {
                on_p((us / 1e6 / dur).clamp(0.0, 1.0));
            }
        }
    }
    let child = job.child.lock().unwrap_or_else(|e| e.into_inner()).take();
    let status = child.map(|mut c| c.wait());
    let err = err_thread.join().unwrap_or_default();
    if job.is_cancelled() {
        return Err(RunErr::Cancelled);
    }
    match status {
        Some(Ok(s)) if s.success() => Ok(()),
        _ => Err(RunErr::Failed(
            err.trim()
                .chars()
                .rev()
                .take(600)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect(),
        )),
    }
}

fn unique_path(dir: &Path, stem: &str, suffix: &str) -> PathBuf {
    let mut p = dir.join(format!("{stem}_{suffix}.mp4"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem}_{suffix}_{n}.mp4"));
        n += 1;
    }
    p
}

/// GPU vendors of all DXGI adapters (adapter 0 first); `0x1002` AMD, `0x10DE` NVIDIA.
fn adapter_vendors() -> Vec<u32> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    let mut v = Vec::new();
    // SAFETY: plain DXGI enumeration.
    unsafe {
        if let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() {
            let mut i = 0;
            while let Ok(a) = f.EnumAdapters1(i) {
                if let Ok(d) = a.GetDesc1() {
                    v.push(d.VendorId);
                }
                i += 1;
            }
        }
    }
    v
}

/// Encoder attempts (name, hw decode) in order: hardware encoders of the installed GPUs (adapter 0's
/// vendor first), each with and without d3d11va decode, then Media Foundation.
fn encoder_chain(h265: bool) -> Vec<(&'static str, bool)> {
    let (amf, nvenc, mf) = if h265 {
        ("hevc_amf", "hevc_nvenc", "hevc_mf")
    } else {
        ("h264_amf", "h264_nvenc", "h264_mf")
    };
    let mut names: Vec<&'static str> = Vec::new();
    for id in adapter_vendors() {
        let n = match id {
            0x10DE => nvenc,
            0x1002 | 0x1022 => amf,
            _ => continue,
        };
        if !names.contains(&n) {
            names.push(n);
        }
    }
    if names.is_empty() {
        names.extend([amf, nvenc]);
    }
    let mut chain = Vec::new();
    for n in names {
        chain.push((n, true));
        chain.push((n, false));
    }
    chain.push((mf, false));
    chain
}

/// Tauri-independent export. `prog(progress, eta_s)` is monotonic. Returns (path, size).
pub fn run_export(
    clips: &Path,
    req: &ExportRequest,
    job: &Job,
    mut prog: impl FnMut(f64, f64),
) -> Result<(PathBuf, u64), String> {
    let mut req = req.clone();
    let src = source(clips, &req.name)?;
    validate(&mut req, &src)?;
    let pl = plan(&req, &src);
    let dur = req.out_s - req.in_s;
    let clip = clips.join(&req.name);
    let exports = clips.join("Exports");
    std::fs::create_dir_all(&exports).map_err(|e| e.to_string())?;
    let stem = req.name.trim_end_matches(".mp4");
    let final_path = unique_path(&exports, stem, req.preset.suffix());
    let tmp = final_path.with_extension("partial.mp4");
    let _ = std::fs::remove_file(&tmp);

    let started = Instant::now();
    let mut last = 0.0f64;
    let mut report = |p: f64| {
        let p = p.min(0.99).max(last);
        last = p;
        let eta = if p > 0.01 {
            started.elapsed().as_secs_f64() * (1.0 - p) / p
        } else {
            0.0
        };
        prog(p, eta);
    };

    let chain: Vec<(&'static str, bool)> = if pl.copy {
        vec![("copy", false)]
    } else {
        encoder_chain(pl.h265)
    };
    let cleanup = || {
        let _ = std::fs::remove_file(&tmp);
    };
    let mut ok: Option<(&'static str, bool)> = None;
    let mut last_err = String::new();
    for (enc, hw) in chain {
        let args = build_args(&clip, &tmp, &req, &src, &pl, pl.video_kbps, enc, hw);
        match run_ffmpeg(&args, dur, job, &mut report) {
            Ok(()) => {
                ok = Some((enc, hw));
                break;
            }
            Err(RunErr::Cancelled) => {
                cleanup();
                return Err("cancelled".into());
            }
            Err(RunErr::Failed(e)) => {
                cleanup();
                last_err = e;
            }
        }
    }
    let Some((enc, hw)) = ok else {
        return Err(format!("ffmpeg failed: {last_err}"));
    };
    let mut size = std::fs::metadata(&tmp).map_err(|e| e.to_string())?.len();
    if let Some(limit) = req.preset.limit_bytes()
        && size as f64 > limit
    {
        let k = (f64::from(pl.video_kbps) * limit / size as f64 * 0.95).max(100.0) as u32;
        let retry = tmp.with_extension("retry.mp4");
        let args = build_args(&clip, &retry, &req, &src, &pl, k, enc, hw);
        match run_ffmpeg(&args, dur, job, &mut report) {
            Ok(()) => {
                let _ = std::fs::remove_file(&tmp);
                std::fs::rename(&retry, &tmp).map_err(|e| e.to_string())?;
                size = std::fs::metadata(&tmp).map_err(|e| e.to_string())?.len();
            }
            Err(RunErr::Cancelled) => {
                cleanup();
                let _ = std::fs::remove_file(&retry);
                return Err("cancelled".into());
            }
            Err(RunErr::Failed(e)) => {
                let _ = std::fs::remove_file(&retry);
                eprintln!("export retry failed, keeping first output: {e}");
            }
        }
    }
    std::fs::rename(&tmp, &final_path).map_err(|e| e.to_string())?;
    Ok((final_path, size))
}

#[tauri::command]
pub fn export_estimate(req: ExportRequest) -> Result<ExportEstimate, String> {
    estimate_for(&library::clips_dir()?, &req)
}

#[tauri::command]
pub fn export_start(
    app: AppHandle,
    state: State<'_, Exports>,
    req: ExportRequest,
) -> Result<String, String> {
    let clips = library::clips_dir()?;
    let id = format!("exp{}", state.next.fetch_add(1, Ordering::SeqCst) + 1);
    let job = Arc::new(Job::default());
    state
        .jobs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.clone(), job.clone());
    let jid = id.clone();
    std::thread::spawn(move || {
        let r = run_export(&clips, &req, &job, |p, eta| {
            let _ = app.emit(
                "export-progress",
                ProgressEv {
                    job_id: jid.clone(),
                    progress: p,
                    eta_s: eta,
                },
            );
        });
        match r {
            Ok((path, size)) => {
                let _ = app.emit(
                    "export-progress",
                    ProgressEv {
                        job_id: jid.clone(),
                        progress: 1.0,
                        eta_s: 0.0,
                    },
                );
                let _ = app.emit(
                    "export-done",
                    DoneEv {
                        job_id: jid.clone(),
                        path: path.to_string_lossy().into_owned(),
                        size_bytes: size,
                    },
                );
            }
            Err(message) => {
                let _ = app.emit(
                    "export-error",
                    ErrEv {
                        job_id: jid.clone(),
                        message,
                    },
                );
            }
        }
        app.state::<Exports>()
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&jid);
    });
    Ok(id)
}

#[tauri::command]
pub fn export_cancel(state: State<'_, Exports>, job_id: String) {
    if let Some(j) = state
        .jobs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&job_id)
    {
        j.cancel();
    }
}

/// `--debug-export <name> <preset> [in out] [muted idx,idx] [gain idx=g,...]` (no Tauri).
pub fn debug_cli(args: &[String]) -> i32 {
    let clips = match crate::config_path()
        .and_then(|p| streak_core::config::Config::load_or_create_at(&p).map_err(|e| e.to_string()))
    {
        Ok(c) => c.resolved_clips_dir(),
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let name = args.first().cloned().unwrap_or_default();
    let preset = match args.get(1).map(String::as_str) {
        Some("discord") => Preset::Discord,
        Some("discordNitro") => Preset::DiscordNitro,
        Some("youtube") => Preset::Youtube,
        _ => Preset::Original,
    };
    let num = |i: usize, d: f64| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    let (in_s, out_s) = (num(2, 0.0), num(3, 1e9));
    let mut tracks: Vec<ReqTrack> = (0..6)
        .map(|index| ReqTrack {
            index,
            gain: 1.0,
            muted: false,
        })
        .collect();
    for m in args
        .get(4)
        .map(String::as_str)
        .unwrap_or("")
        .split(',')
        .filter_map(|s| s.parse::<usize>().ok())
    {
        tracks[m].muted = true;
    }
    for kv in args.get(5).map(String::as_str).unwrap_or("").split(',') {
        if let Some((i, g)) = kv.split_once('=')
            && let (Ok(i), Ok(g)) = (i.parse::<usize>(), g.parse::<f64>())
        {
            tracks[i].gain = g;
        }
    }
    let req = ExportRequest {
        name,
        in_s,
        out_s,
        preset,
        tracks,
    };
    match estimate_for(&clips, &req) {
        Ok(e) => println!("estimate: {e:?}"),
        Err(e) => eprintln!("estimate error: {e}"),
    }
    let job = Arc::new(Job::default());
    if let Some(ms) = std::env::var("STREAK_DEBUG_CANCEL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        let j = job.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            j.cancel();
        });
    }
    let mut lastp = -1.0;
    let r = run_export(&clips, &req, &job, |p, eta| {
        if p < lastp {
            eprintln!("NON-MONOTONIC {p} < {lastp}");
        }
        lastp = p;
        println!("progress {p:.3} eta {eta:.1}");
    });
    match r {
        Ok((p, s)) => {
            println!("done {} {s} bytes", p.display());
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}
