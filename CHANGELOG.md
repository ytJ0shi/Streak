# Changelog

## 1.7.0

- **Export a whole folder**: one click exports every clip in a folder, each one cut to its In and Out points. You can also save the kill markers as JSON files.
- **Previous, next and delete in the editor**: move through your clips or remove one without going back to the library.
- **Edited clips in the library**: the hover preview plays from In to Out, edited clips are marked "Edited", and a "Not edited" filter shows what is left to do.
- **Microphone dropdown**: pick your microphone from a list of inputs and outputs instead of typing its name.
- **Keep apps out of the System track**: choose apps that should not be recorded on the System track.
- **Update notes in the app**: see what an update changes before you install it, and what changed afterwards.
- Fixed: the library keeps its place when you come back from the editor.
- Fixed: trimmed clips start at the In point when reopened.
- Fixed: the markers (chapters) in exported clips had wrong times after changing the speed or cutting the start.

## 1.6.0

- **Speed in the editor**: slow down or speed up a clip from 0.25× to 4×, in the preview and in Discord and YouTube exports. It applies to the whole selection. "Original" exports stay at normal speed.
- **Keep pitch**: voices and sounds keep their normal pitch at any speed. Turn it off and slow motion sounds deeper, fast forward higher.
- **Reset sliders**: Alt+click or double-click puts volume, overlay size and speed back to normal.

## 1.5.0

- **Folders**: sort clips in the library into your own folders. A clip can be in several folders, and the files stay where they are on disk.
- **CS2 weapons**: new clips are sorted by the weapons you got kills with. A clip with several weapons shows up under each of them. Grenade kills can end up under the wrong weapon.

**CS2 players:** restart CS2 once after the update so it starts sending the weapon. Older clips have no weapon data.

## 1.4.1

- Fixed: after switching between RAM and SSD at the wrong moment, the replay buffer could get stuck in RAM and keep growing
- README: clearer explanation of how CS2 events work

## 1.4.0

First public release of Streak, a lightweight game clipper for Windows 11.

- Always-on replay buffer: press a hotkey and the last seconds are saved, without re-encoding
- Six separate audio tracks (game, Discord, music, mic, system and a master mix)
- Automatic clips from CS2 and Fortnite events
- Library and editor with trim, per-track volume and export presets for Discord and YouTube
- Works with [KeyFraps](https://github.com/ytJ0shi/KeyFraps-releases): show or hide the key overlay after the clip was made
- Signed in-app updates, installed only when you click

NVIDIA cards are less tested than AMD.
