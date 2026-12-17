# Valorant – Riot Vanguard (not supported yet)

## Anti-cheat
- Riot Vanguard: kernel driver, loaded at boot.
- Blocks known-vulnerable drivers and drivers used for input faking (e.g. Interception). Riot's stated approach is to prevent Valorant from starting rather than silently blocking software.
- 2025: Riot targets DMA/IOMMU hardware cheats (TechCrunch, 2025-05-03).

## Known capture issues
- July 2026: OBS *Game Capture* (hook-based) broke for Valorant and LoL. OBS blamed Vanguard's certificate/signature handling; a Vanguard update reportedly fixed it. Display/window capture kept working. *Cause unverified.*
- Streak uses no hooks (WGC monitor capture), so it should not be affected. Re-test whenever Vanguard updates.

## Input / overlay tools
- No official Riot statement on `GetAsyncKeyState`, Raw Input, `RegisterHotKey` or WGC.
- KeyFraps (keystroke overlay, separate app) polls `GetAsyncKeyState`. Its own notes rate this the riskiest part. Re-check before recommending KeyFraps together with Valorant.

## Before adding Valorant support
1. Fresh research (Riot support pages, recent ban reports).
2. Test Streak capture + audio + hotkey on a test account first.
3. Event source: no official live API known; decide image/audio analysis separately.

## Sources
- pcgamer.com Vanguard explainer (partly dated)
- OBS forum reports, July 2026
- Riot support "What is Vanguard"; techcrunch.com 2025-05-03
