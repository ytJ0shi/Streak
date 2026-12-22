//! The KeyFraps overlay as a separate video track (`docs/keyfraps-layer.md`).
//!
//! KeyFraps hides its overlay window from screen capture and hands the rendered pixels over in shared
//! memory; one thread here encodes them into their own stream of the replay buffer. The frame is colour
//! (premultiplied, on black) in the top half and alpha as grey in the bottom half. While KeyFraps is not
//! running, the thread only looks for the mapping once per second.
//!
//! Shared memory is untrusted input: every value is validated before use. Overlay content is never logged.

use crate::pipeline::SharedStreams;
use anyhow::{Context, Result, anyhow};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering, fence};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use streak_capture::{GpuContext, ImageConverter, MonitorInfo, clock, enumerate_monitors};
use streak_core::buffer::ReplayBuffer;
use streak_core::packet::{LayerPlacement, Packet};
use streak_encode::{
    Backend, EncoderConfig, EncoderHandle, EncoderPool, Preset, VideoCodec, VideoEncoder,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW,
    UnmapViewOfFile,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::core::PCWSTR;

pub const MAPPING_NAME: &str = r"Local\KeyFraps.StreakLayer.v1";

const MAGIC: u32 = 0x4C53_464B; // "KFSL"
const VERSION: u32 = 1;
const SLOTS: u64 = 3;
const CAPACITY: usize = 8_294_400;
const PIXELS_AT: usize = 4096;
const TOTAL: usize = PIXELS_AT + SLOTS as usize * CAPACITY;

const OFF_MAGIC: usize = 0;
const OFF_VERSION: usize = 4;
const OFF_SLOTS: usize = 8;
const OFF_CAPACITY: usize = 12;
const OFF_PRODUCER_BEAT: usize = 16;
const OFF_FRAME: usize = 24;
const OFF_EXCLUDED: usize = 32;
const OFF_VISIBLE: usize = 36;
const OFF_CONSUMER_BEAT: usize = 40;
const OFF_SLOT_HEADERS: usize = 128;
const SLOT_HEADER_SIZE: usize = 64;

const POLL_IDLE: Duration = Duration::from_secs(1);
const HEARTBEAT_EVERY: Duration = Duration::from_millis(500);
const PRODUCER_STALE_MS: u64 = 3000;
/// A moved or resized overlay starts a new layer once it has been still for this long.
const SETTLE: Duration = Duration::from_millis(500);
const ENCODER_BACKOFF: Duration = Duration::from_secs(60);
/// The main video (and the layer encoder) must have produced a packet this recently.
const HEALTHY_US: i64 = 1_000_000;

/// Smallest size of one half. Deliberately well above the hardware minimums: tiny frames are a
/// rarely used driver path, and a driver fault there can take the whole system down.
const MIN_HALF: (u32, u32) = (384, 192);
/// Largest encoded width / height.
const MAX_CODED: u32 = 4096;

/// Stream indices of layers; never reused, so old packets cannot match a new layer.
static NEXT_STREAM: AtomicU32 = AtomicU32::new(100);

/// What the layer thread needs from the running pipeline.
pub struct LayerEnv {
    pub gpu: Arc<GpuContext>,
    pub buffer: Arc<ReplayBuffer>,
    pub streams: SharedStreams,
    /// GDI device name of the captured monitor.
    pub monitor: String,
    /// Main video size.
    pub output: (u32, u32),
    pub fps: u32,
    pub codec: VideoCodec,
    pub candidates: Vec<(Backend, VideoCodec)>,
    /// `ts_us` of the newest main video packet.
    pub main_ts_us: Arc<AtomicI64>,
}

/// The layer thread; stops and joins on drop.
pub struct OverlayLayer {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl OverlayLayer {
    pub fn start(mapping_name: &str, env: LayerEnv) -> Result<Self> {
        let name: Vec<u16> = mapping_name.encode_utf16().chain([0]).collect();
        let (stop, rx) = channel();
        let thread = std::thread::Builder::new()
            .name("streak-layer".into())
            .spawn(move || run(&name, &env, &rx))
            .context("spawn layer thread")?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for OverlayLayer {
    fn drop(&mut self) {
        self.stop = None;
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            tracing::error!("overlay layer thread panicked");
        }
    }
}

fn now_ms() -> u64 {
    // SAFETY: no arguments, cannot fail.
    unsafe { GetTickCount64() }
}

/// Overlay window of one frame, physical virtual-desktop pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Geometry {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

/// A read/write view of the producer's mapping, at least [`TOTAL`] bytes long.
struct Mapping {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: view and handle were created in `open` and are released exactly once.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

impl Mapping {
    /// `name` is NUL-terminated UTF-16. `None` if it does not exist or is too small.
    fn open(name: &[u16]) -> Option<Self> {
        let access = FILE_MAP_READ | FILE_MAP_WRITE;
        // SAFETY: `name` is NUL-terminated; mapping TOTAL bytes fails if the section is smaller, so
        // every offset below TOTAL is valid in a successful view.
        unsafe {
            let handle = OpenFileMappingW(access.0, false, PCWSTR(name.as_ptr())).ok()?;
            let view = MapViewOfFile(handle, access, 0, 0, TOTAL);
            if view.Value.is_null() {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle, view })
        }
    }

    fn at(&self, offset: usize) -> *mut u8 {
        debug_assert!(offset < TOTAL);
        // SAFETY: all callers pass offsets below TOTAL, the size of the view.
        unsafe { self.view.Value.cast::<u8>().add(offset) }
    }

    fn u32_at(&self, offset: usize) -> u32 {
        // SAFETY: in bounds, 4-byte aligned (page-aligned view, aligned offsets); shared with another
        // process, hence atomic.
        unsafe { AtomicU32::from_ptr(self.at(offset).cast()) }.load(Ordering::Acquire)
    }

    fn u64_at(&self, offset: usize) -> &AtomicU64 {
        // SAFETY: in bounds, 8-byte aligned; the reference cannot outlive the view (tied to &self).
        unsafe { AtomicU64::from_ptr(self.at(offset).cast()) }
    }

    fn header_ok(&self) -> bool {
        self.u32_at(OFF_MAGIC) == MAGIC
            && self.u32_at(OFF_VERSION) == VERSION
            && u64::from(self.u32_at(OFF_SLOTS)) == SLOTS
            && self.u32_at(OFF_CAPACITY) as usize == CAPACITY
    }

    fn producer_alive(&self, now_ms: u64) -> bool {
        let beat = self.u64_at(OFF_PRODUCER_BEAT).load(Ordering::Acquire);
        beat != 0 && now_ms.saturating_sub(beat) < PRODUCER_STALE_MS
    }

    fn latest_frame(&self) -> u64 {
        self.u64_at(OFF_FRAME).load(Ordering::Acquire)
    }

    /// Whether the overlay is on screen and hidden from capture, i.e. the layer should show it.
    fn shown(&self) -> bool {
        self.u32_at(OFF_EXCLUDED) != 0 && self.u32_at(OFF_VISIBLE) != 0
    }

    fn set_consumer_beat(&self, ms: u64) {
        self.u64_at(OFF_CONSUMER_BEAT).store(ms, Ordering::Release);
    }

    /// Copies frame `n` into `pixels`. `None` if it is being written, was overwritten or claims an
    /// impossible size.
    fn read(&self, n: u64, pixels: &mut Vec<u8>) -> Option<Geometry> {
        if n == 0 {
            return None;
        }
        let slot = (n % SLOTS) as usize;
        let header = OFF_SLOT_HEADERS + SLOT_HEADER_SIZE * slot;
        let complete = n.checked_mul(2)?;
        let lock = self.u64_at(header);
        if lock.load(Ordering::Acquire) != complete {
            return None;
        }
        let g = Geometry {
            x: self.u32_at(header + 8) as i32,
            y: self.u32_at(header + 12) as i32,
            width: self.u32_at(header + 16),
            height: self.u32_at(header + 20),
        };
        let len = u64::from(g.width)
            .checked_mul(u64::from(g.height))?
            .checked_mul(4)?;
        if len == 0 || len > CAPACITY as u64 {
            return None;
        }
        let len = len as usize;
        pixels.resize(len, 0);
        // SAFETY: slot < 3 and len <= CAPACITY, so the source is inside the view; `pixels` holds len
        // bytes. A concurrent write only tears the copy, which the seqlock check below rejects.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.at(PIXELS_AT + slot * CAPACITY),
                pixels.as_mut_ptr(),
                len,
            );
        }
        fence(Ordering::Acquire);
        (lock.load(Ordering::Relaxed) == complete).then_some(g)
    }
}

/// How one overlay position maps to the encoded layer.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Layout {
    geometry: Geometry,
    /// Size of the canvas in monitor pixels (one half); the overlay sits at its top left.
    canvas: (u32, u32),
    /// Size of one encoded half, which is also its size in main video pixels.
    half: (u32, u32),
    placement: LayerPlacement,
}

/// `None` if the overlay is not on the captured monitor or too big for a layer.
fn layout(
    g: Geometry,
    monitor: (i32, i32, u32, u32),
    output: (u32, u32),
    codec: VideoCodec,
) -> Option<Layout> {
    let (mx, my, mw, mh) = monitor;
    let (dx, dy) = (
        i64::from(g.x) - i64::from(mx),
        i64::from(g.y) - i64::from(my),
    );
    let intersects = dx < i64::from(mw)
        && dy < i64::from(mh)
        && dx + i64::from(g.width) > 0
        && dy + i64::from(g.height) > 0;
    if !intersects || g.width > mw || g.height > mh || mw == 0 || mh == 0 {
        return None;
    }
    let sx = f64::from(output.0) / f64::from(mw);
    let sy = f64::from(output.1) / f64::from(mh);
    // AV1 (VCN4) pads widths that are not a multiple of 64, which would stretch the layer.
    let align_w = if codec == VideoCodec::Av1 { 64 } else { 16 };
    let half = (
        ((f64::from(g.width) * sx).ceil() as u32)
            .max(MIN_HALF.0)
            .next_multiple_of(align_w),
        ((f64::from(g.height) * sy).ceil() as u32)
            .max(MIN_HALF.1)
            .next_multiple_of(16),
    );
    if half.0 > MAX_CODED || half.1 * 2 > MAX_CODED {
        return None;
    }
    let canvas = (
        ((f64::from(half.0) / sx).round() as u32).max(g.width),
        ((f64::from(half.1) / sy).round() as u32).max(g.height),
    );
    Some(Layout {
        geometry: g,
        canvas,
        half,
        placement: LayerPlacement {
            x: dx as f64 * sx,
            y: dy as f64 * sy,
            w: f64::from(half.0),
            h: f64::from(half.1),
        },
    })
}

/// Builds the layer image: `overlay` (BGRA, `size`) as colour in the top half and as grey alpha in the
/// bottom half of a `canvas.0 x 2 * canvas.1` image. `None` gives a fully transparent frame.
fn compose(out: &mut Vec<u8>, overlay: Option<&[u8]>, size: (u32, u32), canvas: (u32, u32)) {
    let (cw, ch) = (canvas.0 as usize, canvas.1 as usize);
    out.clear();
    out.resize(cw * ch * 2 * 4, 0);
    for px in out.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let Some(overlay) = overlay else { return };
    let row = size.0 as usize * 4;
    if row == 0 || size.0 > canvas.0 || size.1 > canvas.1 {
        return;
    }
    let (colour, alpha) = out.split_at_mut(cw * ch * 4);
    for ((src, c), a) in overlay
        .chunks_exact(row)
        .zip(colour.chunks_exact_mut(cw * 4))
        .zip(alpha.chunks_exact_mut(cw * 4))
    {
        for ((s, c), a) in src
            .as_chunks::<4>()
            .0
            .iter()
            .zip(c.as_chunks_mut::<4>().0)
            .zip(a.as_chunks_mut::<4>().0)
        {
            c[..3].copy_from_slice(&s[..3]);
            a[..3].fill(s[3]);
        }
    }
}

/// One encoder and stream, for one overlay position and size.
struct Layer {
    layout: Layout,
    index: u32,
    enc: VideoEncoder,
    handle: EncoderHandle,
    pool: EncoderPool,
    converter: ImageConverter,
    /// `ts_us` of the newest packet (0 = none yet).
    packet_ts_us: Arc<AtomicI64>,
    fps: u32,
    start_us: i64,
    tick: u64,
    /// Frame number and visibility of the uploaded image.
    uploaded: Option<(u64, bool)>,
}

impl Layer {
    fn new(env: &LayerEnv, layout: Layout) -> Result<Self> {
        let fps = env.fps.clamp(1, 60);
        let (w, h) = (layout.half.0, layout.half.1 * 2);
        let bitrate =
            (u64::from(w) * u64::from(h) * u64::from(fps) / 6).clamp(2_000_000, 6_000_000);
        let index = NEXT_STREAM.fetch_add(1, Ordering::Relaxed);
        let packet_ts_us = Arc::new(AtomicI64::new(0));
        let (buffer, newest) = (env.buffer.clone(), packet_ts_us.clone());
        let mut enc = VideoEncoder::new_auto(
            &env.gpu.device,
            EncoderConfig {
                codec: env.codec,
                width: w,
                height: h,
                fps,
                bitrate_bps: bitrate as i64,
                max_bitrate_factor: 2.0,
                preset: Preset::Quality,
                gop_secs: 0.5,
                stream_index: index,
                queue_depth: 3,
                max_in_flight: 6,
                ..Default::default()
            },
            &env.candidates,
            Box::new(move |p: Packet| {
                newest.store(p.ts_us, Ordering::Release);
                buffer.push(p);
            }),
        )?;
        let converter = ImageConverter::new(
            &env.gpu,
            (layout.canvas.0, layout.canvas.1 * 2),
            (w, h),
            fps,
        )?;
        let mut info = enc.stream_info();
        info.title = Some("Overlay".into());
        info.layer = Some(layout.placement);
        env.streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add_layer(info, &env.buffer);
        tracing::info!(
            "overlay layer {index} started: {}x{} at {},{} -> {w}x{h} @ {fps} fps",
            layout.geometry.width,
            layout.geometry.height,
            layout.geometry.x,
            layout.geometry.y
        );
        Ok(Self {
            layout,
            index,
            handle: enc.handle(),
            pool: enc.surface_pool(),
            enc,
            converter,
            packet_ts_us,
            fps,
            start_us: clock::now_us(),
            tick: 0,
            uploaded: None,
        })
    }

    fn tick_us(&self, tick: u64) -> i64 {
        self.start_us + (i128::from(tick) * 1_000_000 / i128::from(self.fps)) as i64
    }

    /// Sleeps until the next frame time; missed ticks are skipped.
    fn wait(&mut self) {
        let due = self.tick_us(self.tick) - clock::now_us();
        if due > 0 {
            std::thread::sleep(Duration::from_micros(due as u64));
        }
        let now = i128::from(clock::now_us() - self.start_us);
        let current = (now * i128::from(self.fps) / 1_000_000) as u64;
        self.tick = self.tick.max(current);
    }

    fn submit(&mut self) -> Result<()> {
        let ts = self.tick_us(self.tick);
        if let Some(f) = self.converter.frame(&mut self.pool, ts, self.tick)? {
            self.handle.submit(f);
        }
        self.tick += 1;
        match self.enc.error() {
            Some(e) => Err(anyhow!("encoder: {e}")),
            None => Ok(()),
        }
    }
}

fn monitor_rect(name: &str) -> Option<(i32, i32, u32, u32)> {
    let m: MonitorInfo = enumerate_monitors()
        .ok()?
        .into_iter()
        .find(|m| m.name == name)?;
    Some((m.x, m.y, m.width, m.height))
}

fn prune(env: &LayerEnv, active: Option<u32>) {
    env.streams
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .prune_layers(active, &env.buffer);
}

fn stopped(stop: &Receiver<()>) -> bool {
    !matches!(stop.try_recv(), Err(TryRecvError::Empty))
}

/// Polls for the producer and records it while it is there.
fn run(name: &[u16], env: &LayerEnv, stop: &Receiver<()>) {
    let mut retry_at: Option<Instant> = None;
    let mut warned = false;
    while matches!(stop.recv_timeout(POLL_IDLE), Err(RecvTimeoutError::Timeout)) {
        prune(env, None);
        if retry_at.is_some_and(|t| Instant::now() < t) {
            continue;
        }
        // Reopened every time: holding a dead producer's mapping would keep it alive.
        let Some(map) = Mapping::open(name) else {
            continue;
        };
        if !map.header_ok() || !map.producer_alive(now_ms()) || map.latest_frame() == 0 {
            continue;
        }
        let result = record(&map, env, stop);
        // Tell the producer at once that its overlay is no longer recorded.
        map.set_consumer_beat(0);
        if let Err(e) = result {
            if !warned {
                tracing::warn!("overlay layer unavailable, recording without it: {e:#}");
                warned = true;
            }
            retry_at = Some(Instant::now() + ENCODER_BACKOFF);
        }
    }
}

/// Records until the producer goes away or the thread is stopped.
fn record(map: &Mapping, env: &LayerEnv, stop: &Receiver<()>) -> Result<()> {
    let mut layer: Option<Layer> = None;
    // The newest frame read from the producer.
    let mut pixels = Vec::new();
    let mut scratch = Vec::new();
    let mut frame: Option<(u64, Geometry)> = None;
    let mut image = Vec::new();
    let mut monitor = monitor_rect(&env.monitor);
    let mut wanted: Option<Layout> = None;
    let mut wanted_since = Instant::now();
    let mut last_beat: Option<Instant> = None;
    let mut last_check = Instant::now();
    loop {
        match &mut layer {
            Some(l) => l.wait(),
            None => std::thread::sleep(Duration::from_millis(50)),
        }
        if stopped(stop) || !map.header_ok() || !map.producer_alive(now_ms()) {
            break;
        }
        if last_check.elapsed() >= POLL_IDLE {
            last_check = Instant::now();
            monitor = monitor_rect(&env.monitor);
            prune(env, layer.as_ref().map(|l| l.index));
        }

        let n = map.latest_frame();
        if frame.is_none_or(|(last, _)| last != n)
            && let Some(g) = map.read(n, &mut scratch)
        {
            std::mem::swap(&mut pixels, &mut scratch);
            frame = Some((n, g));
        }
        let Some((n, geometry)) = frame else {
            continue;
        };

        let now_wanted = monitor.and_then(|m| layout(geometry, m, env.output, env.codec));
        if now_wanted != wanted {
            wanted = now_wanted;
            wanted_since = Instant::now();
        }
        if wanted != layer.as_ref().map(|l| l.layout) && wanted_since.elapsed() >= SETTLE {
            // Dropping the old encoder flushes its last packets into the buffer.
            if let Some(old) = layer.take() {
                tracing::info!("overlay layer {} stopped", old.index);
            }
            match wanted {
                Some(w) => layer = Some(Layer::new(env, w)?),
                None => map.set_consumer_beat(0),
            }
        }
        let Some(l) = &mut layer else { continue };

        // Blank while hidden, not excluded from capture, or moved away from this layer's place.
        let shown = map.shown() && geometry == l.layout.geometry;
        let key = (if shown { n } else { 0 }, shown);
        if l.uploaded != Some(key) {
            let size = (geometry.width, geometry.height);
            compose(
                &mut image,
                shown.then_some(pixels.as_slice()),
                size,
                l.layout.canvas,
            );
            l.converter.upload(&image)?;
            l.uploaded = Some(key);
        }
        l.submit()?;

        // The producer hides its overlay from capture only while this beats, so beat only while both
        // the main video and this layer really arrive in the buffer and the overlay is on the monitor.
        let now = clock::now_us();
        let fresh = |ts: i64| ts != 0 && now - ts < HEALTHY_US;
        if last_beat.is_none_or(|t| t.elapsed() >= HEARTBEAT_EVERY)
            && wanted.is_some()
            && fresh(l.packet_ts_us.load(Ordering::Acquire))
            && fresh(env.main_ts_us.load(Ordering::Acquire))
        {
            map.set_consumer_beat(now_ms());
            last_beat = Some(Instant::now());
        }
    }
    if let Some(l) = layer {
        tracing::info!("overlay layer {} stopped", l.index);
    }
    Ok(())
}

/// An in-process stand-in for KeyFraps.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};

    pub struct FakeProducer {
        map: Mapping,
        pub name: String,
    }

    // SAFETY: the view is plain shared memory accessed through atomics / the seqlock.
    unsafe impl Send for FakeProducer {}

    impl FakeProducer {
        pub fn new() -> Self {
            Self::with_size(TOTAL)
        }

        fn with_size(size: usize) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let name = format!(
                r"Local\Streak.Test.Layer.{}.{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            );
            let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
            // SAFETY: pagefile-backed section with a NUL-terminated name, mapped in full.
            let map = unsafe {
                let handle = CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    0,
                    size as u32,
                    PCWSTR(wide.as_ptr()),
                )
                .unwrap();
                let view = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, size);
                assert!(!view.Value.is_null());
                Mapping { handle, view }
            };
            let p = Self { map, name };
            p.set_u32(OFF_VERSION, VERSION);
            p.set_u32(OFF_SLOTS, SLOTS as u32);
            p.set_u32(OFF_CAPACITY, CAPACITY as u32);
            p.set_u32(OFF_MAGIC, MAGIC);
            p
        }

        pub fn too_small() -> Self {
            Self::with_size(PIXELS_AT)
        }

        pub fn set_u32(&self, offset: usize, v: u32) {
            // SAFETY: in bounds and aligned.
            unsafe { AtomicU32::from_ptr(self.map.at(offset).cast()) }.store(v, Ordering::Release);
        }

        pub fn set_flags(&self, excluded: bool, visible: bool) {
            self.set_u32(OFF_EXCLUDED, excluded.into());
            self.set_u32(OFF_VISIBLE, visible.into());
        }

        pub fn beat(&self, ms: u64) {
            self.map
                .u64_at(OFF_PRODUCER_BEAT)
                .store(ms, Ordering::Release);
        }

        pub fn consumer_beat(&self) -> u64 {
            self.map.u64_at(OFF_CONSUMER_BEAT).load(Ordering::Acquire)
        }

        /// Writes frame `n` with the seqlock protocol and publishes it.
        pub fn publish(&self, n: u64, x: i32, y: i32, width: u32, height: u32, pixels: &[u8]) {
            let slot = (n % SLOTS) as usize;
            let header = OFF_SLOT_HEADERS + SLOT_HEADER_SIZE * slot;
            self.map.u64_at(header).store(2 * n - 1, Ordering::Release);
            fence(Ordering::Release);
            self.set_u32(header + 8, x as u32);
            self.set_u32(header + 12, y as u32);
            self.set_u32(header + 16, width);
            self.set_u32(header + 20, height);
            let len = pixels.len().min(CAPACITY);
            // SAFETY: the slot's pixel area holds CAPACITY bytes inside the view.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    pixels.as_ptr(),
                    self.map.at(PIXELS_AT + slot * CAPACITY),
                    len,
                );
            }
            self.map.u64_at(header).store(2 * n, Ordering::Release);
            self.map.u64_at(OFF_FRAME).store(n, Ordering::Release);
        }

        pub fn set_seqlock(&self, n: u64, value: u64) {
            let header = OFF_SLOT_HEADERS + SLOT_HEADER_SIZE * (n % SLOTS) as usize;
            self.map.u64_at(header).store(value, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeProducer;
    use super::*;

    fn open(p: &FakeProducer) -> Option<Mapping> {
        let wide: Vec<u16> = p.name.encode_utf16().chain([0]).collect();
        Mapping::open(&wide)
    }

    #[test]
    fn missing_or_short_mapping_is_refused() {
        let wide: Vec<u16> = r"Local\Streak.Test.Nothing"
            .encode_utf16()
            .chain([0])
            .collect();
        assert!(Mapping::open(&wide).is_none());
        assert!(open(&FakeProducer::too_small()).is_none());
    }

    #[test]
    fn header_and_heartbeat_are_checked() {
        let p = FakeProducer::new();
        let m = open(&p).unwrap();
        assert!(m.header_ok());
        for (off, bad, good) in [
            (OFF_MAGIC, 0, MAGIC),
            (OFF_VERSION, 2, VERSION),
            (OFF_SLOTS, 0, SLOTS as u32),
            (OFF_CAPACITY, u32::MAX, CAPACITY as u32),
        ] {
            p.set_u32(off, bad);
            assert!(!m.header_ok(), "offset {off}");
            p.set_u32(off, good);
        }
        assert!(!m.producer_alive(10_000), "no heartbeat yet");
        p.beat(10_000);
        assert!(m.producer_alive(12_999));
        assert!(!m.producer_alive(13_000));
        assert!(!m.shown());
        p.set_flags(true, false);
        assert!(!m.shown());
        p.set_flags(true, true);
        assert!(m.shown());
    }

    #[test]
    fn seqlock_reader() {
        let p = FakeProducer::new();
        let m = open(&p).unwrap();
        let mut buf = Vec::new();
        assert_eq!(m.read(m.latest_frame(), &mut buf), None, "no frame yet");
        let pixels: Vec<u8> = (0..4 * 3 * 4).map(|i| i as u8).collect();
        for n in 1..=5 {
            p.publish(n, -7, 9, 4, 3, &pixels);
            let g = m.read(m.latest_frame(), &mut buf).unwrap();
            assert_eq!(
                g,
                Geometry {
                    x: -7,
                    y: 9,
                    width: 4,
                    height: 3
                }
            );
            assert_eq!(buf, pixels);
        }
        p.set_seqlock(5, 9); // being written
        assert_eq!(m.read(5, &mut buf), None);
        p.set_seqlock(5, 16); // belongs to frame 8
        assert_eq!(m.read(5, &mut buf), None);
        assert_eq!(m.read(u64::MAX, &mut buf), None);
    }

    #[test]
    fn impossible_sizes_are_rejected() {
        let p = FakeProducer::new();
        let m = open(&p).unwrap();
        let mut buf = Vec::new();
        for (w, h) in [
            (0, 10),
            (10, 0),
            (1921, 1080),
            (u32::MAX, u32::MAX),
            (1 << 31, 2),
        ] {
            p.publish(1, 0, 0, w, h, &[]);
            assert_eq!(m.read(1, &mut buf), None, "{w}x{h}");
        }
        p.publish(1, 0, 0, 1920, 1080, &[]);
        assert!(m.read(1, &mut buf).is_some());
        assert_eq!(buf.len(), CAPACITY);
    }

    #[test]
    fn layout_places_and_scales() {
        let g = |x, y, width, height| Geometry {
            x,
            y,
            width,
            height,
        };
        let hevc = VideoCodec::Hevc;
        // Second monitor at x = 2560, recorded at 1080p.
        let mon = (2560, 0, 2560, 1440);
        let l = layout(g(2660, 200, 800, 400), mon, (1920, 1080), hevc).unwrap();
        assert_eq!(l.half, (608, 304)); // 600x300 rounded up to 16
        assert_eq!(l.canvas, (811, 405));
        assert_eq!(
            l.placement,
            LayerPlacement {
                x: 75.0,
                y: 150.0,
                w: 608.0,
                h: 304.0
            }
        );
        // Tiny overlays get the encoder minimum.
        let l = layout(g(0, 0, 10, 10), (0, 0, 1920, 1080), (1920, 1080), hevc).unwrap();
        assert_eq!(l.half, MIN_HALF);
        assert_eq!(l.canvas, MIN_HALF);
        // Partly off screen is fine, other monitors and oversized windows are not.
        assert!(layout(g(2500, 0, 100, 100), mon, (1920, 1080), hevc).is_some());
        assert!(layout(g(0, 0, 100, 100), mon, (1920, 1080), hevc).is_none());
        assert!(layout(g(i32::MIN, i32::MIN, 100, 100), mon, (1920, 1080), hevc).is_none());
        assert!(layout(g(2560, 0, 2561, 100), mon, (1920, 1080), hevc).is_none());
        // Two halves must fit the encoder.
        let big = (0, 0, 3840, 2160);
        assert!(layout(g(0, 0, 500, 2100), big, (3840, 2160), hevc).is_none());
    }

    #[test]
    fn compose_puts_colour_above_alpha() {
        let overlay = [10, 20, 30, 40, 50, 60, 70, 80];
        let mut out = Vec::new();
        compose(&mut out, Some(&overlay), (2, 1), (4, 2));
        assert_eq!(out.len(), 4 * 4 * 4);
        assert_eq!(out[..8], [10, 20, 30, 255, 50, 60, 70, 255]);
        assert_eq!(out[8..12], [0, 0, 0, 255]);
        assert_eq!(out[32..40], [40, 40, 40, 255, 80, 80, 80, 255]);
        compose(&mut out, None, (2, 1), (4, 2));
        assert!(out.as_chunks::<4>().0.iter().all(|p| *p == [0, 0, 0, 255]));
    }
}
