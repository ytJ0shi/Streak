# Spike A: WGC -> D3D11 VideoProcessor -> FFmpeg AMF (zero-copy) -> MP4

Fully GPU-resident capture+encode pipeline on ONE `ID3D11Device` (created with `VIDEO_SUPPORT`, on the adapter that drives the primary monitor).

```
WGC (BGRA texture, our device) -> fixed-clock pacing (latest texture, repeat if none)
 -> ID3D11VideoProcessor (BGRA->NV12 BT.709 limited, optional downscale) -> FFmpeg pool texture (D3D11VA)
 -> hevc_amf / h264_amf / av1_amf (AMF via D3D11, no CPU readback) -> MP4
```

## Run
```
cargo build --release -p spike-capture-encode
.\run.ps1 --seconds 30 --fps 60 --codec hevc_amf --bitrate 20      # adds FFmpeg DLLs to PATH
.\run.ps1 --size 1280x720 --bitrate 10 --codec h264_amf --rc vbr_peak --quality speed --usage lowlatency
.\measure-ffmpeg.ps1 -Seconds 30                                   # ffmpeg CLI baseline
```
Other args: `--cursor`, `--border` (keep yellow border; default tries `IsBorderRequired=false`), `--rc` (vbr_peak, vbr_latency, qvbr, hqvbr, cbr), `--out`.
Runtime DLLs: `third_party/.../bin` must be on PATH (run.ps1 does it) or copied next to the exe.
Output goes to `out/` (gitignored). Motion source used: `ffplay -f lavfi -i testsrc2=s=1280x720:r=60 -noborder` windowed on the primary monitor.

## Crates
- `windows` 0.62.2 directly (not `windows-capture`: it creates its own device; we need capture, VideoProcessor and encoder on one device)
- `rsmpeg` 0.18.0 (ffmpeg8 feature, `link_system_ffmpeg`) + `rusty_ffmpeg` 0.16.7, FFmpeg 8.1 LGPL shared (BtbN), `clap` 4, `anyhow`
- AMF via FFmpeg's D3D11VA hwcontext: `AVHWDeviceContext(D3D11VA)` with `device` = our device; `AVHWFramesContext(D3D11, NV12)`; `hw_frames_ctx` set on the encoder. The struct layouts of `AVD3D11VADeviceContext`/`AVD3D11VAFramesContext` are mirrored by hand in `src/enc.rs` (rusty_ffmpeg doesn't bind `hwcontext_d3d11va.h`).

## Results (RX 7800 XT, 1920x1080@144 Hz SDR monitor, 30 s, 60 fps out, hevc_amf, 20 Mbit/s vbr_peak, speed, lowlatency)
Screen content was not static (ffplay testsrc2 + a live UI), so WGC arrival counts and CPU vary run to run (~3-7 %).

| | ours (rsmpeg + VideoProcessor) | ffmpeg CLI (`gfxcapture` -> hevc_amf) |
|---|---|---|
| process CPU (kernel+user, avg) | 6.9 %, 6.3 %, 3.1 % of one core (= 0.2-0.4 % of 16 logical) | 4.9 %, 5.0 %, 7.5 % of one core |
| working set | 69 MB (peak 69) | 77 MB peak |
| output frames | 1800 emitted / 1800 ticks, 0 dropped, 0 late wakeups, 0 pool misses | 1800, drop=0 |
| duplicated (no new capture) | 1 (moving content) to 1146 (mostly static desktop) | 341 |
| WGC frames superseded (144 Hz capture > 60 fps out) | 25 - 1652 (by design) | n/a |
| ffprobe | hevc Main, 1920x1080, yuv420p, tv/bt709, 60/1, 29.98 s, 1800 frames | hevc, 1920x1080, yuvj420p, 60/1, 30.0 s |
| bitrate | 19.9 Mbit/s (moving content) | 19.0 Mbit/s |

Other configs (10 s): h264_amf 1080p60 ok (3.1 % core); av1_amf ok but **1920x1082** output (confirmed padding); 1280x720 downscale in the VideoProcessor ok (3.3 %); 144 fps output ok (4.8 %), 1440 frames, ffprobe 144/1.
GPU load was not measured (no GPU counters in this spike).

## Problems found
1. **(Resolved in M1: `vendor/rusty_ffmpeg` with bindgen 0.73, prebuilt binding removed.) bindgen/libclang 23 emits opaque structs** (AVFormatContext, AVOption, ...) for FFmpeg 8.1 headers, so rsmpeg doesn't compile. Workaround: `FFMPEG_BINDING_PATH` (in `.cargo/config.toml`) points at `ffi/binding.rs`, the prebuilt FFmpeg 8.0 binding shipped in rusty_ffmpeg (same sonames/ABI as 8.1), with two local patches: `av_parser_init` param type, and errno constants (`EAGAIN` 35 -> 11, `ENOSYS`; the prebuilt file was generated on macOS, which silently broke `receive_packet` EAGAIN handling). Before M1: install an older LLVM (e.g. 18/19) and drop the prebuilt binding, or keep this file.
2. `FFMPEG_DLL_PATH` must point at the `lib` directory (all libs link), not at `avcodec.lib`: changed in `.cargo/config.toml`.
3. **NV12 array textures fail** with `E_INVALIDARG` (`Could not create the texture 80070057`) when `initial_pool_size > 1`, both in our code and in ffmpeg's own `scale_d3d11=format=nv12`. We use `initial_pool_size = 0` (dynamic pool of single textures, reused by AVBufferPool). Works and is zero-copy. Cause not investigated (driver or BindFlags combination).
4. FFmpeg CLI: `gfxcapture ... hwmap, scale_d3d11` fails for the same reason; the working baseline feeds gfxcapture's BGRA d3d11 frames straight into hevc_amf (AMF converts internally). Default `max_framerate=60`.
5. WGC only delivers frames when the screen changes; pacing must repeat the last frame (done). `SetIsBorderRequired(false)` worked without extra consent on this Win11 box; `SetMinUpdateInterval(1ms)` removes the rate cap (~144 fps arrivals seen).
6. rsmpeg 0.18 targets FFmpeg 8.0 headers: AVCodecContext/AVFrame/AVStream fields need raw-pointer writes (no DerefMut).

## Recommendation for M1
- Keep this architecture (`windows` crate + own device + VideoProcessor + rsmpeg/D3D11VA AMF). CPU is at or below the ffmpeg CLI and tiny in absolute terms; memory ~70 MB before the ring buffer.
- Move the capture/pacing/convert code into `streak-capture`, the encoder + mux into `streak-encode`; encode on its own thread via a bounded channel (as here). For the ring buffer keep packets (`AVPacket`) instead of muxing; remux on save.
- Fix the FFmpeg binding story first (see problem 1) and decide hevc_amf `usage`/`rc` defaults (vbr_peak + speed + lowlatency works; qvbr was accepted but not evaluated for quality).
- Next measurements: GPU utilisation/impact while a game runs (the real target), long-run (hours) leak check, display mode changes / monitor switch (recreate the capture item), HDR off assumed.
