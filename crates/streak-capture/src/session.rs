//! Capture session: WGC -> constant-fps pacing -> GPU conversion -> consumer.
use crate::clock;
use crate::convert::Converter;
use crate::gpu::GpuContext;
use crate::hud::{ElimCounter, HudProbe};
use crate::monitors::{MonitorInfo, enumerate_monitors};
use crate::pool::{Nv12Frame, Nv12Pool, SurfacePool};
use crate::wgc::Wgc;
use anyhow::{Context, Result, anyhow, bail};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

/// Receives every paced frame on the pacing thread. Must be quick (hand off, don't encode inline).
pub type FrameSink = Box<dyn FnMut(Nv12Frame) + Send>;

/// Optional Fortnite HUD reader driven from the pacing loop. While `gate` is true the elimination
/// counter ROI (a few KB) is sampled at most every [`HUD_INTERVAL_US`]; nothing else changes in the
/// capture path while it is false.
#[derive(Clone)]
pub struct HudHook {
    /// True while the local player is alive in a match.
    pub gate: Arc<AtomicBool>,
    /// Fortnite HUD scale in percent (100 = default).
    pub scale_pct: Arc<AtomicU32>,
    /// Called on the pacing thread with `(new kills, frame timestamp)`; the timestamp is on the same
    /// timeline as the encoded frames ([`clock::now_us`]). Must be quick.
    pub on_kills: Arc<dyn Fn(u32, i64) + Send + Sync>,
}

/// Minimum spacing between HUD samples (4 Hz).
pub const HUD_INTERVAL_US: i64 = 250_000;

struct HudState {
    hook: HudHook,
    probe: HudProbe,
    counter: ElimCounter,
    active: bool,
    last_us: i64,
    warned: bool,
}

impl HudState {
    fn new(gpu: &GpuContext, hook: HudHook) -> Self {
        Self {
            hook,
            probe: HudProbe::new(gpu),
            counter: ElimCounter::new(),
            active: false,
            last_us: i64::MIN,
            warned: false,
        }
    }

    fn tick(&mut self, tex: &ID3D11Texture2D, ts_us: i64) {
        if !self.hook.gate.load(Ordering::Relaxed) {
            self.active = false;
            return;
        }
        if !self.active {
            self.active = true;
            self.counter.reset();
            self.probe.reset();
            self.last_us = i64::MIN;
        }
        if self.last_us != i64::MIN && ts_us - self.last_us < HUD_INTERVAL_US {
            return;
        }
        self.last_us = ts_us;
        self.probe
            .set_hud_scale(self.hook.scale_pct.load(Ordering::Relaxed) as f32 / 100.0);
        match self.probe.sample(tex, ts_us) {
            Ok(Some(s)) => {
                if let Some(k) = self.counter.on_sample(s.value) {
                    (self.hook.on_kills)(k, s.ts_us);
                }
            }
            Ok(None) => {}
            Err(e) => {
                if !self.warned {
                    self.warned = true;
                    tracing::warn!("HUD probe failed: {e:#}");
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct CaptureConfig {
    /// Monitor index from [`enumerate_monitors`].
    pub monitor: usize,
    /// Constant output frame rate.
    pub fps: u32,
    /// Output size; `None` = native monitor resolution. The conversion scales if it differs.
    pub output_size: Option<(u32, u32)>,
    /// Draw the mouse cursor into the frames.
    pub cursor: bool,
    /// Keep the yellow WGC border (default `false`: try to remove it, best effort).
    pub border: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            monitor: 0,
            fps: 60,
            output_size: None,
            cursor: true,
            border: false,
        }
    }
}

impl CaptureConfig {
    /// Output size for `monitor`: the configured size or the native size, rounded down to even numbers (NV12).
    pub fn resolved_output_size(&self, monitor: &MonitorInfo) -> (u32, u32) {
        let (w, h) = self.output_size.unwrap_or((monitor.width, monitor.height));
        (w & !1, h & !1)
    }
}

/// Live counters of a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureStats {
    /// Frames delivered to the sink.
    pub emitted: u64,
    /// Ticks without a new WGC frame (previous frame repeated).
    pub duplicated: u64,
    /// Ticks lost (late wakeups, no surface available, conversion errors).
    pub dropped: u64,
    /// Ticks skipped because the pool had no free surface.
    pub pool_misses: u64,
    /// WGC frames delivered.
    pub wgc_arrived: u64,
    /// WGC frames replaced before a tick consumed them (expected when capture rate > output fps).
    pub wgc_superseded: u64,
}

#[derive(Default)]
struct Counters {
    emitted: AtomicU64,
    duplicated: AtomicU64,
    dropped: AtomicU64,
    pool_misses: AtomicU64,
}

struct Shared {
    stop: AtomicBool,
    counters: Counters,
    wgc: Mutex<Option<Arc<crate::wgc::WgcCounters>>>,
    error: Mutex<Option<String>>,
}

/// A running capture. Dropping it stops the pacing thread and WGC.
pub struct CaptureSession {
    gpu: Arc<GpuContext>,
    monitor: MonitorInfo,
    output_size: (u32, u32),
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    frames: Option<Receiver<Nv12Frame>>,
    border_disabled: bool,
}

impl CaptureSession {
    /// Standalone session: creates its own device and a small NV12 pool and delivers frames through
    /// [`CaptureSession::recv_frame`]. Use [`CaptureSession::start_with`] to feed an encoder.
    pub fn start(config: CaptureConfig) -> Result<Self> {
        let monitors = enumerate_monitors()?;
        let monitor = monitors
            .get(config.monitor)
            .with_context(|| format!("monitor {} not found", config.monitor))?;
        let gpu = Arc::new(GpuContext::for_monitor(monitor)?);
        let (w, h) = config.resolved_output_size(monitor);
        let pool = Nv12Pool::new(&gpu.device, w, h, 8)?;
        let (tx, rx): (SyncSender<Nv12Frame>, _) = sync_channel(4);
        let sink: FrameSink = Box::new(move |f| {
            // Full channel: drop the frame (its lease returns the surface to the pool).
            let _ = tx.try_send(f);
        });
        let mut s = Self::start_with(gpu, config, Box::new(pool), sink)?;
        s.frames = Some(rx);
        Ok(s)
    }

    /// Start with a caller-provided device, surface pool (typically the encoder's) and sink.
    /// `gpu` must have been created for the same monitor's adapter ([`GpuContext::for_monitor`]).
    pub fn start_with(
        gpu: Arc<GpuContext>,
        config: CaptureConfig,
        pool: Box<dyn SurfacePool>,
        sink: FrameSink,
    ) -> Result<Self> {
        Self::start_with_hud(gpu, config, pool, sink, None)
    }

    /// Like [`CaptureSession::start_with`], with an optional HUD reader hook.
    pub fn start_with_hud(
        gpu: Arc<GpuContext>,
        config: CaptureConfig,
        mut pool: Box<dyn SurfacePool>,
        mut sink: FrameSink,
        hud: Option<HudHook>,
    ) -> Result<Self> {
        if config.fps == 0 || config.fps > 1000 {
            bail!("fps must be 1..=1000, got {}", config.fps);
        }
        let monitors = enumerate_monitors()?;
        let monitor = monitors
            .get(config.monitor)
            .cloned()
            .with_context(|| format!("monitor {} not found", config.monitor))?;
        let output_size = config.resolved_output_size(&monitor);
        if output_size.0 == 0 || output_size.1 == 0 {
            bail!("invalid output size {output_size:?}");
        }
        // WinRT needs an initialised apartment; ignore RPC_E_CHANGED_MODE (thread already in another mode).
        // SAFETY: plain COM initialisation call.
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };

        let wgc =
            Wgc::start(&gpu.device, &monitor, config.cursor, config.border).context("start WGC")?;
        let border_disabled = wgc.border_disabled;
        let converter =
            Converter::new(&gpu.device, &gpu.context, wgc.size, output_size, config.fps)?;
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            counters: Counters::default(),
            wgc: Mutex::new(Some(wgc.counters.clone())),
            error: Mutex::new(None),
        });
        tracing::info!(
            "capture {} {}x{} -> {}x{} @ {} fps (border disabled: {})",
            monitor.name,
            wgc.size.0,
            wgc.size.1,
            output_size.0,
            output_size.1,
            config.fps,
            border_disabled
        );

        let t_shared = shared.clone();
        let t_gpu = gpu.clone();
        let thread = std::thread::Builder::new()
            .name("streak-capture".into())
            .spawn(move || {
                let r = pacing_loop(
                    &t_gpu,
                    wgc,
                    converter,
                    &config,
                    output_size,
                    &t_shared,
                    pool.as_mut(),
                    sink.as_mut(),
                    hud,
                );
                if let Err(e) = r {
                    tracing::error!("capture stopped: {e:#}");
                    *t_shared.error.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(format!("{e:#}"));
                }
            })
            .context("spawn capture thread")?;
        Ok(Self {
            gpu,
            monitor,
            output_size,
            shared,
            thread: Some(thread),
            frames: None,
            border_disabled,
        })
    }

    pub fn gpu(&self) -> &Arc<GpuContext> {
        &self.gpu
    }
    pub fn monitor(&self) -> &MonitorInfo {
        &self.monitor
    }
    pub fn output_size(&self) -> (u32, u32) {
        self.output_size
    }
    /// Whether the WGC border could be disabled.
    pub fn border_disabled(&self) -> bool {
        self.border_disabled
    }

    /// Fatal error that terminated the pacing thread (device lost, monitor removed, ...), if any.
    pub fn error(&self) -> Option<String> {
        self.shared
            .error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// Reason string if the D3D11 device was removed/reset (GPU driver reset, TDR, adapter unplugged).
    pub fn device_removed(&self) -> Option<String> {
        // SAFETY: simple query on a live device.
        unsafe { self.gpu.device.GetDeviceRemovedReason() }
            .err()
            .map(|e| format!("DXGI device removed: {e}"))
    }
    /// `true` while the pacing thread is running.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub fn stats(&self) -> CaptureStats {
        let c = &self.shared.counters;
        let (arrived, superseded) = match self
            .shared
            .wgc
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            Some(w) => (
                w.arrived.load(Ordering::Relaxed),
                w.superseded.load(Ordering::Relaxed),
            ),
            None => (0, 0),
        };
        CaptureStats {
            emitted: c.emitted.load(Ordering::Relaxed),
            duplicated: c.duplicated.load(Ordering::Relaxed),
            dropped: c.dropped.load(Ordering::Relaxed),
            pool_misses: c.pool_misses.load(Ordering::Relaxed),
            wgc_arrived: arrived,
            wgc_superseded: superseded,
        }
    }

    /// Blocking receive for sessions created with [`CaptureSession::start`]. `None` on timeout or when
    /// the session ended / has no receiver.
    pub fn recv_frame(&self, timeout: Duration) -> Option<Nv12Frame> {
        let rx = self.frames.as_ref()?;
        rx.recv_timeout(timeout).ok()
    }
    /// Non-blocking variant of [`CaptureSession::recv_frame`].
    pub fn try_recv_frame(&self) -> Option<Nv12Frame> {
        self.frames.as_ref()?.try_recv().ok()
    }

    /// Stop capturing and join the pacing thread. Idempotent; also called on drop.
    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            tracing::error!("capture thread panicked");
        }
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        self.stop();
    }
}

/// High-resolution waitable timer; falls back to `thread::sleep` when unavailable.
struct Sleeper(Option<HANDLE>);

impl Sleeper {
    fn new() -> Self {
        // SAFETY: creates an unnamed timer; the handle is closed in Drop.
        let h = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        };
        match h {
            Ok(h) => Self(Some(h)),
            Err(e) => {
                tracing::warn!(
                    "high-resolution timer unavailable ({e}); falling back to thread::sleep"
                );
                Self(None)
            }
        }
    }

    /// Sleep until the QPC time `deadline_us`.
    fn until(&self, deadline_us: i64) {
        let remaining = deadline_us - clock::now_us();
        if remaining <= 0 {
            return;
        }
        match self.0 {
            Some(h) => {
                let due = -(remaining * 10); // 100 ns units, negative = relative
                // SAFETY: valid timer handle owned by self.
                unsafe {
                    if SetWaitableTimer(h, &due, 0, None, None, false).is_ok() {
                        WaitForSingleObject(h, INFINITE);
                    } else {
                        std::thread::sleep(Duration::from_micros(remaining as u64));
                    }
                }
            }
            None => std::thread::sleep(Duration::from_micros(remaining as u64)),
        }
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            // SAFETY: handle created in `new`, closed exactly once.
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn pacing_loop(
    gpu: &GpuContext,
    mut wgc: Wgc,
    mut conv: Converter,
    cfg: &CaptureConfig,
    out: (u32, u32),
    shared: &Shared,
    pool: &mut dyn SurfacePool,
    sink: &mut (dyn FnMut(Nv12Frame) + Send),
    hud: Option<HudHook>,
) -> Result<()> {
    let mut hud = hud.map(|h| HudState::new(gpu, h));
    let c = &shared.counters;
    let fps = cfg.fps as i64;
    let sleeper = Sleeper::new();

    // Wait for the first captured frame (WGC delivers one right after start, even for a static screen).
    let wait_start = clock::now_us();
    let mut warned = false;
    while wgc.take().is_none() {
        if shared.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        if wgc.closed.load(Ordering::Acquire) {
            bail!("capture item closed before the first frame");
        }
        if !warned && clock::now_us() - wait_start > 5_000_000 {
            tracing::warn!("no frame captured within 5 s");
            warned = true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    let t0 = clock::now_us();
    let tick_us = |n: u64| t0 + (n as i128 * 1_000_000 / fps as i128) as i64;
    let mut n: u64 = 0;
    let mut src_size = wgc.size;
    let mut consecutive_errors = 0u32;
    while !shared.stop.load(Ordering::Acquire) {
        sleeper.until(tick_us(n));
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        if wgc.closed.load(Ordering::Acquire) {
            bail!("capture item closed (monitor removed or display mode changed)");
        }
        // Oversleeping by >= 1 period: skip ahead to the current tick; the skipped ticks are dropped.
        let cur = ((clock::now_us() - t0) as i128 * fps as i128 / 1_000_000) as u64;
        if cur > n {
            c.dropped.fetch_add(cur - n, Ordering::Relaxed);
            n = cur;
        }
        let Some(latest) = wgc.take() else {
            n += 1;
            continue;
        };
        if !latest.fresh {
            c.duplicated.fetch_add(1, Ordering::Relaxed);
        }

        // Resolution change of the monitor: resize the WGC pool and rebuild the converter.
        let mut desc = Default::default();
        // SAFETY: valid texture and out pointer.
        unsafe { latest.tex.GetDesc(&mut desc) };
        if (desc.Width, desc.Height) != src_size {
            tracing::info!(
                "capture source size changed {src_size:?} -> {}x{}",
                desc.Width,
                desc.Height
            );
            src_size = (desc.Width, desc.Height);
            conv = Converter::new(&gpu.device, &gpu.context, src_size, out, cfg.fps)
                .context("rebuild converter")?;
            wgc.recreate(src_size)?;
        }

        if let Some(h) = &mut hud {
            h.tick(&latest.tex, tick_us(n));
        }

        let Some(surface) = pool.acquire() else {
            c.pool_misses.fetch_add(1, Ordering::Relaxed);
            c.dropped.fetch_add(1, Ordering::Relaxed);
            n += 1;
            continue;
        };
        match conv.convert(&latest.tex, &surface.texture, surface.array_index) {
            Ok(()) => {
                consecutive_errors = 0;
                sink(Nv12Frame::new(surface, tick_us(n), n, out.0, out.1));
                c.emitted.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => {
                c.dropped.fetch_add(1, Ordering::Relaxed);
                consecutive_errors += 1;
                // SAFETY: simple query on a live device.
                let reason = unsafe { gpu.device.GetDeviceRemovedReason() };
                if let Err(re) = reason {
                    return Err(anyhow!("D3D11 device lost: {re}"));
                }
                if consecutive_errors >= 30 {
                    return Err(e.context("conversion failed 30 times in a row"));
                }
                tracing::warn!("conversion failed: {e:#}");
            }
        }
        n += 1;
    }
    Ok(())
}
