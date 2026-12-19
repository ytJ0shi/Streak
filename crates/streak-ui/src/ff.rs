//! Locating and spawning the bundled `ffmpeg.exe` (no console window).

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `ffmpeg.exe` next to the running exe (debug builds fall back to the dev copy under `third_party`).
pub fn ffmpeg_path() -> PathBuf {
    if let Some(d) = std::env::var_os("STREAK_FFMPEG_BIN") {
        return PathBuf::from(d).join("ffmpeg.exe");
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(p) = exe.parent().map(|d| d.join("ffmpeg.exe"))
        && p.exists()
    {
        return p;
    }
    #[cfg(debug_assertions)]
    return PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../third_party/ffmpeg-n8.1-latest-win64-lgpl-shared-8.1/bin/ffmpeg.exe");
    #[cfg(not(debug_assertions))]
    PathBuf::from("ffmpeg.exe")
}

pub fn command() -> Command {
    let bin = ffmpeg_path();
    let mut c = Command::new(&bin);
    if let Some(dir) = bin.parent() {
        let path = format!(
            "{};{}",
            dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        c.env("PATH", path);
    }
    c.args(["-hide_banner", "-nostdin", "-y"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null());
    c
}
