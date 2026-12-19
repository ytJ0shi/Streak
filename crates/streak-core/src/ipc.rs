//! Protocol between `streak.exe` (server) and `streak-ui.exe` (client).
//!
//! Transport: the named pipe [`PIPE_NAME`], one JSON object per line. The client sends one
//! [`Request`] per line and reads exactly one [`Response`] line back.

use serde::{Deserialize, Serialize};

pub const PIPE_NAME: &str = r"\\.\pipe\streak";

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
