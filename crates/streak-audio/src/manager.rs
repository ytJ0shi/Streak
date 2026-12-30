//! Manager thread: resolves which sources should run (mapped apps, "Rest" sessions, mic) and starts
//! and stops capture threads accordingly.

use crate::engine::{Shared, src_index};
use crate::procs::{ProcTable, SessionPid, plan_system};
use crate::source::{SourceHandle, SourceKind, spawn};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use streak_core::audio::Track;
use streak_core::config::{AudioConfig, exe_matches};
use wasapi::initialize_mta;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateExpired, IAudioSessionControl, IAudioSessionControl2,
    IAudioSessionManager2, IAudioSessionNotification, IAudioSessionNotification_Impl,
    IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::core::{Interface, Ref, implement};

/// Periodic rescan interval (catches exited apps and sessions the notification missed).
const SCAN_INTERVAL: Duration = Duration::from_secs(2);
/// Minimum spacing between notification-triggered scans.
const MIN_SCAN_GAP: Duration = Duration::from_millis(100);
/// How often the default render endpoint is re-checked.
const REG_CHECK_INTERVAL: Duration = Duration::from_secs(10);
/// Full process scan at least this often even if nothing visible changed.
const FULL_SCAN_INTERVAL: Duration = Duration::from_secs(10);
const MIC_RETRY: Duration = Duration::from_secs(2);
/// Maximum simultaneous "Rest" captures.
const MAX_REST_SOURCES: usize = 24;

#[implement(IAudioSessionNotification)]
struct SessNotify {
    dirty: Arc<AtomicBool>,
}

impl IAudioSessionNotification_Impl for SessNotify_Impl {
    fn OnSessionCreated(&self, _new: Ref<'_, IAudioSessionControl>) -> windows::core::Result<()> {
        self.dirty.store(true, Relaxed);
        Ok(())
    }
}

/// Session manager of the default render endpoint plus our notification registration.
struct Registration {
    id: String,
    mgr: IAudioSessionManager2,
    notif: IAudioSessionNotification,
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: unregisters the callback registered in `register`.
        unsafe {
            let _ = self.mgr.UnregisterSessionNotification(&self.notif);
        }
    }
}

fn default_render_id(
    en: &IMMDeviceEnumerator,
) -> windows::core::Result<(windows::Win32::Media::Audio::IMMDevice, String)> {
    // SAFETY: COM calls on a live enumerator; the returned id string is freed with CoTaskMemFree.
    unsafe {
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let p = dev.GetId()?;
        let id = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok((dev, id))
    }
}

fn register(
    en: &IMMDeviceEnumerator,
    dirty: &Arc<AtomicBool>,
) -> windows::core::Result<Registration> {
    let (dev, id) = default_render_id(en)?;
    // SAFETY: activation and callback registration on a valid endpoint.
    unsafe {
        let mgr = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)?;
        let notif: IAudioSessionNotification = SessNotify {
            dirty: dirty.clone(),
        }
        .into();
        mgr.RegisterSessionNotification(&notif)?;
        Ok(Registration { id, mgr, notif })
    }
}

/// Sessions on the default render endpoint. The system-sounds session (no real PID) and expired
/// sessions are skipped: process loopback needs a PID.
fn sessions(mgr: &IAudioSessionManager2) -> windows::core::Result<Vec<SessionPid>> {
    let mut out = Vec::new();
    // SAFETY: COM calls on live interfaces.
    unsafe {
        let en = mgr.GetSessionEnumerator()?;
        for i in 0..en.GetCount()? {
            let Ok(c) = en.GetSession(i) else { continue };
            let Ok(c2) = c.cast::<IAudioSessionControl2>() else {
                continue;
            };
            if c2.IsSystemSoundsSession().0 == 0 {
                continue; // S_OK means "is the system sounds session"
            }
            let Ok(state) = c.GetState() else { continue };
            if state == AudioSessionStateExpired {
                continue;
            }
            match c2.GetProcessId() {
                Ok(pid) if pid != 0 => out.push(SessionPid {
                    pid,
                    active: state == AudioSessionStateActive,
                }),
                _ => {}
            }
        }
    }
    Ok(out)
}

/// Sorted PIDs of all running processes (a few hundred microseconds), or `None` on failure.
fn pid_set() -> Option<Vec<u32>> {
    let mut buf = vec![0u32; 4096];
    let mut needed = 0u32;
    // SAFETY: the buffer size in bytes is passed; `needed` is an out-parameter.
    unsafe { EnumProcesses(buf.as_mut_ptr(), (buf.len() * 4) as u32, &mut needed) }.ok()?;
    let n = (needed as usize / 4).min(buf.len());
    if n == buf.len() {
        return None; // buffer full: treat as unknown so the full scan always runs
    }
    buf.truncate(n);
    buf.sort_unstable();
    Some(buf)
}

type Key = (Track, u32);

struct State {
    live: HashMap<Key, SourceHandle>,
    /// Sources that ended by themselves (e.g. process exited); not restarted while still wanted.
    dead: HashSet<Key>,
}

pub(crate) fn run(cfg: AudioConfig, shared: Arc<Shared>, stop: Arc<AtomicBool>) {
    let _ = initialize_mta().ok();
    let own = std::process::id();
    let dirty = Arc::new(AtomicBool::new(true));
    // SAFETY: standard COM instantiation.
    let en: Option<IMMDeviceEnumerator> =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| tracing::error!("cannot create device enumerator: {e}"))
            .ok();
    let mut reg: Option<Registration> = None;
    let mut reg_err_logged = false;
    let mut st = State {
        live: HashMap::new(),
        dead: HashSet::new(),
    };
    let mut mic: Option<SourceHandle> = None;
    let mut mic_next_try = Instant::now();
    let mut last_scan = Instant::now() - SCAN_INTERVAL;
    let mut last_reg_check = Instant::now();
    let mut last_full = Instant::now();
    let mut force_full = true;
    let mut last_sessions: Option<Vec<SessionPid>> = None;
    let mut last_pids: Option<Vec<u32>> = None;
    let mut last_want: HashSet<Key> = HashSet::new();

    while !stop.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(50));

        if cfg.mic_enabled {
            if mic.as_ref().is_some_and(SourceHandle::is_done) {
                if let Some(mut m) = mic.take() {
                    m.join();
                }
                tracing::warn!(
                    "mic capture stopped; retrying in {} s (silence meanwhile)",
                    MIC_RETRY.as_secs()
                );
                mic_next_try = Instant::now() + MIC_RETRY;
            }
            if mic.is_none() && Instant::now() >= mic_next_try {
                match spawn(
                    SourceKind::Mic {
                        device: cfg.mic_device.clone(),
                        output: cfg.mic_is_output,
                        channel: cfg.mic_channel,
                        gain_db: cfg.mic_gain_db.clamp(-20.0, 20.0),
                    },
                    Track::Mic,
                    shared.clone(),
                ) {
                    Ok(h) => mic = Some(h),
                    Err(e) => {
                        tracing::error!("{e:#}");
                        mic_next_try = Instant::now() + MIC_RETRY;
                    }
                }
            }
        }

        let due = last_scan.elapsed() >= SCAN_INTERVAL;
        let notified = dirty.load(Relaxed) && last_scan.elapsed() >= MIN_SCAN_GAP;
        if !due && !notified {
            continue;
        }
        dirty.store(false, Relaxed);
        last_scan = Instant::now();
        let t = Instant::now();

        // (Re)bind to the current default render endpoint (checked every few seconds; ~4 ms each).
        if let Some(en) = &en
            && (reg.is_none() || last_reg_check.elapsed() >= REG_CHECK_INTERVAL)
        {
            last_reg_check = Instant::now();
            let current = default_render_id(en).map(|(_, id)| id);
            if reg.as_ref().map(|r| &r.id) != current.as_ref().ok() {
                if reg.is_some() {
                    tracing::info!(
                        "default render device changed; re-registering session notifications"
                    );
                }
                reg = None;
                match register(en, &dirty) {
                    Ok(r) => {
                        reg = Some(r);
                        reg_err_logged = false;
                    }
                    Err(e) if !reg_err_logged => {
                        tracing::warn!("no render endpoint session manager: {e}");
                        reg_err_logged = true;
                    }
                    Err(_) => {}
                }
                force_full = true;
            }
        }

        // Cheap change detector: session list + PID set. The full ToolHelp snapshot (~10 ms) only
        // runs when one of them changed (or every FULL_SCAN_INTERVAL as a safety net).
        let sess = match reg.as_ref().map(|r| sessions(&r.mgr)) {
            Some(Ok(mut s)) => {
                s.sort_by_key(|x| x.pid);
                Some(s)
            }
            Some(Err(e)) => {
                tracing::warn!("session enumeration failed: {e}");
                None
            }
            None => None,
        };
        let pids = pid_set();
        let unchanged = !force_full
            && sess.is_some()
            && sess == last_sessions
            && pids.is_some()
            && pids == last_pids
            && last_full.elapsed() < FULL_SCAN_INTERVAL;
        if unchanged {
            // still reap sources that ended on their own
            if st.live.values().any(SourceHandle::is_done) {
                let w = last_want.clone();
                apply(&mut st, w, &shared, None);
            }
        } else {
            let procs = match ProcTable::snapshot() {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("process snapshot failed: {e:#}");
                    continue;
                }
            };
            let mut want: HashSet<Key> = HashSet::new();
            let mut mapped_roots = Vec::new();
            for (track, list) in [
                (Track::Game, &cfg.game_apps),
                (Track::Discord, &cfg.discord_apps),
                (Track::Music, &cfg.music_apps),
            ] {
                for root in procs.roots_for(|e| exe_matches(list, e)) {
                    want.insert((track, root));
                    mapped_roots.push(root);
                }
            }
            let excluded = procs.roots_for(|e| exe_matches(&cfg.system_exclude, e));
            match &sess {
                Some(s) => {
                    for pid in
                        plan_system(&procs, s, &mapped_roots, &excluded, own, MAX_REST_SOURCES)
                    {
                        want.insert((Track::System, pid));
                    }
                }
                // keep what we have rather than dropping Rest on a transient error, minus anything
                // that would now include an excluded app
                None => want.extend(
                    st.live
                        .keys()
                        .filter(|k| k.0 == Track::System)
                        .filter(|k| {
                            !excluded
                                .iter()
                                .any(|e| procs.in_tree(*e, k.1) || procs.in_tree(k.1, *e))
                        })
                        .copied(),
                ),
            }
            apply(&mut st, want.clone(), &shared, Some(&procs));
            last_want = want;
            last_sessions = sess;
            last_pids = pids;
            last_full = Instant::now();
            force_full = false;
        }
        tracing::trace!(
            "scan {} took {:?}",
            if unchanged { "quick" } else { "full" },
            t.elapsed()
        );
        shared
            .scan_us
            .fetch_add(t.elapsed().as_micros() as u64, Relaxed);
        shared.scans.fetch_add(1, Relaxed);
    }

    for h in st.live.values() {
        h.request_stop();
    }
    if let Some(m) = &mic {
        m.request_stop();
    }
    for h in st.live.values_mut() {
        h.join();
    }
    if let Some(mut m) = mic {
        m.join();
    }
    drop(reg);
}

fn apply(st: &mut State, want: HashSet<Key>, shared: &Arc<Shared>, procs: Option<&ProcTable>) {
    st.dead.retain(|k| want.contains(k));
    let gone: Vec<Key> = st
        .live
        .iter()
        .filter(|(k, h)| !want.contains(*k) || h.is_done())
        .map(|(k, _)| *k)
        .collect();
    for k in &gone {
        if let Some(h) = st.live.get(k) {
            h.request_stop();
        }
    }
    for k in gone {
        if let Some(mut h) = st.live.remove(&k) {
            h.join();
            if want.contains(&k) {
                st.dead.insert(k);
            }
            tracing::info!("audio source removed: {} pid {}", k.0.title(), k.1);
        }
    }
    for k in want {
        if st.live.contains_key(&k) || st.dead.contains(&k) || src_index(k.0).is_none() {
            continue;
        }
        let exe = procs
            .and_then(|p| p.get(k.1))
            .map_or("?", |p| p.exe.as_str());
        match spawn(SourceKind::Process { pid: k.1 }, k.0, shared.clone()) {
            Ok(h) => {
                // System is every other app: don't record what the user runs.
                if k.0 == Track::System {
                    tracing::info!("audio source added: {} pid {}", k.0.title(), k.1);
                } else {
                    tracing::info!("audio source added: {} {exe} pid {}", k.0.title(), k.1);
                }
                st.live.insert(k, h);
            }
            Err(e) => tracing::error!("{e:#}"),
        }
    }
}
