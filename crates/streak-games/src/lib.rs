//! Game integrations (currently CS2 Game State Integration). Official GSI only: no hooks, no memory reads.
mod events;
mod fortnite;
mod gsi_cfg;
mod listener;

pub use events::weapon_id;
pub use fortnite::{
    FortniteKillTracker, FortniteLogEvent, FortniteLogParser, FortniteLogTailer, FortnitePhase,
    LogFollower, default_log_path as fortnite_log_path,
};
pub use gsi_cfg::{
    CFG_NAME, cfg_status, find_cfg_dir, gen_token, install_cfg, installed_cfg, pick_port,
    uninstall_cfg,
};
pub use listener::Cs2Integration;
pub use streak_core::clip_policy::EventKind;

/// A derived game event on the shared QPC timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameEvent {
    pub game: &'static str,
    pub kind: EventKind,
    /// QPC microseconds (same clock as `streak_capture::clock::now_us`).
    pub ts_us: i64,
    pub detail: Option<String>,
    /// Weapon id of a CS2 kill or headshot, e.g. `ak47`.
    pub weapon: Option<String>,
}

/// Microseconds on the QPC timeline.
pub fn now_us() -> i64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut c, mut f) = (0i64, 0i64);
    // SAFETY: plain out-parameters.
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    if f <= 0 {
        f = 10_000_000;
    }
    ((c as i128 * 1_000_000) / f as i128) as i64
}

/// True if a process named `cs2.exe` is running (ToolHelp snapshot, no process handles).
pub fn is_cs2_running() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    // SAFETY: snapshot handle is closed below; entry is properly sized.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case("cs2.exe") {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}
