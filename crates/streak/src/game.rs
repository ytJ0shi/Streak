//! Foreground game detection. Only the exe name of the foreground process is read
//! (PROCESS_QUERY_LIMITED_INFORMATION); no memory access, no injection.

use std::time::{Duration, Instant};
use streak_core::config::AudioConfig;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::PWSTR;

const POLL_EVERY: Duration = Duration::from_secs(2);

/// Friendly names for common game executables (lower-case exe name without `.exe`).
const KNOWN: &[(&str, &str)] = &[
    ("cs2", "CS2"),
    ("fortniteclient-win64-shipping", "Fortnite"),
    ("valorant-win64-shipping", "Valorant"),
    ("overwatch", "Overwatch"),
    ("r5apex", "Apex Legends"),
    ("eldenring", "Elden Ring"),
    ("javaw", "Minecraft"),
];

/// "cs2.exe" -> "CS2"; unknown executables map to their stem.
pub fn display_name(exe: &str) -> String {
    let base = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    let stem = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .unwrap_or(base);
    let lower = stem.to_ascii_lowercase();
    match KNOWN.iter().find(|(k, _)| *k == lower) {
        Some((_, n)) => (*n).to_string(),
        None => stem.to_string(),
    }
}

/// Makes a name safe for use inside a file name.
pub fn file_safe(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let s = s.trim_matches('_').to_string();
    if s.is_empty() { "Desktop".into() } else { s }
}

/// Exe file name (not path) of the foreground window's process.
fn foreground_exe() -> Option<String> {
    // SAFETY: plain queries; the handle is closed before returning.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let r =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().map(str::to_string)
    }
}

/// True if a process with this exe name exists (ToolHelp snapshot, no process handles).
fn process_running(exe: &str) -> bool {
    // SAFETY: snapshot handle is closed; entry struct is correctly sized.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return true; // unknown: keep the current game
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = &e.szExeFile;
            let len = n.iter().position(|&c| c == 0).unwrap_or(n.len());
            if String::from_utf16_lossy(&n[..len]).eq_ignore_ascii_case(exe) {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// Tracks the last matched game while its process keeps running.
#[derive(Default)]
pub struct GameDetector {
    current: Option<String>, // exe name
    last_poll: Option<Instant>,
}

impl GameDetector {
    /// Polls at most every 2 s.
    pub fn poll(&mut self, audio: &AudioConfig) {
        if self.last_poll.is_some_and(|t| t.elapsed() < POLL_EVERY) {
            return;
        }
        self.last_poll = Some(Instant::now());
        if let Some(exe) = foreground_exe()
            && audio.is_game(&exe)
        {
            if self.current.as_deref() != Some(&exe) {
                tracing::info!("game detected: {exe}");
            }
            self.current = Some(exe);
            return;
        }
        if let Some(cur) = &self.current
            && !process_running(cur)
        {
            tracing::info!("game ended: {cur}");
            self.current = None;
        }
    }

    /// Display name of the current game, if any.
    pub fn name(&self) -> Option<String> {
        self.current.as_deref().map(display_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(display_name("cs2.exe"), "CS2");
        assert_eq!(display_name("CS2.EXE"), "CS2");
        assert_eq!(
            display_name("FortniteClient-Win64-Shipping.exe"),
            "Fortnite"
        );
        assert_eq!(display_name("C:\\Games\\Foo Bar.exe"), "Foo Bar");
        assert_eq!(display_name("thing"), "thing");
    }

    #[test]
    fn safe() {
        assert_eq!(file_safe("Foo Bar"), "Foo_Bar");
        assert_eq!(file_safe("CS2"), "CS2");
        assert_eq!(file_safe("???"), "Desktop");
    }
}
