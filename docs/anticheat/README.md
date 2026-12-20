# Anti-cheat notes

Rule: no game gets Streak-specific support (events, detection) until its file here is written and reviewed.

## What Streak does (every game)
| Technique | Touches game process? | Notes |
|---|---|---|
| WGC monitor capture | No | Same OS API that Discord and OBS use for display/window capture |
| WASAPI process loopback | No | Reads the audio mix from the OS, not from the game |
| `RegisterHotKey` | No | OS-level hotkey; no keyboard hook, no key logging |
| Own toast window (`WDA_EXCLUDEFROMCAPTURE`) | No | Separate topmost window, not an in-game overlay |
| Game detection | No | Foreground window → exe name (`QueryFullProcessImageNameW` on the PID); no `OpenProcess` with VM rights |

Never: DLL injection, graphics hooks (OBS-style game capture), memory reads, process handles with VM access, driver-level input.

## Status per game
| Game | Anti-cheat | Status | File |
|---|---|---|---|
| CS2 | VAC / VAC Live | Supported in v1 (GSI events) | [cs2.md](cs2.md) |
| Fortnite | Easy Anti-Cheat | Events via log + HUD reading (M9) | [fortnite.md](fortnite.md) |
| Valorant | Riot Vanguard (kernel) | Not yet | [valorant.md](valorant.md) |
| Rainbow Six Siege | BattlEye | Not yet | [r6.md](r6.md) |

Research date for all files: 2026-12-17. Several official pages (Valve wiki, Epic help) could not be fetched; claims marked *unverified* come from search snippets or community sources.
