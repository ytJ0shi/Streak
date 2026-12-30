//! In-app updates from GitHub Releases (`plugins.updater` in tauri.conf.json). Only the UI talks to the
//! network. Nothing is installed without [`update_install`], which the user triggers with a click.

use crate::export::Exports;
use crate::{ipc_client, sys};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use streak_core::ipc::{Request, Response};
use tauri::{AppHandle, Emitter, Runtime, State};
use tauri_plugin_updater::{Update, UpdaterExt};

const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// Longer than the recorder waits for a clip to finish writing before it exits.
const QUIT_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_NOTES: usize = 16 * 1024;

/// Update found by the last check.
#[derive(Default)]
pub struct Pending(Mutex<Option<Update>>);

/// The newer release, if the manifest announces one.
async fn find<R: Runtime>(app: &AppHandle<R>) -> tauri_plugin_updater::Result<Option<Update>> {
    let mut update = app
        .updater_builder()
        .timeout(CHECK_TIMEOUT)
        .build()?
        .check()
        .await?;
    if let Some(u) = &mut update {
        u.timeout = Some(DOWNLOAD_TIMEOUT);
    }
    Ok(update)
}

/// What the UI shows about an update.
#[derive(Debug, PartialEq, serde::Serialize)]
pub struct Info {
    version: String,
    /// The manifest is not signed (only the installer is): untrusted plain text.
    notes: Option<String>,
}

fn info(update: &Update) -> Info {
    let notes = update.body.as_deref().map(str::trim).and_then(|n| {
        let end = n.floor_char_boundary(MAX_NOTES);
        (end > 0).then(|| n[..end].to_owned())
    });
    Info {
        version: update.version.clone(),
        notes,
    }
}

/// Returns the newer version, or `None` when up to date.
#[tauri::command]
pub async fn update_check(
    app: AppHandle,
    pending: State<'_, Pending>,
) -> Result<Option<Info>, String> {
    let update = find(&app).await.map_err(|e| {
        tracing::warn!("update check failed: {e}");
        format!("Could not check for updates: {e}")
    })?;
    let found = update.as_ref().map(info);
    if let Some(f) = &found {
        tracing::info!("update available: {}", f.version);
    }
    *pending.0.lock().unwrap_or_else(|e| e.into_inner()) = update;
    Ok(found)
}

/// Downloads and verifies the update, stops the recorder and starts the installer. Does not return on
/// success: the process exits, and the installer starts the UI and the recorder again.
#[tauri::command]
pub async fn update_install(
    app: AppHandle,
    pending: State<'_, Pending>,
    exports: State<'_, Exports>,
) -> Result<(), String> {
    let update = pending
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or("No update found. Check for updates again.")?;
    let _no_exports = exports.lock_for_update()?;
    tracing::info!("downloading update {}", update.version);
    let (mut done, mut shown) = (0u64, None);
    let bytes = update
        .download(
            |chunk, total| {
                done += chunk as u64;
                let pct = total.filter(|t| *t > 0).map(|t| (done * 100 / t).min(100));
                if pct != shown {
                    shown = pct;
                    let _ = app.emit("update-progress", pct);
                }
            },
            || {},
        )
        .await
        .map_err(|e| {
            tracing::warn!("update download failed: {e}");
            format!("Could not download or verify the update: {e}")
        })?;
    tauri::async_runtime::spawn_blocking(move || install(&update, &bytes))
        .await
        .map_err(|e| e.to_string())?
}

fn install(update: &Update, bytes: &[u8]) -> Result<(), String> {
    let was_running = sys::recorder_running();
    let result = stop_recorder().and_then(|()| {
        tracing::info!("starting installer for {}", update.version);
        update
            .install(bytes)
            .map_err(|e| format!("Could not start the installer: {e}"))
    });
    if let Err(e) = &result {
        tracing::warn!("update install failed: {e}");
        if was_running
            && !sys::recorder_running()
            && let Err(e) = sys::start_recorder()
        {
            tracing::warn!("restarting the recorder failed: {e}");
        }
    }
    result
}

/// Asks the recorder to quit and waits until its process is gone.
fn stop_recorder() -> Result<(), String> {
    if !sys::recorder_running() {
        return Ok(());
    }
    // A lost reply is fine as long as the process exits.
    if let Ok(Response::Error { message }) = ipc_client::request(&Request::Quit) {
        return Err(format!("The recorder did not stop: {message}"));
    }
    let start = Instant::now();
    while sys::recorder_running() {
        if start.elapsed() > QUIT_TIMEOUT {
            return Err(
                "The recorder did not stop. Quit it from the tray icon and try again.".into(),
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
