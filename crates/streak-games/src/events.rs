//! Pure event derivation from CS2 GSI payloads (no I/O).
use serde_json::Value;
use std::collections::HashMap;
use streak_core::clip_policy::EventKind as Event;

#[derive(Default)]
pub struct Tracker {
    init: bool,
    round_kills: i64,
    round_killhs: i64,
    health: i64,
    deaths: Option<i64>,
    death_credited: bool,
    /// `ammo_clip` by weapon name, as of the last own payload listing weapons.
    ammo: HashMap<String, i64>,
}

/// Short weapon id (`weapon_ak47` -> `ak47`, any knife -> `knife`). `None` unless it is safe
/// to write into the sidecar JSON unescaped.
pub fn weapon_id(name: &str) -> Option<String> {
    let id = name.strip_prefix("weapon_").unwrap_or(name);
    let id = if id.starts_with("knife") || id == "bayonet" {
        "knife"
    } else {
        id
    };
    let valid = (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    valid.then(|| id.to_string())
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
    /// Weapon behind a kill in this payload, then remembers its ammo counts. The single weapon
    /// that lost ammo wins (the player may already have switched), else the one in hand.
    fn weapon(&mut self, p: &Value) -> Option<String> {
        let weapons = p.get("player")?.get("weapons")?.as_object()?;
        let mut fired = Vec::new();
        let mut held = None;
        let mut ammo = HashMap::new();
        for w in weapons.values() {
            let Some(name) = s(w, &["name"]) else {
                continue;
            };
            if let Some(clip) = i(w, &["ammo_clip"]) {
                if self.ammo.get(name).is_some_and(|&prev| clip < prev) {
                    fired.push(name);
                }
                ammo.insert(name.to_string(), clip);
            }
            if matches!(s(w, &["state"]), Some("active" | "reloading")) {
                held = Some(name);
            }
        }
        self.ammo = ammo;
        match fired[..] {
            [one] => weapon_id(one),
            _ => held.and_then(weapon_id),
        }
    }

    /// Feed one full payload. Uses current values (the `previously`/`added`
    /// blocks only describe deltas of what we already read, so they are not needed
    /// for derivation; tracked state is authoritative).
    /// Kill and headshot events carry the weapon id if known.
    pub fn feed(&mut self, p: &Value) -> Vec<(Event, Option<String>)> {
        let mut out = Vec::new();
        let (Some(me), Some(who)) = (s(p, &["provider", "steamid"]), s(p, &["player", "steamid"]))
        else {
            return out;
        };
        if me != who {
            return out; // spectating / dead-cam: ignore, keep our own state
        }
        let weapon = self.weapon(p);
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
            out.push((Event::Kill, weapon.clone()));
        }
        for _ in self.round_killhs..hs {
            out.push((Event::Headshot, weapon.clone()));
        }
        for n in (self.round_kills + 1)..=kills {
            match n {
                3 | 4 => out.push((Event::Multikill(n as u32), None)),
                5 => out.push((Event::Ace, None)),
                _ => {}
            }
        }
        self.round_kills = kills;
        self.round_killhs = hs;

        if health > 0 {
            self.death_credited = false;
        }
        if self.health > 0 && health == 0 {
            out.push((Event::Death, None));
            self.death_credited = true;
        }
        if let (Some(d), Some(last)) = (deaths, self.deaths)
            && d > last
        {
            if self.death_credited {
                self.death_credited = false; // already emitted via health transition
            } else {
                out.push((Event::Death, None));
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

    fn kinds(t: &mut Tracker, p: &Value) -> Vec<Event> {
        t.feed(p).into_iter().map(|(k, _)| k).collect()
    }

    #[test]
    fn baseline_emits_nothing() {
        let mut t = Tracker::default();
        assert!(kinds(&mut t, &pl("111", 100, 2, 1, 3)).is_empty());
    }

    #[test]
    fn kill_and_headshot() {
        let mut t = Tracker::default();
        kinds(&mut t, &pl("111", 100, 0, 0, 0));
        assert_eq!(
            kinds(&mut t, &pl("111", 100, 1, 1, 0)),
            vec![Event::Kill, Event::Headshot]
        );
        assert_eq!(kinds(&mut t, &pl("111", 100, 2, 1, 0)), vec![Event::Kill]);
    }

    #[test]
    fn double_kill_in_one_payload_and_multikill_ace() {
        let mut t = Tracker::default();
        kinds(&mut t, &pl("111", 100, 0, 0, 0));
        assert_eq!(
            kinds(&mut t, &pl("111", 100, 2, 0, 0)),
            vec![Event::Kill, Event::Kill]
        );
        assert_eq!(
            kinds(&mut t, &pl("111", 100, 4, 0, 0)),
            vec![
                Event::Kill,
                Event::Kill,
                Event::Multikill(3),
                Event::Multikill(4)
            ]
        );
        assert_eq!(
            kinds(&mut t, &pl("111", 100, 5, 0, 0)),
            vec![Event::Kill, Event::Ace]
        );
    }

    #[test]
    fn spectating_ignored() {
        let mut t = Tracker::default();
        kinds(&mut t, &pl("111", 100, 0, 0, 0));
        assert!(kinds(&mut t, &pl("222", 0, 5, 3, 9)).is_empty());
        assert_eq!(kinds(&mut t, &pl("111", 100, 1, 0, 0)), vec![Event::Kill]);
    }

    #[test]
    fn round_reset() {
        let mut t = Tracker::default();
        kinds(&mut t, &pl("111", 100, 0, 0, 0));
        kinds(&mut t, &pl("111", 100, 2, 1, 0));
        assert!(kinds(&mut t, &pl("111", 100, 0, 0, 0)).is_empty());
        assert_eq!(kinds(&mut t, &pl("111", 100, 1, 0, 0)), vec![Event::Kill]);
    }

    #[test]
    fn death_once_via_health_and_deaths() {
        let mut t = Tracker::default();
        kinds(&mut t, &pl("111", 100, 0, 0, 0));
        assert_eq!(kinds(&mut t, &pl("111", 0, 0, 0, 0)), vec![Event::Death]);
        assert!(kinds(&mut t, &pl("111", 0, 0, 0, 1)).is_empty());
        // respawn, then die again with deaths increasing in same payload
        kinds(&mut t, &pl("111", 100, 0, 0, 1));
        assert_eq!(kinds(&mut t, &pl("111", 0, 0, 0, 2)), vec![Event::Death]);
    }

    #[test]
    fn death_via_deaths_counter_only() {
        let mut t = Tracker::default();
        kinds(&mut t, &pl("111", 100, 0, 0, 0));
        assert_eq!(kinds(&mut t, &pl("111", 100, 0, 0, 1)), vec![Event::Death]);
    }

    #[test]
    fn non_player_payload_ignored() {
        let mut t = Tracker::default();
        assert!(t.feed(&json!({"provider": {"steamid": "111"}})).is_empty());
    }

    /// Own (or spectated) payload with `(name, ammo_clip, state)` weapons.
    fn wp(steam: &str, rk: i64, weapons: &[(&str, Option<i64>, &str)]) -> Value {
        let mut p = pl(steam, 100, rk, 0, 0);
        let map: serde_json::Map<String, Value> = weapons
            .iter()
            .enumerate()
            .map(|(n, (name, ammo, state))| {
                let mut w = json!({"name": name, "state": state});
                if let Some(a) = ammo {
                    w["ammo_clip"] = json!(a);
                }
                (format!("weapon_{n}"), w)
            })
            .collect();
        p["player"]["weapons"] = Value::Object(map);
        p
    }

    fn kill_weapon(before: &Value, after: &Value) -> Option<String> {
        let mut t = Tracker::default();
        t.feed(before);
        let mut out = t.feed(after);
        assert_eq!(out.len(), 1);
        out.remove(0).1
    }

    #[test]
    fn weapon_of_kill_and_headshot() {
        let mut t = Tracker::default();
        t.feed(&wp("111", 0, &[("weapon_ak47", Some(30), "active")]));
        let mut p = wp("111", 1, &[("weapon_ak47", Some(29), "active")]);
        p["player"]["state"]["round_killhs"] = json!(1);
        let ak = Some("ak47".to_string());
        assert_eq!(
            t.feed(&p),
            vec![(Event::Kill, ak.clone()), (Event::Headshot, ak)]
        );
    }

    #[test]
    fn weapon_switched_after_shot() {
        let before = wp(
            "111",
            0,
            &[
                ("weapon_awp", Some(5), "active"),
                ("weapon_deagle", Some(7), "holstered"),
            ],
        );
        let after = wp(
            "111",
            1,
            &[
                ("weapon_awp", Some(4), "holstered"),
                ("weapon_deagle", Some(7), "active"),
            ],
        );
        assert_eq!(kill_weapon(&before, &after).as_deref(), Some("awp"));
    }

    #[test]
    fn weapon_reloading() {
        let before = wp("111", 0, &[("weapon_m4a1", Some(0), "reloading")]);
        let after = wp(
            "111",
            1,
            &[
                ("weapon_knife", None, "holstered"),
                ("weapon_m4a1", Some(0), "reloading"),
            ],
        );
        assert_eq!(kill_weapon(&before, &after).as_deref(), Some("m4a1"));
    }

    #[test]
    fn weapon_block_missing() {
        assert_eq!(
            kill_weapon(&pl("111", 100, 0, 0, 0), &pl("111", 100, 1, 0, 0)),
            None
        );
    }

    #[test]
    fn weapon_knife_and_invalid_ids() {
        for name in ["weapon_knife_karambit", "weapon_knife_t", "weapon_bayonet"] {
            assert_eq!(weapon_id(name).as_deref(), Some("knife"));
        }
        let long = "a".repeat(33);
        for name in ["weapon_", "weapon_a\"b", "weapon_AK47", long.as_str()] {
            assert_eq!(weapon_id(name), None);
        }
        let before = wp("111", 0, &[]);
        let after = wp("111", 1, &[("weapon_a\\b", Some(1), "active")]);
        assert_eq!(kill_weapon(&before, &after), None);
    }

    #[test]
    fn weapon_of_spectated_player_ignored() {
        let mut t = Tracker::default();
        t.feed(&wp("111", 0, &[("weapon_ak47", Some(30), "active")]));
        assert!(
            t.feed(&wp("222", 3, &[("weapon_ak47", Some(1), "active")]))
                .is_empty()
        );
        // Ammo is still compared with our own last payload (30), not the spectated one.
        let out = t.feed(&wp(
            "111",
            1,
            &[
                ("weapon_ak47", Some(29), "holstered"),
                ("weapon_awp", Some(5), "active"),
            ],
        ));
        assert_eq!(out, vec![(Event::Kill, Some("ak47".to_string()))]);
    }
}
