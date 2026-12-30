//! Export: size-targeted Discord/YouTube re-encodes and stream-copy "Original" cuts via a bundled
//! `ffmpeg.exe` child process, with progress, cancel and estimates.

mod chapters;
pub mod folder;

use crate::editor::{self, Layer, Rect};
use crate::{ff, library, media};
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
    /// Playback speed of the whole selection (ignored on "Original").
    #[serde(default = "normal")]
    pub speed: f64,
    /// Off: the pitch follows the speed, like tape.
    #[serde(default = "yes")]
    pub keep_pitch: bool,
    pub in_s: f64,
    pub out_s: f64,
    pub preset: Preset,
    pub tracks: Vec<ReqTrack>,
    /// Burn the KeyFraps layer in (no effect on clips without one, or on "Original").
    #[serde(default = "yes")]
    pub overlay: bool,
    /// Replaces the recorded placement.
    #[serde(default)]
    pub overlay_rect: Option<Rect>,
}

fn normal() -> f64 {
    1.0
}

fn yes() -> bool {
    true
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
    /// Set while an update is being installed; read and written under the `jobs` lock.
    installing: AtomicBool,
}

/// Blocks new exports until dropped.
pub struct UpdateLock<'a>(&'a Exports);

impl Exports {
    /// Fails while an export is running: the update restarts the app and would kill it.
    pub fn lock_for_update(&self) -> Result<UpdateLock<'_>, String> {
        let jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if !jobs.is_empty() {
            return Err("An export is running. Wait for it to finish, then install.".into());
        }
        if self.installing.swap(true, Ordering::SeqCst) {
            return Err("The update is already being installed.".into());
        }
        Ok(UpdateLock(self))
    }
}

impl Drop for UpdateLock<'_> {
    fn drop(&mut self) {
        self.0.installing.store(false, Ordering::SeqCst);
    }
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
    layer: Option<Layer>,
}

fn even(v: f64) -> u32 {
    ((v.round() as u32) & !1).max(2)
}

/// A stream copy cannot change the speed.
fn speed_of(req: &ExportRequest) -> f64 {
    if req.preset == Preset::Original {
        1.0
    } else {
        req.speed
    }
}

/// Length of the exported file; `in_s` and `out_s` are source times.
fn out_dur(req: &ExportRequest) -> f64 {
    (req.out_s - req.in_s) / speed_of(req)
}

/// `atempo` factors multiplying to `speed`; above 2 a single instance skips samples.
fn atempo_factors(mut speed: f64) -> Vec<f64> {
    let mut f = Vec::new();
    while speed > 2.0 {
        f.push(2.0);
        speed /= 2.0;
    }
    while speed < 0.5 {
        f.push(0.5);
        speed /= 0.5;
    }
    f.push(speed);
    f
}

/// Filters appended to the mixed audio to change its speed; empty at normal speed.
fn audio_speed(speed: f64, keep_pitch: bool) -> String {
    if speed == 1.0 {
        String::new()
    } else if keep_pitch {
        // `atempo` keeps the first timestamp as it is, so it is scaled here, like the video.
        let tempo: String = atempo_factors(speed)
            .iter()
            .map(|f| format!(",atempo={f}"))
            .collect();
        format!(",asetpts=PTS/{speed}{tempo}")
    } else {
        // `asetrate` keeps the sample count of the timestamps, which scales them by itself.
        let rate = (48_000.0 * speed).round();
        format!(",aresample=48000,asetrate={rate},aresample=48000")
    }
}

fn plan(req: &ExportRequest, src: &Source) -> Plan {
    let dur = out_dur(req).max(0.1);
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
        layer: editor::layer_info(&path).map_err(|e| format!("{e:#}"))?,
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
    if req.overlay_rect.is_some_and(|r| !r.valid()) {
        return Err("invalid overlay position".into());
    }
    if !(0.25..=4.0).contains(&req.speed) {
        return Err("invalid speed".into());
    }
    Ok(())
}

fn estimate_for(clips: &Path, req: &ExportRequest) -> Result<ExportEstimate, String> {
    let mut req = req.clone();
    let src = source(clips, &req.name)?;
    validate(&mut req, &src)?;
    let pl = plan(&req, &src);
    let dur = out_dur(&req);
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

/// Audio filter graph ending in `[a]`, or `None` for no audio. `tail` is applied to the result.
fn audio_graph(tracks: &[ReqTrack], n_audio: usize, tail: &str) -> Option<String> {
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
        return (!m).then(|| format!("[0:a:0]volume={g:.4}{tail}[a]"));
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
        "{ins}amix=inputs={}:normalize=0:duration=longest,alimiter=limit=0.97{tail}[a]",
        others.len()
    ));
    Some(parts.join(";"))
}

/// Where to burn the layer in, if at all: it must be switched on and overlap the selection.
fn burn_in(req: &ExportRequest, src: &Source) -> Option<Rect> {
    let l = src.layer.filter(|_| req.overlay)?;
    (req.in_s < l.end_s && req.out_s > l.start_s).then(|| req.overlay_rect.unwrap_or(l.rect))
}

/// Filter chains compositing the layer of input 1 onto the game video. The result is left open so
/// that the caller can append further filters.
fn overlay_graph(r: Rect) -> String {
    // yuv420 overlays sit on even pixels.
    let pos = |v: f64| (v / 2.0).round() as i64 * 2;
    // The layer is colour (premultiplied) over alpha, both BT.709 limited range. It is merged and
    // scaled premultiplied, then handed to `overlay` as straight alpha: FFmpeg 8.1's
    // `alpha=premultiplied` blends premultiplied YUV wrongly.
    format!(
        "[1:v:1]split[c][a];\
         [c]crop=iw:ih/2:0:0:exact=1,scale=in_color_matrix=bt709:in_range=tv,format=gbrp[cc];\
         [a]extractplanes=y,crop=iw:ih/2:0:ih/2,lut=c0='(val-16)*255/219'[aa];\
         [cc][aa]alphamerge,setparams=alpha_mode=premultiplied,scale={}:{},unpremultiply=inplace=1,\
         scale=out_color_matrix=bt709:out_range=tv,format=yuva420p[ov];\
         [0:v:0][ov]overlay={}:{}:format=yuv420:alpha=straight:eof_action=pass:repeatlast=0,",
        even(r.w),
        even(r.h),
        pos(r.x),
        pos(r.y)
    )
}

/// `-ss` and `-to` of a stream copy. Microseconds: rounded to milliseconds, an In on a keyframe could
/// fall before it and start the copy one keyframe earlier.
fn copy_range(req: &ExportRequest) -> (String, String) {
    (format!("{:.6}", req.in_s), format!("{:.6}", req.out_s))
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
    meta: Option<&Path>,
) -> Vec<OsString> {
    let dur = out_dur(req);
    let speed = speed_of(req);
    let mut a: Vec<OsString> = ["-v", "error", "-progress", "pipe:1", "-nostats"]
        .map(os)
        .into();
    // The chapters are always our own: the source's are in source time and uncut.
    let chapter_input = |a: &mut Vec<OsString>| {
        if let Some(m) = meta {
            a.extend(["-protocol_whitelist", "file", "-f", "ffmetadata", "-i"].map(os));
            a.push(m.into());
        }
    };
    let chapter_map = |index: usize| {
        let i = meta.map_or_else(|| "-1".into(), |_| index.to_string());
        [os("-map_chapters"), os(i)]
    };
    if pl.copy {
        let (ss, to) = copy_range(req);
        a.extend(
            [
                "-ss".into(),
                ss,
                "-to".into(),
                to,
                "-protocol_whitelist".into(),
                "file".into(),
                "-f".into(),
                "mov".into(),
                "-i".into(),
            ]
            .map(os),
        );
        a.push(clip.into());
        chapter_input(&mut a);
        // No data streams: that is where the demuxer shows the source's chapter track.
        a.extend(["-map", "0", "-map", "-0:d", "-c", "copy"].map(os));
        a.extend(chapter_map(1));
        a.extend(["-avoid_negative_ts", "make_zero", "-movflags", "+faststart"].map(os));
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
    let overlay = burn_in(req, src);
    if overlay.is_some() {
        // A second demuxer for the layer: with one, FFmpeg would queue every decoded game frame
        // until the first frame of a layer that starts late.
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
    }
    chapter_input(&mut a);
    a.extend(chapter_map(if overlay.is_some() { 2 } else { 1 }));
    a.extend(["-t".into(), format!("{dur:.3}")].map(os));
    let mut vf = overlay.map_or_else(|| "[0:v:0]".into(), overlay_graph);
    if speed != 1.0 {
        // Not PTS-STARTPTS: after the input `-ss`, 0 is `in_s` for every stream, and rebasing the
        // video alone would move it against the audio.
        vf += &format!("setpts=PTS/{speed},");
    }
    if pl.height != src.probe.height {
        vf += &format!("scale={}:{},", pl.width, pl.height);
    }
    // Constant frame rate: slow motion repeats frames, fast drops them.
    if speed != 1.0 || (pl.fps - src.probe.fps).abs() > 0.01 {
        vf += &format!("fps={},", pl.fps);
    }
    vf += "format=nv12[v]";
    let tail = audio_speed(speed, req.keep_pitch);
    let audio = audio_graph(&req.tracks, src.n_audio, &tail);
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
    let clip = clips.join(&req.name);
    let exports = clips.join("Exports");
    std::fs::create_dir_all(&exports).map_err(|e| e.to_string())?;
    let stem = req.name.trim_end_matches(".mp4");
    let final_path = unique_path(&exports, stem, req.preset.suffix());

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
    let out = export_to(&clip, &src, &req, &final_path, job, &mut report)?;
    Ok((final_path, out.size))
}

struct Exported {
    size: u64,
    /// Source time at which the exported file starts.
    start_s: f64,
    game: String,
    /// The markers of the selection, in seconds of the exported file.
    markers: Vec<chapters::Marker>,
}

/// One validated request into `final_path`, with chapters for the markers of the selection. Leaves
/// nothing behind on failure or cancel.
fn export_to(
    clip: &Path,
    src: &Source,
    req: &ExportRequest,
    final_path: &Path,
    job: &Job,
    report: &mut dyn FnMut(f64),
) -> Result<Exported, String> {
    if job.is_cancelled() {
        return Err("cancelled".into());
    }
    let pl = plan(req, src);
    let dur = out_dur(req);
    let speed = speed_of(req);
    let tmp = final_path.with_extension("partial.mp4");
    let _ = std::fs::remove_file(&tmp);

    // A stream copy starts at a keyframe at or before In, so its time 0 is earlier than In.
    let copy = if pl.copy {
        let (ss, to) = copy_range(req);
        Some(chapters::copy_start(clip, &ss, &to)?)
    } else {
        None
    };
    let mut start_s = copy.map_or(req.in_s, |c| c.zero_s);
    let sidecar = library::sidecar(clip);
    let cut = |start| chapters::cut(&sidecar.markers, req.in_s, req.out_s, start, speed);
    let len = if pl.copy { req.out_s - start_s } else { dur };
    let meta = chapters::ffmetadata(&cut(start_s), len)
        .map(|t| chapters::MetaFile::write(&t))
        .transpose()?;
    let meta = meta.as_ref().map(|m| m.0.as_path());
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
        let args = build_args(clip, &tmp, req, src, &pl, pl.video_kbps, enc, hw, meta);
        match run_ffmpeg(&args, dur, job, report) {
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
        let args = build_args(clip, &retry, req, src, &pl, k, enc, hw, meta);
        match run_ffmpeg(&args, dur, job, report) {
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
    std::fs::rename(&tmp, final_path).map_err(|e| e.to_string())?;
    // What the file actually does: its first video frame is the source keyframe.
    if let Some(c) = copy
        && let Ok(t) = chapters::first_video_time(final_path)
    {
        start_s = c.keyframe_s - t;
    }
    let game = sidecar
        .game
        .clone()
        .unwrap_or_else(|| library::parse_name(&req.name).0);
    Ok(Exported {
        size,
        start_s,
        markers: cut(start_s),
        game,
    })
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
    {
        let mut jobs = state.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if state.installing.load(Ordering::SeqCst) {
            return Err("An update is being installed.".into());
        }
        jobs.insert(id.clone(), job.clone());
    }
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

/// `--debug-export <name> <preset> [in out] [muted idx,idx] [gain idx=g,...] [speed]` (no Tauri).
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
        overlay: true,
        overlay_rect: None,
        speed: num(6, 1.0),
        keep_pitch: true,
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

#[cfg(test)]
mod tests {
    use super::*;

    const RECT: Rect = Rect {
        x: 840.0,
        y: 40.0,
        w: 400.0,
        h: 200.0,
    };

    fn src(layer: bool) -> Source {
        Source {
            probe: media::Probe {
                duration_s: 6.0,
                width: 1280,
                height: 720,
                fps: 60.0,
            },
            file_bytes: 1_000_000,
            n_audio: 6,
            layer: layer.then_some(Layer {
                rect: RECT,
                pts_s: 2.0,
                start_s: 2.0,
                end_s: 4.0,
            }),
        }
    }

    fn req(preset: Preset, overlay: bool, in_s: f64, out_s: f64) -> ExportRequest {
        ExportRequest {
            name: "Streak_x.mp4".into(),
            in_s,
            out_s,
            preset,
            tracks: Vec::new(),
            overlay,
            overlay_rect: None,
            speed: 1.0,
            keep_pitch: true,
        }
    }

    fn at(speed: f64, mut r: ExportRequest) -> ExportRequest {
        r.speed = speed;
        r
    }

    fn args(r: &ExportRequest, s: &Source, hw: bool) -> Vec<String> {
        let pl = plan(r, s);
        build_args(
            Path::new("c.mp4"),
            Path::new("o.mp4"),
            r,
            s,
            &pl,
            5000,
            "h264_mf",
            hw,
            None,
        )
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
    }

    fn graph(a: &[String]) -> &str {
        &a[a.iter().position(|x| x == "-filter_complex").unwrap() + 1]
    }

    #[test]
    fn chapters_come_from_the_last_input() {
        let cmd = |preset, overlay| {
            let r = req(preset, overlay, 0.0, 6.0);
            let s = src(true);
            build_args(
                Path::new("c.mp4"),
                Path::new("o.mp4"),
                &r,
                &s,
                &plan(&r, &s),
                5000,
                "h264_mf",
                false,
                Some(Path::new("m.txt")),
            )
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
        };
        for (preset, overlay, index) in [
            (Preset::Original, true, "1"),
            (Preset::Youtube, false, "1"),
            (Preset::Youtube, true, "2"),
        ] {
            let a = cmd(preset, overlay);
            assert_eq!(after(&a, "-map_chapters"), index);
            let inputs: Vec<&str> = a
                .windows(2)
                .filter(|w| w[0] == "-i")
                .map(|w| w[1].as_str())
                .collect();
            assert_eq!(inputs.len(), index.parse::<usize>().unwrap() + 1);
            assert_eq!(inputs.last(), Some(&"m.txt"));
        }
        let original = args(&req(Preset::Original, false, 1.0, 5.0), &src(false), false);
        assert_eq!(after(&original, "-map_chapters"), "-1");
        assert_eq!(after(&original, "-ss"), "1.000000");
    }

    #[test]
    fn overlay_defaults_to_on() {
        let r: ExportRequest =
            serde_json::from_str(r#"{"name":"a","inS":0,"outS":1,"preset":"youtube","tracks":[]}"#)
                .unwrap();
        assert!(r.overlay && r.overlay_rect.is_none());
    }

    #[test]
    fn overlay_off_or_not_applicable_keeps_the_plain_command() {
        let on = |i, o| req(Preset::Discord, true, i, o);
        for hw in [false, true] {
            let plain = args(&on(0.0, 6.0), &src(false), hw);
            assert!(!graph(&plain).contains("overlay"));
            assert_eq!(
                args(&req(Preset::Discord, false, 0.0, 6.0), &src(true), hw),
                plain
            );
        }
        // Selections before or after the layer.
        for (i, o) in [(0.0, 2.0), (4.0, 6.0)] {
            assert_eq!(
                args(&on(i, o), &src(true), false),
                args(&on(i, o), &src(false), false)
            );
        }
        let original = req(Preset::Original, true, 0.0, 6.0);
        assert_eq!(
            args(&original, &src(true), false),
            args(&original, &src(false), false)
        );
    }

    #[test]
    fn overlay_is_composited_before_scaling_from_a_second_input() {
        let r = req(Preset::Discord, true, 1.0, 5.0);
        let s = src(true);
        let pl = Plan {
            width: 854,
            height: 480,
            fps: 30.0,
            video_kbps: 900,
            h265: false,
            copy: false,
        };
        let a: Vec<String> = build_args(
            Path::new("c.mp4"),
            Path::new("o.mp4"),
            &r,
            &s,
            &pl,
            900,
            "h264_amf",
            true,
            None,
        )
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
        assert_eq!(a.iter().filter(|x| *x == "-i").count(), 2);
        assert_eq!(a.iter().filter(|x| *x == "1.000").count(), 2);
        assert_eq!(a.iter().filter(|x| *x == "-hwaccel").count(), 1);
        assert!(graph(&a).contains(
            "[0:v:0][ov]overlay=840:40:format=yuv420:alpha=straight:eof_action=pass:repeatlast=0,\
             scale=854:480,fps=30,format=nv12[v]"
        ));
        assert!(graph(&a).contains("scale=400:200,"));
    }

    #[test]
    fn placement_override_may_leave_the_picture() {
        let mut r = req(Preset::Youtube, true, 0.0, 6.0);
        r.overlay_rect = Some(Rect {
            x: -101.0,
            y: 700.0,
            w: 601.0,
            h: 300.0,
        });
        let a = args(&r, &src(true), false);
        assert!(graph(&a).contains("scale=600:300,"));
        assert!(graph(&a).contains("overlay=-102:700:"));
        r.overlay_rect = Some(Rect {
            x: f64::NAN,
            ..RECT
        });
        assert!(validate(&mut r, &src(true)).is_err());
    }

    fn after<'a>(a: &'a [String], flag: &str) -> &'a str {
        &a[a.iter().position(|x| x == flag).unwrap() + 1]
    }

    #[test]
    fn speed_defaults_to_normal_and_is_validated() {
        let mut r: ExportRequest =
            serde_json::from_str(r#"{"name":"a","inS":0,"outS":1,"preset":"youtube","tracks":[]}"#)
                .unwrap();
        assert!(r.speed == 1.0 && r.keep_pitch);
        for ok in [0.25, 1.0, 4.0] {
            r.speed = ok;
            assert!(validate(&mut r, &src(false)).is_ok());
        }
        for bad in [0.0, -1.0, 0.2, 4.1, f64::NAN, f64::INFINITY] {
            r.speed = bad;
            assert_eq!(validate(&mut r, &src(false)), Err("invalid speed".into()));
        }
    }

    #[test]
    fn normal_speed_keeps_the_command() {
        let mut r = req(Preset::Youtube, false, 1.0, 5.0);
        let want = "-v error -progress pipe:1 -nostats -ss 1.000 -protocol_whitelist file -f mov \
                    -i c.mp4 -map_chapters -1 -t 4.000 -filter_complex [0:v:0]format=nv12[v];[0:a:0]volume=1.0000[a] \
                    -map [v] -map [a] -c:a aac -b:a 192k -ac 2 -c:v h264_mf -b:v 5000k \
                    -tag:v hvc1 -g 120 -movflags +faststart o.mp4";
        for keep_pitch in [true, false] {
            r.keep_pitch = keep_pitch;
            assert_eq!(
                args(&r, &src(false), false),
                want.split_whitespace().collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn atempo_factors_stay_in_range() {
        for speed in [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0] {
            let f = atempo_factors(speed);
            assert!(f.iter().all(|f| (0.5..=2.0).contains(f)), "{speed}: {f:?}");
            assert!((f.iter().product::<f64>() - speed).abs() < 1e-9);
        }
        assert_eq!(
            audio_speed(0.25, true),
            ",asetpts=PTS/0.25,atempo=0.5,atempo=0.5"
        );
        assert_eq!(audio_speed(3.0, true), ",asetpts=PTS/3,atempo=2,atempo=1.5");
    }

    #[test]
    fn speed_retimes_video_and_audio() {
        for (speed, len, rate) in [(0.5, "8.000", 24000), (2.0, "2.000", 96000)] {
            for keep_pitch in [true, false] {
                let tail = if keep_pitch {
                    format!(",asetpts=PTS/{speed},atempo={speed}[a]")
                } else {
                    format!(",aresample=48000,asetrate={rate},aresample=48000[a]")
                };
                let mut r = at(speed, req(Preset::Youtube, false, 1.0, 5.0));
                r.keep_pitch = keep_pitch;
                let a = args(&r, &src(false), false);
                assert_eq!(after(&a, "-t"), len);
                assert_eq!(
                    graph(&a),
                    format!(
                        "[0:v:0]setpts=PTS/{speed},fps=60,format=nv12[v];[0:a:0]volume=1.0000{tail}"
                    )
                );

                // Overlay composited in source time, then retimed, then scaled.
                let mut r = at(speed, req(Preset::Discord, true, 1.0, 5.0));
                r.keep_pitch = keep_pitch;
                r.tracks = vec![ReqTrack {
                    index: 1,
                    gain: 0.5,
                    muted: false,
                }];
                let pl = Plan {
                    width: 854,
                    height: 480,
                    fps: 30.0,
                    video_kbps: 900,
                    h265: false,
                    copy: false,
                };
                let a: Vec<String> = build_args(
                    Path::new("c.mp4"),
                    Path::new("o.mp4"),
                    &r,
                    &src(true),
                    &pl,
                    900,
                    "h264_mf",
                    false,
                    None,
                )
                .into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
                assert!(graph(&a).contains(&format!(
                    "repeatlast=0,setpts=PTS/{speed},scale=854:480,fps=30,format=nv12[v]"
                )));
                assert!(graph(&a).contains(&format!("alimiter=limit=0.97{tail}")));
            }
        }
        let mut s = src(false);
        s.n_audio = 0;
        let a = args(&at(2.0, req(Preset::Youtube, false, 0.0, 6.0)), &s, false);
        assert_eq!(graph(&a), "[0:v:0]setpts=PTS/2,fps=60,format=nv12[v]");
    }

    #[test]
    fn bitrate_and_size_follow_the_output_length() {
        let s = src(false);
        let kbps = |speed, o| plan(&at(speed, req(Preset::Discord, false, 0.0, o)), &s).video_kbps;
        assert_eq!(kbps(0.5, 3.0), kbps(1.0, 6.0));
        assert_eq!(kbps(2.0, 6.0), kbps(1.0, 3.0));
        assert!(kbps(0.5, 6.0) < kbps(1.0, 6.0));
    }

    #[test]
    fn original_ignores_speed() {
        let (s, plain) = (src(true), req(Preset::Original, true, 0.0, 3.0));
        let fast = at(2.0, plain.clone());
        assert_eq!(out_dur(&fast), 3.0);
        assert_eq!(args(&fast, &s, false), args(&plain, &s, false));
        assert_eq!(
            format!("{:?}", plan(&fast, &s)),
            format!("{:?}", plan(&plain, &s))
        );
    }

    // ---- real export ----

    /// Decoded (video seconds of a 60 fps file, audio seconds, audio frequency in Hz).
    fn measure(file: &Path) -> (f64, f64, f64) {
        let f = file.to_string_lossy();
        let video = ffmpeg(&[
            "-i",
            &f,
            "-map",
            "0:v:0",
            "-vf",
            "scale=2:2,format=gray",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-",
        ]);
        let raw = ffmpeg(&[
            "-i", &f, "-map", "0:a:0", "-ac", "1", "-ar", "48000", "-f", "s16le", "-",
        ]);
        let pcm: Vec<i16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        // Rising zero crossings, away from the encoder's ramps at both ends.
        let mid = &pcm[9600..pcm.len() - 9600];
        let rising = mid.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        (
            video.len() as f64 / 4.0 / 60.0,
            pcm.len() as f64 / 48_000.0,
            rising as f64 * 48_000.0 / mid.len() as f64,
        )
    }

    fn ffmpeg(args: &[&str]) -> Vec<u8> {
        let o = ff::command()
            .args(["-v", "error"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        o.stdout
    }

    /// 6 s of flat blue with 6 audio tracks and a layer: semi-transparent amber at (20,20), opaque
    /// green at (220,20), nothing elsewhere. `from`/`len` place the layer on the timeline.
    fn make_clip(dir: &Path, name: &str, from: &str, len: &str) {
        let conv = "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p";
        let enc = [
            "-c:v",
            "libopenh264",
            "-b:v",
            "12M",
            "-color_range",
            "tv",
            "-colorspace",
            "bt709",
        ];
        let path = |f: &str| dir.join(f).to_string_lossy().into_owned();
        let (main, layer, out) = (path("main.mp4"), path("layer.mp4"), path(name));
        let color =
            |c: &str, s: &str, d: &str| format!("color=c={c}:s={s}:r=60:d={d},format=rgb24");
        let lavfi = |c: String| ["-f".to_string(), "lavfi".into(), "-i".into(), c];
        let run = |v: Vec<String>| ffmpeg(&v.iter().map(String::as_str).collect::<Vec<_>>());

        let mut a: Vec<String> = lavfi(color("0x3C64A0", "1280x720", "6")).into();
        a.extend(["-vf".into(), conv.into()]);
        a.extend(enc.map(String::from));
        a.push(main.clone());
        run(a);

        let mut a: Vec<String> = Vec::new();
        a.extend(lavfi(color("black", "400x400", len)));
        for c in ["0x786414", "0x808080", "0x14DC3C", "white"] {
            a.extend(lavfi(color(c, "160x160", len)));
        }
        a.extend([
            "-filter_complex".into(),
            format!(
                "[0][1]overlay=20:20:format=rgb[a];[a][2]overlay=20:220:format=rgb[b];\
                 [b][3]overlay=220:20:format=rgb[c];[c][4]overlay=220:220:format=rgb,{conv}[v]"
            ),
            "-map".into(),
            "[v]".into(),
        ]);
        a.extend(enc.map(String::from));
        a.push(layer.clone());
        run(a);

        let mut a: Vec<String> = vec!["-i".into(), main];
        a.extend(lavfi("sine=d=6".into()));
        a.extend(["-itsoffset".into(), from.into(), "-i".into(), layer]);
        a.extend(["-map", "0:v"].map(String::from));
        for _ in 0..6 {
            a.extend(["-map", "1:a"].map(String::from));
        }
        a.extend(
            [
                "-map",
                "2:v",
                "-c:v",
                "copy",
                "-c:a",
                "aac",
                "-metadata",
                r#"comment={"streak_layer":{"v":1,"x":840.0,"y":40.0,"w":400.0,"h":200.0}}"#,
                "-metadata:s:v:1",
                "title=Overlay",
                "-disposition:v:1",
                "0",
            ]
            .map(String::from),
        );
        a.push(out);
        run(a);
    }

    fn pixel(file: &Path, t: f64, (x, y): (usize, usize)) -> [i32; 3] {
        let raw = ffmpeg(&[
            "-ss",
            &format!("{t:.3}"),
            "-i",
            &file.to_string_lossy(),
            "-frames:v",
            "1",
            "-vf",
            "scale=in_color_matrix=bt709:in_range=tv,format=rgb24",
            "-f",
            "rawvideo",
            "-",
        ]);
        let w = if raw.len() == 854 * 480 * 3 {
            854
        } else {
            1280
        };
        let o = (y * w + x) * 3;
        [raw[o].into(), raw[o + 1].into(), raw[o + 2].into()]
    }

    /// Probe points in the 1280x720 picture: semi, opaque, transparent part of the layer.
    const PTS: [(usize, usize); 3] = [(940, 140), (1140, 140), (1040, 140)];
    const BG: [i32; 3] = [60, 100, 160];
    // Premultiplied over: (120,100,20) + BG * 127/255.
    const SEMI: [i32; 3] = [150, 150, 100];
    const OPAQUE: [i32; 3] = [20, 220, 60];

    #[track_caller]
    fn check(file: &Path, t: f64, pts: [(usize, usize); 3], on: bool) {
        let want = if on { [SEMI, OPAQUE, BG] } else { [BG, BG, BG] };
        for (p, want) in pts.into_iter().zip(want) {
            let got = pixel(file, t, p);
            println!("{} t={t} {p:?} got {got:?} want {want:?}", file.display());
            assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() <= 5));
        }
    }

    /// `cargo test -p streak-ui -- --ignored --nocapture` (needs the bundled ffmpeg and a GPU for
    /// the hardware path). Writes to `STREAK_TEST_DIR` or a temp folder.
    #[test]
    #[ignore = "runs ffmpeg"]
    fn real_export_blends_the_layer() {
        let dir = std::env::var_os("STREAK_TEST_DIR").map_or_else(
            || std::env::temp_dir().join("streak-layer-test"),
            PathBuf::from,
        );
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let full = "Streak_Full_2026-01-01_00-00-00.mp4";
        let late = "Streak_Late_2026-01-01_00-00-00.mp4";
        make_clip(&dir, full, "0", "6");
        make_clip(&dir, late, "2", "2");
        std::fs::write(
            dir.join(late).with_extension("json"),
            r#"{"markers":[{"kind":"kill","t":3.5}]}"#,
        )
        .unwrap();
        let chapters = |f: &Path| {
            String::from_utf8(ffmpeg(&[
                "-i",
                &f.to_string_lossy(),
                "-f",
                "ffmetadata",
                "-",
            ]))
            .unwrap()
        };

        let export = |name: &str, preset, overlay, i: f64, o: f64| {
            let mut r = req(preset, overlay, i, o);
            r.name = name.into();
            run_export(&dir, &r, &Job::default(), |_, _| {}).unwrap().0
        };
        let frames = |f: &Path| media::probe(f).unwrap().duration_s;

        let l = editor::layer_info(&dir.join(late)).unwrap().unwrap();
        assert!(
            (l.start_s - 2.0).abs() < 0.02 && (l.end_s - 4.0).abs() < 0.02,
            "{l:?}"
        );

        // Editor backend: preview copy rebased to 0, also into a cache that predates it.
        let clip = editor::open_clip(&dir, late).unwrap();
        assert_eq!((clip.width, clip.height, clip.tracks.len()), (1280, 720, 6));
        let ov = clip.overlay.unwrap();
        assert!((ov.start_s - 2.0).abs() < 0.02);
        std::fs::remove_file(&ov.file_path).unwrap();
        let p = PathBuf::from(
            editor::open_clip(&dir, late)
                .unwrap()
                .overlay
                .unwrap()
                .file_path,
        );
        let pr = media::probe(&p).unwrap();
        assert!(
            pr.height == 400 && (pr.duration_s - 2.0).abs() < 0.02,
            "{pr:?}"
        );

        // On and off.
        check(
            &export(full, Preset::Youtube, true, 0.0, 6.0),
            1.0,
            PTS,
            true,
        );
        check(
            &export(full, Preset::Youtube, false, 0.0, 6.0),
            1.0,
            PTS,
            false,
        );

        // Late start and early end: nothing outside 2..4 s, and the game video runs to the end.
        let f = export(late, Preset::Youtube, true, 0.0, 6.0);
        assert!((frames(&f) - 6.0).abs() < 0.1);
        for (t, on) in [
            (0.5, false),
            (1.95, false),
            (2.05, true),
            (3.9, true),
            (4.1, false),
            (5.9, false),
        ] {
            check(&f, t, PTS, on);
        }

        // Trimmed: clip 1..5 s, so the layer is at 1..3 s of the output.
        let f = export(late, Preset::Youtube, true, 1.0, 5.0);
        assert!((frames(&f) - 4.0).abs() < 0.1);
        // With the layer as second input, the chapters are the third.
        let c = chapters(&f);
        assert!(c.contains("START=2500\nEND=4000\ntitle=Kill"), "{c}");
        for (t, on) in [
            (0.9, false),
            (1.1, true),
            (2.9, true),
            (3.1, false),
            (3.9, false),
        ] {
            check(&f, t, PTS, on);
        }
        // Selections that barely touch the layer may leave it without a single frame.
        for (i, o) in [(3.995, 6.0), (0.0, 2.005)] {
            let f = export(late, Preset::Youtube, true, i, o);
            assert!((frames(&f) - (o - i)).abs() < 0.1);
            check(&f, 1.0, PTS, false);
        }

        // Trim starting inside the layer.
        check(
            &export(late, Preset::Youtube, true, 3.0, 6.0),
            0.5,
            PTS,
            true,
        );

        // Original keeps the track, the tag and the disposition.
        let f = export(late, Preset::Original, true, 0.0, 6.0);
        check(&f, 3.0, PTS, false);
        assert!(
            editor::layer_info(&f)
                .unwrap()
                .is_some_and(|l| (l.start_s - 2.0).abs() < 0.05)
        );
        assert_eq!(media::probe(&f).unwrap().height, 720);

        // Downscaled Discord output, software and hardware decode, plus placement partly outside.
        let s = source(&dir, late).unwrap();
        let pl = Plan {
            width: 854,
            height: 480,
            fps: 30.0,
            video_kbps: 4000,
            h265: false,
            copy: false,
        };
        let run = |r: &ExportRequest, enc: &str, hw: bool, file: &str| {
            let out = dir.join(file);
            let a = build_args(&dir.join(late), &out, r, &s, &pl, 4000, enc, hw, None);
            if let Err(RunErr::Failed(e)) = run_ffmpeg(&a, 6.0, &Job::default(), &mut |_| {}) {
                panic!("{e}");
            }
            out
        };
        let small = PTS.map(|(x, y)| (x * 2 / 3, y * 2 / 3));
        let mut r = req(Preset::Discord, true, 0.0, 6.0);
        let sw = run(&r, "libopenh264", false, "sw.mp4");
        check(&sw, 3.0, small, true);
        check(&sw, 5.0, small, false);
        let (enc, _) = encoder_chain(false)[0];
        let hw = run(&r, enc, true, "hw.mp4");
        check(&hw, 3.0, small, true);
        check(&hw, 5.0, small, false);
        // Half off the right edge: the semi part moves to x = 1180, the opaque part is cut off.
        r.overlay_rect = Some(Rect { x: 1080.0, ..RECT });
        let f = run(&r, "libopenh264", false, "edge.mp4");
        let got = pixel(&f, 3.0, (1180 * 2 / 3, 140 * 2 / 3));
        assert!(
            got.iter().zip(SEMI).all(|(g, w)| (g - w).abs() <= 5),
            "{got:?}"
        );

        // Speed: the 6 s clip with its layer at 2..4 s and a 440 Hz tone.
        for (speed, keep_pitch, hz) in [
            (2.0, true, 440.0),
            (0.5, true, 440.0),
            (2.0, false, 880.0),
            (0.5, false, 220.0),
            (4.0, true, 440.0),
            (0.25, true, 440.0),
        ] {
            let mut r = at(speed, req(Preset::Youtube, true, 0.0, 6.0));
            r.name = late.into();
            r.keep_pitch = keep_pitch;
            let f = run_export(&dir, &r, &Job::default(), |_, _| {}).unwrap().0;
            let (video, audio, freq) = measure(&f);
            println!("speed {speed} keep {keep_pitch}: video {video} audio {audio} {freq} Hz");
            let want = 6.0 / speed;
            assert!((video - want).abs() <= 0.1 && (audio - want).abs() <= 0.1);
            assert!((freq - hz).abs() <= hz * 0.03);
            for (t, on) in [(1.9, false), (2.1, true), (3.9, true), (4.1, false)] {
                check(&f, t / speed, PTS, on);
            }
        }
    }
}
