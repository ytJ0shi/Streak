# Spike B: per-app audio tracks + "Rest" (M0)

Crate `spike-audio` (edition 2024). Deps: `wasapi 0.28.0` (HEnquist; process-loopback `AudioClient::new_application_loopback_client`), `windows 0.62.2` (IAudioSessionManager2 / session notifications, ToolHelp, QPC), `windows-core 0.62` (`#[implement]`).

## Run
```
cargo build --release -p spike-audio
target\release\spike-audio.exe test include   [--secs 20]   # 3 mapped + 2 unmapped tones + mic
target\release\spike-audio.exe test dynamic                 # Rest sessions appear (t=5s) / disappear mid-run
target\release\spike-audio.exe test stress                  # 3 mapped + 5 unmapped + mic = 9 captures (+ real apps' sessions)
target\release\spike-audio.exe test exclude                 # alternative: one EXCLUDE client, one mapped app
target\release\spike-audio.exe run --map game=cs2.exe --map discord=Discord.exe --map music=Spotify.exe,AppleMusic.exe --secs 60
```
Test tones are `ffplay -nodisp -autoexit -af volume=0.4 -f lavfi -i sine=...` from `third_party`. WAVs (32-bit float stereo 48 kHz, one per track + master) go to `spikes\audio\out\` (gitignored). Exit code 1 on failed check.

## Design (what the code does)
- Each capture = one thread, `AudioClient::new_application_loopback_client(pid, include_tree)`, requested format 48 kHz stereo f32 + AUTOCONVERTPCM (GetMixFormat is not used), event mode, 50 ms wait (timeouts are normal for silent processes).
- Mapped tracks: exe names -> root PIDs via ToolHelp (match whose parent is not also a match), INCLUDE with tree. Re-resolved every scan, so an app started later gets picked up.
- Rest (INCLUDE mode): manager thread enumerates sessions on the default render endpoint (IAudioSessionEnumerator), `RegisterSessionNotification` sets a dirty flag for new sessions, plus a rescan every 500 ms (needed for disappearing sessions/exited apps). Per uncovered session PID one INCLUDE capture, all summed into `rest`. Added/removed logged with timestamps.
- Mic: default capture device, requests 1 ch if device is mono else 2 ch; stereo is averaged to mono, written L=R. Verified L==R bit-exact.
- Master: every source adds into its track timeline and the master timeline live (summed, no normalisation; clipping/limiter is M2).
- Timeline: interleaved f32 indexed by frame since a shared QPC t0. Packet position from `qpcPosition` (100 ns). Gap > 20 ms => jump to timestamp (silence inserted, counted); < 20 ms => stay contiguous (jitter), diff logged.

## Results (RX 7800 XT box, Win11 26300, release build, 20 s runs, real apps also running)
Separation check (Goertzel per 1 s window, bin-exact): `include` PASS, `dynamic` PASS, `stress` PASS, `exclude` PASS.
- Every mapped track contained only its own tone (0 leakage windows); Rest only the unmapped tones; master all tones.
- `dynamic`: tone launched at t=5 s -> session notification -> Rest source added 0.16 s after launch, before ffplay produced audio (no clipped start). Tone ended ~13.3 s, source removed at 13.5 s. Pass.
- Mic: native 2 ch (SSL 2 MKII), L==R true.
- Caveat of the test: the dev machine had real apps (Discord, Opera, Steam, ShareX...) with open sessions, so Rest also contained their audio (peak up to 1.0). The check therefore tolerates isolated hits on "absent" tones (<=3 windows); sustained leakage fails.

Cost (whole harness process incl. mixing + manager, avg over 20 s):
| Scenario | captures | CPU (% of 1 core) | working set |
|---|---|---|---|
| exclude (1 mapped + 1 EXCLUDE + mic) | 3 | 4.2-4.5 % | 43 MB (peak 46) |
| include (3 mapped + ~11 Rest incl. real apps + mic) | ~15 | 10.1-10.5 % | 65 MB (peak 67) |
| stress (3 mapped + ~13 Rest + mic) | ~17 | 9.9-11 % | 67 MB (peak 69) |
Debug build is ~2x worse (23 %). ~0.6 % core per extra capture. About 3 % of a core of this is the 500 ms session/process scan (12-18 ms per scan: full ToolHelp snapshot + O(n^2) tree walks) which is easy to cut.

Drift / timestamps (4 runs): mic vs QPC: jitter -2.6..+9.5 ms (max), typical -1 ms, slope -4..-10 ppm. Process-loopback streams: `qpcPosition` is contiguous (diff exactly 0.00 ms, only the first packet carries a true QPC), so they all share the endpoint clock and do not drift against each other. Inter-stream offset at end: 0.85-1.5 ms (mic vs loopback; 5 ms in one run due to a jitter spike). Gaps: a couple of 30-40 ms gaps at startup on Rest streams (handled via silence insertion), none on mapped tracks. First packet arrives 0.03-0.4 s after the capture starts.

## Findings / limits
1. INCLUDE always includes the **process tree**; there is no single-process include. Consequences: (a) a Rest candidate whose tree contains a mapped root must be skipped, e.g. `steam.exe` parent of `cs2.exe` would leak the game into Rest, so Steam's own sounds are lost (implemented); (b) nested session PIDs must be de-duplicated to top-most, else double counting (implemented); (c) the harness's own pid is skipped (its tree contains the test tones).
2. EXCLUDE (one client, `include_tree=false`) is the cheap variant: 1 client, new apps auto-included, no session enumeration. But it excludes exactly one tree, so Rest also contains Discord/Music; only valid when one app is mapped. Verified: game tone absent from Rest, all other tones present.
3. Process loopback needs Windows 10 2004+ (OK on 11). Activation is async; ~50-100 ms per client. Capturing sessions that are idle yields silent/no packets (cost is small, no errors).
4. `IsSystemSoundsSession` returns S_OK/S_FALSE (both Ok in windows-rs): compare `.0 == 0`, not `.is_ok()`.
5. Only the default render endpoint's sessions are enumerated; a default-device change is not handled (open risk; loopback capture itself is per-process, not per-endpoint).
6. Mic timestamps are the only ones that carry real device clock info; a resampling/drift correction for mic vs loopback (slope ~-5 ppm = 0.3 ms/min) is not needed for clips of minutes but should be bounded in a long-running service (re-anchor on gaps > 20 ms already works).

## Recommendation for M2 (`streak-audio`)
- Use wasapi 0.28 for capture, `windows` for sessions. Keep the architecture of this spike: one thread per source, shared QPC t0, per-source gap/jitter logic, live mixing.
- Default Rest = INCLUDE per top-most uncovered session PID with the tree rules above; use the EXCLUDE single-client path as fast path when only the game is mapped (e.g. game running, Discord/music not) or as fallback.
- Replace the 500 ms full-process scan with: session notifications + 2 s timer, one ToolHelp snapshot with a precomputed child map; capture only non-expired sessions; cap source count (e.g. 24).
- Replace the unbounded `Vec` timelines with ring buffers that feed the AAC encoders (48 kHz f32, 1024-frame blocks); mixing per 10 ms block from per-source queues.
- Anti-cheat: process loopback only opens WASAPI clients on the audio service for a target PID, no handle/injection into the game. Still needs the `docs/anticheat/<game>.md` review per project rules.
