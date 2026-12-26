//! Per-game clip policies and the Fortnite runtime (log tail + HUD reader wiring).
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use streak_capture::HudHook;
use streak_core::clip_policy::{AutoClip, ClipPolicy, EventKind, Marker};
use streak_core::config::Config;
use streak_games::{FortniteKillTracker, FortniteLogEvent, FortniteLogTailer, GameEvent};

pub const CS2: &str = "CS2";
pub const FORTNITE: &str = "Fortnite";

/// One [`ClipPolicy`] per supported game.
pub struct Policies {
    pub cs2: ClipPolicy,
    pub fortnite: ClipPolicy,
}

impl Policies {
    pub fn new(cfg: &Config) -> Self {
        Self {
            cs2: ClipPolicy::new(cfg.games.cs2.clone(), cfg.buffer_seconds),
            fortnite: ClipPolicy::new(cfg.games.fortnite.clone(), cfg.buffer_seconds),
        }
    }

    pub fn on_event(&mut self, game: &str, kind: EventKind, ts_us: i64, weapon: Option<String>) {
        match game {
            FORTNITE => self.fortnite.on_event(kind, ts_us, weapon),
            _ => self.cs2.on_event(kind, ts_us, weapon),
        }
    }

    /// Next finished auto clip of any game, with the game's name.
    pub fn poll(&mut self, now_us: i64) -> Option<(&'static str, AutoClip)> {
        if let Some(c) = self.cs2.poll(now_us) {
            return Some((CS2, c));
        }
        self.fortnite.poll(now_us).map(|c| (FORTNITE, c))
    }

    pub fn for_game(&self, game: &str) -> &ClipPolicy {
        if game == FORTNITE {
            &self.fortnite
        } else {
            &self.cs2
        }
    }

    /// Markers of all games in the range, oldest first.
    pub fn markers_in(&self, start_us: i64, end_us: i64) -> Vec<Marker> {
        let mut v = self.cs2.markers_in(start_us, end_us);
        v.extend(self.fortnite.markers_in(start_us, end_us));
        v.sort_by_key(|m| m.ts_us);
        v
    }
}

/// Shared state between the log tailer, the capture-thread HUD hook and the main loop.
pub struct FortniteCtl {
    /// Gate for the capture HUD reader (alive in a match).
    pub gate: Arc<AtomicBool>,
    pub scale_pct: Arc<AtomicU32>,
    tracker: Arc<Mutex<FortniteKillTracker>>,
    dead: Arc<AtomicBool>,
    won: Arc<AtomicBool>,
    tailer: Option<FortniteLogTailer>,
}

impl FortniteCtl {
    pub fn new(cfg: &Config) -> Self {
        Self {
            gate: Arc::new(AtomicBool::new(false)),
            scale_pct: Arc::new(AtomicU32::new(cfg.games.fortnite_hud_scale)),
            tracker: Arc::default(),
            dead: Arc::default(),
            won: Arc::default(),
            tailer: None,
        }
    }

    /// Hook handed to the capture session; kills become `GameEvent`s on `tx`.
    pub fn hook(&self, tx: Sender<GameEvent>) -> HudHook {
        let tracker = self.tracker.clone();
        HudHook {
            gate: self.gate.clone(),
            scale_pct: self.scale_pct.clone(),
            on_kills: Arc::new(move |n, ts_us| {
                let kinds = tracker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .on_kills(n, ts_us);
                for kind in kinds {
                    let _ = tx.send(GameEvent {
                        game: FORTNITE,
                        kind,
                        ts_us,
                        detail: None,
                        weapon: None,
                    });
                }
            }),
        }
    }

    /// Starts the log tailer (read-only file tail; never touches the game process).
    pub fn start(&mut self, tx: Sender<GameEvent>) {
        if self.tailer.is_some() {
            return;
        }
        let (tracker, dead, won) = (self.tracker.clone(), self.dead.clone(), self.won.clone());
        let r = FortniteLogTailer::start(None, move |ev| match ev {
            FortniteLogEvent::MatchStarted | FortniteLogEvent::MatchEnded => {
                dead.store(false, Ordering::Relaxed);
                won.store(false, Ordering::Relaxed);
                tracker.lock().unwrap_or_else(|e| e.into_inner()).reset();
            }
            FortniteLogEvent::Victory => {
                won.store(true, Ordering::Relaxed);
                let _ = tx.send(GameEvent {
                    game: FORTNITE,
                    kind: EventKind::Victory,
                    ts_us: streak_games::now_us(),
                    detail: None,
                    weapon: None,
                });
            }
            FortniteLogEvent::Died => {
                dead.store(true, Ordering::Relaxed);
                let _ = tx.send(GameEvent {
                    game: FORTNITE,
                    kind: EventKind::Death,
                    ts_us: streak_games::now_us(),
                    detail: None,
                    weapon: None,
                });
            }
        });
        match r {
            Ok(t) => self.tailer = Some(t),
            Err(e) => tracing::warn!("Fortnite log tail failed: {e}"),
        }
    }

    pub fn stop(&mut self) {
        self.tailer = None;
        self.gate.store(false, Ordering::Relaxed);
        self.dead.store(false, Ordering::Relaxed);
        self.won.store(false, Ordering::Relaxed);
    }

    /// Mirrors the tailer's alive-in-match flag into the capture gate. Call every main-loop tick.
    pub fn sync_gate(&self) {
        let on = self
            .tailer
            .as_ref()
            .is_some_and(FortniteLogTailer::hud_active);
        self.gate.store(on, Ordering::Relaxed);
    }

    /// `"off"`, `"waiting"`, `"in_match"`, `"won"` or `"dead"`.
    pub fn state(&self) -> &'static str {
        match &self.tailer {
            None => "off",
            Some(t) if t.hud_active() => "in_match",
            Some(_) if self.won.load(Ordering::Relaxed) => "won",
            Some(_) if self.dead.load(Ordering::Relaxed) => "dead",
            Some(_) => "waiting",
        }
    }
}
