//! Pure clip policy: turns game events into markers and auto-clip requests. No threads, no clock.

use crate::config::{EventAction, GameEventsConfig};

const US: i64 = 1_000_000;

/// Kind of game event (game independent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Kill,
    Headshot,
    /// 3 or 4 kills in one round.
    Multikill(u32),
    Ace,
    Death,
    /// Won the match (Battle Royale).
    Victory,
}

/// A recorded event on the QPC timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    pub kind: EventKind,
    pub ts_us: i64,
    /// Weapon id of a kill or headshot, e.g. `ak47`.
    pub weapon: Option<String>,
}

/// A finished auto clip request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoClip {
    pub start_us: i64,
    pub end_us: i64,
    pub events: Vec<Marker>,
}

struct Pending {
    start_us: i64,
    last_ts: i64,
    deadline: i64,
    events: Vec<Marker>,
}

pub struct ClipPolicy {
    cfg: GameEventsConfig,
    markers: Vec<Marker>,
    pending: Option<Pending>,
    /// Markers older than newest - retention are pruned.
    retention_us: i64,
}

impl ClipPolicy {
    /// `buffer_seconds` is the replay buffer length; markers are kept at least that long.
    pub fn new(cfg: GameEventsConfig, buffer_seconds: u32) -> Self {
        Self {
            cfg,
            markers: Vec::new(),
            pending: None,
            retention_us: i64::from(buffer_seconds.max(1)) * US,
        }
    }

    fn action(&self, kind: EventKind) -> EventAction {
        match kind {
            EventKind::Kill => self.cfg.kill,
            EventKind::Headshot => self.cfg.headshot,
            EventKind::Multikill(_) => self.cfg.multikill,
            EventKind::Ace => self.cfg.ace,
            EventKind::Death => self.cfg.death,
            EventKind::Victory => self.cfg.victory,
        }
    }

    pub fn on_event(&mut self, kind: EventKind, ts_us: i64, weapon: Option<String>) {
        if !self.cfg.enabled {
            return;
        }
        let action = self.action(kind);
        if action == EventAction::Off {
            return;
        }
        let m = Marker {
            kind,
            ts_us,
            weapon,
        };
        self.markers.push(m.clone());
        let cutoff = ts_us - self.retention_us;
        self.markers.retain(|x| x.ts_us >= cutoff);
        if action != EventAction::AutoSave {
            return;
        }
        let post = i64::from(self.cfg.post_seconds) * US;
        let merge = i64::from(self.cfg.merge_seconds) * US;
        let deadline = ts_us + post.max(merge);
        match &mut self.pending {
            Some(p) => {
                p.last_ts = p.last_ts.max(ts_us);
                p.deadline = p.deadline.max(deadline);
                p.events.push(m);
            }
            None => {
                self.pending = Some(Pending {
                    start_us: ts_us - i64::from(self.cfg.pre_seconds) * US,
                    last_ts: ts_us,
                    deadline,
                    events: vec![m],
                });
            }
        }
    }

    /// Returns the finished clip once `now_us` has reached the deadline.
    pub fn poll(&mut self, now_us: i64) -> Option<AutoClip> {
        if self.pending.as_ref()?.deadline > now_us {
            return None;
        }
        let p = self.pending.take()?;
        Some(AutoClip {
            start_us: p.start_us,
            end_us: p.last_ts + i64::from(self.cfg.post_seconds) * US,
            events: p.events,
        })
    }

    /// Markers with `start_us <= ts <= end_us`, oldest first.
    pub fn markers_in(&self, start_us: i64, end_us: i64) -> Vec<Marker> {
        self.markers
            .iter()
            .filter(|m| m.ts_us >= start_us && m.ts_us <= end_us)
            .cloned()
            .collect()
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: i64) -> i64 {
        n * US
    }
    fn policy() -> ClipPolicy {
        ClipPolicy::new(GameEventsConfig::default(), 120)
    }

    #[test]
    fn single_kill() {
        let mut p = policy();
        p.on_event(EventKind::Kill, s(100), None);
        assert!(p.poll(s(104)).is_none());
        let c = p.poll(s(105)).unwrap();
        assert_eq!(c.start_us, s(90));
        assert_eq!(c.end_us, s(105));
        assert_eq!(c.events.len(), 1);
        assert!(p.poll(s(200)).is_none());
    }

    #[test]
    fn three_kills_merge() {
        let mut p = policy();
        p.on_event(EventKind::Kill, s(100), None);
        p.on_event(EventKind::Kill, s(103), None);
        assert!(p.poll(s(106)).is_none()); // deadline extended to 108
        p.on_event(EventKind::Kill, s(107), None);
        assert!(p.poll(s(111)).is_none());
        let c = p.poll(s(112)).unwrap();
        assert_eq!(c.start_us, s(90));
        assert_eq!(c.end_us, s(112));
        assert_eq!(c.events.len(), 3);
    }

    #[test]
    fn event_after_deadline_starts_new_clip() {
        let mut p = policy();
        p.on_event(EventKind::Kill, s(100), None);
        assert!(p.poll(s(105)).is_some());
        p.on_event(EventKind::Kill, s(200), None);
        let c = p.poll(s(205)).unwrap();
        assert_eq!(c.start_us, s(190));
        assert_eq!(c.events.len(), 1);
    }

    #[test]
    fn merge_longer_than_post() {
        let cfg = GameEventsConfig {
            post_seconds: 2,
            merge_seconds: 8,
            ..Default::default()
        };
        let mut p = ClipPolicy::new(cfg, 120);
        p.on_event(EventKind::Kill, s(100), None);
        assert!(p.poll(s(107)).is_none());
        let c = p.poll(s(108)).unwrap();
        assert_eq!(c.end_us, s(102));
    }

    #[test]
    fn victory_merges_with_prior_kill() {
        let mut p = ClipPolicy::new(
            GameEventsConfig {
                victory: EventAction::AutoSave,
                ..Default::default()
            },
            120,
        );
        p.on_event(EventKind::Kill, s(100), None);
        p.on_event(EventKind::Victory, s(103), None);
        let c = p.poll(s(108)).unwrap();
        assert_eq!((c.start_us, c.end_us, c.events.len()), (s(90), s(108), 2));
    }

    #[test]
    fn marker_only_events() {
        let mut p = policy();
        p.on_event(EventKind::Death, s(50), None);
        assert!(!p.has_pending());
        assert!(p.poll(s(1000)).is_none());
        assert_eq!(p.markers_in(s(0), s(100)).len(), 1);
    }

    #[test]
    fn off_records_nothing() {
        let cfg = GameEventsConfig {
            kill: EventAction::Off,
            ..Default::default()
        };
        let mut p = ClipPolicy::new(cfg, 120);
        p.on_event(EventKind::Kill, s(10), None);
        assert!(p.markers_in(s(0), s(100)).is_empty());
        assert!(!p.has_pending());
    }

    #[test]
    fn disabled_records_nothing() {
        let cfg = GameEventsConfig {
            enabled: false,
            ..Default::default()
        };
        let mut p = ClipPolicy::new(cfg, 120);
        p.on_event(EventKind::Ace, s(10), None);
        assert!(p.markers_in(s(0), s(100)).is_empty());
    }

    #[test]
    fn markers_in_range_and_pruning() {
        let mut p = ClipPolicy::new(GameEventsConfig::default(), 60);
        p.on_event(EventKind::Death, s(10), None);
        p.on_event(EventKind::Death, s(50), None);
        assert_eq!(p.markers_in(s(0), s(100)).len(), 2);
        assert_eq!(p.markers_in(s(20), s(100)).len(), 1);
        p.on_event(EventKind::Death, s(100), None); // cutoff 40: drops the one at 10
        let all = p.markers_in(s(0), s(200));
        assert_eq!(
            all.iter().map(|m| m.ts_us).collect::<Vec<_>>(),
            [s(50), s(100)]
        );
    }

    #[test]
    fn different_weapons_in_one_clip_are_kept() {
        let mut p = policy();
        p.on_event(EventKind::Kill, s(100), Some("ak47".into()));
        p.on_event(EventKind::Kill, s(102), Some("deagle".into()));
        let c = p.poll(s(107)).unwrap();
        let weapons: Vec<_> = c.events.iter().map(|m| m.weapon.as_deref()).collect();
        assert_eq!(weapons, [Some("ak47"), Some("deagle")]);
        assert_eq!(p.markers_in(s(0), s(200)), c.events);
    }
}
