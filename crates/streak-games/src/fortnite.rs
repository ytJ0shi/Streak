//! Fortnite match state from `FortniteGame.log` (read-only file tail; never touches the game process).
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use streak_core::clip_policy::EventKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FortniteLogEvent {
    MatchStarted,
    Died,
    Victory,
    MatchEnded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FortnitePhase {
    #[default]
    Idle,
    Alive,
    Dead,
    /// Won the match (Victory Royale); no `Died` follows.
    Won,
}

const PHASE_MARK: &str = "HandleGamePhaseChanged.";
const NEW_PHASE: &str = "NewPhase = EAthenaGamePhase::";
const STATE_CHANGED: &str = "LogPlayerKills: HandlePlayerStateChanged : ";
const VIEW_CHANGED: &str = "LogPlayerKills: HandleViewModelChanged : ";

const ROUND_WON: &str = "ClientNotifyRoundWon";
const VICTORY_CROWN: &str = "ClientApplyItemAbilitySet - [AS_VictoryCrown";
const RICH_TEXT: &str = "RichText=[";

/// Players left from a presence line like `RichText=[Battle Royale ... Solo – 1 übrig]`
/// (localized; the last integer in the text). Only for Battle Royale texts.
fn presence_players_left(line: &str) -> Option<u32> {
    let i = line.find(RICH_TEXT)? + RICH_TEXT.len();
    let text = &line[i..];
    let text = &text[..text.find(']')?];
    if !text.starts_with("Battle Royale") {
        return None;
    }
    let end = text.rfind(|c: char| c.is_ascii_digit())? + 1;
    let start = text[..end]
        .rfind(|c: char| !c.is_ascii_digit())
        .map_or(0, |k| k + 1);
    text[start..end].parse().ok()
}

/// Pure line-by-line state machine.
#[derive(Debug, Default)]
pub struct FortniteLogParser {
    phase: FortnitePhase,
    local: Option<String>,
}

impl FortniteLogParser {
    pub fn phase(&self) -> FortnitePhase {
        self.phase
    }

    pub fn local_player(&self) -> Option<&str> {
        self.local.as_deref()
    }

    pub fn feed_line(&mut self, line: &str) -> Option<FortniteLogEvent> {
        if let Some(i) = line.find(PHASE_MARK) {
            let rest = &line[i..];
            let j = rest.find(NEW_PHASE)? + NEW_PHASE.len();
            let name = rest[j..].split_whitespace().next()?;
            return match name {
                "Setup" | "Warmup" => {
                    // New match loading: forget the old local player, wait for the next one.
                    self.phase = FortnitePhase::Idle;
                    self.local = None;
                    None
                }
                "Aircraft" | "SafeZones" if self.phase == FortnitePhase::Idle => {
                    self.phase = FortnitePhase::Alive;
                    Some(FortniteLogEvent::MatchStarted)
                }
                _ => None,
            };
        }
        if let Some(i) = line.find(VIEW_CHANGED) {
            let n = line[i + VIEW_CHANGED.len()..].trim();
            if self.local.is_none() && !n.is_empty() {
                self.local = Some(n.to_string());
            }
            return None;
        }
        if let Some(i) = line.find(STATE_CHANGED) {
            let n = line[i + STATE_CHANGED.len()..].trim();
            if n.is_empty() {
                return None;
            }
            match &self.local {
                None => self.local = Some(n.to_string()),
                Some(l) if l != n && self.phase == FortnitePhase::Alive => {
                    self.phase = FortnitePhase::Dead;
                    return Some(FortniteLogEvent::Died);
                }
                _ => {}
            }
            return None;
        }
        if self.phase == FortnitePhase::Alive
            && (line.contains(ROUND_WON)
                || line.contains(VICTORY_CROWN)
                || presence_players_left(line) == Some(1))
        {
            self.phase = FortnitePhase::Won;
            return Some(FortniteLogEvent::Victory);
        }
        if line.contains("LogDemo: StopDemo") && self.phase != FortnitePhase::Idle {
            self.phase = FortnitePhase::Idle;
            self.local = None;
            return Some(FortniteLogEvent::MatchEnded);
        }
        None
    }
}

/// `%LOCALAPPDATA%\FortniteGame\Saved\Logs\FortniteGame.log`
pub fn default_log_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join(r"FortniteGame\Saved\Logs\FortniteGame.log"))
}

/// Opens with full sharing (read/write/delete) so Fortnite is never blocked.
fn open_shared(path: &std::path::Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x7)
        .open(path)
}

fn created(m: &std::fs::Metadata) -> Option<std::time::SystemTime> {
    m.created().ok()
}

const MAX_PENDING: usize = 1 << 20;

/// Follows a growing file: yields complete new lines, handles recreation/truncation/missing file.
pub struct LogFollower {
    path: PathBuf,
    file: Option<File>,
    pos: u64,
    created: Option<std::time::SystemTime>,
    pending: Vec<u8>,
    first: bool,
    replay: bool,
}

impl LogFollower {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            pos: 0,
            created: None,
            pending: Vec::new(),
            first: true,
            replay: false,
        }
    }

    /// Also replay the existing file contents on the first open (reported with `history = true`).
    pub fn replay_history(mut self) -> Self {
        self.replay = true;
        self
    }

    /// Returns newly completed lines since the last poll.
    pub fn poll(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        self.poll_with(|l, _| out.push(l.to_string()));
        out
    }

    /// Streams newly completed lines to `f(line, history)` in bounded chunks.
    pub fn poll_with(&mut self, mut f: impl FnMut(&str, bool)) {
        let first = std::mem::replace(&mut self.first, false);
        let Ok(meta) = std::fs::metadata(&self.path) else {
            self.file = None;
            return;
        };
        let len = meta.len();
        let cr = created(&meta);
        let replaced = self.file.is_some() && (cr != self.created || len < self.pos);
        let mut history = false;
        if self.file.is_none() || replaced {
            let Ok(file) = open_shared(&self.path) else {
                self.file = None;
                return;
            };
            self.file = Some(file);
            self.created = cr;
            self.pending.clear();
            // Only the file present at startup is history; later files are new launches.
            history = first && self.replay;
            self.pos = if first && !self.replay { len } else { 0 };
            if let Some(file) = self.file.as_mut() {
                let _ = file.seek(SeekFrom::Start(self.pos));
            }
            if first && !self.replay {
                return;
            }
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    tracing::debug!("fortnite log read: {e}");
                    self.file = None;
                    return;
                }
            };
            self.pos += n as u64;
            self.pending.extend_from_slice(&buf[..n]);
            let mut start = 0;
            while let Some(i) = self.pending[start..].iter().position(|&b| b == b'\n') {
                let end = start + i;
                f(
                    String::from_utf8_lossy(&self.pending[start..end]).trim_end(),
                    history,
                );
                start = end + 1;
            }
            self.pending.drain(..start);
            if self.pending.len() > MAX_PENDING {
                self.pending.clear();
            }
        }
    }
}

pub struct FortniteLogTailer {
    stop: Arc<AtomicBool>,
    hud: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FortniteLogTailer {
    /// `path = None` uses the default Fortnite log location.
    pub fn start(
        path: Option<PathBuf>,
        sink: impl Fn(FortniteLogEvent) + Send + 'static,
    ) -> std::io::Result<Self> {
        let path = path.or_else(default_log_path).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "LOCALAPPDATA not set")
        })?;
        let stop = Arc::new(AtomicBool::new(false));
        let hud = Arc::new(AtomicBool::new(false));
        let (s, h) = (stop.clone(), hud.clone());
        let thread = std::thread::Builder::new()
            .name("streak-fortnite-log".into())
            .spawn(move || {
                tracing::info!("fortnite log tail: {}", path.display());
                let mut follower = LogFollower::new(path).replay_history();
                let mut parser = FortniteLogParser::default();
                while !s.load(Ordering::Relaxed) {
                    follower.poll_with(|line, history| {
                        let ev = parser.feed_line(line);
                        h.store(parser.phase() == FortnitePhase::Alive, Ordering::Relaxed);
                        if let (Some(ev), false) = (ev, history) {
                            tracing::info!(?ev, "fortnite log event");
                            sink(ev);
                        }
                    });
                    std::thread::sleep(Duration::from_millis(250));
                }
            })?;
        Ok(Self {
            stop,
            hud,
            thread: Some(thread),
        })
    }

    /// True while the local player is alive in a match (gate for HUD sampling).
    pub fn hud_active(&self) -> bool {
        self.hud.load(Ordering::Relaxed)
    }

    /// Shareable flag for other threads.
    pub fn hud_flag(&self) -> Arc<AtomicBool> {
        self.hud.clone()
    }
}

impl Drop for FortniteLogTailer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Kills within this window of the previous kill continue a multikill streak.
pub const MULTIKILL_WINDOW_US: i64 = 10_000_000;

/// Turns HUD kill counts into events: one `Kill` per kill, plus `Multikill(n)` for every kill that
/// makes a streak of `n >= 2` (kills at most [`MULTIKILL_WINDOW_US`] apart). Mirrors CS2, where each
/// kill number past the threshold gets its own `Multikill(n)` marker next to the `Kill`.
#[derive(Debug, Default)]
pub struct FortniteKillTracker {
    last_ts: Option<i64>,
    streak: u32,
}

impl FortniteKillTracker {
    pub fn on_kills(&mut self, count: u32, ts_us: i64) -> Vec<EventKind> {
        let mut out = Vec::new();
        for _ in 0..count {
            self.streak = match self.last_ts {
                Some(t) if ts_us - t <= MULTIKILL_WINDOW_US => self.streak + 1,
                _ => 1,
            };
            self.last_ts = Some(ts_us);
            out.push(EventKind::Kill);
            if self.streak >= 2 {
                out.push(EventKind::Multikill(self.streak));
            }
        }
        out
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn kill_tracker_streaks() {
        use EventKind::*;
        let mut t = FortniteKillTracker::default();
        assert_eq!(t.on_kills(1, 0), vec![Kill]);
        assert_eq!(t.on_kills(1, 8_000_000), vec![Kill, Multikill(2)]);
        assert_eq!(
            t.on_kills(2, 15_000_000),
            vec![Kill, Multikill(3), Kill, Multikill(4)]
        );
        assert_eq!(t.on_kills(1, 40_000_000), vec![Kill]);
        t.reset();
        assert_eq!(t.on_kills(1, 41_000_000), vec![Kill]);
    }

    const WARMUP: &str = "[2026.12.20-16.44.54:194][817]LogBattleRoyaleGamePhaseLogic: HandleGamePhaseChanged. OldPhase = EAthenaGamePhase::Setup. NewPhase = EAthenaGamePhase::Warmup";
    const VIEW: &str =
        "[2026.12.20-16.45.05:636][388]LogPlayerKills: HandleViewModelChanged : LocalPlayer.123";
    const LOCAL: &str =
        "[2026.12.20-16.45.05:962][389]LogPlayerKills: HandlePlayerStateChanged : LocalPlayer.123";
    const BUS: &str = "[2026.12.20-16.45.37:364][ 21]LogBattleRoyaleGamePhaseLogic: HandleGamePhaseChanged. OldPhase = EAthenaGamePhase::Warmup. NewPhase = EAthenaGamePhase::Aircraft";
    const SAFE: &str = "[2026.12.20-16.46.11:788][173]LogBattleRoyaleGamePhaseLogic: HandleGamePhaseChanged. OldPhase = EAthenaGamePhase::Aircraft. NewPhase = EAthenaGamePhase::SafeZones";
    const ENEMY: &str =
        "[2026.12.20-16.59.56:995][985]LogPlayerKills: HandlePlayerStateChanged : Enemy_1";
    const STOP: &str =
        "[2026.12.20-16.59.58:268][ 43]LogDemo: StopDemo: Demo  stopped at frame 53798";

    const CROWN: &str = "[2026.12.20-18.41.01:830][975]LogFort: FortPlayerController::ClientApplyItemAbilitySet - [AS_VictoryCrown_BrightCalm] for Player [LocalPlayer.123] Account [abc]";
    const ROUND_WON_LINE: &str = "[2026.12.20-18.41.01:833][975]LogBrightCalm: [3a5b] ClientNotifyRoundWon: round-won received on client; x";
    const PRES_1: &str = "[2026.12.20-18.41.02:752][ 10]LogEOSSDK: LogEOSPresence: Updating Presence to [Online]. Status=[x] RichText=[Battle Royale Build Unranked Solo – 1 übrig]";
    const PRES_5: &str = "[2026.12.20-18.40.02:752][ 10]LogEOSSDK: LogEOSPresence: Updating Presence to [Online]. RichText=[Battle Royale Build Unranked Solo – 5 übrig]";
    const PRES_LOBBY_1: &str = "[2026.12.20-18.40.02:752][ 10]LogEOSSDK: RichText=[Lobby Solo 1]";

    fn run(lines: &[&str]) -> (Vec<FortniteLogEvent>, FortniteLogParser) {
        let mut p = FortniteLogParser::default();
        let ev = lines.iter().filter_map(|l| p.feed_line(l)).collect();
        (ev, p)
    }

    #[test]
    fn full_match() {
        use FortniteLogEvent::*;
        let (ev, p) = run(&[WARMUP, VIEW, LOCAL, BUS, SAFE, ENEMY, ENEMY, STOP]);
        assert_eq!(ev, vec![MatchStarted, Died, MatchEnded]);
        assert_eq!(p.phase(), FortnitePhase::Idle);
    }

    #[test]
    fn phases_and_no_dup_death() {
        let (_, p) = run(&[WARMUP, VIEW, LOCAL, BUS]);
        assert_eq!(p.phase(), FortnitePhase::Alive);
        assert_eq!(p.local_player(), Some("LocalPlayer.123"));
        let (ev, p) = run(&[WARMUP, VIEW, LOCAL, LOCAL, BUS, SAFE, ENEMY, ENEMY]);
        assert_eq!(ev.len(), 2);
        assert_eq!(p.phase(), FortnitePhase::Dead);
    }

    #[test]
    fn victory_once_and_no_death_after() {
        use FortniteLogEvent::*;
        for first in [CROWN, ROUND_WON_LINE, PRES_1] {
            let (ev, p) = run(&[
                WARMUP, VIEW, LOCAL, BUS, SAFE, PRES_5, first, CROWN, ROUND_WON_LINE, PRES_1,
                ENEMY,
            ]);
            assert_eq!(ev, vec![MatchStarted, Victory]);
            assert_eq!(p.phase(), FortnitePhase::Won);
            let (ev, _) = run(&[WARMUP, VIEW, LOCAL, BUS, first, ENEMY, STOP]);
            assert_eq!(ev, vec![MatchStarted, Victory, MatchEnded]);
        }
    }

    #[test]
    fn no_victory_on_loss_or_outside_match() {
        use FortniteLogEvent::*;
        let (ev, _) = run(&[WARMUP, VIEW, LOCAL, BUS, PRES_5, PRES_LOBBY_1, ENEMY, STOP]);
        assert_eq!(ev, vec![MatchStarted, Died, MatchEnded]);
        let (ev, _) = run(&[PRES_1, CROWN, ROUND_WON_LINE]);
        assert!(ev.is_empty());
        // after death no victory either
        let (ev, _) = run(&[WARMUP, VIEW, LOCAL, BUS, ENEMY, PRES_1]);
        assert_eq!(ev, vec![MatchStarted, Died]);
    }

    #[test]
    fn presence_parsing() {
        assert_eq!(presence_players_left(PRES_1), Some(1));
        assert_eq!(presence_players_left(PRES_5), Some(5));
        assert_eq!(presence_players_left(PRES_LOBBY_1), None);
        assert_eq!(presence_players_left("RichText=[Battle Royale Solo]"), None);
    }

    #[test]
    fn no_death_before_start() {
        let (ev, _) = run(&[WARMUP, VIEW, LOCAL, ENEMY]);
        assert!(ev.is_empty());
    }

    #[test]
    fn new_match_after_end() {
        use FortniteLogEvent::*;
        let (ev, _) = run(&[
            WARMUP, VIEW, LOCAL, BUS, STOP, WARMUP, VIEW, LOCAL, BUS, ENEMY,
        ]);
        assert_eq!(ev, vec![MatchStarted, MatchEnded, MatchStarted, Died]);
    }

    #[test]
    fn new_match_without_stop_demo() {
        use FortniteLogEvent::*;
        let (ev, _) = run(&[WARMUP, VIEW, LOCAL, BUS, ENEMY, WARMUP, VIEW, LOCAL, BUS]);
        assert_eq!(ev, vec![MatchStarted, Died, MatchStarted]);
    }

    #[test]
    fn follower_tail_truncate_partial() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("FortniteGame.log");
        std::fs::write(&path, "old line\n").unwrap();
        let mut f = LogFollower::new(path.clone());
        assert!(f.poll().is_empty()); // history skipped
        let mut w = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        w.write_all(b"one\ntw").unwrap();
        assert_eq!(f.poll(), vec!["one"]);
        w.write_all(b"o\n").unwrap();
        assert_eq!(f.poll(), vec!["two"]);
        drop(w);
        // truncate/rewrite shorter: restart from beginning
        std::fs::write(&path, "x\n").unwrap();
        assert_eq!(f.poll(), vec!["x"]);
        // delete, then recreate: read from start
        std::fs::remove_file(&path).unwrap();
        assert!(f.poll().is_empty());
        std::fs::write(&path, "new1\nnew2\n").unwrap();
        assert_eq!(f.poll(), vec!["new1", "new2"]);
    }

    #[test]
    fn tailer_emits_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("FortniteGame.log");
        std::fs::write(&path, "").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = FortniteLogTailer::start(Some(path.clone()), move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(400));
        let body = [WARMUP, VIEW, LOCAL, BUS].join("\n") + "\n";
        std::fs::write(&path, body).unwrap();
        let e = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(e, FortniteLogEvent::MatchStarted);
        assert!(t.hud_active());
    }

    #[test]
    fn tailer_replays_history_silently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("FortniteGame.log");
        std::fs::write(&path, [WARMUP, VIEW, LOCAL, BUS].join("\n") + "\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = FortniteLogTailer::start(Some(path.clone()), move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(600));
        assert!(t.hud_active());
        assert!(rx.try_recv().is_err());
        let mut w = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        w.write_all(format!("{ENEMY}\n").as_bytes()).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            FortniteLogEvent::Died
        );
        assert!(!t.hud_active());
    }
}
