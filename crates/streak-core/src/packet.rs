//! Encoded media packets and stream descriptions shared between encoder, buffer and muxer.

use bytes::Bytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Audio,
}

/// Rational number `num / den`, e.g. a time base of `1/90000` or a frame rate of `60/1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rational {
    pub num: i32,
    pub den: i32,
}

/// Everything the muxer needs to create an output stream, independent of FFmpeg types.
#[derive(Debug, Clone)]
pub struct StreamInfo {
    /// Index of the stream in the output file; equals `Packet::stream`.
    pub index: u32,
    pub kind: MediaKind,
    /// FFmpeg codec name of the bitstream, e.g. `"hevc"`, `"h264"`, `"av1"`, `"aac"`.
    pub codec_name: String,
    /// Time base of `Packet::pts/dts/duration` for this stream.
    pub time_base: Rational,
    /// Codec extradata (e.g. HEVC VPS/SPS/PPS in hvcC form, AAC AudioSpecificConfig).
    pub extradata: Bytes,
    pub bit_rate: i64,
    // Video only (0 for audio).
    pub width: u32,
    pub height: u32,
    pub frame_rate: Rational,
    // Audio only (0 for video).
    pub sample_rate: u32,
    pub channels: u16,
    /// Track title written as stream metadata, e.g. `"Game"`.
    pub title: Option<String>,
}

/// One encoded packet.
#[derive(Debug, Clone)]
pub struct Packet {
    /// Matches `StreamInfo::index`.
    pub stream: u32,
    /// Timestamps in the stream's `time_base`.
    pub pts: i64,
    pub dts: i64,
    pub duration: i64,
    /// Capture time on the shared monotonic (QPC-derived) timeline in microseconds.
    /// Used to cut all streams of the buffer at the same instant.
    pub ts_us: i64,
    pub keyframe: bool,
    pub data: Bytes,
}
