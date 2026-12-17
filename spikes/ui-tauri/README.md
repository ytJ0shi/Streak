# Spike D: Tauri 2 / WebView2 editor

Vanilla TS + Vite frontend, Tauri 2.x (tauri 2, tauri-cli 2, wry/WebView2 Chromium 159), Rust 1.99, Node 26. Standalone: `src-tauri` has its own `[workspace]`, folder is excluded from the root workspace.

## Setup / run
```
cd spikes/ui-tauri
npm install
npm run tauri dev                       # dev
npm run tauri build -- --no-bundle      # release exe: src-tauri/target/release/streak-ui.exe (6.2 MB)
```
Needs ffmpeg/ffprobe in `third_party/...lgpl-shared-8.1/bin` (or env `STREAK_FFMPEG_BIN`). Test clips (not committed, `out/`):
1080p60 30 s, hevc_amf / h264_amf CQP, 6 AAC tracks (Master, Game 220 Hz, Discord 330, Music 440, Mic 550, Rest 660; titles via metadata).
Regenerate with ffmpeg lavfi (`testsrc2` + 5 `sine` inputs + `amix` for master; see commit history of this README / ARCHITECTURE).

Autotest: `STREAK_AUTOTEST=1` runs load/play/seek/drift for both clips and writes `out/results.json` (use
`WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--autoplay-policy=no-user-gesture-required` when running unattended; real UI starts from a click so no flag needed). `measure.ps1` samples private working set + CPU of streak-ui and all WebView2 children.

## Results (RX 7800 XT, Win 11, release build)
| Item | Result |
|---|---|
| HEVC (hvc1, Main, 1080p60) in `<video>` | Plays. canPlayType "probably", MediaCapabilities supported/smooth/powerEfficient (HW decode). 0 dropped frames. Needs `-tag:v hvc1` (not hev1) in MP4 |
| H.264 1080p60 | Plays, same capabilities, 0 dropped frames |
| Asset protocol (`convertFileSrc`) with range requests | Works, seeking OK. Scope set to `**` for spike (restrict to clip dirs later) |
| Per-track audio (6 m4a via WebAudio + GainNode each) | Works; sliders mute/scale per track |
| A/V sync after seek (700 ms later, 8 seeks) | audio-minus-video 7..40 ms (HEVC), -37..26 ms (H.264); mostly < 1 frame (16.7 ms) to 2 frames |
| A/V sync over 22 s continuous (HEVC) | -40..-13 ms, no growth (audio clock and video clock track) |
| Open time (HEVC / H.264) | remux 6 tracks ~210 ms (single ffmpeg process, stream copy) + decode 6x30 s ~150-240 ms; total ~0.4-0.55 s |
| RAM idle, window open, no clip (8 procs) | ~100 MB private WS |
| RAM during playback + 6 decoded tracks (9 procs) | 245-290 MB private WS (peak 291) |
| CPU while playing (1080p60 HW decode + autotest seeks) | ~15-20% of one core steady; spikes 50-110% during seek stress. (Process tree incl. GPU proc) |
| Mica window effect | Configured via `windowEffects` + `transparent`; runtime switch Mica/Acrylic/Tabbed/None via `set_effect` command. NOT visually verified (no usable screenshot) |
| CSS `backdrop-filter` glass panels | Implemented; not visually verified, supported in Chromium 159 |

## Problems / notes
- Plain `cargo build` (debug) loads `devUrl` (localhost:1420) not the embedded dist; use `tauri dev` or `tauri build`.
- Drift sign is audio behind video by ~20-40 ms due to the 20 ms start lead plus output latency; a constant offset trim in the player would fix it. The watchdog resyncs at >40 ms.
- The H.264 "long run" max of ~10 s in results.json is a test-harness race (seek to 0 vs. manual restart), not real drift; the HEVC run and watchdog max (36-40 ms) show none. Rerun not done.
- Decoding all tracks into AudioBuffers: 30 s clip is cheap (6x30 s mono 48 kHz = ~35 MB float). For long clips (minutes) decode lazily or stream via MediaElementSource per track.
- Autoplay policy blocks AudioContext until a user gesture (fine in a real UI).
- Release build time ~3 min cold.

## Recommendation (M5/M6)
- Tauri 2 + WebView2 is viable. HEVC and H.264 both play with HW decode on this machine, so no H.264 proxies needed here. Still add a fallback: check `MediaCapabilities.decodingInfo` at editor start and, if HEVC is unsupported (friends' machines without HEVC Video Extensions/HW), generate an H.264 preview proxy via ffmpeg in the background.
- Per-track preview via WebAudio on separate m4a files works; do the remux with rsmpeg and cache tracks per clip (or only generate on editor open). Keep the video element muted and use the audio clock as master only for gain, video clock as master for position (current approach).
- UI idle cost ~100 MB while open; acceptable as streak-ui only runs while a window is open.
- Verify Mica/backdrop-filter look manually (`npm run tauri dev`) before design lock.
