# Spike C: CS2 GSI listener

Coexistence test: Streak registers its own `gamestate_integration_streak.cfg`; CS2 POSTs to every
`gamestate_integration_*.cfg` independently, so existing consumers are unaffected.

## Existing cfgs found (`...\Counter-Strike Global Offensive\game\csgo\cfg\`)
- `gamestate_integration_axon.cfg` -> http://127.0.0.1:3000 (buffer/throttle 0.1, heartbeat 1.0)
- `gamestate_integration_medal.cfg` -> http://127.0.0.1:12761/ (timeout 0.1, heartbeat 30)

Streak default port: **38475** (auto-increments if taken by an existing cfg or bound).

## Usage (run from repo root)
```
cargo run -p spike-gsi -- discover     # read-only: list cfg dir + existing cfgs
cargo run -p spike-gsi -- install      # writes gamestate_integration_streak.cfg only
cargo run -p spike-gsi -- listen       # reads port/token from installed cfg
cargo run -p spike-gsi -- uninstall    # removes only our file
```
`STEAM_PATH` env overrides the Steam dir. `--port N` for install/listen, `--token T` for listen.
Log: `spikes/gsi/out/payloads.jsonl` (raw payloads with `mono_us` (Instant/QPC) + `unix_ms`, plus derived `event` lines).

## Field mapping (local player only: `provider.steamid == player.steamid`)
| Event | Source |
|---|---|
| Kill | `player.state.round_kills` increased (one event per kill) |
| Headshot | `player.state.round_killhs` increased |
| Multikill(3/4) | `round_kills` reaches 3 or 4 |
| Ace | `round_kills` reaches 5 |
| Death | `player.state.health` >0 -> 0, or `player.match_stats.deaths` increased (deduped) |

First payload is a baseline (no events). Counter decrease = round reset. Derivation uses current
values with tracked state; `previously`/`added` blocks are not needed. Knockdown does not exist in CS2.

## Manual test checklist
1. `discover`, confirm axon + medal cfgs listed. `install`, restart CS2.
2. `listen`, start a practice/deathmatch with bots.
3. Confirm your lighting/WLED software still reacts to kills/deaths/rounds (the same as before).
4. Confirm console shows Kill/Headshot/Death, a Multikill/Ace (e.g. `sv_cheats`-free: DM streak), and none while spectating after death.
5. Check `payloads.jsonl` has entries; heartbeat ~every 10 s when idle.
6. Check Medal (if running) still receives events. `uninstall` afterwards.
