//! Protocol between `streak.exe` (server) and `streak-ui.exe` (client).
//!
//! Transport: the named pipe [`PIPE_NAME`], one JSON object per line. The client sends one
//! [`Request`] per line and reads exactly one [`Response`] line back.

use serde::{Deserialize, Serialize};

/// Named mutex held by a running `streak.exe` for as long as the process lives.
pub const RECORDER_MUTEX: &str = r"Local\StreakSingleInstance";

/// Maximum length of one request/response line.
pub const MAX_LINE: u64 = 64 * 1024;

/// Per-session pipe name (`\\.\pipe\streak-<session id>`), so users on one machine don't collide.
pub fn pipe_name() -> String {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    let mut sid = 0u32;
    // SAFETY: plain query for the current process; sid is a valid out pointer.
    let _ = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut sid) };
    format!(r"\\.\pipe\streak-{sid}")
}

/// Reads one `\n`-terminated line of at most [`MAX_LINE`] bytes. `Ok(None)` at EOF; an over-long line is an error.
pub fn read_line_capped(r: &mut impl std::io::BufRead) -> std::io::Result<Option<String>> {
    use std::io::{BufRead, Read};
    let mut buf = Vec::new();
    let n = r.by_ref().take(MAX_LINE + 1).read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() as u64 > MAX_LINE {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "line too long",
        ));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Current recorder state.
    Status,
    /// Re-read the config file and apply it (restarting pipelines if capture settings changed).
    ReloadConfig,
    /// Save a clip now, like the hotkey.
    SaveClip,
    SetPaused {
        paused: bool,
    },
    /// Exit cleanly like the tray "Quit", finishing any clip being saved (sent before an update).
    Quit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Status(StatusInfo),
    Ok,
    Error { message: String },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatusInfo {
    pub paused: bool,
    /// Detected game display name, e.g. `"CS2"`; `None` on the desktop.
    pub game: Option<String>,
    /// Seconds currently held in the buffer.
    pub buffer_filled_s: f32,
    /// Configured buffer length.
    pub buffer_max_s: u32,
    /// `"ram"` or `"disk"`.
    pub backend: String,
    pub buffer_ram_mb: u32,
    pub buffer_disk_mb: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Process CPU usage over the last stats window, percent of all logical cores.
    pub cpu_percent: f32,
    pub working_set_mb: u32,
    /// Whether audio capture is running.
    pub audio_ok: bool,
    /// Whether the CS2 integration is installed and listening.
    pub cs2_events: bool,
    /// Fortnite detection: `"off"`, `"waiting"` (for a match), `"in_match"` or `"dead"`. Empty from older builds.
    #[serde(default)]
    pub fortnite_state: String,
    /// Full path of the most recently saved clip.
    pub last_clip: Option<String>,
    /// `"recording"`, `"paused"` or `"recovering"` (pipeline restarting after an error).
    #[serde(default)]
    pub state: String,
    /// Active video encoder, e.g. `"NVENC HEVC"` / `"AMF HEVC"`.
    #[serde(default)]
    pub encoder: String,
}

#[cfg(test)]
mod tests {
    #[test]
    fn line_cap() {
        let mut ok = std::io::Cursor::new(b"abc\n".to_vec());
        assert_eq!(
            super::read_line_capped(&mut ok).unwrap().as_deref(),
            Some("abc\n")
        );
        let mut big = std::io::Cursor::new(vec![b'a'; (super::MAX_LINE as usize) + 10]);
        assert!(super::read_line_capped(&mut big).is_err());
    }

    use super::*;

    #[test]
    fn json_roundtrip() {
        let r = Request::SetPaused { paused: true };
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(s, r#"{"type":"set_paused","paused":true}"#);
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), r);
        let resp = Response::Status(StatusInfo::default());
        let s = serde_json::to_string(&resp).unwrap();
        assert_eq!(serde_json::from_str::<Response>(&s).unwrap(), resp);
    }
}
