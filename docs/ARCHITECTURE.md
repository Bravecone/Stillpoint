# Architecture

Stillpoint is written in Rust and uses Windows directly: Direct3D 11, Direct2D, DXGI, Media Foundation, and WASAPI, through Microsoft's `windows` crate. Only the Settings window uses a toolkit, [Slint](https://slint.dev).

## Processes

| Process | Lifetime | Loads the graphics driver |
|---|---|---|
| `stillpoint.exe` | The tray program: icon, menu, shortcuts, notifications. About 5 MB | Never |
| `stillpoint.exe --worker` | Screenshots: capture, selection, annotation in place. Starts on demand, ends when idle | Yes |
| `stillpoint.exe --recorder` | One recording | Yes |
| `stillpoint.exe --scroller` | One scrolling capture | Yes |
| `stillpoint.exe --editor` | One editor window | Yes |
| `stillpoint-settings.exe` | While Settings is open | No |

A graphics driver stays in the memory of a process until that process ends, often with about 100 MB. That is why the resident program never loads it. A fault of the driver also ends only the worker or the recorder, not the tray program.

The tray program talks to the worker through a private named pipe. It ends with the tray program (job object). If a recorder is interrupted, the tray program recovers the file, at the next start if necessary.

## Crates

```text
crates/
├── stillpoint-core/       Settings, geometry, file names, shortcuts, version
├── stillpoint-windows/    Window list, monitors and scaling, dialogs, focus
├── stillpoint-capture/    Screenshots: DXGI Desktop Duplication, GDI as fallback
├── stillpoint-output/     Image files, clipboard, saving without overwriting
├── stillpoint-annotate/   Marks, undo and redo, hiding, crop, kept parts
├── stillpoint-overlay/    Selection, toolbar, recording bar, editor
├── stillpoint-record/     Recording, reading, cutting, exporting
├── stillpoint-scroll/     Joining the pictures of a scrolling capture
├── stillpoint-ipc/        Named pipe between tray program and worker
├── stillpoint-setup/      Installing, updating, going back, removing
├── stillpoint-settings/   stillpoint-settings.exe
└── stillpoint-app/        stillpoint.exe: tray, worker, recorder, scroller, command line
```

## Screenshots

The screen is frozen first, and the selection happens on the frozen picture.

- **DXGI Desktop Duplication** keeps the picture on the graphics card, from capture to overlay. Only the selected part is read back. The first frame of a new session can be black and is therefore not used.
- **GDI** (`BitBlt`) is the fallback, for example in remote sessions.
- **The windows** are listed once, at the moment of freezing. Invisible, cloaked, and click-through windows are left out, and the visible frame comes from `DWMWA_EXTENDED_FRAME_BOUNDS`, without the invisible border.
- **Browser content viewports** are resolved lazily on first hover over a supported desktop browser and cached for the capture session (`stillpoint-windows::browser` and `stillpoint-overlay::browser_target`). Identification is centralized in `BROWSER_REGISTRY` matching both top-level window class and executable stem, covering mainstream Chromium (`Chrome_WidgetWin_1`) and Gecko (`MozillaWindowClass`) browsers and their preview channels, plus a conservative session-cached fallback for additional installed Windows browsers registered under `StartMenuInternet` (with structural verification so Electron, WebView2, CEF, and mail/reference apps remain untouched). Three native strategies are used: `ChromiumNative` (`Chrome_RenderWidgetHostHWND` child-window geometry, geometric docked DevTools filtering, and bounded UI Automation Views ancestry checks for sidebars), `ChromiumWebUi` (bounded UI Automation lookup of `webview-container` for Vivaldi's HTML-based shell), and `Gecko` (fast depth-1 UI Automation lookup of `#tabbrowser-tabpanels` -> active `deck-selected` tab container -> non-DevTools content `Pane` without entering webpage DOM trees). Native scrollbars (standard and 12-DIP thin Gecko scrollbars) are trimmed only when verified against the frozen desktop pixels. Window titles and webpage text are never read.

All coordinates are physical pixels.

**Limits set by Windows.** Protected videos, windows excluded from capture, the UAC prompt, and the lock screen are not captured, and Stillpoint does not try to. Windows of administrator programs can be captured, but [shortcuts are limited there](HOTKEYS.md).

## Scrolling capture

The worker selects the area (reusing the same cached browser content viewport detection when clicking inside a supported browser webpage). Then a process of its own (`--scroller`) shows the control bar, scrolls, joins, and writes the picture; the tray program treats it like every other capture.

| Part | Choice | Why |
|---|---|---|
| Pictures | Windows Graphics Capture of the one window | The control bar and windows in front are not in it |
| Scrolling | Wheel messages to the window under the area | No simulated input: pointer, keyboard, and focus stay with the user |
| Position, and which part scrolls | UI Automation, only the scroll position and the borders of what scrolls | Finds the end, the way back, and the pane in a larger area. Never read: text or names |
| Joining | `stillpoint-scroll`, without any Windows code | Can be tested exactly, with invented pages and a clock of its own |
| File | Finished rows go into a PNG at once | About 2.5 heights of the area stay in memory |

**A wrong picture is worse than none.** So:

- The distance comes from the pictures: edges in cells of 8 × 1 pixels vote for it, and then everything visible has to agree. If two distances are possible, neither is taken.
- The scroll position decides only where the pictures say nothing, such as in an empty stretch, and only if it agreed with them before. What is left out of the comparison there must have proven that it stays in place, like a header.
- A header or footer that lets the page shine through looks different in every picture. It is left out of the comparison only with proof: edges on it that stayed, up to the border of the picture, and a clear end. What remains then has to agree more strictly than usual, and there has to be more of it.
- Which part scrolls is what the program says first, and what the pictures prove second: a wrong answer is dropped at the first movement, and without an answer, columns that provably stayed in place are left out. What is around the pane comes from the first picture.
- Every finished row is checked once more: a piece that stayed in place while its surroundings moved, or content that was seen to move and is not there, stops the capture.
- A window can be read in the middle of drawing, with one part further than the rest. While the user scrolls, a picture therefore counts only if the next one agrees with all of it.
- What does not fit is tried again, first later, then with smaller steps, and then from the last good place one notch at a time. After a limited number of tries the capture stops and says why; what was joined until then can be kept.

Rows change after they were joined only if something had covered them, or loaded late. The limits are 60,000 rows and 120 million pixels.

## Recording

| Part | Choice | Why |
|---|---|---|
| Capture | Windows Graphics Capture | Records a window even when it is covered |
| Crop, scale, colour | Direct3D 11 video processor, BT.709 | Pictures stay on the graphics card |
| Encoding | Media Foundation with the encoder of the graphics card. The processor only if the user allows it | No codec has to be shipped |
| Format | H.264 up to 4096 pixels wide, AV1 as an option for larger areas | H.264 plays everywhere |
| File | Fragmented MP4 while recording, a normal MP4 at the end | A normal MP4 is lost if the recorder is interrupted |
| Sound | WASAPI, one thread for each source, AAC | – |

- Sound is placed on the clock of the video (`timeline.rs`), also when a device is late or its clock runs a little fast. A pause is cut at the same place in sound and picture.
- If nothing changes on the screen, the last picture is repeated about every 0.1 s.
- The recorder counts pictures that were missed and why, in `cache\last_recording.json`. The file contains no names, paths, or content, and the next recording overwrites it.
- The recording bar, the frame, and the tray menu are excluded from capture (`WDA_EXCLUDEFROMCAPTURE`).

## Editor

Pictures and recordings share one editor and one document: marks, crop, and one history. In a recording, each mark can have a time range, and there is a list of the parts that are kept.

| Shared (`stillpoint-overlay`) | Only for recordings (`stillpoint-record`, `editor/clip.rs`) |
|---|---|
| `viewfinder.rs`, `render.rs`: layout and drawing | `source.rs`, `hear.rs`: any picture and any stretch of sound |
| `logic.rs`, `input.rs`: tools, keyboard, mouse | `clip.rs`: film strip and playing |
| `d2d_draw.rs`: marks in the result | `export.rs`, `gif.rs`, `still.rs`: saving, GIF, finding still parts |

Graphics cards take pictures up to 16,384 pixels. Higher ones are drawn and exported in tiles (`tiles.rs`), and only the visible ones are on the graphics card.

**Rules for saving**

- The opened file is only read. A new file gets its final name when it is complete and checked.
- **Hide** with *Solid* replaces the pixels. In a recording this happens in every picture before it is encoded. The finished file is then decoded, and every hidden place must show only the solid colour (`check.rs`). Otherwise it is not kept.
- If a mark cannot be drawn, nothing is saved.

## Settings and data

`config.toml` and the captures are in `%LOCALAPPDATA%\Stillpoint`, or in `data` beside the program if `portable.txt` is there. All settings with explanations: [config.example.toml](config.example.toml). `lifecycle.json` holds the last 20 starts and ends; `stillpoint.exe --history` shows them.

## Installing

`stillpoint-setup` copies the unpacked files to `%LOCALAPPDATA%\Programs\Stillpoint`, compares every file with `release-manifest.json`, and replaces all files or none. The version before is kept in `StillpointBackups`. The PowerShell scripts in `scripts\` do the same for development and use the same folders, records, and lock.

Until 0.3.2 the program was called Aetherlight. The scripts can still take over from such an installation and go back to it.

## Variables for tests

| Variable | Effect |
|---|---|
| `STILLPOINT_TEST_SYNTHETIC_DESKTOP` | Generated pictures and sound instead of the screen and devices |
| `STILLPOINT_TEST_ISOLATED_ROOT` | Installs into this folder and a registry key of its own. **Without it, `--install`, `--rollback`, `--uninstall`, and `--restart` act on the real installation** |
| `STILLPOINT_CHANNEL`, while building | A build with its own settings and lock, beside the installed one |
