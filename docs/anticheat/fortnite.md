# Fortnite – Easy Anti-Cheat

Research date: 2026-12-20. Epic help pages returned 403 to our fetcher; those claims are from search snippets (*unverified*).

## Anti-cheat
- Easy Anti-Cheat with kernel driver (Epic update 2025-02-27), plus statistical/ML detection. Tournament PCs additionally need Secure Boot, TPM, IOMMU. No BattlEye in Fortnite (older mentions are outdated).
- Epic help "Will I be banned if I use third-party software with Fortnite?": Epic cannot say whether a given tool leads to a ban and does not support third-party software, use at own risk. Bans are based on "technical evidence", not suspicion (*unverified, snippet*).
- EAC errors ("Game Security Violation") are tied to outdated/insecure background software, not to capture tools (*unverified*).
- No report found of bans for screen recorders, overlays or clippers (Medal, Overwolf, OBS are widely used).

## Event sources (ranked)
1. **Screen analysis of our own WGC frames.** Never touches the game. Fits all hard rules. Needs GPU-side work (see below). Works in every mode and with Streamer Mode. Risk: low. Cost: per-resolution templates, HUD-scale tuning, Epic UI changes each season.
2. **Audio cues** on the game's WASAPI loopback track (elimination / knock / victory stingers). Cheap, no frames needed, but sounds are mixed with gunfire and music, vary per season, and don't distinguish knock vs elim reliably. Best as a confirmation signal for #1. Risk: low.
3. **Local `.replay` parsing** (`%LOCALAPPDATA%\FortniteGame\Saved\Demos`; FortniteReplayDecompressor exposes kill-feed/elimination events with timestamps). Medal says most of its auto-clip games build on the game's replay system (*Medal support article, Fortnite not named*). Not confirmed that the file is flushed incrementally or readable mid-match; known parsers work on finished files. Reading a file is not touching the process, but the format is unsupported and changes every patch. Risk: low (file read), reliability unknown. **Worth a 30-minute experiment**: tail a replay during a match and see whether elimination chunks appear.
4. **`FortniteGame.log`** (`%LOCALAPPDATA%\FortniteGame\Saved\Logs`). Official docs only describe it as a support log. No source confirms it logs eliminations or match start/end; one old community tool (`fortlogreader`, stale since 2021) claims to read it. Unknown until we tail a real match. Risk: low (file read).
5. **Overwolf GEP** (`kill`, `knockout`, `knockedout`, `killed`, `killer`, `revived`, `death`, `matchStart/End`, generic `"won"`, `"2kill"`...). Source is the game client via Overwolf's own integration (with Epic/EAC cooperation, *inferred*). Only available inside Overwolf apps; not usable by a native Rust app. **Rejected.**
6. **Epic APIs / UEFN telemetry / Discord RPC / Game Bar.** No public live elimination feed found. Discord presence is coarse status only. Not usable for per-event clips. Rejected for events (Discord RPC could at most mark in-match state).
7. **NVIDIA Highlights SDK.** Now legacy/unsupported, driver-side integration, not available to third parties. **Rejected.**
8. **Memory/network/hooking of any kind.** **Rejected** (hard rule).

## Local test (2026-12-20, one Solo BR match, file sizes polled every 2 s)
- `.replay`: 0 bytes for the whole match, written at match end (~8 s after death). **Not usable for live events** (#3 out for live; post-match only).
- `FortniteGame.log`: written live (grows every few seconds). Timestamps are UTC. Useful lines:
  - `LogBattleRoyaleGamePhaseLogic: HandleGamePhaseChanged ... NewPhase = EAthenaGamePhase::Aircraft` / `::SafeZones` → match start / in progress.
  - `LogPlayerKills: HandlePlayerStateChanged : <other player>` → view switched to another player = **local player died** (matched the user's death to the second).
  - `LogDemo: StopDemo` → match over for the local player. `LogEOSPresence ... RichText=[... – N übrig]` → players left (localised).
- **Victory Royale** (won Solo match, all lines within ~1 s of the win, absent in a lost match; banner text varies by mode, so no screen reading):
  - `LogFort: FortPlayerController::ClientApplyItemAbilitySet - [AS_VictoryCrown_<suffix>] for Player [<name>] ...`
  - `LogBrightCalm: [..] ClientNotifyRoundWon: round-won received on client; ...`
  - `LogEOSPresence ... RichText=[Battle Royale Build Unranked Solo – 1 übrig]` (players left = 1; only trusted for texts starting with "Battle Royale").
  - `ClientSendEndBattleRoyaleMatchForPlayer_Implementation: 0` appears on win and loss: not used. After Victory no Died is emitted (spectate view changes).
- **No log line for the user's own eliminations** (checked the window of a known kill). Eliminations need screen analysis (#1) and/or audio (#2).
- HUD from a manual clip of that match (1920×1080, default HUD scale, German client), verified at a known kill:
  - Top right, left of the minimap: three right-aligned rows of white digits with an icon to their right. Row 1 = eliminations (skull icon, 6 → 7 at the kill), row 2 = players left (person icon, 13 → 12), row 3 = storm timer. Digits area at about x 1500–1590, y 35–135. **Primary signal: row 1 increments.**
  - Lower centre (about y 785–860): "ELIMINIERUNG!" banner with the victim's name plate, about 2–3 s. Text is localised; use it as confirmation only.
  - Right of centre: "+800 EP ELIMINIERUNG" XP popup. Left: kill-feed line. Both localised and cosmetic; not used.
- So: log = match state + death (cheap, reliable gate); screen/audio = eliminations, knocks, Victory Royale.

## Competitors
- Medal: detects Elimination, Multi-Elim, Knockout, Victory Royale, Headshot. Method not published; support article says Streamer Mode obfuscates information it uses and that most games rely on the replay system (*partial*).
- Outplayed: Overwolf GEP (above). SteelSeries Moments, Insights.gg: method unpublished. None expose an API to third parties.

## Screen analysis feasibility (*HUD details from experience, unverified; validate with captures*)
- Candidates: elimination counter (top right, digits), "ELIMINATED <name>" and knock text (lower-centre, white/yellow text), Victory Royale banner (large centre, yellow), spectate/death screen (distinct layout).
- All are anchored to screen edges/centre, so ROI scales with resolution; HUD Scale setting (and 21:9 / 4:3 stretched) shifts them. Calibrate per-user from one sample or support a few presets.
- Counter delta (digit change) is the most robust "elimination" signal; banner text distinguishes knock vs elim.
- GPU-resident: crop+downscale ROI in a D3D11 compute/video-processor pass, read back only a tiny (e.g. 64×32 luma) buffer a few times per second. Readback of a few KB is far from full-frame CPU readback; **needs user sign-off against the "no CPU readback" rule** or a fully GPU-side match returning a scalar.
- Streamer-mode / spectating / replay viewing and cosmetic HUD changes cause false positives; gate on foreground exe + match phase.

## Recommendation
Do not rely on one source; build the detector with pluggable sources. Local test done (see above): tail `FortniteGame.log` for match phase, death and match end, and use it to gate everything else. Eliminations and Victory Royale come from screen analysis of the elimination counter + banner (optionally confirmed by audio cue); knocks later.

## Risk
- Screen analysis, audio, file reads: low; no game-process access. Epic gives no guarantee for any third-party tool.
- Replay/log formats unsupported and fragile across patches.
- Per-season HUD changes will break templates; needs versioned templates.
- Per rules, review this file before any Fortnite-specific detection ships.

## Sources
- https://www.fortnite.com/news/fortnite-anti-cheat-update-february-27-2025 (403 to fetcher; snippet)
- https://www.fortnite.com/news/new-fortnite-anti-cheat-pc-requirements-and-latest-legal-action (snippet)
- https://www.epicgames.com/help/c-202300000001636/c-202300000001720/will-i-be-banned-if-i-use-third-party-software-with-fortnite-a202300000016487 (snippet)
- https://www.epicgames.com/help/c-202300000001639/c-202300000001736/a202300000015740 (snippet)
- https://dev.overwolf.com/ow-native/live-game-data-gep/supported-games/fortnite (fetched)
- https://support.medal.tv/support/solutions/articles/48001167701 (fetched); https://medal.tv/developer/fortnite (snippet)
- https://fortnitereplaydecompressor.readthedocs.io/en/latest/overview/ (fetched)
- https://developer.nvidia.com/highlights (snippet, legacy SDK)
- https://www.epicgames.com/help/c-34254770/c-44323472/a10267324 (log location, snippet)
