//! GPU-resident screen capture.
//!
//! ```text
//! WGC (BGRA texture on OUR device) -> latest-frame slot
//!   -> constant-fps pacing thread (repeats the last frame when the screen did not change)
//!   -> ID3D11VideoProcessor (BGRA -> NV12 BT.709 limited, optional scale)
//!   -> NV12 surface from a [`SurfacePool`] (e.g. the encoder's D3D11VA pool) -> consumer
//! ```
//!
//! Frames never touch the CPU. The D3D11 device is created once ([`GpuContext`]) and shared with the
//! encoder, which hands out its own textures through [`SurfacePool`].
//!
//! Timestamps use [`clock::now_us`] (QPC based, microseconds), the shared monotonic timeline of Streak.

pub mod clock;
mod convert;
mod gpu;
pub mod hud;
mod monitors;
mod pool;
mod session;
mod wgc;

pub use convert::ImageConverter;
pub use gpu::{GpuContext, GpuVendor};
pub use monitors::{MonitorInfo, enumerate_monitors};
pub use pool::{Nv12Frame, Nv12Pool, Surface, SurfacePool};
pub use session::{
    CaptureConfig, CaptureSession, CaptureStats, FrameSink, HUD_INTERVAL_US, HudHook,
};
