# Fortnite – Easy Anti-Cheat

## Anti-cheat
- Easy Anti-Cheat with a kernel driver (Epic anti-cheat update, 2025-02-27). One older article names BattlEye; it looks outdated.
- Epic's help article "Will I be banned if I use third-party software with Fortnite?" says Epic cannot rule on individual tools and does not support third-party software (*search snippet, page not fetched*).
- Bans target game modification and cheat software running during play. No reports found of bans for screen recorders or overlay windows.

## Event source
- No official live API for eliminations.
- Options for later:
  1. Image analysis of Streak's own captured frames (small screen region, a few checks per second on the GPU). Never touches the game. **Preferred.**
  2. Audio cue detection on the captured game track.
  3. Post-match `.replay` parsing (community FortniteReplayReader). Officially unsupported, and too late for a replay buffer.
- How Medal detects Fortnite events: unknown.

## v1 decision
Hotkey only. Auto-detection is a later milestone. Before then, update this file with fresh research.

## Risk
Capture/audio/hotkey: low. Detection option 1: low (no game interaction). Option 3: unclear (unsupported by Epic).

## Sources
- fortnite.com/news/fortnite-anti-cheat-update-february-27-2025
- epicgames.com help: third-party software and bans (snippet)
