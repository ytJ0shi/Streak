use crate::proc;
use crate::timeline::{SR, Timeline, qpc_100ns};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use wasapi::{
    AudioClient, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat, initialize_mta,
};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::{Interface, Ref, implement};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RestMode {
    /// One INCLUDE capture per audio-session PID not covered by a mapped track (default).
    Include,
    /// A single EXCLUDE capture of the (only) mapped app's tree.
    Exclude,
}

#[derive(Clone, Debug)]
pub struct TrackCfg {
    pub name: String,
    pub exes: Vec<String>, // lowercase exe names
    pub pids: Vec<u32>,    // explicit PIDs (test harness)
}

pub struct Config {
    pub tracks: Vec<TrackCfg>,
    pub rest_mode: RestMode,
}

#[derive(Default)]
pub struct SrcStats {
    pub label: String,
    pub track: String,
    pub started_s: Mutex<f64>,
    pub ended_s: Mutex<Option<f64>>,
    pub frames: AtomicU64,
    pub gaps: AtomicU32,
    pub gap_frames: AtomicU64,
    /// (time since t0 [s], qpc-timestamp position minus received position [ms])
    pub diffs: Mutex<Vec<(f32, f32)>>,
    pub error: Mutex<Option<String>>,
    pub note: Mutex<String>,
    pub first_pkt_s: Mutex<Option<f64>>,
}

pub struct Session {
    pub t0: u64,
    pub tracks: Mutex<HashMap<String, Arc<Timeline>>>,
    pub master: Timeline,
    pub streams: Mutex<Vec<Arc<SrcStats>>>,
    pub events: Mutex<Vec<String>>,
}

impl Session {
    pub fn new(t0: u64) -> Self {
        Self {
            t0,
            tracks: Default::default(),
            master: Timeline::default(),
            streams: Default::default(),
            events: Default::default(),
        }
    }
    pub fn now_s(&self) -> f64 {
        (qpc_100ns() as f64 - self.t0 as f64) / 1e7
    }
    pub fn track(&self, name: &str) -> Arc<Timeline> {
        self.tracks
            .lock()
            .unwrap()
            .entry(name.to_string())
            .or_default()
            .clone()
    }
    pub fn log(&self, msg: String) {
        let line = format!("[t={:6.2}s] {msg}", self.now_s());
        println!("{line}");
        self.events.lock().unwrap().push(line);
    }
    pub fn report_streams(&self) {
        println!(
            "\n== streams / drift (diff = qpc-timestamp position minus received-frame position, ms)"
        );
        let streams = self.streams.lock().unwrap();
        let mut finals = Vec::new();
        for s in streams.iter() {
            let d = s.diffs.lock().unwrap();
            let small: Vec<(f32, f32)> =
                d.iter().copied().filter(|(_, v)| v.abs() < 20.0).collect();
            let (mn, mx) = small.iter().fold((f32::MAX, f32::MIN), |(a, b), (_, v)| {
                (a.min(*v), b.max(*v))
            });
            let avg = |sl: &[(f32, f32)]| {
                sl.iter().map(|x| x.1 as f64).sum::<f64>() / sl.len().max(1) as f64
            };
            let n = small.len();
            let (first, last) = if n >= 20 {
                (avg(&small[..10]), avg(&small[n - 10..]))
            } else {
                (0.0, 0.0)
            };
            let span = if n >= 20 {
                (small[n - 1].0 - small[0].0) as f64
            } else {
                1.0
            };
            let ppm = (last - first) / 1000.0 / span * 1e6;
            if n >= 20 {
                finals.push(last);
            }
            println!(
                "{:<9} {:<18} t={:6.2}(1st pkt {})..{:>6} frames={:>8} ({:.1}s) gaps={} gap_frames={} diff[ms] min={:.2} max={:.2} first={:.2} last={:.2} slope={:.1} ppm {} {}",
                s.track,
                s.label,
                *s.started_s.lock().unwrap(),
                s.first_pkt_s
                    .lock()
                    .unwrap()
                    .map(|e| format!("{e:.2}"))
                    .unwrap_or("-".into()),
                s.ended_s
                    .lock()
                    .unwrap()
                    .map(|e| format!("{e:.2}"))
                    .unwrap_or("end".into()),
                s.frames.load(Relaxed),
                s.frames.load(Relaxed) as f64 / SR as f64,
                s.gaps.load(Relaxed),
                s.gap_frames.load(Relaxed),
                if n > 0 { mn } else { 0.0 },
                if n > 0 { mx } else { 0.0 },
                first,
                last,
                ppm,
                s.note.lock().unwrap(),
                s.error
                    .lock()
                    .unwrap()
                    .as_deref()
                    .map(|e| format!("ERR:{e}"))
                    .unwrap_or_default()
            );
        }
        if finals.len() > 1 {
            let mx = finals.iter().cloned().fold(f64::MIN, f64::max);
            let mn = finals.iter().cloned().fold(f64::MAX, f64::min);
            println!(
                "inter-stream offset spread at end (long-running streams): {:.2} ms",
                mx - mn
            );
        }
    }
}

pub enum Kind {
    Process { pid: u32, include_tree: bool },
    Mic,
}

pub struct Handle {
    pub stop: Arc<AtomicBool>,
    pub done: Arc<AtomicBool>,
    pub join: Option<JoinHandle<()>>,
}

pub fn spawn_capture(kind: Kind, track: &str, label: String, session: Arc<Session>) -> Handle {
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let stats = Arc::new(SrcStats {
        label,
        track: track.to_string(),
        ..Default::default()
    });
    *stats.started_s.lock().unwrap() = session.now_s();
    session.streams.lock().unwrap().push(stats.clone());
    let (s2, d2, track) = (stop.clone(), done.clone(), track.to_string());
    let join = std::thread::spawn(move || {
        let r = capture_loop(&kind, &track, &session, &stats, &s2);
        if let Err(e) = r {
            *stats.error.lock().unwrap() = Some(format!("{e}"));
        }
        *stats.ended_s.lock().unwrap() = Some(session.now_s());
        d2.store(true, Relaxed);
    });
    Handle {
        stop,
        done,
        join: Some(join),
    }
}

fn capture_loop(
    kind: &Kind,
    track: &str,
    session: &Session,
    stats: &SrcStats,
    stop: &AtomicBool,
) -> anyhow::Result<()> {
    let _ = initialize_mta().ok();
    // Process loopback: GetMixFormat unsupported -> ask for 48 kHz stereo f32 with AUTOCONVERTPCM.
    let (mut client, channels, mic) = match kind {
        Kind::Process { pid, include_tree } => (
            AudioClient::new_application_loopback_client(*pid, *include_tree)?,
            2usize,
            false,
        ),
        Kind::Mic => {
            let dev = DeviceEnumerator::new()?.get_default_device(Direction::Capture)?;
            let c = dev.get_iaudioclient()?;
            let native = c.get_mixformat()?.get_nchannels() as usize;
            *stats.note.lock().unwrap() = format!(
                "[mic '{}' native {} ch]",
                dev.get_friendlyname().unwrap_or_default(),
                native
            );
            (c, if native == 1 { 1 } else { 2 }, true)
        }
    };
    let fmt = WaveFormat::new(32, 32, SampleType::Float, SR as usize, channels, None);
    let block = fmt.get_blockalign() as usize;
    let period = if mic {
        client.get_device_period()?.0
    } else {
        0
    };
    client.initialize_client(
        &fmt,
        Direction::Capture,
        StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: period,
        },
        None,
    )?;
    let ev = client.set_get_eventhandle()?;
    let cap = client.get_audiocaptureclient()?;
    client.start_stream()?;

    let tl = session.track(track);
    let mut buf = vec![0u8; block * 48_000];
    let mut cum_pos: Option<u64> = None; // frame index (since t0) of the next expected frame
    while !stop.load(Relaxed) {
        let _ = ev.wait_for_event(50); // timeout is normal for silent process streams
        loop {
            let n = cap.get_next_packet_size()?.unwrap_or(0) as usize;
            if n == 0 {
                break;
            }
            if buf.len() < n * block {
                buf.resize(n * block, 0);
            }
            let (frames, info) = cap.read_from_device(&mut buf[..n * block])?;
            if frames == 0 {
                continue;
            }
            // timestamp -> frame index since t0 (can be negative for the very first packet)
            let ts_pos = (info.timestamp as i128 - session.t0 as i128) * SR as i128 / 10_000_000;
            let mut stereo: Vec<f32> = Vec::with_capacity(frames as usize * 2);
            for fr in buf[..frames as usize * block].chunks_exact(block) {
                let l = f32::from_le_bytes(fr[0..4].try_into().unwrap());
                if channels == 2 {
                    let r = f32::from_le_bytes(fr[4..8].try_into().unwrap());
                    if mic {
                        let m = (l + r) * 0.5; // centre: average L/R, duplicate
                        stereo.extend([m, m]);
                    } else {
                        stereo.extend([l, r]);
                    }
                } else {
                    stereo.extend([l, l]);
                }
            }
            let mut start = match cum_pos {
                None => ts_pos,
                Some(c) => {
                    if info.flags.timestamp_error {
                        c as i128
                    } else {
                        let diff = ts_pos - c as i128;
                        let ms = diff as f32 * 1000.0 / SR as f32;
                        stats
                            .diffs
                            .lock()
                            .unwrap()
                            .push((session.now_s() as f32, ms));
                        if diff.abs() > (SR as i128 / 50) {
                            // > 20 ms: gap (silence implicit, timeline is zero-initialised) or overlap
                            stats.gaps.fetch_add(1, Relaxed);
                            if diff > 0 {
                                stats.gap_frames.fetch_add(diff as u64, Relaxed);
                            }
                            ts_pos
                        } else {
                            c as i128
                        } // small jitter: stay contiguous
                    }
                }
            };
            let mut data: &[f32] = &stereo;
            if start < 0 {
                let skip = (-start) as usize;
                if skip * 2 >= data.len() {
                    cum_pos = Some(0);
                    continue;
                }
                data = &data[skip * 2..];
                start = 0;
            }
            stats
                .first_pkt_s
                .lock()
                .unwrap()
                .get_or_insert_with(|| session.now_s());
            tl.add_at(start as u64, data);
            session.master.add_at(start as u64, data);
            stats.frames.fetch_add(frames as u64, Relaxed);
            cum_pos = Some(start as u64 + (data.len() / 2) as u64);
        }
    }
    client.stop_stream()?;
    Ok(())
}

// ---- session notifications ----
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

/// PIDs of all (non-expired, non-system) sessions on the default render endpoint.
fn session_pids(mgr: &IAudioSessionManager2) -> windows::core::Result<HashSet<u32>> {
    let mut out = HashSet::new();
    unsafe {
        let en = mgr.GetSessionEnumerator()?;
        for i in 0..en.GetCount()? {
            let c = en.GetSession(i)?;
            let c2: IAudioSessionControl2 = c.cast()?;
            if c2.IsSystemSoundsSession().0 == 0 {
                // S_OK == system sounds (S_FALSE otherwise)
                continue;
            }
            if c.GetState()? == AudioSessionStateExpired {
                continue;
            }
            let pid = c2.GetProcessId()?;
            if pid != 0 {
                out.insert(pid);
            }
        }
    }
    Ok(out)
}

pub struct Manager {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Manager {
    pub fn start(cfg: Arc<Mutex<Config>>, session: Arc<Session>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let join = std::thread::spawn(move || {
            if let Err(e) = manager_loop(cfg, session.clone(), s2) {
                session.log(format!("manager error: {e}"));
            }
        });
        Self {
            stop,
            join: Some(join),
        }
    }
    pub fn stop(mut self) {
        self.stop.store(true, Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub static SCAN_US: AtomicU64 = AtomicU64::new(0);
pub static SCAN_N: AtomicU64 = AtomicU64::new(0);
type Key = (String, u32, bool); // (track, pid, include_tree)

fn manager_loop(
    cfg: Arc<Mutex<Config>>,
    session: Arc<Session>,
    stop: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let _ = initialize_mta().ok();
    let dirty = Arc::new(AtomicBool::new(true));
    let mgr: IAudioSessionManager2 = unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)?
    };
    let notif: IAudioSessionNotification = SessNotify {
        dirty: dirty.clone(),
    }
    .into();
    unsafe { mgr.RegisterSessionNotification(&notif)? };

    // mic is always captured
    let mic = spawn_capture(Kind::Mic, "mic", "default capture".into(), session.clone());
    let mut live: HashMap<Key, Handle> = HashMap::new();
    let mut last_scan = std::time::Instant::now() - Duration::from_secs(10);
    let mut dead: HashSet<Key> = HashSet::new();

    while !stop.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
        // rescan on new-session notification or every 500 ms (catches disappearing sessions / exiting apps)
        if !dirty.swap(false, Relaxed) && last_scan.elapsed() < Duration::from_millis(500) {
            continue;
        }
        last_scan = std::time::Instant::now();
        let scan_t = std::time::Instant::now();

        let procs = proc::snapshot();
        let (tracks, rest_mode) = {
            let c = cfg.lock().unwrap();
            (c.tracks.clone(), c.rest_mode)
        };
        let mut want: HashMap<Key, String> = HashMap::new();
        let mut covered: HashSet<u32> = HashSet::new();
        let mut mapped_roots = Vec::new();
        for t in &tracks {
            let mut roots = proc::roots_for_exes(&procs, &t.exes);
            roots.extend(t.pids.iter().copied().filter(|p| proc::alive(&procs, *p)));
            for r in roots {
                covered.extend(proc::tree(&procs, r));
                want.insert(
                    (t.name.clone(), r, true),
                    format!("{} pid {r} (tree)", t.name),
                );
                mapped_roots.push(r);
            }
        }
        match rest_mode {
            RestMode::Include => {
                // INCLUDE always captures a process *tree* (no single-process include exists), so:
                // 1) skip candidates whose tree contains a mapped root (would leak the mapped app into Rest),
                // 2) of the rest keep only top-most PIDs (a descendant is already inside its ancestor's tree).
                let me = std::process::id();
                let cand: HashSet<u32> = session_pids(&mgr)?
                    .into_iter()
                    .filter(|p| *p != me && !covered.contains(p) && proc::alive(&procs, *p))
                    .filter(|p| {
                        let t = proc::tree(&procs, *p);
                        !mapped_roots.iter().any(|r| t.contains(r))
                    })
                    .collect();
                for &pid in &cand {
                    let has_cand_ancestor = cand
                        .iter()
                        .any(|a| *a != pid && proc::tree(&procs, *a).contains(&pid));
                    if !has_cand_ancestor {
                        let exe = procs
                            .iter()
                            .find(|p| p.pid == pid)
                            .map(|p| p.exe.clone())
                            .unwrap_or_default();
                        want.insert(("rest".into(), pid, true), format!("{exe} pid {pid}"));
                    }
                }
            }
            RestMode::Exclude => {
                // exactly one mapped app supported: EXCLUDE its tree (include_tree=false => exclude mode)
                if mapped_roots.len() == 1 {
                    want.insert(
                        ("rest".into(), mapped_roots[0], false),
                        format!("EXCLUDE tree of pid {}", mapped_roots[0]),
                    );
                }
            }
        }
        dead.retain(|k| want.contains_key(k));
        SCAN_US.fetch_add(scan_t.elapsed().as_micros() as u64, Relaxed);
        SCAN_N.fetch_add(1, Relaxed);
        // stop sources that are no longer wanted or have finished
        let gone: Vec<Key> = live
            .iter()
            .filter(|(k, h)| !want.contains_key(*k) || h.done.load(Relaxed))
            .map(|(k, _)| k.clone())
            .collect();
        for k in gone {
            if let Some(mut h) = live.remove(&k) {
                if h.done.load(Relaxed) {
                    dead.insert(k.clone());
                }
                h.stop.store(true, Relaxed);
                session.log(format!(
                    "source removed: {} pid {} (tree={})",
                    k.0, k.1, k.2
                ));
                if let Some(j) = h.join.take() {
                    let _ = j.join();
                }
            }
        }
        for (k, label) in want {
            if !live.contains_key(&k) && !dead.contains(&k) {
                session.log(format!("source added: {} {label}", k.0));
                let kind = Kind::Process {
                    pid: k.1,
                    include_tree: k.2,
                };
                live.insert(k.clone(), spawn_capture(kind, &k.0, label, session.clone()));
            }
        }
    }
    for (_, mut h) in live.drain() {
        h.stop.store(true, Relaxed);
        if let Some(j) = h.join.take() {
            let _ = j.join();
        }
    }
    let mut mic = mic;
    mic.stop.store(true, Relaxed);
    if let Some(j) = mic.join.take() {
        let _ = j.join();
    }
    unsafe {
        let _ = mgr.UnregisterSessionNotification(&notif);
    }
    Ok(())
}
