<p align="center">
  <img src="design/ui-kit/streak-app-256.svg" alt="Streak app icon" width="128">
</p>

<h1 align="center">Streak</h1>

<p align="center">
  <b>A lightweight, anti-cheat-safe game clipper for Windows 11.</b><br>
  Always-on replay buffer, one hotkey, six separate audio tracks, automatic clips from game events.
</p>

<p align="center">
  <img alt="Platform: Windows 11" src="https://img.shields.io/badge/platform-Windows%2011%20x64-0078d4">
  <img alt="Written in Rust" src="https://img.shields.io/badge/built%20with-Rust-dea584">
  <img alt="Version 1.3.1" src="https://img.shields.io/badge/version-1.3.1-6f5cff">
</p>

<p align="center">
  <img src="docs/images/hero-library.png" alt="Streak clip library with thumbnails, badges and favourites" width="860">
</p>

## What it does

Streak records your screen into a rolling buffer (10 seconds to 10 minutes). When something good happens, press a hotkey and the last N seconds are saved as an MP4. It never touches your game: no injection, no hooks, no memory reads.

The recorder (`streak.exe`) lives in the tray and does only capture, audio and buffering. The UI (`streak-ui.exe`) for settings, library and editor runs only while its window is open.

## Features

- **Replay buffer** in RAM (up to 1.5 GB while at least 3 GB are free), otherwise on SSD; migrates live between the two.
- **Hotkey save**, no re-encode: buffered packets are remuxed straight into an MP4.
- **Six audio tracks** per clip (Master mix plus Game, Discord, Music, System and Mic), captured per application via WASAPI process loopback. Mix them any way you like in the editor.
- **Automatic clips from game events** (kill, headshot, multikill, ace, death, Victory Royale) with markers stored as MP4 chapters. CS2 uses Valve's official Game State Integration; Fortnite uses its own match log plus a tiny read of the on-screen elimination counter (only while you're alive in a match).
- **Library**: thumbnails, hover preview, badges, favourites, live updates, recycle-bin cleanup that keeps favourites.
- **Editor**: trim, per-track volume, export presets (Discord up to 20 MB, Nitro Basic up to 50 MB, YouTube, Original stream-copy).
- **Tray, save sound and toast.** The toast is its own window excluded from capture (`WDA_EXCLUDEFROMCAPTURE`), so it never shows up in your clips.
- **GPU encoders**: AMD AMF (default on AMD), NVIDIA NVENC, Media Foundation as fallback. HEVC, H.264 and AV1 (where supported).
- 30/60/120/144 fps, themes (Frost default, Photon, Ember), autostart, single instance.

> **NVENC is less tested.** It is implemented and selected automatically on NVIDIA GPUs, but development and measurements so far were on AMD only. Bug reports are welcome.

<p align="center">
  <img src="docs/images/editor.png" alt="Editor with trim handles and per-track volume sliders" width="760">
</p>

<p align="center">
  <img src="docs/images/settings-audio.png" alt="Settings: audio tracks and app mapping" width="760">
</p>

## Anti-cheat safety

| Technique | Touches the game process? |
|---|---|
| Windows Graphics Capture (monitor capture), same OS API Discord and OBS use | No |
| WASAPI process loopback (reads the OS audio mix) | No |
| `RegisterHotKey` (OS hotkey, no keyboard hook, no key logging) | No |
| Game detection: foreground window to exe name via `PROCESS_QUERY_LIMITED_INFORMATION` | Read-only exe name |
| CS2 events: official GSI, the game pushes JSON to a localhost listener | No |

Never used: DLL injection, graphics hooks, memory reads, process handles with VM access, drivers. A game only gets Streak-specific support after a reviewed write-up exists. Details and per-game status: [docs/anticheat](docs/anticheat/README.md). This is a design description, not a guarantee from any anti-cheat vendor.

## Performance

Capture cost is Streak's main design goal. All numbers below were measured by the author; none are from competitors.

**Test hardware:** AMD RX 7800 XT, Ryzen 7 3700X, Windows 11, `hevc_amf`, 1080p60.

| Measurement | Result | Source |
|---|---|---|
| Capture + encode, 20 Mbit/s, no audio (spike) | 3-7 % of one core (~0.2-0.4 % of the CPU), 0 dropped frames | [M0 spike A](docs/ARCHITECTURE.md#m0-results-2026-12-17-rx-7800-xt-ryzen-7-3700x) |
| Recorder, video only, 20 s RAM buffer | ~0.4 % CPU, ~115 MB RAM | M1 |
| Recorder, video + 6 audio tracks | ~1.4 % CPU total, ~125 MB RAM | M2 |
| FPS impact while capturing CS2 | No noticeable loss (~130 fps) | M0 in-game test |
| UI window open | ~100 MB RAM idle, ~270 MB while playing a clip | M0 spike D |

Not measured yet: GPU/FPS impact across more games, long-run memory leaks, NVENC. Treat the numbers as one machine, not a benchmark suite.

**Comparison with other clippers:** no competitor figures are listed because no reputable, reproducible published measurement was used. Streak's design choices that keep overhead low:

- Native Rust recorder; no Electron or overlay framework in the recording process.
- UI process exists only while a window is open.
- GPU-resident capture: WGC frame, GPU colour conversion and hardware encode on one D3D11 device; frames are never copied to the CPU (only an ~8 KB HUD crop, 4×/s, during Fortnite matches).
- Save is a remux of already-encoded packets, so clips appear instantly and cost no extra encode.

Reproduce on your machine: run `streak.exe` with your settings and read CPU/RAM in Task Manager or Performance Monitor; compare against any other recorder with the same resolution, fps and bitrate. The capture spike lives in `spikes/capture-encode`.

## Install

Download the installer `Streak_<version>_x64-setup.exe` (per-user NSIS, you choose the drive; includes FFmpeg DLLs). Uninstall is clean.

> Public Releases and in-app updates via GitHub are planned once the repository is public. Until then, build the installer yourself (see below).

## Usage

1. Start Streak; it sits in the tray and begins buffering.
2. Press **Alt+F9** (default, configurable) to save the last N seconds (default 120 s, 10-600).
3. Open the library from the tray or toast, trim, set track volumes, export.

| Setting | Default |
|---|---|
| Save hotkey | `Alt+F9` |
| Buffer length | 120 s |
| Frame rate | 60 fps |
| Audio | AAC-LC, 160 kbit/s per track |
| Clip location | configurable; logs in `%LOCALAPPDATA%\Streak\logs` |

## Supported games

Hotkey clips work in any game or app (monitor capture, best with borderless/windowed fullscreen; exclusive fullscreen is planned).

| Game | Anti-cheat | Automatic events |
|---|---|---|
| Counter-Strike 2 | VAC | Yes, via official GSI |
| Fortnite | Easy Anti-Cheat | Yes: kills, multikills, death, Victory Royale (match log + on-screen elimination counter) |
| Valorant | Vanguard | Not yet |
| Rainbow Six Siege | BattlEye | Not yet |

<p align="center">
  <img src="docs/images/games-fortnite.png" alt="Games page: Fortnite event detection and per-event actions" width="760">
</p>

## Building from source

Requirements: Windows 11 x64, Rust stable (MSVC), Node.js, LLVM/libclang (`C:\Program Files\LLVM\bin`), and the FFmpeg 8.1 LGPL shared build (BtbN `ffmpeg-n8.1-latest-win64-lgpl-shared-8.1.zip`) extracted into `third_party/`. Build env vars are set in `.cargo/config.toml`; the FFmpeg `bin` folder must be on `PATH` or next to the exe.

```powershell
cargo build --release -p streak       # recorder
cargo build --release -p streak-ui    # UI - always a separate invocation
scripts\package.ps1                   # installer: target\release\bundle\nsis\Streak_<ver>_x64-setup.exe
```

Building `streak` and `streak-ui` in one command unifies `rsmpeg` features and `streak.exe` then fails at startup. See [CLAUDE.md](CLAUDE.md) for more build notes (`vendor/rusty_ffmpeg` patch for bindgen).

## Architecture

```mermaid
flowchart LR
  A[WGC capture] --> B[GPU convert NV12]
  B --> C[HW encode AMF / NVENC]
  C --> D[(Ring buffer RAM / SSD)]
  E[WASAPI per-app audio] --> F[AAC tracks + master] --> D
  G[CS2 GSI] --> H[Clip policy] --> D
  D -->|hotkey / event| I[MP4 remux + markers]
  UI[streak-ui] <-->|named pipe| REC[streak.exe]
```

Cargo workspace: `streak-core` (config, buffer, IPC), `streak-capture`, `streak-encode`, `streak-audio`, `streak-games`, `streak` (recorder), `streak-ui` (Tauri 2 + Svelte 5). Full design, decisions and milestones: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Privacy

No telemetry, no accounts, no update pings. The only network socket in the code is the CS2 GSI listener bound to `127.0.0.1` (default port 38475); the UI's content security policy allows only local/IPC connections. Clips and logs stay on your disk.

## License

**TODO (owner):** no license file exists yet; choose one before making the repository public. FFmpeg is used under the LGPL as shared DLLs (`third_party/`, shipped next to the executables in the installer); its license text and source offer must accompany distributed builds.
