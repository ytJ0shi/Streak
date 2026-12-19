//! Encoder configuration.

/// Encoder implementation family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Amf,
    Nvenc,
    /// Windows Media Foundation (`*_mf`).
    Mf,
}

impl Backend {
    pub fn label(self) -> &'static str {
        match self {
            Self::Amf => "AMF",
            Self::Nvenc => "NVENC",
            Self::Mf => "MF",
        }
    }
}

/// User preference for the encoder family (`encoder` in the config).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderPref {
    Auto,
    Amf,
    Nvenc,
    Mf,
}

/// Ordered (backend, codec) candidates to try: the forced backend first (if any), then the one
/// matching the GPU vendor, then Media Foundation. NVENC AV1 (RTX 40+) falls back to NVENC HEVC.
pub fn encoder_candidates(
    pref: EncoderPref,
    vendor: streak_capture::GpuVendor,
    codec: VideoCodec,
) -> Vec<(Backend, VideoCodec)> {
    use streak_capture::GpuVendor as V;
    let mut order: Vec<Backend> = Vec::new();
    match pref {
        EncoderPref::Amf => order.push(Backend::Amf),
        EncoderPref::Nvenc => order.push(Backend::Nvenc),
        _ => {}
    }
    match vendor {
        V::Amd => order.push(Backend::Amf),
        V::Nvidia => order.push(Backend::Nvenc),
        _ => {}
    }
    order.push(Backend::Mf);
    let mut out = Vec::new();
    for b in order {
        if out.iter().any(|(ob, _)| *ob == b) {
            continue;
        }
        out.push((b, codec));
        if b == Backend::Nvenc && codec == VideoCodec::Av1 {
            out.push((b, VideoCodec::Hevc));
        }
    }
    out
}

/// Hardware video codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    Hevc,
    H264,
    Av1,
}

impl VideoCodec {
    /// FFmpeg encoder name.
    pub fn encoder_name(self, backend: Backend) -> &'static str {
        match (self, backend) {
            (Self::Hevc, Backend::Amf) => "hevc_amf",
            (Self::H264, Backend::Amf) => "h264_amf",
            (Self::Av1, Backend::Amf) => "av1_amf",
            (Self::Hevc, Backend::Nvenc) => "hevc_nvenc",
            (Self::H264, Backend::Nvenc) => "h264_nvenc",
            (Self::Av1, Backend::Nvenc) => "av1_nvenc",
            (Self::Hevc, Backend::Mf) => "hevc_mf",
            (Self::H264, Backend::Mf) => "h264_mf",
            (Self::Av1, Backend::Mf) => "av1_mf",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Hevc => "HEVC",
            Self::H264 => "H.264",
            Self::Av1 => "AV1",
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
    /// Encoder family; `VideoEncoder::new_auto` overrides it per candidate.
    pub backend: Backend,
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
            backend: Backend::Amf,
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

#[cfg(test)]
mod tests {
    use super::*;
    use streak_capture::GpuVendor as V;

    #[test]
    fn candidate_chain() {
        let c = |p, v, k| encoder_candidates(p, v, k);
        assert_eq!(
            c(EncoderPref::Auto, V::Amd, VideoCodec::Hevc),
            vec![
                (Backend::Amf, VideoCodec::Hevc),
                (Backend::Mf, VideoCodec::Hevc)
            ]
        );
        assert_eq!(
            c(EncoderPref::Auto, V::Nvidia, VideoCodec::Av1),
            vec![
                (Backend::Nvenc, VideoCodec::Av1),
                (Backend::Nvenc, VideoCodec::Hevc),
                (Backend::Mf, VideoCodec::Av1)
            ]
        );
        // forced NVENC on an AMD GPU falls back to AMF, then MF
        let f = c(EncoderPref::Nvenc, V::Amd, VideoCodec::H264);
        assert_eq!(f[0].0, Backend::Nvenc);
        assert_eq!(f[1].0, Backend::Amf);
        assert_eq!(f[2].0, Backend::Mf);
        assert_eq!(c(EncoderPref::Auto, V::Intel, VideoCodec::Hevc).len(), 1);
    }
}
