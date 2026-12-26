#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Streak: background replay buffer (video + six audio tracks). Saves the last `buffer_seconds` on a global hotkey.

mod audio;
mod autostart;
mod game;
mod games_rt;
mod hotkey;
mod ipc_server;
mod overlay_layer;
mod pipeline;
mod sound;
mod sys;
mod toast;
mod tray;

use anyhow::{Context, Result};
use audio::{AudioContinuity, AudioPipeline, SharedAudioContinuity};
use games_rt::{FortniteCtl, Policies};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use pipeline::{Continuity, Pipeline, SharedContinuity, SharedStreams, Streams};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use streak_core::audio::Track;
use streak_core::buffer::{ClipData, ReplayBuffer};
use streak_core::cleanup;
use streak_core::clip_policy::{AutoClip, ClipPolicy, EventKind, Marker};
use streak_core::config::Config;
use streak_core::ipc::{Request, Response, StatusInfo};
use streak_core::packet::MediaKind;
use streak_core::storage::{Backend, StorageSetup};
use streak_core::sysinfo;
use streak_encode::mux::Chapter;
use streak_games::{Cs2Integration, GameEvent};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    TranslateMessage, WM_QUIT,
};

const STATS_EVERY: Duration = Duration::from_secs(30);
const MAINTAIN_EVERY: Duration = Duration::from_secs(2);
/// Restart delays after consecutive failures; the last one repeats.
const BACKOFF: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(30),
];
/// A restarted pipeline that ran this long counts as healthy again (backoff resets).
const STABLE_AFTER: Duration = Duration::from_secs(60);

fn load_config() -> Result<Config> {
    match std::env::var_os("STREAK_CONFIG") {
        Some(p) => Config::load_or_create_at(&PathBuf::from(p)),
        None => Config::load_or_create(),
    }
}

/// Audio reaches the buffer ~100 ms after video (capture and encoder latency). Cut every stream at the
/// earliest "newest packet" so all tracks end together instead of video trailing the audio.
/// Overlay layers have no say: a stale or lagging layer must not shorten the clip.
fn trim_to_common_end(clip: &mut ClipData) {
    let mut newest: Vec<(u32, i64)> = Vec::new();
    let is_layer = |stream: u32| {
        clip.streams
            .iter()
            .any(|s| s.index == stream && s.layer.is_some())
    };
    for p in clip.packets.iter().filter(|p| !is_layer(p.stream)) {
        match newest.iter_mut().find(|(s, _)| *s == p.stream) {
            Some((_, t)) => *t = (*t).max(p.ts_us),
            None => newest.push((p.stream, p.ts_us)),
        }
    }
    if let Some(cut) = newest.iter().map(|(_, t)| *t).min() {
        clip.packets.retain(|p| p.ts_us <= cut);
    }
}

/// Result of a background save, handled on the main thread.
enum SaveEvent {
    Done {
        path: PathBuf,
        game: Option<String>,
        /// Set for auto clips: what happened in them ("3 kills").
        auto: Option<String>,
        secs: f64,
        mib: f64,
    },
    Failed(String),
}

fn fmt_mmss(secs: f64) -> String {
    let s = secs.round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// One clip to write.
struct Job {
    clip: ClipData,
    game: Option<String>,
    /// `Some(summary)` for auto clips.
    auto: Option<String>,
    markers: Vec<Marker>,
}

/// Single writer thread: clips are written one after another; submitting never drops a job.
struct SaveWorker {
    tx: Sender<Job>,
    pending: Arc<AtomicUsize>,
    /// Clips folder and cleanup budget; replaced on config reload.
    settings: Arc<Mutex<WorkerSettings>>,
}

type WorkerSettings = (PathBuf, Option<u64>);

fn worker_settings(cfg: &Config) -> WorkerSettings {
    (
        cfg.resolved_clips_dir(),
        cfg.storage
            .cleanup_enabled
            .then(|| u64::from(cfg.storage.cleanup_max_gb) << 30),
    )
}

impl SaveWorker {
    fn spawn(cfg: &Config, events: &Sender<SaveEvent>) -> Self {
        let (tx, rx) = channel::<Job>();
        let pending = Arc::new(AtomicUsize::new(0));
        let settings = Arc::new(Mutex::new(worker_settings(cfg)));
        let (events, count, shared) = (events.clone(), pending.clone(), settings.clone());
        std::thread::spawn(move || {
            // Saving happens while a game runs: background mode lowers this thread's CPU, I/O and
            // memory priority so the game wins over the clip write.
            // SAFETY: pseudo-handle of the current thread; the mode only affects this thread.
            if let Err(e) = unsafe {
                windows::Win32::System::Threading::SetThreadPriority(
                    windows::Win32::System::Threading::GetCurrentThread(),
                    windows::Win32::System::Threading::THREAD_MODE_BACKGROUND_BEGIN,
                )
            } {
                tracing::warn!("save worker: background priority: {e}");
            }
            while let Ok(job) = rx.recv() {
                let (dir, cleanup_max) = shared.lock().unwrap_or_else(|e| e.into_inner()).clone();
                write_job(job, &dir, cleanup_max, &events);
                count.fetch_sub(1, Ordering::AcqRel);
                sys::wake_main();
            }
        });
        Self {
            tx,
            pending,
            settings,
        }
    }

    fn update(&self, cfg: &Config) {
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = worker_settings(cfg);
    }

    fn busy(&self) -> bool {
        self.pending.load(Ordering::Acquire) > 0
    }

    fn submit(&self, job: Job) {
        self.pending.fetch_add(1, Ordering::AcqRel);
        if self.tx.send(job).is_err() {
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Start (first video keyframe) of a clip on the shared timeline; this is time zero of the written file.
fn clip_start_us(clip: &ClipData) -> Option<i64> {
    let v = clip
        .streams
        .iter()
        .find(|s| s.kind == MediaKind::Video && s.layer.is_none())?;
    clip.packets
        .iter()
        .find(|p| p.stream == v.index && p.keyframe)
        .map(|p| p.ts_us)
}

fn marker_title(k: EventKind) -> String {
    match k {
        EventKind::Kill => "Kill".into(),
        EventKind::Headshot => "Headshot".into(),
        EventKind::Multikill(n) => format!("Multikill {n}"),
        EventKind::Ace => "Ace".into(),
        EventKind::Death => "Death".into(),
        EventKind::Victory => "Victory Royale".into(),
    }
}

fn marker_json(k: EventKind) -> &'static str {
    match k {
        EventKind::Kill => "\"kill\"",
        EventKind::Headshot => "\"headshot\"",
        EventKind::Multikill(_) => "\"multikill\"",
        EventKind::Ace => "\"ace\"",
        EventKind::Death => "\"death\"",
        EventKind::Victory => "\"victory\"",
    }
}

fn sidecar_json(game: &str, start_us: i64, dur_s: f64, markers: &[Marker]) -> String {
    let items: Vec<String> = markers
        .iter()
        .map(|m| {
            let mut extra = match m.kind {
                EventKind::Multikill(n) => format!(",\"count\":{n}"),
                _ => String::new(),
            };
            // Weapon ids are validated to [a-z0-9_], so no escaping is needed.
            if let Some(w) = &m.weapon {
                extra += &format!(",\"weapon\":\"{w}\"");
            }
            format!(
                "{{\"kind\":{}{extra},\"t\":{:.2}}}",
                marker_json(m.kind),
                (m.ts_us - start_us) as f64 / 1e6
            )
        })
        .collect();
    format!(
        "{{\"game\":\"{}\",\"start_us\":{start_us},\"duration_s\":{dur_s:.2},\"markers\":[{}]}}\n",
        game.replace('\\', "\\\\").replace('"', "\\\""),
        items.join(",")
    )
}

/// "3 kills" / "Ace" style description of an auto clip.
fn summarize(markers: &[Marker]) -> String {
    let kills = markers.iter().filter(|m| m.kind == EventKind::Kill).count();
    if markers.iter().any(|m| m.kind == EventKind::Ace) {
        "Ace".into()
    } else if kills > 0 {
        format!("{kills} kill{}", if kills == 1 { "" } else { "s" })
    } else {
        "Highlight".into()
    }
}

fn write_job(
    job: Job,
    dir: &std::path::Path,
    cleanup_max: Option<u64>,
    events: &Sender<SaveEvent>,
) {
    let t0 = Instant::now();
    let Job {
        clip,
        game,
        auto,
        markers,
    } = job;
    let tag = game
        .as_deref()
        .map_or_else(|| "Desktop".to_string(), game::file_safe);
    let suffix = if auto.is_some() { "_auto" } else { "" };
    let path = dir.join(format!(
        "Streak_{tag}_{}{suffix}.mp4",
        sys::local_timestamp()
    ));
    let start_us = clip_start_us(&clip);
    let chapters: Vec<Chapter> = markers
        .iter()
        .map(|m| Chapter {
            ts_us: m.ts_us,
            title: marker_title(m.kind),
        })
        .collect();
    let result = std::fs::create_dir_all(dir)
        .with_context(|| format!("creating {}", dir.display()))
        .and_then(|()| {
            streak_encode::mux::write_mp4_chapters(&path, &clip.streams, &clip.packets, &chapters)
                .context("write_mp4")
        });
    match result {
        Ok(()) => {
            let dur = match (start_us, clip.packets.iter().map(|p| p.ts_us).max()) {
                (Some(a), Some(b)) => (b - a) as f64 / 1e6,
                _ => 0.0,
            };
            if let Some(start) = start_us
                && (auto.is_some() || !markers.is_empty())
            {
                let json = sidecar_json(game.as_deref().unwrap_or("Desktop"), start, dur, &markers);
                if let Err(e) = std::fs::write(path.with_extension("json"), json) {
                    tracing::warn!("writing sidecar failed: {e}");
                }
            }
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let mib = size as f64 / 1048576.0;
            tracing::info!(
                "saved {} ({dur:.1} s, {mib:.1} MiB, {} marker(s)) in {:.0} ms",
                path.display(),
                markers.len(),
                t0.elapsed().as_secs_f64() * 1000.0
            );
            let _ = events.send(SaveEvent::Done {
                path,
                game,
                auto,
                secs: dur,
                mib,
            });
            if let Some(max) = cleanup_max {
                run_cleanup(dir, max);
            }
        }
        Err(e) => {
            tracing::error!("saving clip failed: {e:#}");
            let _ = events.send(SaveEvent::Failed("Could not write the clip".into()));
        }
    }
}

/// Hotkey save: last `buffer_seconds`, with any game markers inside the clip. False if nothing was queued.
fn trigger_save(
    buffer: &Arc<ReplayBuffer>,
    cfg: &Config,
    worker: &SaveWorker,
    policy: &Policies,
    game: Option<String>,
    events: &Sender<SaveEvent>,
) -> bool {
    if worker.busy() {
        tracing::info!("save already in progress, ignoring hotkey");
        return false;
    }
    let Some(mut clip) = buffer.snapshot(Duration::from_secs(u64::from(cfg.buffer_seconds))) else {
        tracing::warn!("nothing to save yet (no keyframe buffered)");
        let _ = events.send(SaveEvent::Failed("Nothing buffered yet".into()));
        sys::wake_main();
        return false;
    };
    trim_to_common_end(&mut clip);
    let markers = clip_markers(&clip, |a, b| policy.markers_in(a, b));
    worker.submit(Job {
        clip,
        game,
        auto: None,
        markers,
    });
    true
}

fn clip_markers(clip: &ClipData, markers_in: impl Fn(i64, i64) -> Vec<Marker>) -> Vec<Marker> {
    match (
        clip_start_us(clip),
        clip.packets.iter().map(|p| p.ts_us).max(),
    ) {
        (Some(a), Some(b)) => markers_in(a, b),
        _ => Vec::new(),
    }
}

/// Queues an auto clip for a finished policy request.
fn queue_auto_clip(
    buffer: &ReplayBuffer,
    worker: &SaveWorker,
    policy: &ClipPolicy,
    game: &str,
    ac: &AutoClip,
) {
    let Some(mut clip) = buffer.snapshot_range(ac.start_us, ac.end_us) else {
        tracing::warn!("auto clip: nothing buffered for the requested range");
        return;
    };
    trim_to_common_end(&mut clip);
    let markers = clip_markers(&clip, |a, b| policy.markers_in(a, b));
    let summary = summarize(&markers);
    tracing::info!("auto clip: {summary}, {} marker(s)", markers.len());
    worker.submit(Job {
        clip,
        game: Some(game.into()),
        auto: Some(summary),
        markers,
    });
}

/// Writes the CS2 GSI cfg (once a token exists) and starts the listener. Returns `None` when CS2 isn't set up.
fn start_cs2(
    cfg: &mut Config,
    config_path: &std::path::Path,
    tx: Sender<GameEvent>,
) -> Option<(Cs2Integration, bool)> {
    let dir = match streak_games::find_cfg_dir() {
        Ok(d) => d,
        Err(e) => {
            tracing::info!("CS2 not found, auto clips off: {e:#}");
            return None;
        }
    };
    let mut changed = false;
    if cfg.games.gsi.token.is_none() {
        cfg.games.gsi.token = Some(streak_games::gen_token());
        changed = true;
    }
    let token = cfg.games.gsi.token.clone().unwrap_or_default();
    let port = streak_games::pick_port(&dir, cfg.games.gsi.port);
    if port != cfg.games.gsi.port {
        cfg.games.gsi.port = port;
        changed = true;
    }
    if changed && let Err(e) = cfg.save_to(config_path) {
        tracing::warn!("saving config failed: {e:#}");
    }
    let wrote = match streak_games::install_cfg(port, &token) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("installing CS2 cfg failed: {e:#}");
            false
        }
    };
    let restart_needed = wrote && streak_games::is_cs2_running();
    match Cs2Integration::start(port, token, move |e| {
        let _ = tx.send(e);
    }) {
        Ok(i) => {
            tracing::info!("CS2 integration listening on 127.0.0.1:{port}");
            Some((i, restart_needed))
        }
        Err(e) => {
            tracing::warn!("CS2 integration failed: {e:#}");
            None
        }
    }
}

/// Debug: `STREAK_DEBUG_FAKE_EVENTS="kill:ak47@12,headshot@14"` ->
/// (seconds after start, kind, optional weapon).
fn parse_fake_events(s: &str) -> Vec<(Duration, EventKind, Option<String>)> {
    s.split(',')
        .filter_map(|item| {
            let (k, t) = item.trim().split_once('@')?;
            let (k, weapon) = match k.split_once(':') {
                Some((k, w)) => (k, streak_games::weapon_id(w)),
                None => (k, None),
            };
            let kind = match k {
                "kill" => EventKind::Kill,
                "headshot" => EventKind::Headshot,
                "ace" => EventKind::Ace,
                "death" => EventKind::Death,
                "victory" => EventKind::Victory,
                _ => EventKind::Multikill(k.strip_prefix("multikill")?.parse().ok()?),
            };
            Some((Duration::from_secs_f64(t.parse().ok()?), kind, weapon))
        })
        .collect()
}

/// Removes the oldest non-favourite clips beyond the budget (to the Recycle Bin) and logs the result.
fn run_cleanup(dir: &std::path::Path, max_bytes: u64) {
    let r = cleanup::cleanup_clips_default(dir, max_bytes);
    if r.deleted > 0 || r.failed > 0 {
        tracing::info!(
            "cleanup: removed {} clip(s), freed {:.1} MiB, {} failed, {} favourite(s) kept; folder {:.1} -> {:.1} MiB",
            r.deleted,
            r.freed_bytes as f64 / 1048576.0,
            r.failed,
            r.favorites_kept,
            r.total_before as f64 / 1048576.0,
            r.total_after as f64 / 1048576.0
        );
    } else {
        tracing::info!(
            "cleanup: nothing to remove ({:.1} MiB in folder)",
            r.total_before as f64 / 1048576.0
        );
    }
}

/// "RAM 412 MB" / "SSD 1.2 GB" style description of where the buffer lives.
fn storage_label(b: &streak_core::buffer::BufferStats) -> String {
    match b.backend {
        Backend::Ram => format!("RAM {:.0} MB", b.ram_bytes as f64 / 1048576.0),
        Backend::Disk => {
            let mb = b.disk_bytes as f64 / 1048576.0;
            if mb >= 1024.0 {
                format!("SSD {:.1} GB", mb / 1024.0)
            } else {
                format!("SSD {mb:.0} MB")
            }
        }
    }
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
            "stats: buffer {:.1} s / {:.1} MiB / {} pkts ({:?}, ram {:.1} MiB, disk {:.1} MiB) | capture {:?} | encoder drops queue={} pool={} | cpu {:.1}% of one core ({:.2}% of {} threads) | ram {:.0} MiB",
            b.duration.as_secs_f64(),
            b.bytes as f64 / 1048576.0,
            b.packets,
            b.backend,
            b.ram_bytes as f64 / 1048576.0,
            b.disk_bytes as f64 / 1048576.0,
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

/// Restart bookkeeping with backoff (1 s, 2 s, 5 s, then every 30 s).
struct Supervisor {
    retry_at: Option<Instant>,
    failures: usize,
    started: Option<Instant>,
}

impl Supervisor {
    fn new() -> Self {
        Self {
            retry_at: None,
            failures: 0,
            started: None,
        }
    }

    /// Records that the running pipeline (or a start attempt) failed and schedules the next attempt.
    fn note_failure(&mut self) {
        let now = Instant::now();
        if self
            .started
            .take()
            .is_some_and(|t| t.elapsed() > STABLE_AFTER)
        {
            self.failures = 0;
        }
        let d = BACKOFF[self.failures.min(BACKOFF.len() - 1)];
        self.failures += 1;
        self.retry_at = Some(now + d);
    }

    fn try_restart<T>(&mut self, what: &str, start: impl FnOnce() -> Result<T>) -> Option<T> {
        if self.retry_at.is_none_or(|t| Instant::now() < t) {
            return None;
        }
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(start))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("panicked while starting")));
        match r {
            Ok(p) => {
                tracing::info!("{what} (re)started");
                self.retry_at = None;
                self.started = Some(Instant::now());
                Some(p)
            }
            Err(e) => {
                self.note_failure();
                tracing::error!("{what} start failed (attempt {}): {e:#}", self.failures);
                None
            }
        }
    }
}

/// Shuts a pipeline down, logging errors and surviving panics.
fn shutdown_logged<T>(what: &str, f: impl FnOnce() -> Result<T>) {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!("{what} shutdown: {e:#}"),
        Err(_) => tracing::error!("{what} shutdown panicked"),
    }
}

/// Pauses: stops both pipelines and drops buffered footage.
fn pause_buffer(
    pipe: &mut Option<Pipeline>,
    apipe: &mut Option<AudioPipeline>,
    buffer: &ReplayBuffer,
    cont: &SharedContinuity,
    acont: &SharedAudioContinuity,
) {
    if let Some(a) = apipe.take()
        && let Err(e) = a.shutdown()
    {
        tracing::warn!("{e:#}");
    }
    if let Some(p) = pipe.take()
        && let Err(e) = p.shutdown()
    {
        tracing::warn!("{e:#}");
    }
    buffer.clear();
    *cont.lock().unwrap_or_else(|e| e.into_inner()) = Continuity::default();
    *acont.lock().unwrap_or_else(|e| e.into_inner()) = AudioContinuity::default();
    tracing::info!("buffer paused");
}

fn open_path(program: &str, path: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if let Err(e) = std::process::Command::new(program)
        .arg(path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        tracing::warn!("could not open {}: {e}", path.display());
    }
}

/// Launches `streak-ui.exe` next to this exe. False if it is not installed or failed to start.
fn open_ui() -> bool {
    launch_ui(None)
}

/// Opens `clip` in the UI's editor (starts the UI, or focuses the running one).
pub(crate) fn open_ui_with_clip(clip: &std::path::Path) {
    if !launch_ui(Some(clip)) {
        tracing::warn!("could not open clip in streak-ui.exe");
    }
}

fn launch_ui(clip: Option<&std::path::Path>) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
    else {
        return false;
    };
    let exe = dir.join("streak-ui.exe");
    if !exe.exists() {
        return false;
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.current_dir(&dir).creation_flags(CREATE_NO_WINDOW);
    if let Some(c) = clip {
        tracing::info!("opening clip in editor");
        cmd.arg("--open").arg(c);
    }
    match cmd.spawn() {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!("could not start {}: {e}", exe.display());
            false
        }
    }
}

fn tooltip_text(cfg: &Config, paused: bool, recovering: bool, size: Option<(u32, u32)>) -> String {
    if paused {
        "Streak · Paused".to_string()
    } else if recovering {
        "Streak · Recovering…".to_string()
    } else {
        format!(
            "Streak · Buffer {}{}",
            fmt_mmss(f64::from(cfg.buffer_seconds)),
            size.map_or_else(String::new, |(_, h)| format!(" · {h}p{}", cfg.fps))
        )
    }
}

/// What differs between two configs, i.e. what a reload has to apply.
#[derive(Debug, Default, PartialEq, Eq)]
struct Changes {
    hotkey: bool,
    autostart: bool,
    buffer_len: bool,
    policy_cs2: bool,
    policy_fortnite: bool,
    worker: bool,
    storage_restart: bool,
    capture: bool,
    audio: bool,
    cs2_enabled: bool,
    fortnite_enabled: bool,
    fortnite_hud: bool,
}

fn diff_config(a: &Config, b: &Config) -> Changes {
    Changes {
        hotkey: a.hotkey_save != b.hotkey_save,
        autostart: a.general.autostart != b.general.autostart,
        buffer_len: a.buffer_seconds != b.buffer_seconds,
        policy_cs2: a.buffer_seconds != b.buffer_seconds || a.games.cs2 != b.games.cs2,
        policy_fortnite: a.buffer_seconds != b.buffer_seconds
            || a.games.fortnite != b.games.fortnite,
        worker: a.resolved_clips_dir() != b.resolved_clips_dir()
            || a.storage.cleanup_enabled != b.storage.cleanup_enabled
            || a.storage.cleanup_max_gb != b.storage.cleanup_max_gb,
        storage_restart: a.ram_limit_mb != b.ram_limit_mb
            || a.min_free_ram_mb != b.min_free_ram_mb
            || a.storage.buffer_dir != b.storage.buffer_dir,
        capture: a.monitor != b.monitor
            || a.fps != b.fps
            || a.resolution != b.resolution
            || a.codec != b.codec
            || a.quality != b.quality
            || a.custom_bitrate_kbps != b.custom_bitrate_kbps
            || a.capture_cursor != b.capture_cursor,
        audio: a.audio != b.audio,
        cs2_enabled: a.games.cs2.enabled != b.games.cs2.enabled,
        fortnite_enabled: a.games.fortnite.enabled != b.games.fortnite.enabled,
        fortnite_hud: a.games.fortnite_hud_scale != b.games.fortnite_hud_scale,
    }
}

fn mtime(p: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

enum Cmd {
    Tray(tray::Action),
    Ipc(ipc_server::IpcMsg),
    ReloadFile,
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(not(debug_assertions))]
    if args.iter().any(|a| a == "--console") {
        sys::attach_console();
    }
    sys::set_dpi_aware();
    if !sys::acquire_single_instance() {
        toast::notify_running_instance();
        return Ok(());
    }
    let _log_guard = streak_core::logging::init("recorder", sys::has_console())?;
    let mut cfg = load_config()?;
    let config_path = std::env::var_os("STREAK_CONFIG")
        .map(PathBuf::from)
        .map_or_else(Config::default_path, Ok)?;
    tracing::info!(
        "Streak starting{}: buffer {} s, {} fps, {:?}, hotkey {}",
        if args.iter().any(|a| a == "--autostart") {
            " (autostart)"
        } else {
            ""
        },
        cfg.buffer_seconds,
        cfg.fps,
        cfg.codec,
        cfg.hotkey_save
    );
    if let Err(e) = autostart::set(cfg.general.autostart) {
        tracing::warn!("autostart sync failed: {e:#}");
    }

    let setup = StorageSetup::from_config(&cfg);
    let clips_dir = cfg.resolved_clips_dir();
    let mut slow_disk: Option<&str> = None;
    if sysinfo::is_ssd(&clips_dir) == Some(false) {
        tracing::warn!(
            "clips folder {} is on a hard disk (HDD)",
            clips_dir.display()
        );
        slow_disk = Some("clips folder");
    }
    if sysinfo::is_ssd(&setup.buffer_dir) == Some(false) {
        tracing::warn!(
            "buffer folder {} is on a hard disk (HDD); disk buffering may stutter",
            setup.buffer_dir.display()
        );
        slow_disk = Some("buffer folder");
    }
    if cfg.storage.cleanup_enabled {
        run_cleanup(&clips_dir, u64::from(cfg.storage.cleanup_max_gb) << 30);
    }
    let buffer = Arc::new(
        ReplayBuffer::with_storage(Duration::from_secs(u64::from(cfg.buffer_seconds)), setup)
            .context("creating replay buffer")?,
    );
    let cont: SharedContinuity = Arc::new(Mutex::new(Continuity::default()));
    let streams: SharedStreams = Arc::new(Mutex::new(Streams::default()));
    let acont: SharedAudioContinuity = Arc::new(Mutex::new(AudioContinuity::default()));
    let mut sup = Supervisor::new();
    let (game_tx, game_rx) = channel::<GameEvent>();
    let mut fortnite = FortniteCtl::new(&cfg);
    let hud_hook = fortnite.hook(game_tx.clone());
    let mut pipe = match Pipeline::start(&cfg, &buffer, &cont, &streams, Some(hud_hook.clone())) {
        Ok(p) => {
            sup.started = Some(Instant::now());
            Some(p)
        }
        Err(e) => {
            tracing::error!("starting pipeline failed, will retry: {e:#}");
            sup.note_failure();
            None
        }
    };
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
    let mut cur_hotkey: Option<HotKey> = None;
    match hotkey::parse_hotkey(&cfg.hotkey_save) {
        Ok(hk) => match manager.register(hk) {
            Ok(()) => {
                hotkey_id = Some(hk.id());
                cur_hotkey = Some(hk);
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
    let debug_second = std::env::var("STREAK_DEBUG_SAVE_AGAIN")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .map(Duration::from_secs_f64);
    let mut debug_second_at: Option<Instant> = None;

    let mut stats = StatsReporter::new();
    let mut asup = Supervisor::new();
    if apipe.is_none() {
        asup.note_failure();
    } else {
        asup.started = Some(Instant::now());
    }
    let mut debug_fail_at = std::env::var("STREAK_DEBUG_FAIL_AFTER")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|s| Instant::now() + Duration::from_secs_f64(s));
    let mut recovering = pipe.is_none();
    let mut last_tooltip_size = None;

    let mut policy = Policies::new(&cfg);
    let fake_events = std::env::var("STREAK_DEBUG_FAKE_EVENTS")
        .map(|s| parse_fake_events(&s))
        .unwrap_or_default();
    let fake_start = Instant::now();
    let mut fake_next = 0usize;
    let mut cs2 = None;
    let mut cs2_restart = false;
    if cfg.games.cs2.enabled
        && fake_events.is_empty()
        && let Some((i, restart)) = start_cs2(&mut cfg, &config_path, game_tx.clone())
    {
        cs2 = Some(i);
        cs2_restart = restart;
    }
    if cfg.games.fortnite.enabled && fake_events.is_empty() {
        fortnite.start(game_tx.clone());
    }
    let hk_label = hotkey::hotkey_label(&cfg.hotkey_save);
    let mut size = pipe.as_ref().map(|p| p.size);
    let mut monitor_name = pipe
        .as_ref()
        .map(|p| p.monitor_name.clone())
        .unwrap_or_default();
    let mut tray = match tray::Tray::new(
        &hk_label,
        cfg.general.autostart,
        &tooltip_text(&cfg, false, recovering, size),
    ) {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::error!("tray unavailable: {e:#}");
            None
        }
    };
    let toasts = toast::ToastHost::spawn();
    let (ev_tx, ev_rx) = channel::<SaveEvent>();
    let worker = SaveWorker::spawn(&cfg, &ev_tx);
    if cs2_restart && cfg.general.toast {
        toasts.show(
            toast::Toast {
                open: None,
                kind: toast::Kind::Info,
                title: "CS2 integration installed".into(),
                subtitle: "Restart CS2 to enable auto clips".into(),
            },
            &monitor_name,
        );
    }
    let mut detector = game::GameDetector::default();
    let (ipc_tx, ipc_rx) = channel::<ipc_server::IpcMsg>();
    ipc_server::spawn(ipc_tx);
    let mut last_clip: Option<PathBuf> = None;
    let mut last_ui_launch: Option<Instant> = None;
    let mut cfg_mtime = mtime(&config_path);
    let mut last_cfg_poll = Instant::now();
    let cores = std::thread::available_parallelism().map_or(1.0, |n| n.get() as f32);
    let mut cpu_sample = (Instant::now(), sys::process_cpu_100ns());
    let mut cpu_pct = 0.0f32;
    let mut paused = false;
    let mut last_status = Instant::now() - Duration::from_secs(10);
    let mut last_maintain = Instant::now();
    let slow_disk_toast_at = Instant::now() + Duration::from_secs(3);
    let mut slow_disk_pending = slow_disk;

    tracing::info!("running; press Ctrl+C or use the tray menu to exit");
    'main: loop {
        // SAFETY: waits for window messages with no handles; the message pump below drains them.
        unsafe { MsgWaitForMultipleObjects(None::<&[HANDLE]>, false, 250, QS_ALLINPUT) };
        let mut msg = MSG::default();
        // SAFETY: standard message pump on the thread that owns the hotkey and tray windows.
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

        detector.poll(&cfg.audio);

        if last_maintain.elapsed() >= MAINTAIN_EVERY {
            last_maintain = Instant::now();
            buffer.maintain();
        }
        if slow_disk_pending.is_some() && Instant::now() >= slow_disk_toast_at {
            let what = slow_disk_pending.take().unwrap_or_default();
            if cfg.general.toast {
                toasts.show(
                    toast::Toast {
                        open: None,
                        kind: toast::Kind::Info,
                        title: "Slow disk".into(),
                        subtitle: format!("The {what} is on a hard disk; an SSD is recommended"),
                    },
                    &monitor_name,
                );
            }
        }

        let mut want_save = false;
        while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
            if Some(ev.id()) == hotkey_id && ev.state() == HotKeyState::Pressed {
                tracing::info!("save requested (hotkey)");
                want_save = true;
            }
        }
        while let Ok(e) = game_rx.try_recv() {
            policy.on_event(e.game, e.kind, e.ts_us, e.weapon);
        }
        while fake_events
            .get(fake_next)
            .is_some_and(|(t, ..)| fake_start.elapsed() >= *t)
        {
            let (_, kind, weapon) = &fake_events[fake_next];
            tracing::info!("debug fake event {kind:?} {weapon:?}");
            policy.on_event(games_rt::CS2, *kind, streak_games::now_us(), weapon.clone());
            fake_next += 1;
        }
        fortnite.sync_gate();
        while let Some((game, ac)) = policy.poll(streak_games::now_us()) {
            queue_auto_clip(&buffer, &worker, policy.for_game(game), game, &ac);
        }
        if debug_pending.is_some_and(|t| Instant::now() >= t) {
            debug_pending = None;
            debug_second_at = debug_second.map(|d| Instant::now() + d);
            tracing::info!("debug save trigger");
            want_save = true;
        }
        if debug_second_at.is_some_and(|t| Instant::now() >= t) {
            debug_second_at = None;
            tracing::info!("debug save trigger (second)");
            want_save = true;
        }

        let mut quit = false;
        let mut cmds: Vec<Cmd> = tray
            .as_ref()
            .map(tray::Tray::poll)
            .unwrap_or_default()
            .into_iter()
            .map(Cmd::Tray)
            .collect();
        while let Ok(m) = ipc_rx.try_recv() {
            cmds.push(Cmd::Ipc(m));
        }
        if last_cfg_poll.elapsed() >= Duration::from_secs(2) {
            last_cfg_poll = Instant::now();
            let m = mtime(&config_path);
            if m != cfg_mtime {
                cfg_mtime = m;
                cmds.push(Cmd::ReloadFile);
            }
        }
        for cmd in cmds {
            let mut ack: Option<std::sync::mpsc::Sender<Response>> = None;
            let mut set_pause: Option<bool> = None;
            let mut do_reload = false;
            match cmd {
                Cmd::ReloadFile => do_reload = true,
                Cmd::Ipc(m) => match m.req {
                    Request::Status => {
                        let b = buffer.stats();
                        let info = StatusInfo {
                            paused,
                            game: detector.name(),
                            buffer_filled_s: b.duration.as_secs_f32(),
                            buffer_max_s: cfg.buffer_seconds,
                            backend: match b.backend {
                                Backend::Ram => "ram",
                                Backend::Disk => "disk",
                            }
                            .into(),
                            buffer_ram_mb: (b.ram_bytes >> 20) as u32,
                            buffer_disk_mb: (b.disk_bytes >> 20) as u32,
                            width: size.map_or(0, |s| s.0),
                            height: size.map_or(0, |s| s.1),
                            fps: cfg.fps,
                            cpu_percent: cpu_pct,
                            working_set_mb: (sys::working_set_bytes() >> 20) as u32,
                            audio_ok: apipe.is_some(),
                            cs2_events: cs2.is_some(),
                            fortnite_state: fortnite.state().into(),
                            last_clip: last_clip.as_ref().map(|p| p.display().to_string()),
                            encoder: pipe
                                .as_ref()
                                .map(|p| p.encoder_label.clone())
                                .unwrap_or_default(),
                            state: if paused {
                                "paused"
                            } else if pipe.is_none() {
                                "recovering"
                            } else {
                                "recording"
                            }
                            .into(),
                        };
                        let _ = m.reply.send(Response::Status(info));
                    }
                    Request::SaveClip => {
                        let r = if paused {
                            Response::Error {
                                message: "Buffer is paused".into(),
                            }
                        } else if trigger_save(
                            &buffer,
                            &cfg,
                            &worker,
                            &policy,
                            detector.name(),
                            &ev_tx,
                        ) {
                            if let Some(t) = &mut tray {
                                t.set_state(tray::TrayState::Saving);
                            }
                            Response::Ok
                        } else {
                            Response::Error {
                                message: "Nothing to save right now".into(),
                            }
                        };
                        let _ = m.reply.send(r);
                    }
                    Request::SetPaused { paused: p } => {
                        set_pause = Some(p);
                        ack = Some(m.reply);
                    }
                    Request::ReloadConfig => {
                        do_reload = true;
                        ack = Some(m.reply);
                    }
                    Request::Quit => {
                        tracing::info!("quit requested over IPC");
                        quit = true;
                        let _ = m.reply.send(Response::Ok);
                    }
                },
                Cmd::Tray(a) => match a {
                    tray::Action::Save => want_save = true,
                    tray::Action::Quit => break 'main,
                    tray::Action::OpenClips => {
                        let dir = cfg.resolved_clips_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        open_path("explorer.exe", &dir);
                    }
                    tray::Action::OpenLogs => {
                        if let Ok(d) = streak_core::logging::log_dir() {
                            let _ = std::fs::create_dir_all(&d);
                            open_path("explorer.exe", &d);
                        }
                    }
                    tray::Action::OpenLastClip => match &last_clip {
                        Some(p) if p.exists() => open_ui_with_clip(p),
                        _ => toasts.show(
                            toast::Toast {
                                open: None,
                                kind: toast::Kind::Info,
                                title: "No clip yet".into(),
                                subtitle: "Save a clip first".into(),
                            },
                            &monitor_name,
                        ),
                    },
                    tray::Action::OpenConfig => open_path("notepad.exe", &config_path),
                    tray::Action::OpenUi => {
                        if last_ui_launch.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
                            last_ui_launch = Some(Instant::now());
                            if !open_ui() {
                                toasts.show(
                                    toast::Toast {
                                        open: None,
                                        kind: toast::Kind::Info,
                                        title: "UI not installed".into(),
                                        subtitle: "streak-ui.exe was not found next to Streak"
                                            .into(),
                                    },
                                    &monitor_name,
                                );
                            }
                        }
                    }
                    tray::Action::ToggleAutostart => {
                        cfg.general.autostart = !cfg.general.autostart;
                        if let Err(e) = autostart::set(cfg.general.autostart) {
                            tracing::warn!("autostart change failed: {e:#}");
                            cfg.general.autostart = !cfg.general.autostart;
                        } else if let Err(e) = cfg.save_to(&config_path) {
                            tracing::warn!("saving config failed: {e:#}");
                        }
                        if let Some(t) = &tray {
                            t.set_autostart_checked(cfg.general.autostart);
                        }
                    }
                    tray::Action::TogglePause => set_pause = Some(!paused),
                },
            }
            if let Some(p) = set_pause
                && p != paused
            {
                paused = p;
                if paused {
                    pause_buffer(&mut pipe, &mut apipe, &buffer, &cont, &acont);
                } else {
                    tracing::info!("buffer resumed");
                    sup.retry_at = Some(Instant::now());
                    asup.retry_at = Some(Instant::now());
                }
                if let Some(t) = &mut tray {
                    t.set_paused(paused);
                    t.set_state(if paused {
                        tray::TrayState::Idle
                    } else {
                        tray::TrayState::Buffering
                    });
                    t.set_tooltip(&tooltip_text(&cfg, paused, recovering, size));
                }
                last_status = Instant::now() - Duration::from_secs(10);
            }
            let mut result = Response::Ok;
            if do_reload {
                cfg_mtime = mtime(&config_path);
                match Config::load_or_create_at(&config_path) {
                    Err(e) => {
                        tracing::warn!("config reload failed, keeping current settings: {e:#}");
                        result = Response::Error {
                            message: format!("{e:#}"),
                        };
                    }
                    Ok(new) => {
                        let ch = diff_config(&cfg, &new);
                        cfg = new;
                        let mut applied: Vec<&str> = Vec::new();
                        if ch.hotkey {
                            if let Some(old) = cur_hotkey.take() {
                                let _ = manager.unregister(old);
                            }
                            hotkey_id = None;
                            match hotkey::parse_hotkey(&cfg.hotkey_save) {
                                Ok(hk) => match manager.register(hk) {
                                    Ok(()) => {
                                        hotkey_id = Some(hk.id());
                                        cur_hotkey = Some(hk);
                                        if let Some(t) = &tray {
                                            t.set_save_label(&hotkey::hotkey_label(
                                                &cfg.hotkey_save,
                                            ));
                                        }
                                    }
                                    Err(e) => tracing::error!(
                                        "could not register hotkey {}: {e}",
                                        cfg.hotkey_save
                                    ),
                                },
                                Err(e) => {
                                    tracing::error!("invalid hotkey {:?}: {e}", cfg.hotkey_save)
                                }
                            }
                            applied.push("hotkey");
                        }
                        if ch.autostart {
                            if let Err(e) = autostart::set(cfg.general.autostart) {
                                tracing::warn!("autostart sync failed: {e:#}");
                            }
                            if let Some(t) = &tray {
                                t.set_autostart_checked(cfg.general.autostart);
                            }
                            applied.push("autostart");
                        }
                        if ch.buffer_len {
                            buffer.set_max_duration(Duration::from_secs(u64::from(
                                cfg.buffer_seconds,
                            )));
                            if let Some(t) = &mut tray {
                                t.set_tooltip(&tooltip_text(&cfg, paused, recovering, size));
                            }
                            applied.push("buffer length");
                        }
                        if ch.policy_cs2 || ch.policy_fortnite {
                            let fresh = Policies::new(&cfg);
                            if ch.policy_cs2 {
                                policy.cs2 = fresh.cs2;
                            }
                            if ch.policy_fortnite {
                                policy.fortnite = fresh.fortnite;
                            }
                            applied.push("game events");
                        }
                        if ch.fortnite_hud {
                            fortnite
                                .scale_pct
                                .store(cfg.games.fortnite_hud_scale, Ordering::Relaxed);
                            applied.push("Fortnite HUD scale");
                        }
                        if ch.fortnite_enabled {
                            if cfg.games.fortnite.enabled {
                                fortnite.start(game_tx.clone());
                            } else {
                                fortnite.stop();
                            }
                            applied.push("Fortnite events");
                        }
                        if ch.worker {
                            worker.update(&cfg);
                            applied.push("clips folder/cleanup");
                        }
                        if ch.cs2_enabled {
                            if cfg.games.cs2.enabled && cs2.is_none() {
                                if let Some((i, _)) =
                                    start_cs2(&mut cfg, &config_path, game_tx.clone())
                                {
                                    cs2 = Some(i);
                                }
                            } else if !cfg.games.cs2.enabled
                                && let Some(mut i) = cs2.take()
                            {
                                i.stop();
                            }
                            applied.push("CS2 integration");
                        }
                        if ch.capture {
                            if let Some(p) = pipe.take() {
                                shutdown_logged("pipeline", || p.shutdown());
                            }
                            sup.retry_at = Some(Instant::now());
                            applied.push("capture (restarting video)");
                        }
                        if ch.audio {
                            if let Some(a) = apipe.take() {
                                shutdown_logged("audio", || a.shutdown());
                            }
                            asup.retry_at = Some(Instant::now());
                            applied.push("audio (restarting)");
                        }
                        if ch.storage_restart {
                            tracing::warn!(
                                "RAM limit / buffer folder changed: takes effect after restarting Streak"
                            );
                        }
                        tracing::info!(
                            "config reloaded; applied: {}",
                            if applied.is_empty() {
                                "(nothing changed)".to_string()
                            } else {
                                applied.join(", ")
                            }
                        );
                    }
                }
            }
            if let Some(tx) = ack {
                let _ = tx.send(result);
            }
        }
        if want_save
            && trigger_save(&buffer, &cfg, &worker, &policy, detector.name(), &ev_tx)
            && let Some(t) = &mut tray
        {
            t.set_state(tray::TrayState::Saving);
        }
        // After the save above, so a hotkey press from this tick is still written.
        if quit {
            break 'main;
        }

        while let Ok(ev) = ev_rx.try_recv() {
            if let Some(t) = &mut tray {
                t.set_state(if paused {
                    tray::TrayState::Idle
                } else {
                    tray::TrayState::Buffering
                });
            }
            match ev {
                SaveEvent::Done {
                    path,
                    game,
                    auto,
                    secs,
                    mib,
                } => {
                    last_clip = Some(path.clone());
                    let (play_sound, show_toast) = if auto.is_some() {
                        (cfg.general.auto_clip_sound, cfg.general.auto_clip_toast)
                    } else {
                        (cfg.general.save_sound, cfg.general.toast)
                    };
                    if play_sound {
                        sound::play_save();
                    }
                    if show_toast {
                        toasts.show(
                            toast::Toast {
                                open: Some(path),
                                kind: toast::Kind::Saved,
                                title: if auto.is_some() {
                                    "Auto clip"
                                } else {
                                    "Clip saved"
                                }
                                .into(),
                                subtitle: format!(
                                    "{} · {}{} · {:.0} MB",
                                    game.unwrap_or_else(|| "Desktop".into()),
                                    auto.map(|a| format!("{a} · ")).unwrap_or_default(),
                                    fmt_mmss(secs),
                                    mib
                                ),
                            },
                            &monitor_name,
                        );
                    }
                }
                SaveEvent::Failed(why) => {
                    if cfg.general.toast {
                        toasts.show(
                            toast::Toast {
                                open: None,
                                kind: toast::Kind::Failed,
                                title: "Save failed".into(),
                                subtitle: why,
                            },
                            &monitor_name,
                        );
                    }
                }
            }
        }

        if !paused {
            // Pipeline supervision.
            let mut err = pipe.as_ref().and_then(Pipeline::failure);
            if pipe.is_some() && err.is_none() && debug_fail_at.is_some_and(|t| Instant::now() >= t)
            {
                debug_fail_at = None;
                err = Some("injected debug failure".into());
            }
            if let Some(err) = err {
                tracing::error!("pipeline failed ({err}); restarting");
                if let Some(p) = pipe.take() {
                    shutdown_logged("pipeline", || p.shutdown());
                }
                sup.note_failure();
            }
            if pipe.is_none() {
                pipe = sup.try_restart("pipeline", || {
                    Pipeline::start(&cfg, &buffer, &cont, &streams, Some(hud_hook.clone()))
                });
            }

            // Audio supervision (independent of video).
            if let Some(a) = &mut apipe
                && let Some(err) = a.failure()
            {
                tracing::error!("audio failed ({err}); restarting");
                if let Some(a) = apipe.take() {
                    shutdown_logged("audio", || a.shutdown());
                }
                asup.note_failure();
            }
            if apipe.is_none() {
                apipe = asup.try_restart("audio", || {
                    AudioPipeline::start(&cfg, &buffer, &streams, &acont)
                });
            }
            if let Some(p) = &pipe
                && (size != Some(p.size) || monitor_name != p.monitor_name)
            {
                size = Some(p.size);
                monitor_name.clone_from(&p.monitor_name);
            }
        }
        let now_recovering = !paused && pipe.is_none();
        if now_recovering != recovering || last_tooltip_size != size {
            recovering = now_recovering;
            last_tooltip_size = size;
            if let Some(t) = &mut tray {
                t.set_tooltip(&tooltip_text(&cfg, paused, recovering, size));
                if !paused {
                    t.set_state(if recovering {
                        tray::TrayState::Idle
                    } else {
                        tray::TrayState::Buffering
                    });
                }
            }
            last_status = Instant::now() - Duration::from_secs(10);
        }

        if last_status.elapsed() >= Duration::from_secs(3) {
            last_status = Instant::now();
            let (now, cpu) = (Instant::now(), sys::process_cpu_100ns());
            let wall = now.duration_since(cpu_sample.0).as_secs_f32().max(1e-3);
            cpu_pct = cpu.saturating_sub(cpu_sample.1) as f32 / 1e7 / wall * 100.0 / cores;
            cpu_sample = (now, cpu);
            if let Some(t) = &tray {
                if paused {
                    t.set_status("Paused");
                } else if pipe.is_none() {
                    t.set_status("Recovering…");
                } else {
                    let b = buffer.stats();
                    t.set_status(&format!(
                        "Buffer {} · {}",
                        fmt_mmss(b.duration.as_secs_f64()),
                        storage_label(&b)
                    ));
                }
            }
        }

        if stats.last_at.elapsed() >= STATS_EVERY {
            stats.report(&buffer, pipe.as_ref(), apipe.as_ref());
        }
    }

    tracing::info!("shutting down");
    drop(tray);
    drop(manager);
    fortnite.stop();
    if let Some(mut i) = cs2.take() {
        i.stop();
    }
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
    while worker.busy() && t.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(100));
    }
    buffer.shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use streak_core::packet::{LayerPlacement, Packet, Rational, StreamInfo};

    #[test]
    fn stale_layer_does_not_shorten_the_clip() {
        let info = |index, layer: bool| StreamInfo {
            index,
            kind: MediaKind::Video,
            codec_name: "hevc".into(),
            time_base: Rational { num: 1, den: 60 },
            extradata: Default::default(),
            bit_rate: 0,
            width: 16,
            height: 16,
            frame_rate: Rational { num: 60, den: 1 },
            sample_rate: 0,
            channels: 0,
            title: None,
            layer: layer.then_some(LayerPlacement {
                x: 0.0,
                y: 0.0,
                w: 16.0,
                h: 16.0,
            }),
        };
        let pkt = |stream, ts_us: i64| Packet {
            stream,
            pts: ts_us,
            dts: ts_us,
            duration: 1,
            ts_us,
            keyframe: true,
            data: Default::default(),
        };
        let mut clip = ClipData {
            streams: vec![info(100, true), info(0, false)],
            packets: vec![pkt(100, 5), pkt(0, 10), pkt(100, 20), pkt(0, 30)],
        };
        assert_eq!(clip_start_us(&clip), Some(10));
        trim_to_common_end(&mut clip);
        assert_eq!(clip.packets.len(), 4);
        clip.packets.truncate(2);
        clip.packets.push(pkt(100, 40));
        trim_to_common_end(&mut clip);
        // Layer packets past the end of the video are still cut off.
        assert_eq!(clip.packets.len(), 2);
    }

    #[test]
    fn diff_config_detects_what_changed() {
        let a = Config::default();
        assert_eq!(diff_config(&a, &a.clone()), Changes::default());
        let mut b = a.clone();
        b.buffer_seconds += 10;
        b.fps = if a.fps == 60 { 30 } else { 60 };
        b.audio.bitrate_kbps += 16;
        let c = diff_config(&a, &b);
        assert!(c.buffer_len && c.policy_cs2 && c.policy_fortnite && c.capture && c.audio);
        assert!(!c.hotkey && !c.worker && !c.cs2_enabled && !c.fortnite_enabled && !c.fortnite_hud);
    }

    #[test]
    fn sidecar_weapon_only_when_known() {
        let marker = |weapon: Option<&str>| Marker {
            kind: EventKind::Kill,
            ts_us: 1_000_000,
            weapon: weapon.map(Into::into),
        };
        let json = sidecar_json("CS2", 0, 2.0, &[marker(Some("ak47")), marker(None)]);
        assert!(json.contains(
            r#""markers":[{"kind":"kill","weapon":"ak47","t":1.00},{"kind":"kill","t":1.00}]"#
        ));
    }

    #[test]
    fn fake_events_with_and_without_weapon() {
        let secs = Duration::from_secs;
        assert_eq!(
            parse_fake_events("kill:ak47@12,headshot@14"),
            [
                (secs(12), EventKind::Kill, Some("ak47".to_string())),
                (secs(14), EventKind::Headshot, None),
            ]
        );
    }
}
