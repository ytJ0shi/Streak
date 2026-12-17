//! Pure event derivation from CS2 GSI payloads (no I/O).
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Kill,
    Headshot,
    /// 3 or 4 kills in the current round
    Multikill(u32),
    Ace,
    Death,
}

#[derive(Default)]
pub struct Tracker {
    init: bool,
    round_kills: i64,
    round_killhs: i64,
    health: i64,
    deaths: Option<i64>,
    death_credited: bool,
}

fn i(v: &Value, path: &[&str]) -> Option<i64> {
    let mut c = v;
    for p in path {
        c = c.get(p)?;
    }
    c.as_i64()
}
fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut c = v;
    for p in path {
        c = c.get(p)?;
    }
    c.as_str()
}

impl Tracker {
    /// Feed one full payload. Uses current values (the `previously`/`added`
    /// blocks only describe deltas of what we already read, so they are not needed
    /// for derivation; tracked state is authoritative).
    pub fn feed(&mut self, p: &Value) -> Vec<Event> {
        let mut out = Vec::new();
        let (Some(me), Some(who)) = (s(p, &["provider", "steamid"]), s(p, &["player", "steamid"]))
        else {
            return out;
        };
        if me != who {
            return out; // spectating / dead-cam: ignore, keep our own state
        }
        // Payload may carry player without state (e.g. menu heartbeat)
        let Some(health) = i(p, &["player", "state", "health"]) else {
            return out;
        };
        let kills = i(p, &["player", "state", "round_kills"]).unwrap_or(self.round_kills);
        let hs = i(p, &["player", "state", "round_killhs"]).unwrap_or(self.round_killhs);
        let deaths = i(p, &["player", "match_stats", "deaths"]);

        if !self.init {
            self.init = true;
            self.round_kills = kills;
            self.round_killhs = hs;
            self.health = health;
            self.deaths = deaths;
            return out;
        }

        if kills < self.round_kills {
            self.round_kills = 0; // round reset
        }
        if hs < self.round_killhs {
            self.round_killhs = 0;
        }
        for _ in self.round_kills..kills {
            out.push(Event::Kill);
        }
        for _ in self.round_killhs..hs {
            out.push(Event::Headshot);
        }
        for n in (self.round_kills + 1)..=kills {
            match n {
                3 | 4 => out.push(Event::Multikill(n as u32)),
                5 => out.push(Event::Ace),
                _ => {}
            }
        }
        self.round_kills = kills;
        self.round_killhs = hs;

        if health > 0 {
            self.death_credited = false;
        }
        if self.health > 0 && health == 0 {
            out.push(Event::Death);
            self.death_credited = true;
        }
        if let (Some(d), Some(last)) = (deaths, self.deaths)
            && d > last
        {
            if self.death_credited {
                self.death_credited = false; // already emitted via health transition
            } else {
                out.push(Event::Death);
            }
        }
        if deaths.is_some() {
            self.deaths = deaths;
        }
        self.health = health;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pl(steam: &str, health: i64, rk: i64, hs: i64, deaths: i64) -> Value {
        json!({
            "provider": {"steamid": "111"},
            "player": {"steamid": steam,
                "state": {"health": health, "round_kills": rk, "round_killhs": hs},
                "match_stats": {"kills": 0, "deaths": deaths}},
            "previously": {"player": {"state": {"round_kills": 0}}},
            "added": {"player": {"match_stats": true}}
        })
    }

    #[test]
    fn baseline_emits_nothing() {
        let mut t = Tracker::default();
        assert!(t.feed(&pl("111", 100, 2, 1, 3)).is_empty());
    }

    #[test]
    fn kill_and_headshot() {
        let mut t = Tracker::default();
        t.feed(&pl("111", 100, 0, 0, 0));
        assert_eq!(
            t.feed(&pl("111", 100, 1, 1, 0)),
            vec![Event::Kill, Event::Headshot]
        );
        assert_eq!(t.feed(&pl("111", 100, 2, 1, 0)), vec![Event::Kill]);
    }

    #[test]
    fn double_kill_in_one_payload_and_multikill_ace() {
        let mut t = Tracker::default();
        t.feed(&pl("111", 100, 0, 0, 0));
        assert_eq!(
            t.feed(&pl("111", 100, 2, 0, 0)),
            vec![Event::Kill, Event::Kill]
        );
        assert_eq!(
            t.feed(&pl("111", 100, 4, 0, 0)),
            vec![
                Event::Kill,
                Event::Kill,
                Event::Multikill(3),
                Event::Multikill(4)
            ]
        );
        assert_eq!(
            t.feed(&pl("111", 100, 5, 0, 0)),
            vec![Event::Kill, Event::Ace]
        );
    }

    #[test]
    fn spectating_ignored() {
        let mut t = Tracker::default();
        t.feed(&pl("111", 100, 0, 0, 0));
        assert!(t.feed(&pl("222", 0, 5, 3, 9)).is_empty());
        assert_eq!(t.feed(&pl("111", 100, 1, 0, 0)), vec![Event::Kill]);
    }

    #[test]
    fn round_reset() {
        let mut t = Tracker::default();
        t.feed(&pl("111", 100, 0, 0, 0));
        t.feed(&pl("111", 100, 2, 1, 0));
        assert!(t.feed(&pl("111", 100, 0, 0, 0)).is_empty());
        assert_eq!(t.feed(&pl("111", 100, 1, 0, 0)), vec![Event::Kill]);
    }

    #[test]
    fn death_once_via_health_and_deaths() {
        let mut t = Tracker::default();
        t.feed(&pl("111", 100, 0, 0, 0));
        assert_eq!(t.feed(&pl("111", 0, 0, 0, 0)), vec![Event::Death]);
        assert!(t.feed(&pl("111", 0, 0, 0, 1)).is_empty());
        // respawn, then die again with deaths increasing in same payload
        t.feed(&pl("111", 100, 0, 0, 1));
        assert_eq!(t.feed(&pl("111", 0, 0, 0, 2)), vec![Event::Death]);
    }

    #[test]
    fn death_via_deaths_counter_only() {
        let mut t = Tracker::default();
        t.feed(&pl("111", 100, 0, 0, 0));
        assert_eq!(t.feed(&pl("111", 100, 0, 0, 1)), vec![Event::Death]);
    }

    #[test]
    fn non_player_payload_ignored() {
        let mut t = Tracker::default();
        assert!(t.feed(&json!({"provider": {"steamid": "111"}})).is_empty());
    }
}
