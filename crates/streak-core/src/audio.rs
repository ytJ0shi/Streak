//! Shared audio types between capture (`streak-audio`) and encoding (`streak-encode`).

/// All tracks use 48 kHz interleaved stereo `f32`.
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;

/// The six audio tracks of a clip, in output stream order (video is stream 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Track {
    Master,
    Game,
    Discord,
    Music,
    Mic,
    /// "Rest of Windows": every app not mapped to another track.
    System,
}

impl Track {
    pub const ALL: [Track; 6] = [
        Track::Master,
        Track::Game,
        Track::Discord,
        Track::Music,
        Track::Mic,
        Track::System,
    ];

    /// Title written as stream metadata.
    pub fn title(self) -> &'static str {
        match self {
            Track::Master => "Master",
            Track::Game => "Game",
            Track::Discord => "Discord",
            Track::Music => "Music",
            Track::Mic => "Mic",
            Track::System => "System",
        }
    }

    /// Output stream index (1..=6; 0 is video).
    pub fn stream_index(self) -> u32 {
        match self {
            Track::Master => 1,
            Track::Game => 2,
            Track::Discord => 3,
            Track::Music => 4,
            Track::Mic => 5,
            Track::System => 6,
        }
    }
}

/// A block of PCM for one track on the shared timeline.
///
/// Every track produces a gap-free stream: silence is inserted for gaps and drift is corrected,
/// so `sample_index` advances by exactly `samples.len() / CHANNELS` per chunk.
#[derive(Debug, Clone)]
pub struct AudioChunk {
    pub track: Track,
    /// Position of the first sample since the audio timeline started, in sample frames.
    pub sample_index: u64,
    /// Time of the first sample on the shared monotonic (QPC-derived) timeline, in µs.
    pub ts_us: i64,
    /// Interleaved stereo `f32` samples (`L R L R …`).
    pub samples: Vec<f32>,
}
