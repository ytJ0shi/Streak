//! Video encoding (AMF/NVENC via FFmpeg D3D11VA, on the capture device, no CPU readback) and MP4 muxing.
//!
//! Typical wiring (see `examples/record_5s.rs`):
//! ```text
//! GpuContext -> VideoEncoder::new(device, cfg, packet_sink)
//!            -> CaptureSession::start_with(gpu, cap_cfg, Box::new(enc.surface_pool()), sink = enc.handle().submit)
//! ```

mod audio;
mod config;
mod encoder;
pub mod mux;

pub use audio::{AudioEncoder, AudioHandle};
pub use config::{
    Backend, EncoderConfig, EncoderPref, Preset, RateControl, Usage, VideoCodec, encoder_candidates,
};
pub use encoder::{EncoderHandle, EncoderPool, EncoderStats, PacketSink, VideoEncoder};
