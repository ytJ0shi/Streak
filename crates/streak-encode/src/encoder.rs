//! AMF/NVENC encoder fed with D3D11 NV12 textures through an `AVHWDeviceContext` that wraps the capture device.
use crate::config::{Backend, EncoderConfig, VideoCodec};
use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use rsmpeg::avcodec::{AVCodec, AVCodecContext};
use rsmpeg::avutil::{AVDictionary, AVFrame, AVHWDeviceContext, AVHWFramesContext};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use std::any::Any;
use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use streak_capture::{Nv12Frame, Surface, SurfacePool};
use streak_core::packet::{MediaKind, Packet, Rational, StreamInfo};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, ID3D11Device, ID3D11Texture2D,
};
use windows::core::Interface;

/// Receives every encoded packet on the encoder thread.
pub type PacketSink = Box<dyn FnMut(Packet) + Send>;

/// Mirrors `AVD3D11VADeviceContext` (libavutil/hwcontext_d3d11va.h, FFmpeg 8.1); rusty_ffmpeg doesn't bind it.
#[repr(C)]
struct D3d11vaDeviceContext {
    device: *mut c_void,
    device_context: *mut c_void,
    video_device: *mut c_void,
    video_context: *mut c_void,
    lock: *mut c_void,
    unlock: *mut c_void,
    lock_ctx: *mut c_void,
    bind_flags: u32,
    misc_flags: u32,
}

/// Mirrors `AVD3D11VAFramesContext`.
#[repr(C)]
struct D3d11vaFramesContext {
    texture: *mut c_void,
    bind_flags: u32,
    misc_flags: u32,
    texture_infos: *mut c_void,
}

/// Counters of an encoder; all monotonic.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EncoderStats {
    pub frames_submitted: u64,
    /// Frames dropped because the hand-off queue to the encoder thread was full.
    pub dropped_queue_full: u64,
    /// Frames refused because too many textures were in flight (see `max_in_flight`).
    pub dropped_pool_exhausted: u64,
    pub packets: u64,
    pub keyframes: u64,
    pub bytes: u64,
}

#[derive(Default)]
struct AtomicStats {
    frames_submitted: AtomicU64,
    dropped_queue_full: AtomicU64,
    dropped_pool_exhausted: AtomicU64,
    packets: AtomicU64,
    keyframes: AtomicU64,
    bytes: AtomicU64,
}

impl AtomicStats {
    fn snapshot(&self) -> EncoderStats {
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        EncoderStats {
            frames_submitted: g(&self.frames_submitted),
            dropped_queue_full: g(&self.dropped_queue_full),
            dropped_pool_exhausted: g(&self.dropped_pool_exhausted),
            packets: g(&self.packets),
            keyframes: g(&self.keyframes),
            bytes: g(&self.bytes),
        }
    }
}

/// An `AVFrame` that owns one pool texture slice, plus the in-flight accounting guard.
struct EncLease {
    frame: AVFrame,
    _guard: InFlightGuard,
}
// SAFETY: the AVFrame owns refcounted buffers (D3D11 texture slice) and is only used by one thread at a time.
unsafe impl Send for EncLease {}

struct InFlightGuard(Arc<AtomicUsize>);
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Hands out NV12 textures from the encoder's D3D11VA frame pool. Give it to
/// `CaptureSession::start_with` so conversion writes straight into encoder-owned memory.
pub struct EncoderPool {
    frames: AVHWFramesContext,
    width: i32,
    height: i32,
    in_flight: Arc<AtomicUsize>,
    max_in_flight: usize,
    stats: Arc<AtomicStats>,
}
// SAFETY: AVHWFramesContext is a refcounted AVBufferRef; av_hwframe_get_buffer is thread-safe.
unsafe impl Send for EncoderPool {}

impl SurfacePool for EncoderPool {
    fn acquire(&mut self) -> Option<Surface> {
        if self.in_flight.load(Ordering::Acquire) >= self.max_in_flight {
            self.stats
                .dropped_pool_exhausted
                .fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let mut f = AVFrame::new();
        // SAFETY: setting plain fields on a fresh frame before get_buffer, as FFmpeg requires.
        unsafe {
            let p = f.as_mut_ptr();
            (*p).width = self.width;
            (*p).height = self.height;
            (*p).format = ffi::AV_PIX_FMT_D3D11;
        }
        if let Err(e) = self.frames.get_buffer(&mut f) {
            tracing::warn!("av_hwframe_get_buffer failed: {e}");
            self.stats
                .dropped_pool_exhausted
                .fetch_add(1, Ordering::Relaxed);
            return None;
        }
        // data[0] = ID3D11Texture2D*, data[1] = array slice index (D3D11VA frame layout).
        let raw = f.data[0] as *mut c_void;
        let index = f.data[1] as usize as u32;
        // SAFETY: the frame owns the texture; `from_raw_borrowed` does not take ownership, `clone` adds a ref.
        let texture = unsafe { ID3D11Texture2D::from_raw_borrowed(&raw) }?.clone();
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        let lease = EncLease {
            frame: f,
            _guard: InFlightGuard(self.in_flight.clone()),
        };
        Some(Surface {
            texture,
            array_index: index,
            lease: Box::new(lease),
        })
    }
}

enum Msg {
    Frame { lease: Box<EncLease>, ts_us: i64 },
    Stop,
}

/// Cheap, cloneable, thread-safe handle used by the capture sink.
#[derive(Clone)]
pub struct EncoderHandle {
    tx: SyncSender<Msg>,
    stats: Arc<AtomicStats>,
}

impl EncoderHandle {
    /// Queue a frame for encoding without blocking; drops it (counted) when the queue is full.
    /// Frames must come from this encoder's [`EncoderPool`].
    pub fn submit(&self, frame: Nv12Frame) {
        let ts_us = frame.ts_us;
        let index = frame.index;
        let lease: Box<dyn Any + Send> = frame.into_lease();
        let Ok(mut lease) = lease.downcast::<EncLease>() else {
            tracing::error!("frame was not allocated from the encoder pool; dropped");
            return;
        };
        lease.frame.set_pts(index as i64);
        self.stats.frames_submitted.fetch_add(1, Ordering::Relaxed);
        match self.tx.try_send(Msg::Frame { lease, ts_us }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.stats
                    .dropped_queue_full
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    pub fn stats(&self) -> EncoderStats {
        self.stats.snapshot()
    }
}

struct EncoderCore {
    ctx: AVCodecContext,
    // Keeps the device/frames contexts alive for the lifetime of the codec context.
    _frames: AVHWFramesContext,
}
// SAFETY: the codec context is created on one thread and then used exclusively by the encoder thread.
unsafe impl Send for EncoderCore {}

/// Hardware video encoder running on its own thread.
pub struct VideoEncoder {
    label: String,
    handle: EncoderHandle,
    pool: Option<EncoderPool>,
    info: StreamInfo,
    thread: Option<JoinHandle<Result<()>>>,
    error: Arc<Mutex<Option<String>>>,
}

impl VideoEncoder {
    /// Create the encoder on `device` (must be the capture device) and start its thread.
    /// `sink` is called on the encoder thread for every packet.
    pub fn new(device: &ID3D11Device, cfg: EncoderConfig, sink: PacketSink) -> Result<Self> {
        if cfg.width == 0
            || cfg.height == 0
            || cfg.fps == 0
            || !cfg.width.is_multiple_of(2)
            || !cfg.height.is_multiple_of(2)
        {
            bail!(
                "invalid encoder size/fps {}x{}@{}",
                cfg.width,
                cfg.height,
                cfg.fps
            );
        }
        let (core, info) = open_encoder(device, &cfg)?;
        Self::from_core(core, info, cfg, sink)
    }

    /// Like `new`, but tries `candidates` in order (see `encoder_candidates`), logging each failure,
    /// and uses the first encoder that opens. `cfg.backend`/`cfg.codec` are overridden per candidate.
    pub fn new_auto(
        device: &ID3D11Device,
        mut cfg: EncoderConfig,
        candidates: &[(Backend, VideoCodec)],
        sink: PacketSink,
    ) -> Result<Self> {
        if cfg.width == 0
            || cfg.height == 0
            || cfg.fps == 0
            || !cfg.width.is_multiple_of(2)
            || !cfg.height.is_multiple_of(2)
        {
            bail!(
                "invalid encoder size/fps {}x{}@{}",
                cfg.width,
                cfg.height,
                cfg.fps
            );
        }
        let mut errors = Vec::new();
        for (i, &(b, k)) in candidates.iter().enumerate() {
            cfg.backend = b;
            cfg.codec = k;
            match open_encoder(device, &cfg) {
                Ok((core, info)) => {
                    if i > 0 {
                        tracing::warn!(
                            "using {} after failures: {}",
                            k.encoder_name(b),
                            errors.join("; ")
                        );
                    }
                    return Self::from_core(core, info, cfg, sink);
                }
                Err(e) => {
                    tracing::warn!("encoder {} unavailable: {e:#}", k.encoder_name(b));
                    errors.push(format!("{}: {e:#}", k.encoder_name(b)));
                }
            }
        }
        bail!(
            "no usable video encoder (unsupported GPU or missing driver; AMD AMF and NVIDIA NVENC are supported): {}",
            errors.join("; ")
        )
    }

    fn from_core(
        core: EncoderCore,
        info: StreamInfo,
        cfg: EncoderConfig,
        sink: PacketSink,
    ) -> Result<Self> {
        let stats = Arc::new(AtomicStats::default());
        let pool = EncoderPool {
            frames: core._frames.clone(),
            width: cfg.width as i32,
            height: cfg.height as i32,
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_in_flight: cfg.max_in_flight.max(2),
            stats: stats.clone(),
        };
        let (tx, rx) = sync_channel::<Msg>(cfg.queue_depth.max(1));
        let error = Arc::new(Mutex::new(None));
        let t_stats = stats.clone();
        let t_error = error.clone();
        let info_clone = info.clone();
        let thread = std::thread::Builder::new()
            .name("streak-encode".into())
            .spawn(move || {
                let r = encode_loop(core, rx, sink, &t_stats, &info_clone);
                if let Err(e) = &r {
                    tracing::error!("encoder thread failed: {e:#}");
                    *t_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{e:#}"));
                }
                r
            })
            .context("spawn encoder thread")?;
        tracing::info!(
            "{} {}x{}@{} {} bit/s opened",
            cfg.codec.encoder_name(cfg.backend),
            cfg.width,
            cfg.height,
            cfg.fps,
            cfg.bitrate_bps
        );
        Ok(Self {
            label: format!("{} {}", cfg.backend.label(), cfg.codec.label()),
            handle: EncoderHandle { tx, stats },
            pool: Some(pool),
            info,
            thread: Some(thread),
            error,
        })
    }

    /// Stream description for the muxer (codec, extradata with global header, size, frame rate, time base).
    pub fn stream_info(&self) -> StreamInfo {
        self.info.clone()
    }

    /// The texture pool. Can be taken once; pass it to `CaptureSession::start_with`.
    pub fn surface_pool(&mut self) -> EncoderPool {
        self.pool
            .take()
            .expect("surface_pool() can only be taken once")
    }

    /// Human-readable name, e.g. "NVENC HEVC".
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn handle(&self) -> EncoderHandle {
        self.handle.clone()
    }

    pub fn stats(&self) -> EncoderStats {
        self.handle.stats()
    }

    /// Fatal error of the encoder thread, if it died.
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Flush the encoder (all queued frames are encoded), join the thread and return the final stats.
    pub fn finish(mut self) -> Result<EncoderStats> {
        let _ = self.handle.tx.send(Msg::Stop);
        if let Some(t) = self.thread.take() {
            t.join().map_err(|_| anyhow!("encoder thread panicked"))??;
        }
        Ok(self.handle.stats())
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = self.handle.tx.send(Msg::Stop);
            let _ = t.join();
        }
    }
}

/// FFmpeg's NVENC wrapper crashes (segfault) when the NVIDIA driver DLLs are missing, so check first.
fn require_nvenc_driver() -> Result<()> {
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows::core::w;
    for (name, dll) in [
        ("nvcuda.dll", w!("nvcuda.dll")),
        ("nvEncodeAPI64.dll", w!("nvEncodeAPI64.dll")),
    ] {
        // SAFETY: loads a system DLL by name and immediately releases it again.
        match unsafe { LoadLibraryExW(dll, None, LOAD_LIBRARY_SEARCH_SYSTEM32) } {
            Ok(h) => {
                let _ = unsafe { FreeLibrary(h) };
            }
            Err(_) => bail!("{name} not found (no NVIDIA driver with NVENC)"),
        }
    }
    Ok(())
}

fn open_encoder(device: &ID3D11Device, c: &EncoderConfig) -> Result<(EncoderCore, StreamInfo)> {
    if c.backend == Backend::Nvenc {
        require_nvenc_driver()?;
    }
    // SAFETY: FFmpeg C API through rsmpeg; raw field writes follow the documented setup order
    // (set fields -> hw_frames_ctx -> avcodec_open2). The D3D11 device reference given to FFmpeg is owned
    // by the hw device context and released when it is freed.
    unsafe {
        // 1. AVHWDeviceContext (D3D11VA) wrapping our device
        let mut dev = AVHWDeviceContext::alloc(ffi::AV_HWDEVICE_TYPE_D3D11VA);
        let dctx = dev.data as *mut ffi::AVHWDeviceContext;
        let hw = (*dctx).hwctx as *mut D3d11vaDeviceContext;
        (*hw).device = device.clone().into_raw();
        dev.init().context("av_hwdevice_ctx_init")?;

        // 2. AVHWFramesContext (NV12 textures)
        let mut frames = dev.hwframe_ctx_alloc();
        {
            let d = frames.data();
            d.format = ffi::AV_PIX_FMT_D3D11;
            d.sw_format = ffi::AV_PIX_FMT_NV12;
            d.width = c.width as i32;
            d.height = c.height as i32;
            // 0 = dynamic pool of single textures (array NV12 textures fail with E_INVALIDARG on this driver).
            d.initial_pool_size = 0;
            let fh = d.hwctx as *mut D3d11vaFramesContext;
            (*fh).bind_flags = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
        }
        frames.init().context("av_hwframe_ctx_init")?;

        // 3. codec context
        let codec = AVCodec::find_encoder_by_name(&CString::new(c.codec.encoder_name(c.backend))?)
            .ok_or_else(|| {
                anyhow!(
                    "encoder {} not found in this FFmpeg build",
                    c.codec.encoder_name(c.backend)
                )
            })?;
        let mut ctx = AVCodecContext::new(&codec);
        let p = ctx.as_mut_ptr();
        let fps = c.fps as i32;
        (*p).width = c.width as i32;
        (*p).height = c.height as i32;
        (*p).pix_fmt = ffi::AV_PIX_FMT_D3D11;
        (*p).time_base = ffi::AVRational { num: 1, den: fps };
        (*p).framerate = ffi::AVRational { num: fps, den: 1 };
        (*p).gop_size = ((c.gop_secs * c.fps as f32).round() as i32).max(1);
        (*p).max_b_frames = 0;
        (*p).bit_rate = c.bitrate_bps;
        (*p).rc_max_rate = (c.bitrate_bps as f64 * c.max_bitrate_factor.max(1.0) as f64) as i64;
        (*p).rc_buffer_size = (c.bitrate_bps * 2).min(i32::MAX as i64) as i32;
        (*p).color_range = ffi::AVCOL_RANGE_MPEG;
        (*p).colorspace = ffi::AVCOL_SPC_BT709;
        (*p).color_primaries = ffi::AVCOL_PRI_BT709;
        (*p).color_trc = ffi::AVCOL_TRC_BT709;
        (*p).flags |= ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
        ctx.set_hw_frames_ctx(frames.clone());
        let mut opts = match c.backend {
            Backend::Amf => AVDictionary::new(c"usage", &CString::new(c.usage.amf_name())?, 0)
                .set(c"quality", &CString::new(c.preset.amf_name())?, 0)
                .set(c"rc", &CString::new(c.rate_control.amf_name())?, 0),
            // Same fixed-GOP, no-B-frame structure as AMF so the GOP-aligned buffer logic is unchanged.
            Backend::Nvenc => AVDictionary::new(c"preset", c"p4", 0)
                .set(c"tune", c"hq", 0)
                .set(c"rc", c"vbr", 0)
                .set(c"forced-idr", c"1", 0)
                .set(c"no-scenecut", c"1", 0)
                .set(c"zerolatency", c"0", 0)
                .set(c"bf", c"0", 0),
            Backend::Mf => {
                AVDictionary::new(c"rate_control", c"pc_vbr", 0).set(c"hw_encoding", c"1", 0)
            }
        };
        if c.codec == VideoCodec::H264 && c.backend != Backend::Mf {
            opts = opts.set(c"profile", c"high", 0);
        }
        for (k, v) in &c.extra_options {
            opts = opts.set(&CString::new(k.as_str())?, &CString::new(v.as_str())?, 0);
        }
        ctx.open(Some(opts)).with_context(|| {
            format!(
                "avcodec_open2 {} (GPU/driver support?)",
                c.codec.encoder_name(c.backend)
            )
        })?;

        let p = ctx.as_mut_ptr();
        let extradata = if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            Bytes::new()
        } else {
            Bytes::copy_from_slice(std::slice::from_raw_parts(
                (*p).extradata,
                (*p).extradata_size as usize,
            ))
        };
        if extradata.is_empty() {
            tracing::warn!("encoder produced no global header (extradata)");
        }
        let info = StreamInfo {
            index: c.stream_index,
            kind: MediaKind::Video,
            codec_name: c.codec.codec_name().to_string(),
            time_base: Rational { num: 1, den: fps },
            extradata,
            bit_rate: c.bitrate_bps,
            width: c.width,
            height: c.height,
            frame_rate: Rational { num: fps, den: 1 },
            sample_rate: 0,
            channels: 0,
            title: None,
            layer: None,
        };
        Ok((
            EncoderCore {
                ctx,
                _frames: frames,
            },
            info,
        ))
    }
}

fn encode_loop(
    core: EncoderCore,
    rx: Receiver<Msg>,
    mut sink: PacketSink,
    stats: &AtomicStats,
    info: &StreamInfo,
) -> Result<()> {
    let EncoderCore { mut ctx, _frames } = core;
    // pts -> capture timestamp, for packets coming out of the encoder.
    let mut ts_by_pts: HashMap<i64, i64> = HashMap::new();
    let tb_us_per_tick = 1_000_000f64 * info.time_base.num as f64 / info.time_base.den as f64;
    let mut first: Option<(i64, i64)> = None;

    let mut drain = |ctx: &mut AVCodecContext,
                     ts_by_pts: &mut HashMap<i64, i64>,
                     first: &Option<(i64, i64)>|
     -> Result<()> {
        loop {
            match ctx.receive_packet() {
                Ok(pkt) => {
                    let key = pkt.flags & ffi::AV_PKT_FLAG_KEY as i32 != 0;
                    // SAFETY: data/size describe the packet's own buffer.
                    let data = if pkt.data.is_null() || pkt.size <= 0 {
                        Bytes::new()
                    } else {
                        Bytes::copy_from_slice(unsafe {
                            std::slice::from_raw_parts(pkt.data, pkt.size as usize)
                        })
                    };
                    let ts_us = ts_by_pts.remove(&pkt.pts).unwrap_or_else(|| {
                        // Should not happen without B-frames; extrapolate from the first frame.
                        first.map_or(0, |(p0, t0)| {
                            t0 + ((pkt.pts - p0) as f64 * tb_us_per_tick) as i64
                        })
                    });
                    stats.packets.fetch_add(1, Ordering::Relaxed);
                    stats.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                    if key {
                        stats.keyframes.fetch_add(1, Ordering::Relaxed);
                    }
                    sink(Packet {
                        stream: info.index,
                        pts: pkt.pts,
                        dts: pkt.dts,
                        duration: if pkt.duration > 0 { pkt.duration } else { 1 },
                        ts_us,
                        keyframe: key,
                        data,
                    });
                }
                Err(RsmpegError::EncoderDrainError) | Err(RsmpegError::EncoderFlushedError) => {
                    return Ok(());
                }
                Err(e) => bail!("receive_packet: {e}"),
            }
        }
    };

    let mut failed: Option<anyhow::Error> = None;
    while let Ok(msg) = rx.recv() {
        let (lease, ts_us) = match msg {
            Msg::Frame { lease, ts_us } => (lease, ts_us),
            Msg::Stop => break,
        };
        if failed.is_some() {
            continue; // keep draining the queue so the capture side never blocks on a dead encoder
        }
        let pts = lease.frame.pts;
        first.get_or_insert((pts, ts_us));
        ts_by_pts.insert(pts, ts_us);
        let r: Result<()> = (|| {
            loop {
                match ctx.send_frame(Some(&lease.frame)) {
                    Ok(()) => break,
                    Err(RsmpegError::SendFrameAgainError) => {
                        drain(&mut ctx, &mut ts_by_pts, &first)?
                    }
                    Err(e) => bail!("send_frame: {e}"),
                }
            }
            drain(&mut ctx, &mut ts_by_pts, &first)
        })();
        if let Err(e) = r {
            tracing::error!("encoding failed: {e:#}");
            failed = Some(e);
        }
    }
    if let Some(e) = failed {
        return Err(e);
    }
    // Flush.
    match ctx.send_frame(None) {
        Ok(()) | Err(RsmpegError::EncoderFlushedError) => {}
        Err(e) => bail!("flush send_frame: {e}"),
    }
    drain(&mut ctx, &mut ts_by_pts, &first)
}
