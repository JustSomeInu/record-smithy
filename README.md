# Record Smithy

**Record the screen, a window or a region, as MP4 or GIF.** For macOS, Windows and Linux, in English and German.

English · [Deutsch](README.de.md)

![Record Smithy](assets/screenshot.webp)

## What it does

- **Capture Monitor**: any connected display at native resolution, 30 or 60 FPS.
- **Capture Window**: live-refreshed list of open application windows (minimized, hidden and
  zero-size helper windows are filtered out). Resizing the window mid-recording never corrupts the
  stream: frames are padded or scaled to the size locked at the start.
- **Region**: full-screen drag-to-select overlay.
- **Screenshot**: takes a picture of the same monitor, window or region. The window moves out of the way for
  it (not on Wayland, where it can be minimized during the **Delay**). Then add arrows, boxes and text, hide
  something for good, crop, and save as PNG or JPEG or copy the picture.
- **Copy text**: takes the words out of a screenshot, ready to paste. It reads English, German and other
  languages in Latin letters, keeps columns in order and puts tabs between the cells of a table. Hidden and
  cropped parts are left out. The first time, the text recognition is downloaded (10 MB, shared by the Smithy apps).
- **Mic** toggle with a live RMS level meter and input device picker, plus **Sys Audio** for desktop
  audio (loopback on Windows and macOS, the PulseAudio/PipeWire monitor source on Linux). Both
  tracks are mixed into the MP4.
- **Single-app audio**: the Sys Audio **Source** picker records either all system audio or just one
  application, such as a game without your music or Discord. It needs PipeWire on Linux, Windows 10
  version 2004 or later, or macOS 13 or later. Apps are listed once they have played sound (on
  macOS, any app with a window). A browser's tabs and restarted streams are all picked up, and
  the track stays in sync while the app is silent.
- **Quality**: `Standard` (default, CRF 20) suits desktop work and nearly everything else; `High`
  (CRF 16, roughly twice the bitrate) keeps fast game footage sharp. Both are variable-bitrate,
  constant-quality encodes like HandBrake's RF setting, and the choice is remembered.
- **Delay**: optionally count down 3, 5 or 10 seconds after pressing Record (off by default). The
  toolbar can be minimized meanwhile, and the choice is remembered.
- **MP4** (default) or **GIF** output, **Record / Pause / Resume / Stop** with an elapsed timer, and
  a start/end trim bar before saving.
- **Size estimate**: roughly how big the MP4 is, shown while recording and updated as you trim,
  crop or change the speed.
- **Copy clip**: after saving, one click puts the file on the clipboard, ready to paste into a chat
  or a folder.
- **Recent**: the last six saved clips and screenshots, to open, copy or show in the file manager. The save
  dialog starts in the folder used last.
- **Send to**: with Cut Smithy or Shrink Smithy installed, a saved MP4 opens there with one click, and
  a screenshot in Image Smithy or PDF Smithy. Each app is offered once it has been started at least once.
- **Clip preview**: after recording, the trim panel shows the clip itself, with a filmstrip behind
  the trim bar and the exact start or end frame while you drag. Step either end one frame at a time,
  or play the kept part (silent) before saving.
- **Cut out a piece**: takes one or several pieces out of the middle. Drag the ends of a piece on the bar or
  step them by one frame; **Restore** brings it back. Sound and picture stay in step, and the preview skips it.
- **Undo** (Ctrl+Z, on macOS Cmd+Z) takes back every change made in the edit panel.
- **Crop**: drag on the clip preview to keep only part of the picture, then move it or pull its edges
  and corners. Exact values can be typed in, and **Reset** brings back the whole picture.
- **Speed**: save at 0.5x, 1x, 1.5x, 2x or 4x. The sound follows at its normal pitch. Crop and speed
  work for both MP4 and GIF.

The language is chosen at the top right: English, German, or **Automatic**, which follows the system.

The window opens where it was closed. If something goes wrong, **Copy error report** puts the details
on the clipboard to pass on; nothing is sent, and the name of the home folder is left out.

### Advanced

The **Simple | Advanced** switch in the header adds a row of options. All of them are off at first.

- **Mouse clicks**: draws a ring around every click into the recording (MP4 and GIF), not onto the
  screen. Only the mouse button and its position are looked at, and only while recording. Not
  available on Wayland, where apps cannot see clicks in other windows.
- **Camera**: shows a webcam in a corner of the recording, in three sizes. The camera is only on while
  recording. If it is missing or fails, the recording goes on without it.
- **Hotkeys**: start, stop, pause and resume while another app is in front, with keys of your choice
  (Ctrl+Alt+R and Ctrl+Alt+P at first), and take a screenshot if that is switched on too (Ctrl+Alt+S). On Wayland the desktop has to support global shortcuts, and
  it may choose other keys. While this is off, nothing is registered.
- **Hide**: in the edit panel, drag over what nobody should see. The area is blurred beyond recovery or
  filled with black for the whole clip.
- **Arrow, Box, Text**: in the edit panel, draw on the clip in six colours and three sizes. Each mark can be
  moved and removed, and is shown for the whole clip or between two times. MP4 and GIF get them exactly as
  the preview shows them.
- **When finished**: play a sound, open the folder, or put the computer to sleep once a clip is saved.
  Sleep counts down 30 seconds first and can be cancelled. It is off again when the app is closed.

## Download

Take the file for your system from the [latest release](https://github.com/JustSomeInu/record-smithy/releases/latest). Everything the app needs is included.

| System | File |
| --- | --- |
| macOS (Apple chip) | `Record-Smithy_<version>_aarch64.dmg` |
| Windows (64-bit) | `Record-Smithy_<version>_x64-setup.exe` |
| Linux (64-bit) | `Record-Smithy_<version>_amd64.AppImage` |

[Smithy Hub](https://github.com/JustSomeInu/smithy-hub/releases/latest) installs and updates all Smithy apps in one place.

To check a download, put `SHA256SUMS.txt` from the same page next to it and run
`sha256sum -c --ignore-missing SHA256SUMS.txt` (macOS: `shasum -a 256 -c --ignore-missing SHA256SUMS.txt`).
On Windows, compare the result of `Get-FileHash <file>` in PowerShell with the list.

### First start

The apps are not signed with a paid certificate, so macOS and Windows warn once.

- **macOS:** open the app and close the warning. Then go to **System Settings → Privacy & Security**,
  scroll down to the note about Record Smithy and choose **Open Anyway**.
- **Windows:** when SmartScreen appears, choose **More info**, then **Run anyway**.
- **Linux:** make the `.AppImage` executable (file properties, or `chmod +x`) and start it.

On macOS, also allow Record Smithy under **System Settings → Privacy & Security → Screen & System Audio
Recording**. The system asks for the **Microphone** and the **Camera** when they are first switched on.

### Updating

Install the new version over the old one: run the new `-setup.exe`, replace the app in
Applications, or swap the `.AppImage`. Settings are kept.

## How to use it

1. Choose **Capture Monitor**, **Capture Window** or **Region**.
2. Switch on **Mic** and **Sys Audio** if the clip needs sound.
3. Press **Record**, then **Stop**.
4. Trim the ends, crop or change the speed if you like, and save.
5. **Copy clip** puts the finished file on the clipboard, ready to paste into a chat.

## Settings explained

### Always shown

| Setting | What it means |
| --- | --- |
| Capture Monitor, Capture Window, Region | What to record: a whole screen, one window, or an area you draw. |
| Mic, Mic input | Records the microphone, and which one. The bar shows how loud it is. |
| Sys Audio, Source | Records what the computer plays: everything, or only one app. |
| Format | **MP4** for normal videos with sound. **GIF** for short loops: no sound, at most 1280 pixels wide and 30 frames per second. |
| Frame rate | **30** suits most things. **60** is smoother for games and makes larger files. |
| Quality | **Standard** suits nearly everything. **High** keeps fast movement sharp and needs about twice the space. |
| Delay | Waits 3, 5 or 10 seconds after you press Record or Screenshot. Off at first. |

### After recording

| Setting | What it means |
| --- | --- |
| Start, End | Cut off what you do not need at either end. |
| Cut out a piece | Removes something from the middle. |
| Crop | Keeps only part of the picture, by dragging or with numbers. |
| Speed | From half speed (0.5x) to four times as fast (4x). |
| Hide (Advanced) | **Blur** or **Black** over an area, for the whole clip. |
| Arrow, Box, Text (Advanced) | Color, size and whether it shows for the **whole clip** or **from–to** two times. |

### Advanced

| Setting | What it means |
| --- | --- |
| Mouse clicks | Draws a ring around each click in the recording. |
| Camera | Shows a webcam in a corner of your choice, in size S, M or L. |
| Hotkeys | Keys for start and stop, pause and screenshot that also work in other apps. Click a key to change it. |
| When finished | Play a sound, open the folder, or put the computer to sleep after saving. |
| New versions | Asks GitHub once per start whether there is a newer version. On at first. |

## Privacy

Recordings stay on the computer; nothing is uploaded. **Copy text** also reads the picture on the computer; only the text recognition itself is downloaded, once, when the button is first used. Once per start the app asks GitHub whether there is a newer version. This can be turned off, and nothing is installed by itself.

## For developers

### Building

```bash
cargo build --release
```

Linux needs the development packages for PipeWire, xcb, Wayland, D-Bus and ALSA (the list is in
`.github/workflows/release.yml`).

`ffmpeg` is looked up in this order: the `CLIP_FORGE_FFMPEG` environment variable, next to the
executable, inside the platform bundle (`Contents/Resources` on macOS, `../lib/clip-forge` on Linux),
then `PATH`.

#### Packages

- **macOS (.dmg)**: `./build_macos.sh` builds `dist/Record Smithy.app` and
  `dist/Record-Smithy_<version>_aarch64.dmg`, downloading a static ffmpeg into `vendor/` if needed.
- **Windows and Linux**: `scripts/package_windows.sh` and `scripts/package_appimage.sh`, after
  `cargo build --release` and `scripts/fetch_ffmpeg.sh`.

Every package is checked against the 200 MB size budget.

### Releases

Set the version in `Cargo.toml`, commit, and push the tag `v<version>`.
`.github/workflows/release.yml` stops if the two do not match. It builds the three files into a draft,
adds `SHA256SUMS.txt` and publishes the release once every build has succeeded. Started by hand,
the workflow only builds and tests; it keeps nothing.

### How it works

Capture, audio and encoding each run on their own worker thread, connected by bounded channels, so
the UI never blocks. The capture loop is paced with `Instant` deadlines and repeats the previous
frame when a grab runs late, so video length always matches wall-clock time and the audio track.
Raw RGBA frames are piped into `ffmpeg` (`libx264`, `yuv420p`, even-dimension padding); audio is
captured through a lock-free ring buffer into WAV files and muxed as AAC when saving. A clip that was
trimmed, cropped or changed in speed is encoded again; an untouched one is copied as it is. GIFs are
encoded with `gifski`.

## License

Copyright © 2026 JustSomeInu. Free software under the [GNU General Public License](LICENSE), version 3 or
later. It comes without any warranty. Together with gifski, which it contains, the app is covered by the
[AGPL](LICENSE-AGPL), version 3.

## Third-party parts

The bundled `ffmpeg` builds are GPL-licensed, see <https://ffmpeg.org/legal.html>. GIFs are made with [gifski](https://gif.ski), licensed under the AGPL, version 3 or later.

The models behind **Copy text** are downloaded once, on first use, and are not part of the app: `ocrs` text detection (https://github.com/robertknight/ocrs) and PaddleOCR PP-OCRv5 Latin recognition (https://github.com/PaddlePaddle/PaddleOCR, Apache License 2.0, ONNX version from https://huggingface.co/monkt/paddleocr-onnx).
