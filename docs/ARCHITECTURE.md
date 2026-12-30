# Streak – Architecture

## Goals
- Replay-buffer game clipper for Windows 11. Hotkey saves the last N seconds (10 s – 10 min).
- Minimal overhead **while capturing**. The UI may use more resources, but only while it is open.
- No game injection, no memory reading, no keystroke logging. Anti-cheat safety beats features.

## Processes
| Process | Role | Lifetime |
|---|---|---|
| `streak.exe` | Tray, capture, audio, ring buffer, hotkey, toast, game events | Always running (autostart) |
| `streak-ui.exe` | Settings, clip library, editor (Tauri 2 + WebView2) | Only while a window is open |

They talk over a local named pipe (`\\.\pipe\streak-<session id>`) with JSON messages.

## Pipeline
```
WGC monitor capture (D3D11 BGRA)
  → frame pacing (constant 30/60/120/144 fps)
  → GPU convert + scale (D3D11 VideoProcessor → NV12)
  → HW encode via FFmpeg (hevc_amf default, h264_amf, av1_amf; NVENC via `*_nvenc`, see M8; QSV later)
  → encoded packets → ring buffer (RAM ≤1.5 GB while ≥3 GB free, else SSD file; live migration)
Audio: WASAPI process loopback per track (Game, Discord, Music, Rest) + mic (mono → centred)
  → 48 kHz float → live Master mix → AAC-LC ~160 kbit/s per track
Save: remux buffered packets → MP4 (1 video + 6 audio tracks + markers), no re-encode
```

## Crates (Cargo workspace)
| Crate | Responsibility |
|---|---|
| `streak-core` | Config (TOML), ring buffer + storage backends, clip policy (event merging), shared types, IPC messages |
| `streak-capture` | WGC capture, frame pacing, GPU colour conversion / scaling |
| `streak-encode` | FFmpeg (rsmpeg) video/audio encoders, MP4 muxer, export |
| `streak-audio` | Process loopback, session enumeration for the "Rest" track, mic, mixer, sync |
| `streak-games` | Game detection (foreground exe), CS2 GSI server + event derivation |
| `streak` (bin) | Orchestrator, tray, hotkey, toast (excluded from capture), autostart |
| `streak-ui` (bin) | Tauri 2 app: settings, library, editor |

## Key decisions
- **Capture: WGC monitor capture** in v1 (borderless games). Bakes in overlays like KeyFraps. Exclusive fullscreen (DXGI Desktop Duplication) later.
- **FFmpeg 8.1 LGPL shared** (BtbN build, `third_party/`, not committed) via `rsmpeg`. Media Foundation was rejected (hard to tune).
- **HEVC default** for clips. AV1 on RDNA3 (VCN 4.0) pads 1080p to 1082 lines (confirmed on RX 7800 XT). The Discord export preset uses H.264.
- **AAC-LC** audio in MP4 (best compatibility with Discord, Windows, Resolve).
- **UI: Tauri 2.** It may use resources only while open. It gives full CSS glass (`backdrop-filter`) and reuses HTML/CSS from design mockups. The editor previews per-track audio via WebAudio from tracks remuxed per clip. Spike D verifies HEVC playback in WebView2.
- **Design system**: `design/ui-kit/` (tokens.css, components.css, icon sprite, app/tray icons; from Claude Design, V2) and `design/screens.html` (screen mockups, self-contained bundle). M5/M6 build on them directly.
- **Window look**: the default window effect is *None* (own background, no Mica), with Mica/Acrylic selectable. The glass panels use a light `backdrop-filter` blur plus a "liquid glass" refraction (SVG `feDisplacementMap` via `backdrop-filter: url(#…)`, which works in Chromium/WebView2). M5 must check the GPU cost.
- **Own toast window** with `WDA_EXCLUDEFROMCAPTURE`, because WinRT toasts would appear in monitor captures.
- **Fortnite events without touching the game**: match state and death come from the game's own log file; kills from the elimination counter on our own WGC frame. The only CPU readback in the capture path is that small ROI, and only while the log says the local player is alive in a match.

## In-app updates
- Source: `latest.json` on the newest GitHub Release. Only `streak-ui.exe` goes online; the recorder does no networking.
- `tauri-plugin-updater`, reached only through the `update_check` / `update_install` commands (no updater permissions for the webview). Checked when the UI opens (can be turned off); installed only on click, never during an export.
- Signed with minisign; the public key is in `tauri.conf.json`, the private key in the `TAURI_SIGNING_PRIVATE_KEY` Actions secret. Losing it means installed copies can no longer update. `requireSignedVersion` stops an old signed installer being offered as a new one.
- `CHANGELOG.md` is the only source of release notes: the release workflow stops without a section for the version and puts the sections into `latest.json` (`notes`, shown before installing) and the GitHub release. The app bundles the file and shows the new sections once after an update. The manifest is not signed, so the UI treats `notes` as plain text.
- Install: download + verify → IPC `quit` (the recorder finishes the clip being written) → NSIS installer (passive, `/UPDATE`), which starts the recorder (`installer/hooks.nsh`) and the UI again. The replay buffer is lost.
- Release: run `.github/workflows/release.yml` by hand after bumping the version. It pins the FFmpeg build named in `scripts/licenses/ffmpeg-notice.txt`.

## M0 results (2026-12-17, RX 7800 XT, Ryzen 7 3700X)
Details are in each `spikes/*/README.md`.
| Spike | Result |
|---|---|
| A capture→encode | WGC (`windows` crate directly, since `windows-capture` can't take an external device) → VideoProcessor NV12 → `hevc_amf` via D3D11VA, one device, zero-copy. 1080p60 at 20 Mbit/s: 3–7 % of one core (≈0.2–0.4 % of the CPU), 69 MB, 0 dropped frames. Same cost as the ffmpeg CLI `gfxcapture` baseline. 144 fps and AV1 (1082 lines) work. |
| B audio | `wasapi` 0.28 process loopback. Mapped tracks, a dynamic Rest (one INCLUDE capture per uncovered session), mic mono L=R and Master all pass the tone separation tests. 3 captures ≈4 % of one core, about 16 captures ≈11 %, 65 MB. Loopback streams don't drift against each other; the mic jitters by a few ms. |
| C CS2 GSI | Listener + event derivation (kill, headshot, multikill, ace, death; local player only), 8 unit tests. Existing cfgs `axon` (:3000) and `medal` (:12761) are untouched; Streak defaults to :38475. In-game test passed: events arrive, lighting unaffected. |
| In-game capture | 60 s capture during CS2: no noticeable FPS loss (~130 fps). |
| D Tauri UI | HEVC and H.264 play hardware-decoded in WebView2, 0 dropped frames. 6 tracks via WebAudio with a constant 20–40 ms offset (fixable). Opening a clip takes ~0.5 s. RAM ~100 MB idle with the window open, ~270 MB while playing. |

Known issues carried into M1:
- bindgen 0.71 with libclang 23 emitted opaque FFmpeg structs. Fixed in M1: `vendor/rusty_ffmpeg` (bindgen 0.73, wired via `[patch.crates-io]`); no prebuilt binding needed. libclang 23 still cannot resolve MSVC CRT `size_t`, so those CRT functions are blocklisted in `vendor/rusty_ffmpeg/build.rs`.
- NV12 array textures fail when `initial_pool_size > 1`. A dynamic pool (`0`) works, still zero-copy.
- INCLUDE captures whole process trees, so a parent such as `steam.exe` of `cs2.exe` is left out of Rest.
- Not measured yet: GPU/FPS impact in a running game, long-run leaks, default-device and monitor-mode changes.

## Milestones
| | Scope |
|---|---|
| M0 ✅ | Spikes: capture→AMF, per-app audio + Rest, CS2 GSI coexistence, Tauri HEVC/multitrack; anti-cheat docs |
| M1 ✅ | Video replay buffer (RAM), hotkey → MP4, config. Console app `streak.exe`: ~0.4 % CPU, ~115 MB with a 20 s buffer at 1080p60 |
| M2 ✅ | Six audio tracks + master, mic centred, A/V sync. Clips: 1 HEVC + 6 AAC (Master default), audio within ~10 ms of video. ~1.4 % CPU total, ~125 MB. Windows system sounds (no app process) are not in the System track. `audio.system_exclude` keeps apps out of System, `audio.mic_is_output` records a playback device (endpoint loopback) as the mic. Possible optimisation: skip encoding silent tracks (AAC is about half the CPU) |
| M3 ✅ | Tray (design icons), toast hidden from capture (`WDA_EXCLUDEFROMCAPTURE`), save sound, autostart (HKCU Run), single instance, game detection (foreground exe, `PROCESS_QUERY_LIMITED_INFORMATION` only), live RAM↔SSD buffer migration, HDD warning, recycle-bin cleanup with favourites. Apple Music audio comes from `AMPLibraryAgent.exe` |
| M4 ✅ | CS2 GSI events -> clip policy -> auto clips (`_auto.mp4`), markers as MP4 chapters + sidecar `.json`. Kill and headshot markers carry `weapon` (weapon whose clip ammo dropped in the same payload, else the active one; grenade kills can be mislabelled) |
| M5 ✅ | UI (`streak-ui.exe`, Tauri 2 + Svelte 5): status strip, all settings, clip library (thumbnails, hover preview, badges, favourites, live updates). Folders are virtual (`<clips>\.streak\folders.json`, clip files never move); weapon folders are derived from the sidecar markers, not stored. V2 "Frost" theme default (Photon/Ember selectable). Recorder ↔ UI over `\\.\pipe\streak-<session id>` (`streak-core::ipc`) |
| M6 ✅ | Editor: trim, speed (0.25-4× for the whole selection, pitch preserved or following the speed, not for "Original"), track volumes, export presets (Discord ≤20 MB, Nitro Basic ≤50 MB, YouTube, Original). Preview: `<video>` + WebAudio per track from remuxed `.m4a`s. Export and remux run the bundled `ffmpeg.exe` (LGPL build, shipped next to the exes) as a child process: decode → trim → amix with track gains → `h264`/`hevc` via NVENC/AMF by installed GPU, falling back to `*_mf`; "Original" = stream-copy cut that keeps all tracks and starts at the keyframe at or before In. Every export gets its own chapters from the sidecar markers, cut and retimed. Folder export (`export/folder.rs`): one preset for all clips of a folder, always 1×, into `Exports\<folder>\`, optionally with `<clip>.json` next to each video (`markers[].t` = seconds of the exported file; `in_s`/`out_s` likewise, `source_*` = seconds of the original clip). In/Out live only in the UI's localStorage |
| M7 ✅ | V1 polish: per-user NSIS installer (Tauri bundler, user picks drive; ships `streak.exe`, `streak-ui.exe`, FFmpeg DLLs + `ffmpeg.exe`; clean uninstall), log files + crash resilience, toast/tray → open the clip in the editor, known nits |
| M8 ⚠️ | NVENC. `GpuContext.vendor` (DXGI `VendorId`) drives `encoder = "auto"` (config; also `amf`/`nvenc`/`mf`): AMD → `*_amf`, NVIDIA → `*_nvenc`, then `*_mf` as last resort; a forced or failing encoder falls through the chain with a log line (NVENC AV1 → NVENC HEVC on pre-RTX 40). NVENC: D3D11 NV12 hw frames, preset p4, tune hq, rc vbr, no B-frames, fixed GOP, `forced-idr`, `no-scenecut` (same GOP-aligned buffer as AMF). NVENC is only checked for `nvcuda.dll`/`nvEncodeAPI64.dll` first (FFmpeg segfaults without them). Export picks nvenc/amf by adapter vendors (`-preset p5 -rc vbr`). `StatusInfo.encoder` shows e.g. "NVENC HEVC". **NVENC is untested on real NVIDIA hardware** (dev PC is AMD only) |
| M9 ⚠️ | Fortnite auto-detection (untested in a live match). `FortniteLogTailer` reads `FortniteGame.log` (read-only, shared access): match state + death + Victory Royale (`ClientNotifyRoundWon` / `AS_VictoryCrown` / presence "1 left"; Victory suppresses a later Death). While alive in a match, the capture loop reads only the elimination-counter ROI (~8 KB, double-buffered non-blocking staging copy, 4 Hz; digit template matching + debounce) of the WGC frame; the kill timestamp is the paced frame's QPC timestamp. Events: kill, multikill (2+ kills within 10 s, `Multikill(n)` like CS2), death, victory (default auto-save for Fortnite, off for CS2); per-game `ClipPolicy` (`games.fortnite`, `games.fortnite_hud_scale`). Not yet: knocks, team-mode verification, reboot |
| M10 ⚠️ | KeyFraps overlay layer (`docs/keyfraps-layer.md`): a second encoder records the overlay from shared memory as its own video track that never affects keyframes, eviction, cutting or time zero. Verified on AMD with the real KeyFraps overlay (~2-4 % of one core). Layer frames stay at or above 384x384 on purpose. **Not yet tested in a live game or on NVIDIA** |
| Later | exclusive fullscreen, QSV + release for friends, noise suppression, no duplicate auto clip shortly after a manual save of the same moment (skip it, or save only what is new) |
