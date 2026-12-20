# Streak – project notes

- Architecture and milestones: `docs/ARCHITECTURE.md`. Keep it in sync with major decisions.
- Target: Windows 11 x64, Rust stable (MSVC). Dev GPU: AMD RX 7800 XT (AMF).
- FFmpeg 8.1 LGPL shared build lives in `third_party/ffmpeg-n8.1-latest-win64-lgpl-shared-8.1/` (gitignored; BtbN release asset `ffmpeg-n8.1-latest-win64-lgpl-shared-8.1.zip`). Build env vars are set in `.cargo/config.toml`. The DLLs must sit next to the exe or be on PATH at runtime.
- libclang (bindgen) comes from LLVM at `C:\Program Files\LLVM\bin`. bindgen 0.71 emits opaque structs with libclang 23, so `[patch.crates-io]` in the root `Cargo.toml` uses `vendor/rusty_ffmpeg` (rusty_ffmpeg 0.16.7 with bindgen bumped to 0.73); bindings are generated from the real 8.1 headers. After changing FFmpeg headers run `cargo clean -p rusty_ffmpeg -p rsmpeg`.
- To run binaries that use FFmpeg, put `third_party\...\bin` on PATH (see `spikes/capture-encode/run.ps1`).

## Hard rules
- Never inject into, hook, or read/write memory of game processes. The only allowed handle to a game process is `PROCESS_QUERY_LIMITED_INFORMATION` to read its exe name (game detection); no other access rights. Never log keystrokes.
- Before supporting a new game, write `docs/anticheat/<game>.md` and get it reviewed.
- Capture-path code must stay GPU-resident (no CPU readback of frames). Approved exception: the small Fortnite HUD ROI (~8 KB) for event detection, read back non-blocking and only while the log-derived gate says the player is alive in a match.
- Anything visible on screen from Streak itself (toasts) uses `WDA_EXCLUDEFROMCAPTURE`.
- Build `streak` and `streak-ui` in separate cargo invocations: building both in one command unifies rsmpeg features and the resulting `streak.exe` fails at startup ("entry point not found"). The installer is built with `scripts/package.ps1` (output: `target\release\bundle\nsis\Streak_<ver>_x64-setup.exe`).
- Logs: `%LOCALAPPDATA%\Streak\logs`.
