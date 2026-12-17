//! Encoder configuration.

/// Hardware video codec (AMF encoders).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    Hevc,
    H264,
    Av1,
}

impl VideoCodec {
    /// FFmpeg encoder name.
    pub fn encoder_name(self) -> &'static str {
        match self {
            Self::Hevc => "hevc_amf",
            Self::H264 => "h264_amf",
            Self::Av1 => "av1_amf",
        }
    }
    /// FFmpeg codec (bitstream) name as stored in `StreamInfo::codec_name`.
    pub fn codec_name(self) -> &'static str {
        match self {
            Self::Hevc => "hevc",
            Self::H264 => "h264",
            Self::Av1 => "av1",
        }
    }
}

/// AMF rate control method (`rc` option).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateControl {
    VbrPeak,
    VbrLatency,
    Qvbr,
    Hqvbr,
    Cbr,
}

impl RateControl {
    pub fn amf_name(self) -> &'static str {
        match self {
            Self::VbrPeak => "vbr_peak",
            Self::VbrLatency => "vbr_latency",
            Self::Qvbr => "qvbr",
            Self::Hqvbr => "hqvbr",
            Self::Cbr => "cbr",
        }
    }
}

/// AMF quality preset (`quality` option).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Speed,
    Balanced,
    Quality,
}

impl Preset {
    pub fn amf_name(self) -> &'static str {
        match self {
            Self::Speed => "speed",
            Self::Balanced => "balanced",
            Self::Quality => "quality",
        }
    }
}

/// AMF usage (`usage` option).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Usage {
    LowLatency,
    UltraLowLatency,
    Transcoding,
    Webcam,
}

impl Usage {
    pub fn amf_name(self) -> &'static str {
        match self {
            Self::LowLatency => "lowlatency",
            Self::UltraLowLatency => "ultralowlatency",
            Self::Transcoding => "transcoding",
            Self::Webcam => "webcam",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EncoderConfig {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Target bitrate in bit/s.
    pub bitrate_bps: i64,
    /// Peak bitrate = `bitrate_bps * max_bitrate_factor` (VBR modes).
    pub max_bitrate_factor: f32,
    pub rate_control: RateControl,
    pub preset: Preset,
    pub usage: Usage,
    /// Keyframe interval in seconds.
    pub gop_secs: f32,
    /// Index written to `Packet::stream` / `StreamInfo::index`.
    pub stream_index: u32,
    /// Frames queued between capture and encoder thread before new ones are dropped.
    pub queue_depth: usize,
    /// Maximum textures in flight (queued + being encoded); the surface pool refuses beyond this.
    pub max_in_flight: usize,
    /// Extra AMF/AVCodecContext options passed to `avcodec_open2`, e.g. `("qvbr_quality_level", "23")`.
    pub extra_options: Vec<(String, String)>,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            codec: VideoCodec::Hevc,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_bps: 20_000_000,
            max_bitrate_factor: 1.5,
            rate_control: RateControl::VbrPeak,
            preset: Preset::Speed,
            usage: Usage::LowLatency,
            gop_secs: 2.0,
            stream_index: 0,
            queue_depth: 6,
            max_in_flight: 10,
            extra_options: Vec::new(),
        }
    }
}
