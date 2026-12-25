# Architecture

Stillpoint is written in Rust and uses Windows directly: Direct3D 11, Direct2D, DXGI, Media Foundation, and WASAPI, through Microsoft's `windows` crate. Only the Settings window uses a toolkit, [Slint](https://slint.dev).

## Processes

| Process | Lifetime | Loads the graphics driver |
|---|---|---|
| `stillpoint.exe` | The tray program: icon, menu, shortcuts, notifications. About 5 MB | Never |
| `stillpoint.exe --worker` | Screenshots: capture, selection, annotation in place. Starts on demand, ends when idle | Yes |
| `stillpoint.exe --recorder` | One recording | Yes |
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
├── stillpoint-ipc/        Named pipe between tray program and worker
├── stillpoint-setup/      Installing, updating, going back, removing
├── stillpoint-settings/   stillpoint-settings.exe
└── stillpoint-app/        stillpoint.exe: tray, worker, recorder, command line
```

## Screenshots

The screen is frozen first, and the selection happens on the frozen picture.

- **DXGI Desktop Duplication** keeps the picture on the graphics card, from capture to overlay. Only the selected part is read back. The first frame of a new session can be black and is therefore not used.
- **GDI** (`BitBlt`) is the fallback, for example in remote sessions.
- **The windows** are listed once, at the moment of freezing. Invisible, cloaked, and click-through windows are left out, and the visible frame comes from `DWMWA_EXTENDED_FRAME_BOUNDS`, without the invisible border.

All coordinates are physical pixels.

**Limits set by Windows.** Protected videos, windows excluded from capture, the UAC prompt, and the lock screen are not captured, and Stillpoint does not try to. Windows of administrator programs can be captured, but [shortcuts are limited there](HOTKEYS.md).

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
