<div align="center">

<img src="images/icon.png" width="96" alt="">

# Stillpoint

A lightweight, native Windows utility for screenshots, screen recording, and visual documentation.
Open source, written in Rust.

[Download](../../releases/latest) · [Guide](docs/GUIDE.md) · [Changes](CHANGELOG.md) · [Security and privacy](SECURITY.md) · [Building](docs/BUILDING.md)

</div>

![The editor: hiding an address and a phone number, then adding a box, a text, an arrow, and numbered steps](images/annotate.gif)

Press a key, click a window or drag an area, and the picture is ready to paste. Annotate only when you need to. Recordings work the same way and open in the same editor. Everything is saved on your computer.

## What it does

**Screenshots**
- One key for a window, an area, or a whole screen; repeat the last area, or capture after a delay
- [Scrolling capture](docs/GUIDE.md#capture-a-long-page): a long page or list as one picture
- Copy to the clipboard, save automatically, or both
- Annotate right where you captured, or in the editor

**Editor for pictures and recordings**
- Arrows, lines, boxes, ellipses, marker, pen, text, and numbered steps
- Crop, resize, and save as PNG, JPG, or BMP
- **Hide** paints over private details, so that the original pixels are not in the saved file

**Screen recording**
- Record a window, an area, or a whole screen as MP4, at 30 or 60 pictures per second
- Computer sound and microphone, both off until you switch them on
- Trim, cut, crop, and remove parts in which nothing moves
- Marks that appear only for part of the recording
- Save as MP4 or GIF

## A look around

**Pictures.** The canvas is free; the tools float below it.

![The picture editor with numbered steps, an arrow, and two hidden fields](images/editor.png)

**Recordings.** The same tools, plus a film strip. The grey part is cut out; the bars show when a mark is visible.

![The editor with a recording: film strip, a part that is cut out, and bars that show when each mark is visible](images/recording-editor.png)

**Record.** Choose a region, window, or screen. The size of the video is shown before you start.

![An area selected for recording, with the size of the video above and a bar with Record, sound, and quality below](images/record.png)

**Annotated capture.** Mark something without opening a window.

![A captured area with the small annotation toolbar beside it](images/annotated-capture.png)

<table><tr>
<td width="38%"><img src="images/tray.png" alt="The menu of the tray icon: Capture, Record, the latest capture, and switches for clipboard and saving"></td>
<td><img src="images/settings.png" alt="Settings, page Recording, in the light theme"></td>
</tr></table>

*The pictures show the real program with an invented shop program. Shortcuts in them differ from the standard ones.*

### From key to recording

1. Press `Ctrl+PrintScreen`, or choose **Record** in the tray menu.
2. Click a window, drag an area, or press `F` for the whole screen. Switch on **Sound** or **Mic** if you need them.
3. Press `Enter`. A frame marks what is recorded: red while recording, amber while paused. The frame and the controls are not in the video.
4. Press the shortcut again. The MP4 is saved, and **Edit** opens it.

## Get started

1. Download `Stillpoint-…-portable.zip` from the [latest release](../../releases/latest).
2. Unpack it into a folder of your own, for example `Documents\Stillpoint`.
3. Start `stillpoint.exe`. Its icon appears in the taskbar, perhaps under the arrow `^`.

That is all; nothing has to be installed. Settings and captures stay in the `data` folder beside the program.

Every release lists SHA-256 checksums. Its builds are reproducible: the same source with the same tools gives the same files, byte for byte ([how to compare](docs/BUILDING.md#reproducible-builds)).

**Install it, if you like.** Settings → **General** → **Install on this computer** copies Stillpoint into your user account, with your settings and captures. You choose whether it gets entries in the Start menu and starts with Windows. The same page later goes back to the version before or removes Stillpoint; captures and recordings always stay. Neither way needs administrator rights. [More about installing, updating, and removing](docs/GUIDE.md#start-install-update-remove).

> [!NOTE]
> **Stillpoint is not code-signed.** Windows therefore cannot name a verified publisher, and may show a warning or block the start. Compare the [checksum](docs/GUIDE.md#check-the-download) before you start it. If "Windows protected your PC" appears, **More info** and then **Run anyway** start it, where your computer's rules allow that.

## Shortcuts

| Key | What happens |
|---|---|
| `PrintScreen` | Capture: click a window or drag an area |
| `Shift+PrintScreen` | Capture and annotate in place |
| `Ctrl+PrintScreen` | Record, and stop recording |
| `Space`, `M`, `Esc` | While selecting: annotate, magnifier, cancel |

All shortcuts can be changed in Settings. If another program already uses one, Stillpoint says so and does not take it away. The [guide](docs/GUIDE.md#shortcuts-in-the-editor) lists the keys of the editor.

## Privacy

- No account, no telemetry, no advertising, no automatic update. Stillpoint has no function that uses the network, and its two programs load none of Windows' networking libraries themselves.
- Captures and recordings are saved in the folder you choose, and nowhere else. If that folder is synchronised, for example by OneDrive, the service behind it gets them too.
- It does not watch the keyboard. Windows reports only the shortcuts you set; the keys you press in its own windows are used there.
- The microphone and the computer's sound are opened only while recording, and only if you switched them on.
- It runs with normal user rights and never asks for more.

This describes how the programs are built and what our own tests check. No outside party has examined them. The source is here, so you can check it yourself.

Details, limits, and how to report a problem: [SECURITY.md](SECURITY.md).

## Requirements

- Windows 11, 64-bit (x64). It has been tested on one computer so far. Windows 10 and ARM computers have not been tested.
- For recording, a graphics card that can encode H.264 video. Without one, Settings can allow the processor to do it, at up to 1920 pixels and 30 pictures per second.
- About 25 MB of disk space, plus your captures. An installed copy also keeps up to five earlier versions, about 25 MB each.

Measured on one fast development computer: about 5 MB of memory while waiting in the tray, and less than a tenth of one processor core for recording 5120 × 2160 at 60 pictures per second. That computer has a graphics card with its own video encoder; other computers will differ.

## Known limits

- The programs are not code-signed, and there is no automatic update.
- Windows does not pass `PrintScreen` on while a program running as administrator is in front. A second shortcut with Ctrl or Alt works there ([why, and how](docs/GUIDE.md#printscreen-does-nothing)).
- H.264 recordings are at most 4096 pixels wide; larger areas are reduced, or saved as AV1 if the graphics card can do that.
- HDR screens and several screens with different scaling have not been tested systematically.
- Scrolling capture goes down only, not sideways, and up to 60,000 pixels. Pages in which every row looks the same cannot be joined ([more](docs/GUIDE.md#capture-a-long-page)).
- **Blur** is only for looks. Use **Hide** with *Solid* for anything private.

## Build from source

Needs Windows 11, [Rust](https://rustup.rs), the Visual Studio C++ build tools with a Windows SDK, and PowerShell 7.

```powershell
git clone https://github.com/Bravecone/Stillpoint.git
cd Stillpoint
cargo fetch --locked
cargo test --workspace --locked
pwsh -NoProfile -File .\scripts\build-release.ps1
```

The programs are then in `target\release`. Packages, further tests, and how to compare a download with the source: [docs/BUILDING.md](docs/BUILDING.md).

| Path | Content |
|---|---|
| `crates\` | The application ([architecture](docs/ARCHITECTURE.md)) |
| `scripts\` | Build, package, install, and tests |
| `prototypes\recording\` | `recprobe`, a test tool for the recorder. Not part of the application |

Issues and contributions are welcome. Stillpoint is provided as it is: there is no promise of support, response times, or future versions. Each version is published here as one commit, so an accepted change appears with a later version, if there is one.

## Licence

[MIT](LICENSE.txt). Copyright (c) 2026 Bravecone.

The libraries in the programs keep their own licences: [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt). The Settings window is made with [Slint](https://slint.dev), used under its royalty-free licence. If you distribute a changed version, keep the "Made with Slint" box in Settings, or use Slint under another of [its licences](https://slint.dev/legal/).
