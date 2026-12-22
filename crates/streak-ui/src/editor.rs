//! Editor backend: per-clip track cache (`.m4a` remux + waveform peaks), clipboard and reveal helpers.

use crate::{ff, library, media};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tauri::{AppHandle, Manager};

const NAMES: [&str; 6] = ["Master", "Game", "Discord", "Music", "Mic", "System"];
const BUCKETS: usize = 1200;

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct EditorTrack {
    pub index: u32,
    pub title: String,
    pub file_path: String,
    pub peaks: Vec<f32>,
}

#[derive(Serialize, Clone)]
pub struct EditorMarker {
    pub kind: String,
    pub t: f64,
}

/// Overlay placement in pixels of the main video.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    /// Finite and of a plausible size; the values come from a file or the webview.
    pub fn valid(&self) -> bool {
        const MAX: f64 = 16_384.0;
        [self.x, self.y].iter().all(|v| v.abs() <= MAX)
            && [self.w, self.h].iter().all(|v| (1.0..=MAX).contains(v))
    }
}

/// The KeyFraps layer track of a clip (see `docs/keyfraps-layer.md`).
#[derive(Clone, Copy, Debug)]
pub struct Layer {
    pub rect: Rect,
    /// Stream start in the file's timeline.
    pub pts_s: f64,
    /// Start and end relative to the start of the game video.
    pub start_s: f64,
    pub end_s: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorOverlay {
    pub file_path: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub start_s: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorClip {
    pub name: String,
    pub path: String,
    pub duration_s: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub video_codec: String,
    pub video_url_path: String,
    pub tracks: Vec<EditorTrack>,
    pub markers: Vec<EditorMarker>,
    pub overlay: Option<EditorOverlay>,
}

#[derive(Serialize, Deserialize)]
struct PeaksFile {
    mtime_ms: u64,
    size: u64,
    peaks: Vec<Vec<f32>>,
}

pub fn cache_dir(clips: &Path, name: &str) -> PathBuf {
    let stem = name.strip_suffix(".mp4").unwrap_or(name);
    clips.join(".streak").join("cache").join(stem)
}

pub(crate) fn stream_info(path: &Path) -> Result<(usize, String)> {
    use rsmpeg::avformat::AVFormatContextInput;
    use rsmpeg::ffi;
    let c = std::ffi::CString::new(path.to_string_lossy().as_bytes())?;
    let ctx = AVFormatContextInput::open(&c)?;
    let audio = ctx
        .streams()
        .iter()
        .filter(|s| s.codecpar().codec_type == ffi::AVMEDIA_TYPE_AUDIO)
        .count();
    let codec = ctx
        .streams()
        .iter()
        .find(|s| s.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO)
        .map(|s| {
            // SAFETY: avcodec_get_name returns a static NUL-terminated string.
            unsafe { std::ffi::CStr::from_ptr(ffi::avcodec_get_name(s.codecpar().codec_id)) }
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_default();
    Ok((audio, codec))
}

fn layer_rect(comment: &str) -> Option<Rect> {
    #[derive(Deserialize)]
    struct Tag {
        streak_layer: Body,
    }
    #[derive(Deserialize)]
    struct Body {
        v: u32,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }
    let b = serde_json::from_str::<Tag>(comment).ok()?.streak_layer;
    let rect = Rect {
        x: b.x,
        y: b.y,
        w: b.w,
        h: b.h,
    };
    (b.v == 1 && rect.valid()).then_some(rect)
}

/// `Some` if the file has a second video stream and a valid placement tag.
pub(crate) fn layer_info(path: &Path) -> Result<Option<Layer>> {
    use rsmpeg::avformat::AVFormatContextInput;
    use rsmpeg::ffi;
    let c = std::ffi::CString::new(path.to_string_lossy().as_bytes())?;
    let ctx = AVFormatContextInput::open(&c)?;
    let Some(rect) = ctx
        .metadata()
        .and_then(|m| {
            m.get(c"comment", None, 0)
                // SAFETY: dictionary values are NUL-terminated and live as long as `ctx`.
                .map(|e| unsafe { std::ffi::CStr::from_ptr(e.value) }.to_owned())
        })
        .and_then(|v| layer_rect(&v.to_string_lossy()))
    else {
        return Ok(None);
    };
    let secs = |ts: i64, tb: ffi::AVRational| {
        if ts == ffi::AV_NOPTS_VALUE {
            0.0
        } else {
            ts as f64 * f64::from(tb.num) / f64::from(tb.den.max(1))
        }
    };
    let mut video = ctx
        .streams()
        .iter()
        .filter(|s| s.codecpar().codec_type == ffi::AVMEDIA_TYPE_VIDEO);
    let (Some(main), Some(layer)) = (video.next(), video.next()) else {
        return Ok(None);
    };
    let pts_s = secs(layer.start_time, layer.time_base);
    let start_s = pts_s - secs(main.start_time, main.time_base);
    Ok(Some(Layer {
        rect,
        pts_s,
        start_s,
        end_s: start_s + secs(layer.duration, layer.time_base),
    }))
}

/// Video-only copy of the layer for the preview, rebased to 0.
fn remux_layer(clip: &Path, out: &Path, layer: &Layer) -> Result<()> {
    if out.exists() {
        return Ok(());
    }
    let tmp = out.with_extension("partial.mp4");
    let o = ff::command()
        .args(["-v", "error", "-itsoffset", &format!("{:.6}", -layer.pts_s)])
        .args(["-protocol_whitelist", "file", "-f", "mov", "-i"])
        .arg(clip)
        .args(["-map", "0:v:1", "-c", "copy", "-movflags", "+faststart"])
        .arg(&tmp)
        .output()
        .context("spawn ffmpeg")?;
    if !o.status.success() {
        bail!("remux layer: {}", String::from_utf8_lossy(&o.stderr));
    }
    std::fs::rename(&tmp, out)?;
    Ok(())
}

/// Decodes one track to 8 kHz mono f32 and reduces it to `BUCKETS` abs-peak values.
fn compute_peaks(file: &Path) -> Result<Vec<f32>> {
    let mut child = ff::command()
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            "mov",
            "-i",
        ])
        .arg(file)
        .args(["-ac", "1", "-ar", "8000", "-f", "f32le", "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn ffmpeg")?;
    let mut raw = Vec::new();
    child
        .stdout
        .take()
        .context("stdout")?
        .read_to_end(&mut raw)?;
    child.wait()?;
    let samples: Vec<f32> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b).abs())
        .collect();
    if samples.is_empty() {
        return Ok(vec![0.0; 1]);
    }
    let per = samples.len().div_ceil(BUCKETS).max(1);
    Ok(samples
        .chunks(per)
        .map(|c| c.iter().fold(0f32, |a, b| a.max(*b)).min(1.0))
        .collect())
}

fn build_cache(clip: &Path, dir: &Path, n_audio: usize) -> Result<Vec<Vec<f32>>> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir)?;
    let mut cmd = ff::command();
    cmd.args([
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-f",
        "mov",
        "-i",
    ])
    .arg(clip);
    for i in 0..n_audio {
        cmd.args(["-map", &format!("0:a:{i}"), "-c", "copy", "-vn"])
            .arg(dir.join(format!("track-{i}.m4a")));
    }
    let o = cmd.output().context("spawn ffmpeg")?;
    if !o.status.success() {
        bail!("remux: {}", String::from_utf8_lossy(&o.stderr));
    }
    let peaks: Vec<Vec<f32>> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..n_audio)
            .map(|i| {
                let f = dir.join(format!("track-{i}.m4a"));
                s.spawn(move || compute_peaks(&f).unwrap_or_default())
            })
            .collect();
        hs.into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let md = std::fs::metadata(clip)?;
    let pf = PeaksFile {
        mtime_ms: library::mtime_ms(&md),
        size: md.len(),
        peaks: peaks.clone(),
    };
    std::fs::write(dir.join("peaks.json"), serde_json::to_string(&pf)?)?;
    Ok(peaks)
}

/// Core of `editor_open` (no Tauri): ensures the cache and returns clip + tracks + markers.
pub fn open_clip(clips: &Path, name: &str) -> Result<EditorClip> {
    let clip = clips.join(name);
    let p = media::probe(&clip)?;
    let (n_audio, codec) = stream_info(&clip)?;
    let n_audio = n_audio.min(NAMES.len());
    let dir = cache_dir(clips, name);
    let md = std::fs::metadata(&clip)?;
    let cached: Option<PeaksFile> = std::fs::read_to_string(dir.join("peaks.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(|c: &PeaksFile| {
            c.mtime_ms == library::mtime_ms(&md)
                && c.size == md.len()
                && c.peaks.len() == n_audio
                && (0..n_audio).all(|i| dir.join(format!("track-{i}.m4a")).exists())
        });
    let peaks = match cached {
        Some(c) => c.peaks,
        None => build_cache(&clip, &dir, n_audio)?,
    };
    let tracks = peaks
        .into_iter()
        .enumerate()
        .map(|(i, peaks)| EditorTrack {
            index: i as u32,
            title: NAMES[i].into(),
            file_path: dir
                .join(format!("track-{i}.m4a"))
                .to_string_lossy()
                .into_owned(),
            peaks,
        })
        .collect();
    // A stale cache was wiped by `build_cache`; caches from before the layer only lack this file.
    let overlay = layer_info(&clip)?.and_then(|layer| {
        let file = dir.join("overlay.mp4");
        if let Err(e) = remux_layer(&clip, &file, &layer) {
            tracing::warn!("{name}: {e:#}");
            return None;
        }
        Some(EditorOverlay {
            file_path: file.to_string_lossy().into_owned(),
            x: layer.rect.x,
            y: layer.rect.y,
            w: layer.rect.w,
            h: layer.rect.h,
            start_s: layer.start_s,
        })
    });
    Ok(EditorClip {
        name: name.into(),
        path: clip.to_string_lossy().into_owned(),
        duration_s: p.duration_s,
        width: p.width,
        height: p.height,
        fps: p.fps,
        video_codec: codec,
        video_url_path: clip.to_string_lossy().into_owned(),
        tracks,
        markers: library::sidecar_markers(&clip),
        overlay,
    })
}

#[tauri::command]
pub async fn editor_open(app: AppHandle, name: String) -> Result<EditorClip, String> {
    library::valid_name(&name)?;
    tracing::info!("editor opening {name}");
    let dir = library::clips_dir()?;
    let cache = cache_dir(&dir, &name);
    let _ = std::fs::create_dir_all(&cache);
    let _ = app.asset_protocol_scope().allow_directory(&cache, true);
    tauri::async_runtime::spawn_blocking(move || {
        open_clip(&dir, &name).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The path must exist and live inside the clips dir.
fn checked_path(path: &str) -> Result<PathBuf, String> {
    let dir = library::clips_dir()?;
    let p = Path::new(path).canonicalize().map_err(|e| e.to_string())?;
    let root = dir.canonicalize().map_err(|e| e.to_string())?;
    if p.starts_with(&root) {
        Ok(p)
    } else {
        Err("path outside the clips folder".into())
    }
}

#[tauri::command]
pub fn reveal_path(path: String) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let p = checked_path(&path)?;
    let p = p.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{p}\""))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn copy_file_to_clipboard(path: String) -> Result<(), String> {
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::UI::Shell::DROPFILES;
    let p = checked_path(&path)?;
    let p = p.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    let wide: Vec<u16> = p.encode_utf16().chain([0, 0]).collect();
    let hdr = std::mem::size_of::<DROPFILES>();
    // SAFETY: standard CF_HDROP construction; the global block is sized for header + wide path and
    // ownership passes to the clipboard on success.
    unsafe {
        let h: HGLOBAL =
            GlobalAlloc(GMEM_MOVEABLE, hdr + wide.len() * 2).map_err(|e| e.to_string())?;
        let ptr = GlobalLock(h).cast::<u8>();
        if ptr.is_null() {
            return Err("GlobalLock failed".into());
        }
        let df = DROPFILES {
            pFiles: hdr as u32,
            fWide: true.into(),
            ..Default::default()
        };
        std::ptr::write_unaligned(ptr.cast::<DROPFILES>(), df);
        std::ptr::copy_nonoverlapping(wide.as_ptr().cast::<u8>(), ptr.add(hdr), wide.len() * 2);
        let _ = GlobalUnlock(h);
        OpenClipboard(None).map_err(|e| e.to_string())?;
        let _ = EmptyClipboard();
        let r = SetClipboardData(15, Some(HANDLE(h.0)));
        let _ = CloseClipboard();
        r.map(|_| ()).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_tag_is_validated() {
        let tag = |v: u32, x: &str, w: &str| {
            format!(r#"{{"streak_layer":{{"v":{v},"x":{x},"y":2,"w":{w},"h":4}}}}"#)
        };
        assert_eq!(
            layer_rect(&tag(1, "-5", "3")),
            Some(Rect {
                x: -5.0,
                y: 2.0,
                w: 3.0,
                h: 4.0
            })
        );
        for bad in [
            tag(2, "0", "3"),
            tag(1, "1e999", "3"),
            tag(1, "1e9", "3"),
            tag(1, "0", "0"),
            tag(1, "0", "-3"),
            tag(1, "null", "3"),
            "hello".into(),
        ] {
            assert_eq!(layer_rect(&bad), None, "{bad}");
        }
    }
}
