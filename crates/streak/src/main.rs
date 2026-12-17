//! Streak: console replay buffer (video + six audio tracks). Saves the last `buffer_seconds` on a global hotkey.

mod audio;
mod hotkey;
mod pipeline;
mod sys;

use anyhow::{Context, Result};
use audio::{AudioContinuity, AudioPipeline, SharedAudioContinuity};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use pipeline::{Continuity, Pipeline, SharedContinuity, SharedStreams, Streams};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use streak_core::audio::Track;
use streak_core::buffer::{ClipData, ReplayBuffer};
use streak_core::config::Config;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    TranslateMessage, WM_QUIT,
};

const STATS_EVERY: Duration = Duration::from_secs(30);
const RETRY_DELAY: Duration = Duration::from_secs(2);
const MAX_STARTS_PER_MIN: usize = 5;

fn init_logging() -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let dir = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .context("APPDATA is not set")?
        .join("Streak")
        .join("logs");
    std::fs::create_dir_all(&dir)?;
    let (file, guard) =
        tracing_appender::non_blocking(tracing_appender::rolling::daily(dir, "streak.log"));
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(file),
        )
        .init();
    Ok(guard)
}

fn load_config() -> Result<Config> {
    match std::env::var_os("STREAK_CONFIG") {
        Some(p) => Config::load_or_create_at(&PathBuf::from(p)),
        None => Config::load_or_create(),
    }
}

/// Audio reaches the buffer ~100 ms after video (capture and encoder latency). Cut every stream at the
/// earliest "newest packet" so all tracks end together instead of video trailing the audio.
fn trim_to_common_end(clip: &mut ClipData) {
    let mut newest: Vec<(u32, i64)> = Vec::new();
    for p in &clip.packets {
        match newest.iter_mut().find(|(s, _)| *s == p.stream) {
            Some((_, t)) => *t = (*t).max(p.ts_us),
            None => newest.push((p.stream, p.ts_us)),
        }
    }
    if let Some(cut) = newest.iter().map(|(_, t)| *t).min() {
        clip.packets.retain(|p| p.ts_us <= cut);
    }
}

/// Saves a clip on a worker thread; ignores the request while another save runs.
fn trigger_save(buffer: &Arc<ReplayBuffer>, cfg: &Config, saving: &Arc<AtomicBool>) {
    if saving.swap(true, Ordering::AcqRel) {
        tracing::info!("save already in progress, ignoring hotkey");
        return;
    }
    let Some(mut clip) = buffer.snapshot(Duration::from_secs(u64::from(cfg.buffer_seconds))) else {
        tracing::warn!("nothing to save yet (no keyframe buffered)");
        saving.store(false, Ordering::Release);
        return;
    };
    trim_to_common_end(&mut clip);
    let dir = cfg.resolved_clips_dir();
    let saving = saving.clone();
    std::thread::spawn(move || {
        let t0 = Instant::now();
        let path = dir.join(format!("Streak_Desktop_{}.mp4", sys::local_timestamp()));
        let result = std::fs::create_dir_all(&dir)
            .with_context(|| format!("creating {}", dir.display()))
            .and_then(|()| {
                streak_encode::mux::write_mp4(&path, &clip.streams, &clip.packets)
                    .context("write_mp4")
            });
        match result {
            Ok(()) => {
                let dur = match (clip.packets.first(), clip.packets.last()) {
                    (Some(a), Some(b)) => (b.ts_us - a.ts_us) as f64 / 1e6,
                    _ => 0.0,
                };
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                tracing::info!(
                    "saved {} ({dur:.1} s, {:.1} MiB) in {:.0} ms",
                    path.display(),
                    size as f64 / 1048576.0,
                    t0.elapsed().as_secs_f64() * 1000.0
                );
                sys::beep_ok();
            }
            Err(e) => tracing::error!("saving clip failed: {e:#}"),
        }
        saving.store(false, Ordering::Release);
    });
}

struct StatsReporter {
    last_at: Instant,
    last_cpu: u64,
    last_aac: Duration,
    cores: f64,
}

impl StatsReporter {
    fn new() -> Self {
        Self {
            last_at: Instant::now(),
            last_cpu: sys::process_cpu_100ns(),
            last_aac: Duration::ZERO,
            cores: std::thread::available_parallelism().map_or(1.0, |n| n.get() as f64),
        }
    }

    fn report(
        &mut self,
        buffer: &ReplayBuffer,
        pipe: Option<&Pipeline>,
        audio: Option<&AudioPipeline>,
    ) {
        let now = Instant::now();
        let cpu = sys::process_cpu_100ns();
        let wall = now.duration_since(self.last_at).as_secs_f64().max(1e-3);
        let cpu_pct = (cpu.saturating_sub(self.last_cpu)) as f64 / 1e7 / wall * 100.0;
        self.last_at = now;
        self.last_cpu = cpu;
        let b = buffer.stats();
        let (cap, enc) = pipe.map(Pipeline::stats).unzip();
        tracing::info!(
            "stats: buffer {:.1} s / {:.1} MiB / {} pkts | capture {:?} | encoder drops queue={} pool={} | cpu {:.1}% of one core ({:.2}% of {} threads) | ram {:.0} MiB",
            b.duration.as_secs_f64(),
            b.bytes as f64 / 1048576.0,
            b.packets,
            cap,
            enc.as_ref().map_or(0, |e| e.dropped_queue_full),
            enc.as_ref().map_or(0, |e| e.dropped_pool_exhausted),
            cpu_pct,
            cpu_pct / self.cores,
            self.cores,
            sys::working_set_bytes() as f64 / 1048576.0
        );
        if let Some(a) = audio {
            let (st, busy, dropped) = a.stats();
            let aac_pct = busy.saturating_sub(self.last_aac).as_secs_f64() / wall * 100.0;
            self.last_aac = busy;
            let per_track = |f: &dyn Fn(&streak_audio::TrackStats) -> u64| {
                Track::ALL
                    .iter()
                    .map(|t| format!("{}={}", t.title(), f(st.track(*t))))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            tracing::info!(
                "audio: sources [{}] | drift corrections [{}] | late dropped frames [{}] | chunks dropped capture={} aac={} | aac busy {:.1}%",
                per_track(&|t| u64::from(t.active_sources)),
                per_track(&|t| t.drift_corrections),
                per_track(&|t| t.late_dropped_frames),
                st.chunks_dropped,
                dropped,
                aac_pct
            );
        } else {
            tracing::info!("audio: not running");
        }
    }
}

/// Restart bookkeeping: retry after `RETRY_DELAY`, at most `MAX_STARTS_PER_MIN` attempts per minute.
struct Supervisor {
    retry_at: Option<Instant>,
    starts: VecDeque<Instant>,
}

impl Supervisor {
    fn new(retry_at: Option<Instant>) -> Self {
        Self {
            retry_at,
            starts: VecDeque::from([Instant::now()]),
        }
    }

    fn try_restart<T>(&mut self, what: &str, start: impl FnOnce() -> Result<T>) -> Option<T> {
        let now = Instant::now();
        if self.retry_at.is_none_or(|t| now < t) {
            return None;
        }
        while self
            .starts
            .front()
            .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60))
        {
            self.starts.pop_front();
        }
        if self.starts.len() >= MAX_STARTS_PER_MIN {
            tracing::warn!("{what}: too many restart attempts, waiting");
            self.retry_at = Some(now + Duration::from_secs(10));
            return None;
        }
        self.starts.push_back(now);
        match start() {
            Ok(p) => {
                tracing::info!("{what} restarted");
                self.retry_at = None;
                Some(p)
            }
            Err(e) => {
                tracing::error!("{what} restart failed: {e:#}");
                self.retry_at = Some(now + RETRY_DELAY);
                None
            }
        }
    }
}

fn main() -> Result<()> {
    let _log_guard = init_logging()?;
    let cfg = load_config()?;
    tracing::info!(
        "Streak starting: buffer {} s, {} fps, {:?}, hotkey {}",
        cfg.buffer_seconds,
        cfg.fps,
        cfg.codec,
        cfg.hotkey_save
    );

    let buffer = Arc::new(ReplayBuffer::new(
        Duration::from_secs(u64::from(cfg.buffer_seconds)),
        cfg.ram_limit_mb as usize * 1024 * 1024,
    ));
    let cont: SharedContinuity = Arc::new(Mutex::new(Continuity::default()));
    let streams: SharedStreams = Arc::new(Mutex::new(Streams::default()));
    let acont: SharedAudioContinuity = Arc::new(Mutex::new(AudioContinuity::default()));
    let mut pipe =
        Some(Pipeline::start(&cfg, &buffer, &cont, &streams).context("starting pipeline")?);
    // Audio is optional: without it Streak records video-only clips and retries in the background.
    let mut apipe = match AudioPipeline::start(&cfg, &buffer, &streams, &acont) {
        Ok(a) => Some(a),
        Err(e) => {
            tracing::warn!("audio unavailable, recording video only (retrying): {e:#}");
            None
        }
    };

    sys::install_ctrl_handler();

    // Hotkey: registration failure is not fatal.
    let manager = GlobalHotKeyManager::new().context("creating hotkey manager")?;
    let mut hotkey_id = None;
    match hotkey::parse_hotkey(&cfg.hotkey_save) {
        Ok(hk) => match manager.register(hk) {
            Ok(()) => {
                hotkey_id = Some(hk.id());
                tracing::info!("hotkey {} registered", cfg.hotkey_save);
            }
            Err(e) => tracing::error!(
                "could not register hotkey {} (already in use?): {e}",
                cfg.hotkey_save
            ),
        },
        Err(e) => tracing::error!("invalid hotkey {:?}: {e}", cfg.hotkey_save),
    }

    let debug_save_at = std::env::var("STREAK_DEBUG_SAVE_AFTER")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|s| Instant::now() + Duration::from_secs_f64(s));
    let mut debug_pending = debug_save_at;

    let saving = Arc::new(AtomicBool::new(false));
    let mut stats = StatsReporter::new();
    let mut sup = Supervisor::new(None);
    let mut asup = Supervisor::new(apipe.is_none().then(|| Instant::now() + RETRY_DELAY));

    tracing::info!("running; press Ctrl+C to exit");
    'main: loop {
        // SAFETY: waits for window messages with no handles; the message pump below drains them.
        unsafe { MsgWaitForMultipleObjects(None::<&[HANDLE]>, false, 250, QS_ALLINPUT) };
        let mut msg = MSG::default();
        // SAFETY: standard message pump on the thread that owns the hotkey window.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                break 'main;
            }
            // SAFETY: msg was filled by PeekMessageW.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
            if Some(ev.id()) == hotkey_id && ev.state() == HotKeyState::Pressed {
                tracing::info!("hotkey pressed");
                trigger_save(&buffer, &cfg, &saving);
            }
        }
        if debug_pending.is_some_and(|t| Instant::now() >= t) {
            debug_pending = None;
            tracing::info!("debug save trigger");
            trigger_save(&buffer, &cfg, &saving);
        }

        // Pipeline supervision.
        if let Some(p) = &pipe
            && let Some(err) = p.failure()
        {
            tracing::error!("pipeline failed ({err}); restarting in {RETRY_DELAY:?}");
            if let Some(p) = pipe.take()
                && let Err(e) = p.shutdown()
            {
                tracing::warn!("{e:#}");
            }
            sup.retry_at = Some(Instant::now() + RETRY_DELAY);
        }
        if pipe.is_none() {
            pipe = sup.try_restart("pipeline", || {
                Pipeline::start(&cfg, &buffer, &cont, &streams)
            });
        }

        // Audio supervision (independent of video).
        if let Some(a) = &mut apipe
            && let Some(err) = a.failure()
        {
            tracing::error!("audio failed ({err}); restarting in {RETRY_DELAY:?}");
            if let Some(a) = apipe.take()
                && let Err(e) = a.shutdown()
            {
                tracing::warn!("{e:#}");
            }
            asup.retry_at = Some(Instant::now() + RETRY_DELAY);
        }
        if apipe.is_none() {
            apipe = asup.try_restart("audio", || {
                AudioPipeline::start(&cfg, &buffer, &streams, &acont)
            });
        }

        if stats.last_at.elapsed() >= STATS_EVERY {
            stats.report(&buffer, pipe.as_ref(), apipe.as_ref());
        }
    }

    tracing::info!("shutting down");
    drop(manager);
    if let Some(a) = apipe.take() {
        match a.shutdown() {
            Ok(()) => tracing::info!("audio stopped"),
            Err(e) => tracing::warn!("{e:#}"),
        }
    }
    if let Some(p) = pipe.take() {
        match p.shutdown() {
            Ok(s) => tracing::info!("encoder finished: {s:?}"),
            Err(e) => tracing::warn!("{e:#}"),
        }
    }
    let t = Instant::now();
    while saving.load(Ordering::Acquire) && t.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
