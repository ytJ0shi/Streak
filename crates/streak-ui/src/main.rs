#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Streak UI: Tauri shell. Talks to `streak.exe` over the named pipe; edits the shared config file.

mod audio_devices;
mod editor;
mod export;
mod ff;
mod ipc_client;
mod library;
mod media;
mod sys;
mod update;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;
use streak_core::config::Config;
use streak_core::ipc::{Request, Response};
use tauri::window::{Color, Effect, EffectsBuilder};
use tauri::{Emitter, Manager, WebviewWindow};

/// Opens `THIRD_PARTY_NOTICES.txt` from the install directory (fixed name, next to the exe).
#[tauri::command]
fn open_licenses() -> Result<(), String> {
    let p = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("THIRD_PARTY_NOTICES.txt");
    if !p.is_file() {
        return Err("THIRD_PARTY_NOTICES.txt not found".into());
    }
    std::process::Command::new("notepad.exe")
        .arg(p)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Clip name requested via `--open` that the frontend has not picked up yet.
#[derive(Default)]
struct PendingOpen(Mutex<Option<String>>);

/// Value of `--open <clip path or name>` as a bare clip file name.
fn open_arg(args: &[String]) -> Option<String> {
    let i = args.iter().position(|a| a == "--open")?;
    PathBuf::from(args.get(i + 1)?)
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
}

/// Remembers the requested clip and tells a running frontend to show it.
fn request_open(app: &tauri::AppHandle, args: &[String]) {
    let Some(name) = open_arg(args) else { return };
    tracing::info!("open requested: {name}");
    *app.state::<PendingOpen>()
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(name.clone());
    let _ = app.emit("open-clip", name);
}

#[tauri::command]
fn take_pending_open(state: tauri::State<PendingOpen>) -> Option<String> {
    state.0.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// UI-only settings, stored in `%APPDATA%\Streak\ui.json`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct UiSettings {
    /// `"none"` (default), `"mica"` or `"acrylic"`.
    window_effect: String,
    /// `"frost"` (default), `"photon"` or `"ember"`.
    theme: String,
    /// Check for updates when the UI opens. Absent = on; `None` from the frontend keeps the stored value.
    auto_update_check: Option<bool>,
}

fn sanitize(s: &mut UiSettings) {
    if !matches!(s.window_effect.as_str(), "mica" | "acrylic") {
        s.window_effect = "none".into();
    }
    if !matches!(s.theme.as_str(), "photon" | "ember") {
        s.theme = "frost".into();
    }
}

fn ui_path() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("APPDATA")?)
            .join("Streak")
            .join("ui.json"),
    )
}

fn load_ui_settings() -> UiSettings {
    let mut s: UiSettings = ui_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    sanitize(&mut s);
    s
}

fn apply_effect(win: &WebviewWindow, name: &str) {
    let r = match name {
        "mica" => win.set_effects(EffectsBuilder::new().effect(Effect::Mica).build()),
        "acrylic" => win.set_effects(
            EffectsBuilder::new()
                .effect(Effect::Acrylic)
                .color(Color(18, 18, 28, 140))
                .build(),
        ),
        _ => win.set_effects(None::<tauri::utils::config::WindowEffectsConfig>),
    };
    if let Err(e) = r {
        eprintln!("window effect {name}: {e}");
    }
}

/// Config file in use: `STREAK_CONFIG` or the default path (same rule as `streak.exe`).
pub(crate) fn config_path() -> Result<PathBuf, String> {
    match std::env::var_os("STREAK_CONFIG") {
        Some(p) => Ok(PathBuf::from(p)),
        None => Config::default_path().map_err(|e| e.to_string()),
    }
}

#[tauri::command]
fn get_ui_settings() -> UiSettings {
    load_ui_settings()
}

#[tauri::command]
fn set_ui_settings(win: WebviewWindow, settings: UiSettings) -> Result<UiSettings, String> {
    let mut s = settings;
    sanitize(&mut s);
    s.auto_update_check = s
        .auto_update_check
        .or_else(|| load_ui_settings().auto_update_check);
    let p = ui_path().ok_or("APPDATA is not set")?;
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(
        &p,
        serde_json::to_string_pretty(&s).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    apply_effect(&win, &s.window_effect);
    Ok(s)
}

#[tauri::command]
fn get_config() -> Result<Config, String> {
    Config::load_or_create_at(&config_path()?).map_err(|e| format!("{e:#}"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Cs2CfgStatus {
    cs2_found: bool,
    cfg_path: Option<String>,
    installed: bool,
    cs2_running: bool,
}

#[tauri::command]
fn cs2_cfg_status() -> Cs2CfgStatus {
    let (cs2_found, p, installed) = streak_games::cfg_status();
    Cs2CfgStatus {
        cs2_found,
        cfg_path: p.map(|p| p.display().to_string()),
        installed,
        cs2_running: streak_games::is_cs2_running(),
    }
}

/// Writes our cfg (port/token from the config; token generated + saved if missing).
#[tauri::command]
fn cs2_install_cfg() -> Result<Cs2CfgStatus, String> {
    let path = config_path()?;
    let mut cfg = Config::load_or_create_at(&path).map_err(|e| format!("{e:#}"))?;
    let dir = streak_games::find_cfg_dir().map_err(|e| format!("{e:#}"))?;
    let mut changed = false;
    if cfg.games.gsi.token.is_none() {
        cfg.games.gsi.token = Some(streak_games::gen_token());
        changed = true;
    }
    let port = streak_games::pick_port(&dir, cfg.games.gsi.port);
    if port != cfg.games.gsi.port {
        cfg.games.gsi.port = port;
        changed = true;
    }
    if changed {
        cfg.save_to(&path).map_err(|e| format!("{e:#}"))?;
    }
    let token = cfg.games.gsi.token.clone().unwrap_or_default();
    streak_games::install_cfg(port, &token).map_err(|e| format!("{e:#}"))?;
    Ok(cs2_cfg_status())
}

#[derive(Serialize)]
struct SaveResult {
    config: Config,
    /// Whether the running recorder acknowledged the reload.
    reloaded: bool,
}

#[tauri::command]
fn save_config(config: Config) -> Result<SaveResult, String> {
    let path = config_path()?;
    let mut config = config;
    config.validate();
    config.save_to(&path).map_err(|e| format!("{e:#}"))?;
    let reloaded = matches!(
        ipc_client::request(&Request::ReloadConfig),
        Ok(Response::Ok)
    );
    Ok(SaveResult { config, reloaded })
}

#[tauri::command]
async fn ipc_request(request: Request) -> Result<Response, String> {
    tauri::async_runtime::spawn_blocking(move || ipc_client::request(&request))
        .await
        .map_err(|e| e.to_string())?
}

#[derive(Serialize)]
struct Estimate {
    video_kbps: u32,
    total_kbps: u32,
    mb_per_min: f64,
    buffer_ram_mb: f64,
    clip30_mb: f64,
    out_w: u32,
    out_h: u32,
}

/// Bitrate/size estimate for the quality slider. Audio: 6 tracks at the AAC bitrate.
#[tauri::command]
fn estimate(config: Config, native_w: u32, native_h: u32) -> Estimate {
    let (w, h) = config
        .resolution
        .target_size(native_w.max(2), native_h.max(2));
    let video_kbps = config.video_bitrate_kbps(w, h, config.fps);
    let total_kbps = video_kbps + 6 * config.audio.bitrate_kbps;
    let mb_per_s = f64::from(total_kbps) / 8000.0;
    Estimate {
        video_kbps,
        total_kbps,
        mb_per_min: mb_per_s * 60.0,
        buffer_ram_mb: mb_per_s * f64::from(config.buffer_seconds),
        clip30_mb: mb_per_s * 30.0,
        out_w: w,
        out_h: h,
    }
}

#[tauri::command]
fn list_monitors() -> Vec<sys::Monitor> {
    sys::monitors()
}

#[tauri::command]
async fn monitor_thumbnail(index: u32) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || sys::monitor_thumbnail(index))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn list_running_apps() -> Vec<String> {
    sys::running_apps()
}

#[tauri::command]
fn start_recorder() -> Result<(), String> {
    sys::start_recorder()
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    if argv.get(1).map(String::as_str) == Some("--debug-export") {
        std::process::exit(export::debug_cli(&argv[2..]));
    }
    if argv.get(1).map(String::as_str) == Some("--debug-open") {
        let clips = config_path()
            .and_then(|p| Config::load_or_create_at(&p).map_err(|e| e.to_string()))
            .map(|c| c.resolved_clips_dir())
            .unwrap_or_default();
        match editor::open_clip(&clips, argv.get(2).map_or("", String::as_str)) {
            Ok(c) => println!(
                "{} tracks, peaks {:?}, markers {}",
                c.tracks.len(),
                c.tracks.iter().map(|t| t.peaks.len()).collect::<Vec<_>>(),
                c.markers.len()
            ),
            Err(e) => eprintln!("error: {e:#}"),
        }
        return;
    }
    let console = cfg!(debug_assertions);
    let _log_guard = streak_core::logging::init("streak-ui", console)
        .map_err(|e| eprintln!("logging unavailable: {e:#}"))
        .ok();
    tracing::info!("Streak UI starting");
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            request_open(app, &args);
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        // No capability grants updater permissions: the webview only reaches `update::*`.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(PendingOpen::default())
        .manage(library::Library::default())
        .manage(export::Exports::default())
        .manage(update::Pending::default())
        .setup(move |app| {
            request_open(app.handle(), &argv);
            if let Some(w) = app.get_webview_window("main") {
                apply_effect(&w, &load_ui_settings().window_effect);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_ui_settings,
            set_ui_settings,
            get_config,
            cs2_cfg_status,
            cs2_install_cfg,
            save_config,
            ipc_request,
            estimate,
            list_monitors,
            monitor_thumbnail,
            list_running_apps,
            audio_devices::list_audio_devices,
            start_recorder,
            take_pending_open,
            library::list_clips,
            library::thumbnail,
            library::set_favorite,
            library::list_folders,
            library::create_folder,
            library::rename_folder,
            library::delete_folder,
            library::set_in_folder,
            library::delete_clip,
            library::reveal_clip,
            library::open_clips_folder,
            open_licenses,
            library::storage_usage,
            editor::editor_open,
            editor::reveal_path,
            editor::copy_file_to_clipboard,
            export::export_estimate,
            export::export_start,
            export::export_cancel,
            export::folder::folder_export_start,
            update::update_check,
            update::update_install,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Streak UI");
}
