//! User configuration stored as TOML at `%APPDATA%\Streak\config.toml`.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Allowed capture frame rates.
pub const ALLOWED_FPS: [u32; 4] = [30, 60, 120, 144];

/// Output resolution relative to the captured monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Resolution {
    #[default]
    Native,
    P900,
    P720,
}

impl Resolution {
    /// Output size for a native capture size. Dimensions are rounded down to even numbers
    /// and never upscale.
    pub fn target_size(self, native_w: u32, native_h: u32) -> (u32, u32) {
        let target_h = match self {
            Resolution::Native => native_h,
            Resolution::P900 => 900,
            Resolution::P720 => 720,
        };
        if target_h >= native_h || native_h == 0 {
            return (native_w & !1, native_h & !1);
        }
        let w = (u64::from(native_w) * u64::from(target_h) / u64::from(native_h)) as u32;
        (w & !1, target_h & !1)
    }
}

/// Which hardware encoder family records the replay buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EncoderChoice {
    /// Pick by GPU vendor (AMD -> AMF, NVIDIA -> NVENC), falling back to Media Foundation.
    #[default]
    Auto,
    Amf,
    Nvenc,
    Mf,
}

/// Video codec used for the replay buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VideoCodec {
    #[default]
    Hevc,
    H264,
    Av1,
}

impl VideoCodec {
    /// Bitrate multiplier relative to HEVC for similar visual quality.
    pub fn bitrate_factor(self) -> f64 {
        match self {
            VideoCodec::Hevc => 1.0,
            VideoCodec::H264 => 1.4,
            VideoCodec::Av1 => 0.85,
        }
    }
}

/// Quality preset, from smallest files to maximum quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum QualityPreset {
    Tiny,
    Low,
    #[default]
    Medium,
    High,
    Max,
    /// Uses `Config::custom_bitrate_kbps` verbatim.
    Custom,
}

impl QualityPreset {
    /// HEVC bitrate in kbit/s for 1080p60.
    fn base_kbps_1080p60(self) -> Option<u32> {
        match self {
            QualityPreset::Tiny => Some(3_000),
            QualityPreset::Low => Some(6_000),
            QualityPreset::Medium => Some(12_000),
            QualityPreset::High => Some(20_000),
            QualityPreset::Max => Some(40_000),
            QualityPreset::Custom => None,
        }
    }
}

/// Allowed AAC bitrate range per audio track in kbit/s.
pub const AUDIO_BITRATE_RANGE_KBPS: std::ops::RangeInclusive<u32> = 64..=320;

/// Returns true if `exe` (file name such as `cs2.exe`) is in `list`, ignoring case and any
/// leading directory part.
pub fn exe_matches(list: &[String], exe: &str) -> bool {
    let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    list.iter().any(|e| {
        let e = e.trim();
        let e = e.rsplit(['\\', '/']).next().unwrap_or(e);
        !e.is_empty() && e.eq_ignore_ascii_case(name)
    })
}

/// Channel selection for stereo microphones (audio interfaces often feed one input only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MicChannel {
    #[default]
    Auto,
    Left,
    Right,
    Mix,
}

/// Audio capture settings: which executables feed which track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Executables mapped to the Game track.
    pub game_apps: Vec<String>,
    /// Executables mapped to the Discord track.
    pub discord_apps: Vec<String>,
    /// Executables mapped to the Music track.
    pub music_apps: Vec<String>,
    pub mic_enabled: bool,
    /// Friendly name of the mic device; `None` = default capture device.
    pub mic_device: Option<String>,
    /// `mic_device` names a playback device, recorded through loopback as the mic.
    pub mic_is_output: bool,
    /// Executables whose process trees are kept out of the System track.
    pub system_exclude: Vec<String>,
    /// Which channel of a stereo capture device carries the mic: "auto" (loudest), "left", "right" or "mix".
    pub mic_channel: MicChannel,
    /// Extra mic gain in dB (clamped to -20..=20).
    pub mic_gain_db: f32,
    /// AAC bitrate per track in kbit/s (64..=320).
    pub bitrate_kbps: u32,
}

impl Default for AudioConfig {
    fn default() -> Self {
        let v = |a: &[&str]| a.iter().map(|s| (*s).to_string()).collect();
        Self {
            game_apps: v(&["cs2.exe", "FortniteClient-Win64-Shipping.exe"]),
            discord_apps: v(&["Discord.exe", "DiscordPTB.exe", "DiscordCanary.exe"]),
            // Apple Music for Windows plays audio from its AMPLibraryAgent.exe helper, not AppleMusic.exe.
            music_apps: v(&["Spotify.exe", "AppleMusic.exe", "AMPLibraryAgent.exe"]),
            mic_enabled: true,
            mic_device: None,
            mic_is_output: false,
            system_exclude: Vec::new(),
            mic_channel: MicChannel::Auto,
            mic_gain_db: 0.0,
            bitrate_kbps: 160,
        }
    }
}

impl AudioConfig {
    /// Case-insensitive match against the Game list.
    pub fn is_game(&self, exe: &str) -> bool {
        exe_matches(&self.game_apps, exe)
    }
    pub fn is_discord(&self, exe: &str) -> bool {
        exe_matches(&self.discord_apps, exe)
    }
    pub fn is_music(&self, exe: &str) -> bool {
        exe_matches(&self.music_apps, exe)
    }

    /// Clamps the bitrate and trims the device name (empty = default input device, never an output).
    pub fn validate(&mut self) {
        self.bitrate_kbps = self.bitrate_kbps.clamp(
            *AUDIO_BITRATE_RANGE_KBPS.start(),
            *AUDIO_BITRATE_RANGE_KBPS.end(),
        );
        self.mic_device = self
            .mic_device
            .take()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty());
        self.mic_is_output &= self.mic_device.is_some();
    }
}

/// What to do when a game event happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EventAction {
    Off,
    /// Record a marker only (shown in clips saved by hotkey).
    #[default]
    Marker,
    /// Record a marker and automatically save a clip.
    AutoSave,
}

/// Per-game event settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameEventsConfig {
    pub enabled: bool,
    pub kill: EventAction,
    pub headshot: EventAction,
    pub multikill: EventAction,
    pub ace: EventAction,
    pub death: EventAction,
    /// Won the match (Fortnite only; unused for CS2).
    pub victory: EventAction,
    /// Seconds before the first event included in an auto clip (1..=120).
    pub pre_seconds: u32,
    /// Seconds after the last event included in an auto clip (0..=60).
    pub post_seconds: u32,
    /// Events closer than this many seconds are merged into one clip (1..=30).
    pub merge_seconds: u32,
}

impl Default for GameEventsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            kill: EventAction::AutoSave,
            headshot: EventAction::AutoSave,
            multikill: EventAction::AutoSave,
            ace: EventAction::AutoSave,
            death: EventAction::Marker,
            victory: EventAction::Off,
            pre_seconds: 10,
            post_seconds: 5,
            merge_seconds: 5,
        }
    }
}

impl GameEventsConfig {
    pub fn validate(&mut self) {
        self.pre_seconds = self.pre_seconds.clamp(1, 120);
        self.post_seconds = self.post_seconds.min(60);
        self.merge_seconds = self.merge_seconds.clamp(1, 30);
    }
}

/// Game State Integration listener settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GsiConfig {
    pub port: u16,
    /// Auth token written to the game cfg; generated on first install when `None`.
    pub token: Option<String>,
}

impl Default for GsiConfig {
    fn default() -> Self {
        Self {
            port: 38475,
            token: None,
        }
    }
}

/// Settings for supported games.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GamesConfig {
    pub cs2: GameEventsConfig,
    /// Fortnite: kill/multikill/death/victory only (headshot/ace are unused).
    pub fortnite: GameEventsConfig,
    /// Fortnite HUD Scale setting in percent (50..=150), needed to locate the elimination counter.
    pub fortnite_hud_scale: u32,
    pub gsi: GsiConfig,
}

impl Default for GamesConfig {
    fn default() -> Self {
        Self {
            cs2: GameEventsConfig::default(),
            fortnite: GameEventsConfig {
                headshot: EventAction::Off,
                ace: EventAction::Off,
                victory: EventAction::AutoSave,
                ..Default::default()
            },
            fortnite_hud_scale: 100,
            gsi: GsiConfig::default(),
        }
    }
}

impl GamesConfig {
    pub fn validate(&mut self) {
        self.cs2.validate();
        self.fortnite.validate();
        self.fortnite_hud_scale = self.fortnite_hud_scale.clamp(50, 150);
        if self.gsi.port == 0 {
            self.gsi.port = GsiConfig::default().port;
        }
        self.gsi.token = self
            .gsi
            .token
            .take()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
    }
}

const MIN_BITRATE_KBPS: u32 = 500;
const MAX_BITRATE_KBPS: u32 = 200_000;
const DEFAULT_HOTKEY: &str = "Alt+F9";

/// Application settings. Missing or unknown fields fall back to defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Replay buffer length in seconds (10..=600).
    pub buffer_seconds: u32,
    /// Capture frame rate (30, 60, 120 or 144).
    pub fps: u32,
    pub resolution: Resolution,
    pub codec: VideoCodec,
    /// Encoder family (`auto`, `amf`, `nvenc`, `mf`).
    pub encoder: EncoderChoice,
    pub quality: QualityPreset,
    pub custom_bitrate_kbps: u32,
    /// Monitor index; 0 = primary.
    pub monitor: u32,
    pub capture_cursor: bool,
    pub hotkey_save: String,
    /// Clip output folder; `None` means `<exe dir>\Clips`.
    pub clips_dir: Option<PathBuf>,
    /// Maximum RAM used by the buffer (reserved for later SSD spill logic).
    pub ram_limit_mb: u32,
    /// Minimum free system RAM required to keep buffering in RAM (reserved).
    pub min_free_ram_mb: u32,
    pub audio: AudioConfig,
    pub general: GeneralConfig,
    pub storage: StorageConfig,
    pub games: GamesConfig,
}

/// App behaviour settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// Start Streak with Windows (HKCU Run key).
    pub autostart: bool,
    /// Play a short sound when a clip is saved.
    pub save_sound: bool,
    /// Show a toast when a clip is saved.
    pub toast: bool,
    /// Same as `save_sound` for clips saved automatically from game events.
    pub auto_clip_sound: bool,
    /// Same as `toast` for automatically saved clips.
    pub auto_clip_toast: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            autostart: true,
            save_sound: true,
            toast: true,
            auto_clip_sound: true,
            auto_clip_toast: true,
        }
    }
}

/// Disk usage settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// Folder for the SSD spill buffer; `None` means `<clips dir>\.buffer`.
    pub buffer_dir: Option<PathBuf>,
    /// Delete the oldest non-favourite clips when the clip folder exceeds `cleanup_max_gb`.
    pub cleanup_enabled: bool,
    pub cleanup_max_gb: u32,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            buffer_dir: None,
            cleanup_enabled: false,
            cleanup_max_gb: 50,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            buffer_seconds: 120,
            fps: 60,
            resolution: Resolution::Native,
            codec: VideoCodec::Hevc,
            encoder: EncoderChoice::Auto,
            quality: QualityPreset::Medium,
            custom_bitrate_kbps: 12_000,
            monitor: 0,
            capture_cursor: false,
            hotkey_save: DEFAULT_HOTKEY.to_string(),
            clips_dir: None,
            ram_limit_mb: 1536,
            min_free_ram_mb: 3072,
            audio: AudioConfig::default(),
            general: GeneralConfig::default(),
            storage: StorageConfig::default(),
            games: GamesConfig::default(),
        }
    }
}

impl Config {
    /// Path of the config file: `%APPDATA%\Streak\config.toml`.
    pub fn default_path() -> Result<PathBuf> {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .context("APPDATA environment variable is not set")?;
        Ok(base.join("Streak").join("config.toml"))
    }

    /// Loads the config from the default path, creating it with defaults if missing.
    pub fn load_or_create() -> Result<Config> {
        Self::load_or_create_at(&Self::default_path()?)
    }

    /// Saves to the default path.
    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::default_path()?)
    }

    /// Loads from `path`, writing defaults there if the file does not exist.
    /// The returned config is validated.
    pub fn load_or_create_at(path: &Path) -> Result<Config> {
        if !path.exists() {
            let cfg = Config::default();
            cfg.save_to(path)?;
            return Ok(cfg);
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut cfg: Config =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        cfg.validate();
        Ok(cfg)
    }

    /// Validates and writes the config to `path`, creating parent directories.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let mut cfg = self.clone();
        cfg.validate();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let text = toml::to_string_pretty(&cfg).context("serializing config")?;
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    }

    /// Clamps all values into their valid ranges.
    pub fn validate(&mut self) {
        self.buffer_seconds = self.buffer_seconds.clamp(10, 600);
        if !ALLOWED_FPS.contains(&self.fps) {
            self.fps = *ALLOWED_FPS
                .iter()
                .min_by_key(|f| f.abs_diff(self.fps))
                .expect("non-empty");
        }
        self.custom_bitrate_kbps = self
            .custom_bitrate_kbps
            .clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS);
        self.hotkey_save = self.hotkey_save.trim().to_string();
        if self.hotkey_save.is_empty() {
            self.hotkey_save = DEFAULT_HOTKEY.to_string();
        }
        self.ram_limit_mb = self.ram_limit_mb.clamp(64, 65_536);
        self.min_free_ram_mb = self.min_free_ram_mb.min(65_536);
        self.audio.validate();
        self.storage.cleanup_max_gb = self.storage.cleanup_max_gb.clamp(1, 10_000);
        self.games.validate();
    }

    /// Clip folder, defaulting to `<exe dir>\Clips`.
    pub fn resolved_clips_dir(&self) -> PathBuf {
        if let Some(dir) = &self.clips_dir {
            return dir.clone();
        }
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Clips")
    }

    /// Target video bitrate in kbit/s for the given output size and frame rate.
    ///
    /// Presets are defined for HEVC at 1080p60 and scale linearly with pixel rate;
    /// H.264 needs 1.4x and AV1 0.85x. `Custom` returns `custom_bitrate_kbps` as is.
    pub fn video_bitrate_kbps(&self, width: u32, height: u32, fps: u32) -> u32 {
        let kbps = match self.quality.base_kbps_1080p60() {
            None => f64::from(self.custom_bitrate_kbps),
            Some(base) => {
                let rate = f64::from(width) * f64::from(height) * f64::from(fps);
                let ref_rate = 1920.0 * 1080.0 * 60.0;
                f64::from(base) * rate / ref_rate * self.codec.bitrate_factor()
            }
        };
        (kbps.round() as u32).clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_defaults_and_validate() {
        let mut cfg = Config::default();
        assert_eq!(cfg.games.cs2.death, EventAction::Marker);
        assert_eq!(cfg.games.cs2.ace, EventAction::AutoSave);
        assert_eq!(cfg.games.gsi.port, 38475);
        cfg.games.cs2.pre_seconds = 0;
        cfg.games.cs2.post_seconds = 999;
        cfg.games.cs2.merge_seconds = 99;
        cfg.games.gsi.port = 0;
        cfg.games.gsi.token = Some("  ".into());
        cfg.validate();
        assert_eq!(cfg.games.cs2.pre_seconds, 1);
        assert_eq!(cfg.games.cs2.post_seconds, 60);
        assert_eq!(cfg.games.cs2.merge_seconds, 30);
        assert_eq!(cfg.games.gsi.port, 38475);
        assert_eq!(cfg.games.gsi.token, None);
    }

    #[test]
    fn games_partial_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        std::fs::write(&path, "[games.cs2]\nkill = \"Off\"\npre_seconds = 20\n").unwrap();
        let cfg = Config::load_or_create_at(&path).unwrap();
        assert_eq!(cfg.games.cs2.kill, EventAction::Off);
        assert_eq!(cfg.games.cs2.pre_seconds, 20);
        assert_eq!(cfg.games.cs2.post_seconds, 5);
        assert!(cfg.games.cs2.enabled);
    }

    #[test]
    fn defaults_created_and_reloaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("config.toml");
        let cfg = Config::load_or_create_at(&path).unwrap();
        assert_eq!(cfg, Config::default());
        assert!(path.exists());
        assert_eq!(Config::load_or_create_at(&path).unwrap(), cfg);
    }

    #[test]
    fn partial_and_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        std::fs::write(&path, "fps = 144\nfoo = 1\ncodec = \"Av1\"\n").unwrap();
        let cfg = Config::load_or_create_at(&path).unwrap();
        assert_eq!(cfg.fps, 144);
        assert_eq!(cfg.codec, VideoCodec::Av1);
        assert_eq!(cfg.buffer_seconds, 120);
    }

    #[test]
    fn save_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        let cfg = Config {
            clips_dir: Some(PathBuf::from("D:\\Clips")),
            quality: QualityPreset::Max,
            ..Config::default()
        };
        cfg.save_to(&path).unwrap();
        assert_eq!(Config::load_or_create_at(&path).unwrap(), cfg);
    }

    #[test]
    fn fortnite_defaults_and_old_config() {
        let cfg: Config = toml::from_str("[games.cs2]\nkill = \"Off\"\n").unwrap();
        assert!(cfg.games.fortnite.enabled);
        assert_eq!(cfg.games.fortnite.kill, EventAction::AutoSave);
        assert_eq!(cfg.games.fortnite.headshot, EventAction::Off);
        assert_eq!(cfg.games.fortnite_hud_scale, 100);
        let mut c = cfg;
        c.games.fortnite_hud_scale = 500;
        c.validate();
        assert_eq!(c.games.fortnite_hud_scale, 150);
    }

    #[test]
    fn validate_clamps() {
        let mut c = Config {
            buffer_seconds: 5000,
            fps: 100,
            custom_bitrate_kbps: 1,
            hotkey_save: "  ".into(),
            ..Config::default()
        };
        c.validate();
        assert_eq!(c.buffer_seconds, 600);
        assert_eq!(c.fps, 120);
        assert_eq!(c.custom_bitrate_kbps, 500);
        assert_eq!(c.hotkey_save, "Alt+F9");
        c.buffer_seconds = 1;
        c.validate();
        assert_eq!(c.buffer_seconds, 10);
    }

    #[test]
    fn bitrates() {
        let mut c = Config::default();
        assert_eq!(c.video_bitrate_kbps(1920, 1080, 60), 12_000);
        assert_eq!(c.video_bitrate_kbps(1920, 1080, 120), 24_000);
        c.codec = VideoCodec::H264;
        assert_eq!(c.video_bitrate_kbps(1920, 1080, 60), 16_800);
        c.codec = VideoCodec::Av1;
        assert_eq!(c.video_bitrate_kbps(1920, 1080, 60), 10_200);
        c.codec = VideoCodec::Hevc;
        c.quality = QualityPreset::Tiny;
        assert_eq!(c.video_bitrate_kbps(1920, 1080, 60), 3_000);
        c.quality = QualityPreset::Custom;
        c.custom_bitrate_kbps = 9_000;
        assert_eq!(c.video_bitrate_kbps(3840, 2160, 144), 9_000);
    }

    #[test]
    fn resolution_sizes() {
        assert_eq!(Resolution::Native.target_size(1920, 1080), (1920, 1080));
        assert_eq!(Resolution::P720.target_size(1920, 1080), (1280, 720));
        assert_eq!(Resolution::P900.target_size(1920, 1080), (1600, 900));
        assert_eq!(Resolution::P900.target_size(1280, 720), (1280, 720));
    }

    #[test]
    fn clips_dir_resolution() {
        let c = Config {
            clips_dir: Some(PathBuf::from("X:\\c")),
            ..Config::default()
        };
        assert_eq!(c.resolved_clips_dir(), PathBuf::from("X:\\c"));
        assert!(Config::default().resolved_clips_dir().ends_with("Clips"));
    }

    #[test]
    fn exe_matching_ignores_case_and_path() {
        let a = AudioConfig::default();
        assert!(a.is_game("CS2.EXE"));
        assert!(a.is_game("C:\\Games\\cs2.exe"));
        assert!(a.is_game("fortniteclient-win64-shipping.exe"));
        assert!(a.is_discord("discordptb.exe"));
        assert!(a.is_music("SPOTIFY.exe"));
        assert!(!a.is_game("cs2"));
        assert!(!a.is_music(""));
        assert!(!exe_matches(&["".to_string()], ""));
    }

    #[test]
    fn audio_defaults_and_partial_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        std::fs::write(
            &path,
            "[audio]\ngame_apps = [\"foo.exe\"]\nbitrate_kbps = 9999\nmic_device = \"  \"\n",
        )
        .unwrap();
        let cfg = Config::load_or_create_at(&path).unwrap();
        assert_eq!(cfg.audio.game_apps, vec!["foo.exe"]);
        assert_eq!(cfg.audio.bitrate_kbps, 320);
        assert_eq!(cfg.audio.mic_device, None);
        assert!(cfg.audio.mic_enabled);
        assert_eq!(cfg.audio.music_apps, AudioConfig::default().music_apps);
        // Keys that older configs don't have keep the old behaviour.
        assert!(!cfg.audio.mic_is_output);
        assert!(cfg.audio.system_exclude.is_empty());
        let mut a = AudioConfig {
            bitrate_kbps: 1,
            ..AudioConfig::default()
        };
        a.validate();
        assert_eq!(a.bitrate_kbps, 64);
        // An output needs a name: without one it is the default input again.
        a.mic_is_output = true;
        a.mic_device = Some(" ".into());
        a.validate();
        assert!(!a.mic_is_output);
    }

    #[test]
    fn audio_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        let mut cfg = Config::default();
        cfg.audio.mic_device = Some("CABLE Output (VB-Audio Virtual Cable)".into());
        cfg.audio.mic_is_output = true;
        cfg.audio.system_exclude = vec!["mixer.exe".into()];
        cfg.save_to(&path).unwrap();
        assert_eq!(Config::load_or_create_at(&path).unwrap(), cfg);
    }
}
