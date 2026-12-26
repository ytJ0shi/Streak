# CS2 – VAC / VAC Live

## Anti-cheat
- VAC plus VAC Live (third-generation VACnet; cancels matches with detected cheaters).
- Steam "Trusted mode" blocks third-party code *inside* the game process unless `-allow_third_party_software` is set. Streak puts no code in the game process, so this does not apply.
- No 2025–2026 Valve rule found that targets screen capture, OBS or overlay windows.

## Event source: Game State Integration (official)
- Valve-documented feature. Widely used by lighting/RGB tools, stream overlays and coaching tools.
- Config: `game/csgo/cfg/gamestate_integration_<name>.cfg`. Each file defines one endpoint. Multiple files coexist, so Streak's `gamestate_integration_streak.cfg` runs alongside the user's lighting software. Verified in game on 2026-12-17: the lighting kept reacting while Streak received kill, headshot, multikill, ace and death events. CS2 must be restarted after a cfg is installed.
- Fields used (names from community crates, *to confirm against real payloads*): `player_state.round_kills`, `player_state.round_killhs`, `player_state.health`, `player_match_stats.kills/deaths`, `player_weapons` (name, state and clip ammo of the local player's own weapons, to label kills; other players' data is ignored), `provider.steamid` vs `player.steamid` (to ignore spectating).
- Streak only receives HTTP POSTs from the game; it never reads game files beyond writing its own cfg.

## Risk
Low. GSI is official. Capture and audio don't touch the game.

## Sources
- Valve Developer Community: CS:GO/CS2 Game State Integration (search snippets; page returned 403)
- esportsinsider.com/cs2-cheating (2026), VAC Live overview
- Community crates `cs2-gsi`, `csgo-gsi2` (docs.rs) for field names
