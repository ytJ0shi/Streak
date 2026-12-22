# KeyFraps layer

KeyFraps (separate app, https://github.com/ytJ0shi/KeyFraps-releases) has a "Streak mode". While Streak is recording, its overlay is hidden from
screen capture and Streak stores it as a separate video track, so the clip editor can switch it on or off.

Only rendered overlay pixels cross the process boundary: no key names, key codes or input events, and nothing is logged.
Neither side touches a game process.

## Shared memory v1

Pagefile-backed mapping `Local\KeyFraps.StreakLayer.v1`, created by KeyFraps while Streak mode is on, opened read/write by Streak.
Little endian. Total size `4096 + 3 * 8_294_400` bytes.

Header (offsets in bytes):

| Offset | Type | Writer | Meaning |
|---|---|---|---|
| 0 | u32 | KeyFraps | magic `0x4C53464B` (`"KFSL"`), written last during init |
| 4 | u32 | KeyFraps | version = 1 |
| 8 | u32 | KeyFraps | slot count = 3 |
| 12 | u32 | KeyFraps | slot capacity in bytes = 8294400 |
| 16 | u64 | KeyFraps | producer heartbeat, `GetTickCount64` ms, at least every 500 ms (also while hidden) |
| 24 | u64 | KeyFraps | latest frame number `n` (0 = none yet); its slot is `n % 3` |
| 32 | u32 | KeyFraps | `excluded`: 1 while `WDA_EXCLUDEFROMCAPTURE` is verified active on the overlay window |
| 36 | u32 | KeyFraps | `visible`: 1 while the overlay is shown |
| 40 | u64 | Streak | consumer heartbeat, `GetTickCount64` ms, every 500 ms, only while Streak can really record the layer |

Slot header `i` at `128 + 64 * i`:

| Offset | Type | Meaning |
|---|---|---|
| 0 | u64 | seqlock: `2n - 1` while frame `n` is being written, `2n` when complete |
| 8, 12 | i32 | x, y of the overlay window, physical virtual-desktop pixels |
| 16, 20 | u32 | width, height |

Pixels of slot `i` at `4096 + i * 8294400`: BGRA8, premultiplied alpha, top-down, stride `width * 4`.
The reader copies the slot and accepts it only if the seqlock is even, belongs to `n` and is unchanged after the copy.
Readers must validate `width * height * 4 <= capacity` and never trust header values.

Rules:
- KeyFraps excludes its window only while the consumer heartbeat is younger than 3 s, the frame fits a slot and edit mode is off.
  Otherwise the overlay is captured normally (baked in), so other recorders and a closed Streak keep working.
- A heartbeat older than 3 s means the other side is gone.
- Streak records blank frames while `excluded == 0` or `visible == 0`.

## Clip format

- The layer is an extra video track after the audio tracks, titled `Overlay`, without the default disposition. The game stays `v:0`, the layer is `v:1`.
- Frame: colour (premultiplied, on black) in the top half, alpha as grey in the bottom half. BT.709 limited range, both halves the same size.
- Position in the MP4 `comment` tag: `{"streak_layer":{"v":1,"x":0.0,"y":0.0,"w":0.0,"h":0.0}}`, in pixels of the main video; `w`/`h` is the size of one half as shown.
- The track may start later than the game track (KeyFraps started mid-clip); before that the overlay is absent or baked in.
- If the overlay is moved or resized while recording, a new layer starts. A clip contains only the newest layer.
- Players other than the Streak editor show the clip without the overlay. Exports with the overlay switched on burn it in; "Original" is a stream copy and keeps the separate track.
