#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use serde::Serialize;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use tauri::window::{Effect, EffectsBuilder};
use tauri::{Manager, WebviewWindow};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn spike_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}
fn ffmpeg_bin(exe: &str) -> PathBuf {
    if let Ok(p) = std::env::var("STREAK_FFMPEG_BIN") { return Path::new(&p).join(exe); }
    spike_root().join("../../third_party/ffmpeg-n8.1-latest-win64-lgpl-shared-8.1/bin").join(exe)
}
fn run(exe: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let bin = ffmpeg_bin(exe);
    let dir = bin.parent().unwrap().to_path_buf();
    let path = format!("{};{}", dir.display(), std::env::var("PATH").unwrap_or_default());
    let o = Command::new(&bin).args(args).env("PATH", path).creation_flags(CREATE_NO_WINDOW)
        .output().map_err(|e| format!("{}: {e}", bin.display()))?;
    if !o.status.success() { return Err(String::from_utf8_lossy(&o.stderr).into()); }
    Ok(o.stdout)
}

#[derive(Serialize)]
struct Track { index: usize, title: String, path: String }
#[derive(Serialize)]
struct Prepared { video: String, tracks: Vec<Track>, remux_ms: u128 }

#[tauri::command]
fn default_clip(kind: String) -> String {
    spike_root().join("out").join(format!("test_{kind}.mp4")).to_string_lossy().replace('\\', "/")
}

/// Remux every audio stream into its own .m4a (stream copy). Later: rsmpeg.
#[tauri::command]
fn prepare_clip(path: String) -> Result<Prepared, String> {
    let t = Instant::now();
    let out = Path::new(&path).parent().unwrap().join("tracks").join(Path::new(&path).file_stem().unwrap());
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let probe = run("ffprobe.exe", &["-v", "error", "-select_streams", "a", "-show_entries",
        "stream=index:stream_tags=title", "-of", "json", &path])?;
    let v: serde_json::Value = serde_json::from_slice(&probe).map_err(|e| e.to_string())?;
    let streams = v["streams"].as_array().ok_or("no streams")?;
    // one ffmpeg process, N outputs: single demux pass
    let mut args: Vec<String> = vec!["-v".into(), "error".into(), "-y".into(), "-i".into(), path.clone()];
    let mut tracks = vec![];
    for (i, s) in streams.iter().enumerate() {
        let p = out.join(format!("a{i}.m4a")).to_string_lossy().replace('\\', "/");
        for a in ["-map".to_string(), format!("0:a:{i}"), "-c".into(), "copy".into(), "-vn".into(), p.clone()] { args.push(a); }
        tracks.push(Track { index: i, title: s["tags"]["title"].as_str().unwrap_or("?").to_string(), path: p });
    }
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    run("ffmpeg.exe", &refs)?;
    Ok(Prepared { video: path, tracks, remux_ms: t.elapsed().as_millis() })
}

#[tauri::command]
fn set_effect(win: WebviewWindow, name: String) -> Result<(), String> {
    let r = match name.as_str() {
        "mica" => win.set_effects(EffectsBuilder::new().effect(Effect::Mica).build()),
        "acrylic" => win.set_effects(EffectsBuilder::new().effect(Effect::Acrylic).color(tauri::window::Color(20, 20, 30, 120)).build()),
        "tabbed" => win.set_effects(EffectsBuilder::new().effect(Effect::Tabbed).build()),
        _ => win.set_effects(None::<tauri::utils::config::WindowEffectsConfig>),
    };
    r.map_err(|e| e.to_string())
}

/// Autotest hook: frontend posts results here, written to out/results.json, then exit.
#[tauri::command]
fn report(app: tauri::AppHandle, json: String, quit: bool) {
    let _ = std::fs::write(spike_root().join("out").join("results.json"), json);
    if quit { app.exit(0); }
}
#[tauri::command]
fn autotest() -> bool { std::env::var("STREAK_AUTOTEST").is_ok() }

fn main() {
    tauri::Builder::default()
        .setup(|app| { let _ = app.get_webview_window("main"); Ok(()) })
        .invoke_handler(tauri::generate_handler![default_clip, prepare_clip, set_effect, report, autotest])
        .run(tauri::generate_context!())
        .expect("error while running tauri app");
}
