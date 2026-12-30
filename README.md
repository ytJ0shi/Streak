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
  <a href="https://github.com/ytJ0shi/Streak/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/ytJ0shi/Streak?label=latest&color=6f5cff"></a>
  <a href="LICENSE"><img alt="License: GPL-3.0" src="https://img.shields.io/badge/license-GPL--3.0-blue"></a>
</p>

<p align="center">
  <a href="https://github.com/ytJ0shi/Streak/releases/latest"><b>Download</b></a> ·
  <a href="#usage">Usage</a> ·
  <a href="#supported-games">Supported games</a> ·
  <a href="#feedback">Feedback</a>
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
- **Library**: thumbnails, hover preview, badges, favourites, live updates, recycle-bin cleanup that keeps favourites. Sort clips into your own folders (one clip can be in several; the files stay where they are). New CS2 clips are also sorted by the weapons you got kills with. Export a whole folder with one click, with the kill markers as JSON files if you like.
- **Editor**: trim, slow motion and fast forward (0.25× to 4×), per-track volume, export presets (Discord up to 20 MB, Nitro Basic up to 50 MB, YouTube, Original stream-copy).
- **KeyFraps overlay layer**: with [KeyFraps](https://github.com/ytJ0shi/KeyFraps) in Streak mode, the key overlay is recorded as its own layer, so you can show, hide, move or resize it after the clip was made.
- **In-app updates**: Streak tells you when a new version is out; one click installs it.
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

1. Download `Streak_<version>_x64-setup.exe` from the [latest release](https://github.com/ytJ0shi/Streak/releases/latest) and run it. No admin rights needed; you choose the folder.
2. The installer has no paid code-signing certificate, so Windows SmartScreen may warn about an unknown publisher. Choose **More info**, then **Run anyway**.

**Requirements:** Windows 11 x64 and a GPU with a hardware video encoder. AMD is tested, NVIDIA is less tested, Intel Quick Sync has no dedicated support yet.

**Updates:** Streak checks for a new version when you open its window (can be turned off in Settings, General). Nothing is installed until you click. Every update is signed, and Streak refuses files whose signature doesn't match. Installing restarts Streak, which clears the replay buffer.

Uninstalling keeps your clips and settings.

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

No telemetry, no accounts, and your clips and logs stay on your disk. Streak uses the network for two things only:

- **Update check**: the Streak window asks GitHub for the latest version. GitHub sees your IP address, as with any download. You can turn the automatic check off.
- **CS2 events**: CS2 sends events such as kills directly to Streak on your own computer. This never leaves your PC, and other devices can't connect to it (local address `127.0.0.1`, default port 38475).

## Feedback

Found a bug or have a wish? Fill in the [feedback form](https://forms.gle/7MhNZbYrzYPLuUXE8) (no account needed) or [open an issue](https://github.com/ytJ0shi/Streak/issues). For bugs, please add your Streak version, GPU and game. Logs are in `%LOCALAPPDATA%\Streak\logs`; read through them before you share them.

## Check out KeyFraps

[**KeyFraps**](https://github.com/ytJ0shi/KeyFraps) is open source too and shows your key presses, CPS and mouse movement as an overlay for your clips. It works on its own and pairs with Streak: turn on Streak mode in KeyFraps, and you can decide in Streak's editor whether the overlay is in the clip.

## License

Streak is free software under the [GNU General Public License v3.0](LICENSE). Copyright (C) 2026 ytJ0shi.

FFmpeg is included as separate, replaceable DLLs under the LGPL v3. The licenses of all bundled components are installed with Streak (Settings, General, Licenses). Streak is not affiliated with Valve, Epic Games, Riot Games, Ubisoft or any anti-cheat vendor.
