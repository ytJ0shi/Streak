//! Folder export: every clip of a library folder as its own file, cut to its own In/Out, one after
//! the other, optionally with a JSON file of its kill markers next to it.

use super::{ExportRequest, Exports, Job, Preset, Source, chapters, export_to, source, validate};
use crate::editor::Rect;
use crate::{library, media};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FolderClip {
    pub name: String,
    #[serde(default)]
    pub in_s: Option<f64>,
    #[serde(default)]
    pub out_s: Option<f64>,
    #[serde(default)]
    pub overlay: Option<bool>,
    /// Percent of the recorded size.
    #[serde(default)]
    pub overlay_size: Option<f64>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct FolderRequest {
    pub folder: String,
    pub clips: Vec<FolderClip>,
    pub preset: Preset,
    /// Write `<clip>.json` next to each video.
    pub markers: bool,
}

#[derive(Serialize, Debug, Clone)]
pub struct Failed {
    pub name: String,
    pub message: String,
}

#[derive(Debug)]
pub struct Summary {
    pub path: PathBuf,
    pub exported: usize,
    pub failed: Vec<Failed>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Progress<'a> {
    /// 1-based.
    pub index: usize,
    pub total: usize,
    pub name: &'a str,
    /// Whole folder, 0..1.
    pub progress: f64,
    pub eta_s: f64,
}

#[derive(Serialize, Clone)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum FolderEv {
    Progress {
        job_id: String,
        index: usize,
        total: usize,
        name: String,
        progress: f64,
        eta_s: f64,
    },
    Done {
        job_id: String,
        path: String,
        exported: usize,
        failed: Vec<Failed>,
        cancelled: bool,
    },
}

/// The JSON next to an exported clip; times are seconds of that file unless named `source_`.
#[derive(Serialize)]
struct ClipJson<'a> {
    version: u32,
    video: &'a str,
    source: &'a str,
    game: &'a str,
    fps: f64,
    width: u32,
    height: u32,
    duration_s: f64,
    in_s: f64,
    out_s: f64,
    source_in_s: f64,
    source_out_s: f64,
    markers: &'a [chapters::Marker],
}

/// A virtual folder name as a Windows directory name (one path component).
fn safe_dir_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .take(80)
        .collect();
    // Windows drops trailing dots and spaces; this also empties "." and "..".
    let s = s.trim_start().trim_end_matches(['.', ' ']);
    let base = s.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let device = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|p| {
            base.strip_prefix(p).is_some_and(|n| {
                n.chars().count() == 1 && n.chars().all(|c| "0123456789¹²³".contains(c))
            })
        });
    match s {
        "" => "Folder".into(),
        _ if device => format!("_{s}"),
        _ => s.into(),
    }
}

/// `<parent>/<name>`, or `<name> 2`, `<name> 3`... if that one holds something already.
fn unique_dir(parent: &Path, name: &str) -> PathBuf {
    let free = |p: &Path| match std::fs::read_dir(p) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => !p.exists(),
    };
    let mut p = parent.join(name);
    let mut n = 2;
    while !free(&p) {
        p = parent.join(format!("{name} {n}"));
        n += 1;
    }
    p
}

/// The recorded placement scaled around the corner or edge it sits at, like `overlayRect` in the
/// editor. `None` at 100 %.
fn overlay_rect(o: Rect, video_w: u32, video_h: u32, percent: f64) -> Option<Rect> {
    let percent = if percent.is_finite() {
        percent.clamp(50.0, 200.0)
    } else {
        100.0
    };
    if percent == 100.0 {
        return None;
    }
    let (w, h) = (o.w * percent / 100.0, o.h * percent / 100.0);
    let anchor = |pos: f64, len: f64, full: f64| {
        let c = (pos + len / 2.0) / full;
        if c < 1.0 / 3.0 {
            0.0
        } else if c > 2.0 / 3.0 {
            1.0
        } else {
            0.5
        }
    };
    Some(Rect {
        x: o.x + (o.w - w) * anchor(o.x, o.w, video_w.into()),
        y: o.y + (o.h - h) * anchor(o.y, o.h, video_h.into()),
        w,
        h,
    })
}

/// In/Out within a clip of `dur` seconds; anything missing or unusable means the whole clip.
fn selection(c: &FolderClip, dur: f64) -> (f64, f64) {
    let pick = |v: Option<f64>, d: f64| v.filter(|v| v.is_finite()).unwrap_or(d).clamp(0.0, dur);
    let (i, o) = (pick(c.in_s, 0.0), pick(c.out_s, dur));
    if o - i < 0.1 { (0.0, dur) } else { (i, o) }
}

/// Speed 1 and no track settings: the re-encodes then use the recorded mix of all tracks.
fn clip_request(c: &FolderClip, preset: Preset, src: &Source) -> ExportRequest {
    let (in_s, out_s) = selection(c, src.probe.duration_s);
    ExportRequest {
        name: c.name.clone(),
        speed: 1.0,
        keep_pitch: true,
        in_s,
        out_s,
        preset,
        tracks: Vec::new(),
        overlay: c.overlay.unwrap_or(true),
        overlay_rect: src.layer.and_then(|l| {
            overlay_rect(
                l.rect,
                src.probe.width,
                src.probe.height,
                c.overlay_size.unwrap_or(100.0),
            )
        }),
    }
}

fn export_clip(
    clips: &Path,
    dir: &Path,
    c: &FolderClip,
    req: &FolderRequest,
    job: &Job,
    report: &mut dyn FnMut(f64),
) -> Result<(), String> {
    let src = source(clips, &c.name)?;
    let mut r = clip_request(c, req.preset, &src);
    validate(&mut r, &src)?;
    let stem = c.name.trim_end_matches(".mp4");
    let mut path = dir.join(format!("{stem}.mp4"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem}_{n}.mp4"));
        n += 1;
    }
    let out = export_to(&clips.join(&c.name), &src, &r, &path, job, report)?;
    if !req.markers {
        return Ok(());
    }
    let write = || -> Result<(), String> {
        let probe = media::probe(&path).map_err(|e| format!("{e:#}"))?;
        let dur = chapters::millis(probe.duration_s);
        let rel = |t: f64| chapters::millis(t - out.start_s).clamp(0.0, dur);
        let json = ClipJson {
            version: 1,
            video: &path.file_name().unwrap_or_default().to_string_lossy(),
            source: &c.name,
            game: &out.game,
            fps: chapters::millis(probe.fps),
            width: probe.width,
            height: probe.height,
            duration_s: dur,
            in_s: rel(r.in_s),
            out_s: rel(r.out_s),
            source_in_s: chapters::millis(r.in_s),
            source_out_s: chapters::millis(r.out_s),
            markers: &out.markers,
        };
        let text = serde_json::to_string_pretty(&json).map_err(|e| e.to_string())?;
        std::fs::write(path.with_extension("json"), text).map_err(|e| e.to_string())
    };
    write().map_err(|e| format!("video exported, but the JSON file failed: {e}"))
}

/// Tauri-independent. A failing clip is recorded and the rest continues.
pub fn run_folder(
    clips: &Path,
    req: &FolderRequest,
    job: &Job,
    mut on: impl FnMut(Progress),
) -> Summary {
    let exports = clips.join("Exports");
    let dir = unique_dir(&exports, &safe_dir_name(&req.folder));
    let mut sum = Summary {
        path: dir.clone(),
        exported: 0,
        failed: Vec::new(),
        cancelled: false,
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        sum.failed = req
            .clips
            .iter()
            .map(|c| Failed {
                name: c.name.clone(),
                message: format!("cannot create the export folder: {e}"),
            })
            .collect();
        return sum;
    }
    // Progress weighs each clip by the length of its selection.
    let weights: Vec<f64> = req
        .clips
        .iter()
        .map(|c| {
            library::valid_name(&c.name)
                .ok()
                .and_then(|()| media::probe(&clips.join(&c.name)).ok())
                .map_or(1.0, |p| {
                    let (i, o) = selection(c, p.duration_s);
                    (o - i).max(0.1)
                })
        })
        .collect();
    let all: f64 = weights.iter().sum();
    let started = Instant::now();
    let (mut before, mut last) = (0.0, 0.0f64);
    let total = req.clips.len();
    for (i, (c, weight)) in req.clips.iter().zip(&weights).enumerate() {
        if job.is_cancelled() {
            break;
        }
        let mut report = |p: f64| {
            last = last.max(((before + p * weight) / all).min(1.0));
            let eta_s = if last > 0.01 {
                started.elapsed().as_secs_f64() * (1.0 - last) / last
            } else {
                0.0
            };
            on(Progress {
                index: i + 1,
                total,
                name: &c.name,
                progress: last,
                eta_s,
            });
        };
        report(0.0);
        match export_clip(clips, &dir, c, req, job, &mut report) {
            Ok(()) => {
                sum.exported += 1;
                report(1.0);
            }
            Err(_) if job.is_cancelled() => break,
            Err(message) => sum.failed.push(Failed {
                name: c.name.clone(),
                message,
            }),
        }
        before += weight;
    }
    sum.cancelled = job.is_cancelled();
    // Nothing made it: no empty folder left behind.
    if sum.exported == 0 {
        let _ = std::fs::remove_dir(&dir);
    }
    sum
}

#[tauri::command]
pub fn folder_export_start(
    app: AppHandle,
    state: State<'_, Exports>,
    folder: String,
    clips: Vec<FolderClip>,
    preset: Preset,
    markers: bool,
) -> Result<String, String> {
    let dir = library::clips_dir()?;
    if clips.is_empty() {
        return Err("The folder has no clips.".into());
    }
    let id = format!("fld{}", state.next.fetch_add(1, Ordering::SeqCst) + 1);
    let job = Arc::new(Job::default());
    {
        let mut jobs = state.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if state.installing.load(Ordering::SeqCst) {
            return Err("An update is being installed.".into());
        }
        if jobs.keys().any(|k| k.starts_with("fld")) {
            return Err("A folder export is already running.".into());
        }
        jobs.insert(id.clone(), job.clone());
    }
    let req = FolderRequest {
        folder,
        clips,
        preset,
        markers,
    };
    let job_id = id.clone();
    std::thread::spawn(move || {
        let sum = run_folder(&dir, &req, &job, |p| {
            let _ = app.emit(
                "folder-export",
                FolderEv::Progress {
                    job_id: job_id.clone(),
                    index: p.index,
                    total: p.total,
                    name: p.name.into(),
                    progress: p.progress,
                    eta_s: p.eta_s,
                },
            );
        });
        // Removed first, so that the UI can start the next one right on "done".
        app.state::<Exports>()
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&job_id);
        let _ = app.emit(
            "folder-export",
            FolderEv::Done {
                job_id,
                path: sum.path.to_string_lossy().into_owned(),
                exported: sum.exported,
                failed: sum.failed,
                cancelled: sum.cancelled,
            },
        );
    });
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_are_safe() {
        for (name, want) in [
            ("Aces", "Aces"),
            ("  a/b\\c:d*e?f\"g<h>i|j  ", "a_b_c_d_e_f_g_h_i_j"),
            ("..", "Folder"),
            (". . .", "Folder"),
            ("", "Folder"),
            ("..\\..\\x", ".._.._x"),
            ("dots...", "dots"),
            ("con", "_con"),
            ("NUL.txt", "_NUL.txt"),
            ("Com7", "_Com7"),
            ("LPT¹", "_LPT¹"),
            ("console", "console"),
            ("COM10", "COM10"),
        ] {
            let got = safe_dir_name(name);
            assert_eq!(got, want, "{name}");
            assert_eq!(Path::new(&got).file_name().unwrap(), got.as_str());
        }
    }

    #[test]
    fn used_directories_get_a_number() {
        let root = std::env::temp_dir().join(format!("streak-unique-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(unique_dir(&root, "a"), root.join("a"));
        std::fs::create_dir_all(root.join("a")).unwrap();
        assert_eq!(unique_dir(&root, "a"), root.join("a"));
        std::fs::write(root.join("a/x"), "x").unwrap();
        assert_eq!(unique_dir(&root, "a"), root.join("a 2"));
        std::fs::write(root.join("a 2"), "a file").unwrap();
        assert_eq!(unique_dir(&root, "a"), root.join("a 3"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn overlay_scales_around_its_anchor() {
        let at = |x, y| Rect {
            x,
            y,
            w: 200.0,
            h: 100.0,
        };
        let get = |o, p| {
            let r = overlay_rect(o, 1200, 900, p).unwrap();
            (r.x, r.y, r.w, r.h)
        };
        assert_eq!(overlay_rect(at(0.0, 0.0), 1200, 900, 100.0), None);
        // Top left keeps the corner, bottom right the opposite one, the middle the centre.
        assert_eq!(get(at(20.0, 20.0), 200.0), (20.0, 20.0, 400.0, 200.0));
        assert_eq!(get(at(980.0, 780.0), 150.0), (880.0, 730.0, 300.0, 150.0));
        assert_eq!(get(at(500.0, 400.0), 50.0), (550.0, 425.0, 100.0, 50.0));
        // Same range as the editor.
        assert_eq!(get(at(20.0, 20.0), 900.0).2, 400.0);
    }

    #[test]
    fn missing_or_bad_trims_mean_the_whole_clip() {
        let c = |in_s, out_s| FolderClip {
            name: "Streak_x.mp4".into(),
            in_s,
            out_s,
            overlay: None,
            overlay_size: None,
        };
        for (i, o, want) in [
            (None, None, (0.0, 6.0)),
            (Some(1.0), None, (1.0, 6.0)),
            (None, Some(2.0), (0.0, 2.0)),
            (Some(-1.0), Some(99.0), (0.0, 6.0)),
            (Some(4.0), Some(2.0), (0.0, 6.0)),
            (Some(f64::NAN), Some(f64::INFINITY), (0.0, 6.0)),
        ] {
            assert_eq!(selection(&c(i, o), 6.0), want, "{i:?} {o:?}");
        }
    }

    #[test]
    fn request_shape_from_the_frontend() {
        let c: FolderClip =
            serde_json::from_str(r#"{"name":"a","inS":1.5,"overlaySize":120}"#).unwrap();
        assert_eq!(
            (c.in_s, c.out_s, c.overlay_size),
            (Some(1.5), None, Some(120.0))
        );
    }

    // ---- real export ----

    use super::super::run_export;
    use crate::ff;

    fn run(args: &[&str]) -> Vec<u8> {
        let o = ff::command()
            .args(["-v", "error"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        o.stdout
    }

    fn ffprobe(args: &[&str], file: &Path) -> serde_json::Value {
        let o = std::process::Command::new(ff::ffmpeg_path().with_file_name("ffprobe.exe"))
            .args(["-v", "error", "-of", "json"])
            .args(args)
            .arg(file)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    }

    /// (start s, title) as a player lists them.
    fn chapter_list(file: &Path) -> Vec<(f64, String)> {
        ffprobe(&["-show_chapters"], file)["chapters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["start_time"].as_str().unwrap().parse().unwrap(),
                    c["tags"]["title"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect()
    }

    #[track_caller]
    fn assert_chapters(file: &Path, want: &[(f64, &str)]) {
        let got = chapter_list(file);
        println!("{} chapters {got:?}", file.display());
        assert_eq!(got.len(), want.len(), "{got:?}");
        for (g, w) in got.iter().zip(want) {
            assert!(
                (g.0 - w.0).abs() < 0.03 && g.1 == w.1,
                "{got:?} != {want:?}"
            );
        }
    }

    fn streams(file: &Path, kind: &str) -> usize {
        ffprobe(&["-show_streams"], file)["streams"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["codec_type"] == kind)
            .count()
    }

    /// Every decoded video frame: (presentation time a player shows, hash).
    fn frames(file: &Path) -> Vec<(f64, String)> {
        let out = run(&[
            "-copyts",
            "-i",
            &file.to_string_lossy(),
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-enc_time_base",
            "1/90000",
            "-f",
            "framemd5",
            "-",
        ]);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("#tb 0: 1/90000"));
        text.lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| {
                let f: Vec<&str> = l.split(',').map(str::trim).collect();
                (f[2].parse::<f64>().unwrap() / 90_000.0, f[5].to_string())
            })
            .collect()
    }

    /// The frame on screen at `t`.
    fn shown(frames: &[(f64, String)], t: f64) -> usize {
        frames.iter().rposition(|f| f.0 <= t + 0.004).unwrap_or(0)
    }

    /// Source time of the file's time 0, found by looking at the picture: every frame of a stream
    /// copy must be a source frame, all with the same offset.
    fn offset_by_picture(source: &[(f64, String)], copy: &Path) -> f64 {
        let out = frames(copy);
        let mut offsets = out.iter().map(|(t, hash)| {
            let src = source.iter().find(|s| &s.1 == hash).expect("source frame");
            src.0 - t
        });
        let first = offsets.next().unwrap();
        assert!(offsets.all(|o| (o - first).abs() < 0.002));
        first
    }

    fn gray(file: &Path, t: f64) -> Vec<u8> {
        run(&[
            "-ss",
            &format!("{:.4}", (t - 0.004).max(0.0)),
            "-i",
            &file.to_string_lossy(),
            "-frames:v",
            "1",
            "-vf",
            "scale=320:180,format=gray",
            "-f",
            "rawvideo",
            "-",
        ])
    }

    /// For re-encodes: the output picture at `t` is closest to the source picture at `at`, not to a
    /// neighbouring frame.
    #[track_caller]
    fn assert_same_moment(source: &Path, at: f64, out: &Path, t: f64) {
        let got = gray(out, t);
        let diff = |k: i32| -> u64 {
            gray(source, at + f64::from(k) / 60.0)
                .iter()
                .zip(&got)
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum()
        };
        let best = (-3..=3).min_by_key(|k| diff(*k)).unwrap();
        println!("{} t={t} ~ source {at} {best:+} frames", out.display());
        assert!(best.abs() <= 1);
    }

    /// 10 s of a moving test picture with a timer, keyframe every 2 s, 6 audio tracks, and a
    /// chapter as the recorder leaves it (which no export may carry over).
    fn make_source(dir: &Path, name: &str) {
        let meta = dir.join("source-chapters.txt");
        std::fs::write(
            &meta,
            ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=9000\ntitle=OLD\n",
        )
        .unwrap();
        let out = dir.join(name);
        let mut a: Vec<String> = [
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=1280x720:r=60:d=10",
            "-f",
            "lavfi",
            "-i",
            "sine=d=10",
            "-f",
            "ffmetadata",
            "-i",
        ]
        .map(String::from)
        .into();
        a.push(meta.to_string_lossy().into_owned());
        a.extend(["-map", "0:v"].map(String::from));
        for _ in 0..6 {
            a.extend(["-map", "1:a"].map(String::from));
        }
        a.extend(
            [
                "-map_chapters",
                "2",
                "-c:v",
                "libopenh264",
                "-b:v",
                "8M",
                "-g",
                "120",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
            ]
            .map(String::from),
        );
        a.push(out.to_string_lossy().into_owned());
        run(&a.iter().map(String::as_str).collect::<Vec<_>>());
        std::fs::write(
            out.with_extension("json"),
            r#"{"game":"Test \"Game\"","start_us":0,"duration_s":10,"markers":[
                {"kind":"kill","t":0.5},{"kind":"headshot","weapon":"ak47","t":3.5},
                {"kind":"multikill","count":3,"t":6.25},{"kind":"death","t":9.5}]}"#,
        )
        .unwrap();
    }

    fn clip(name: &str, in_s: f64, out_s: f64) -> FolderClip {
        FolderClip {
            name: name.into(),
            in_s: Some(in_s),
            out_s: Some(out_s),
            overlay: None,
            overlay_size: None,
        }
    }

    fn json(path: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn num(v: &serde_json::Value) -> f64 {
        v.as_f64().unwrap()
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        let mine = format!("streak-chapters-{}-", std::process::id());
        std::fs::read_dir(dir)
            .unwrap()
            .chain(std::fs::read_dir(std::env::temp_dir()).unwrap())
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("partial") || n.contains("retry") || n.starts_with(&mine))
            .collect()
    }

    /// `cargo test -p streak-ui -- --ignored real_export --nocapture`
    #[test]
    #[ignore = "runs ffmpeg"]
    fn real_export_folder() {
        let dir = std::env::var_os("STREAK_TEST_DIR").map_or_else(
            || std::env::temp_dir().join("streak-folder-test"),
            |d| PathBuf::from(format!("{}-folder", PathBuf::from(d).display())),
        );
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = "Streak_A_2026-01-01_00-00-00.mp4";
        let bad = "Streak_Bad_2026-01-01_00-00-00.mp4";
        let b = "Streak_B_2026-01-01_00-00-00.mp4";
        make_source(&dir, a);
        std::fs::copy(dir.join(a), dir.join(b)).unwrap();
        std::fs::write(dir.join(bad), "not a video").unwrap();
        let source = frames(&dir.join(a));
        assert_eq!(source.len(), 600);
        assert_eq!(chapter_list(&dir.join(a))[0].1, "OLD");

        // Where a stream copy starts, for In on, just before, just after and between keyframes.
        for (in_s, keyframe) in [
            (0.0, 0.0),
            (1.0, 0.0),
            (1.98, 0.0),
            (1.999, 0.0),
            (2.0, 2.0),
            (2.01, 2.0),
            (3.0, 2.0),
            (3.999, 2.0),
            (4.0, 4.0),
            (5.5, 4.0),
        ] {
            let summary = run_folder(
                &dir,
                &FolderRequest {
                    folder: format!("in {in_s}"),
                    clips: vec![clip(a, in_s, 9.8)],
                    preset: Preset::Original,
                    markers: true,
                },
                &Job::default(),
                |_| {},
            );
            assert_eq!(summary.exported, 1, "{:?}", summary.failed);
            let out = summary.path.join(a);
            let by_picture = offset_by_picture(&source, &out);
            let j = json(&out.with_extension("json"));
            let start = num(&j["source_in_s"]) - num(&j["in_s"]);
            println!("In {in_s}: file starts at source {by_picture:.4}, JSON says {start:.4}");
            // Audio may begin a few ms before the keyframe.
            assert!((by_picture - keyframe).abs() < 0.05, "{by_picture}");
            assert!((start - by_picture).abs() < 0.002, "{start} {by_picture}");
            // Every marker time shows the picture of the source marker.
            let copy = frames(&out);
            let want: Vec<f64> = [0.5, 3.5, 6.25, 9.5]
                .into_iter()
                .filter(|t| *t >= in_s)
                .collect();
            let got = j["markers"].as_array().unwrap();
            assert_eq!(got.len(), want.len());
            for (m, t) in got.iter().zip(&want) {
                assert_eq!(
                    copy[shown(&copy, num(&m["t"]))].1,
                    source[shown(&source, *t)].1
                );
            }
            // Chapters agree with the JSON.
            let chapters = chapter_list(&out);
            assert!(chapters.iter().all(|c| c.1 != "OLD"));
            let named: Vec<f64> = chapters
                .iter()
                .filter(|c| !c.1.is_empty())
                .map(|c| c.0)
                .collect();
            assert_eq!(named.len(), want.len(), "{chapters:?}");
            for (c, m) in named.iter().zip(got) {
                assert!((c - num(&m["t"])).abs() < 0.03, "{chapters:?}");
            }
        }

        // Three clips, the middle one broken.
        let mut seen = Vec::new();
        let req = FolderRequest {
            folder: "My: clips.".into(),
            clips: vec![clip(a, 3.0, 8.0), clip(bad, 0.0, 5.0), clip(b, 1.0, 3.0)],
            preset: Preset::Original,
            markers: true,
        };
        let sum = run_folder(&dir, &req, &Job::default(), |p| {
            seen.push((p.index, p.progress))
        });
        assert_eq!(
            (sum.exported, sum.failed.len(), sum.cancelled),
            (2, 1, false)
        );
        assert_eq!(sum.failed[0].name, bad);
        assert_eq!(sum.path, dir.join("Exports").join("My_ clips"));
        assert!(
            seen.windows(2)
                .all(|w| w[0].1 <= w[1].1 && w[0].0 <= w[1].0)
        );
        assert_eq!(seen.last().unwrap(), &(3, 1.0));
        assert_eq!(std::fs::read_dir(&sum.path).unwrap().count(), 4);
        let out = sum.path.join(a);
        assert_eq!((streams(&out, "audio"), streams(&out, "data")), (6, 1));
        let j = json(&out.with_extension("json"));
        println!("{j:#}");
        assert_eq!(
            (&j["version"], &j["video"], &j["source"]),
            (&1.into(), &a.into(), &a.into())
        );
        assert_eq!(j["game"], "Test \"Game\"");
        assert_eq!(
            (&j["width"], &j["height"], num(&j["fps"])),
            (&1280.into(), &720.into(), 60.0)
        );
        assert!((num(&j["duration_s"]) - 6.0).abs() < 0.05);
        assert!((num(&j["out_s"]) - 6.0).abs() < 0.05);
        assert_eq!(j["markers"][0]["weapon"], "ak47");
        assert_eq!(j["markers"][1]["count"], 3);
        assert_chapters(&out, &[(0.0, ""), (1.5, "Headshot"), (4.25, "Multikill 3")]);
        // No marker inside the cut: no chapters at all, but still a JSON file.
        let out = sum.path.join(b);
        assert_chapters(&out, &[]);
        assert_eq!(
            json(&out.with_extension("json"))["markers"],
            serde_json::json!([])
        );

        // Again into the same folder name, re-encoded and without JSON.
        let req = FolderRequest {
            preset: Preset::Youtube,
            markers: false,
            clips: vec![clip(a, 3.0, 8.0)],
            ..req
        };
        let sum2 = run_folder(&dir, &req, &Job::default(), |_| {});
        assert_eq!(sum2.path, dir.join("Exports").join("My_ clips 2"));
        assert_eq!(std::fs::read_dir(&sum2.path).unwrap().count(), 1);
        let out = sum2.path.join(a);
        assert_eq!(streams(&out, "audio"), 1);
        assert_chapters(&out, &[(0.0, ""), (0.5, "Headshot"), (3.25, "Multikill 3")]);
        assert_same_moment(&dir.join(a), 3.5, &out, 0.5);
        assert_same_moment(&dir.join(a), 6.25, &out, 3.25);

        // Single export at another speed.
        for (speed, want) in [(2.0, [0.25, 1.625]), (0.5, [1.0, 6.5])] {
            let r = ExportRequest {
                name: a.into(),
                speed,
                keep_pitch: true,
                in_s: 3.0,
                out_s: 8.0,
                preset: Preset::Youtube,
                tracks: Vec::new(),
                overlay: true,
                overlay_rect: None,
            };
            let out = run_export(&dir, &r, &Job::default(), |_, _| {}).unwrap().0;
            assert_chapters(
                &out,
                &[(0.0, ""), (want[0], "Headshot"), (want[1], "Multikill 3")],
            );
            assert_same_moment(&dir.join(a), 3.5, &out, want[0]);
        }

        // Cancel during the second clip: the first stays, nothing partial.
        let job = Job::default();
        let req = FolderRequest {
            folder: "cancel".into(),
            clips: vec![clip(a, 3.0, 5.0), clip(b, 0.0, 10.0)],
            preset: Preset::Youtube,
            markers: true,
        };
        let sum = run_folder(&dir, &req, &job, |p| {
            if p.index == 2 {
                job.cancel();
            }
        });
        assert_eq!(
            (sum.exported, sum.failed.len(), sum.cancelled),
            (1, 0, true)
        );
        assert_eq!(std::fs::read_dir(&sum.path).unwrap().count(), 2);
        assert_eq!(leftovers(&sum.path), Vec::<String>::new());
    }
}
