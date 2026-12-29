# Guide

## Start, install, update, remove

Stillpoint runs from any folder of yours. Installing it is optional and adds entries in the Start menu, starting with Windows, and a way back to earlier versions.

| | Unpacked (portable) | Installed |
|---|---|---|
| **Start** | `stillpoint.exe` in the folder | Start menu → Stillpoint |
| **Settings and captures** | `data` beside the program | `%LOCALAPPDATA%\Stillpoint`, unless you choose another folder for captures |
| **Update** | Tray menu → **Exit**, then unpack the new zip over the folder. `data` stays | Unpack the new zip into a new folder, start `stillpoint-settings.exe` there, and choose **Update** |
| **Go back** | Keep the old zip | Settings → General → **Go back to …** |
| **Remove** | Exit, save what you need from `data`, delete the folder | Settings → General → **Remove Stillpoint…**, or Windows Settings → Apps |

A portable copy can also be moved, for example to a USB drive: exit first, then move the whole folder. The file `portable.txt` keeps settings and captures in `data`; without it they are kept as in an installed copy.

### Install on this computer

Start the unpacked copy, open Settings from the tray menu, and choose **Install** on the page General. No administrator rights are needed, and other users of the computer are not affected.

- The programs go to `%LOCALAPPDATA%\Programs\Stillpoint`. Every file is compared with the list in the download first and again afterwards.
- Your settings and captures are **copied**. The unpacked folder stays as it is; delete it when you no longer need it. If Stillpoint was installed before, the settings and captures there stay, and those of the unpacked copy are not taken over.
- Nothing is installed while the editor has unsaved edits or a recording runs.
- An update saves the version before it. Up to five are kept.

**Removing** deletes the programs, their earlier versions, and the shortcuts. **Captures and recordings are never deleted.** Settings stay too, unless you say otherwise when asked. One file, `stillpoint-removed-….tmp`, can remain in the folder for temporary files (`%TEMP%`), because a program cannot delete itself while it runs. You can delete it.

### Check the download

In PowerShell, in the folder of the download:

```powershell
Get-FileHash .\Stillpoint-*-portable.zip
```

The result must match the line in `SHA256SUMS.txt` of the same release.

## Take a screenshot

`PrintScreen`, then click a window or drag an area. The picture is copied to the clipboard. Settings → **Output** switches automatic saving on and sets the folder and file names.

In supported desktop browsers, moving the pointer into the rendered webpage contracts the frame to the webpage content alone (excluding tabs, address bar, bookmarks bar, browser sidebars, docked developer tools, and verified native scrollbars). Move back over the browser toolbar or press `Tab` to select the entire browser window. Clicking captures whichever area is highlighted; dragging selects a custom region as usual.

### Browser content detection compatibility

| Status | Browsers |
|---|---|
| **Verified** | Google Chrome, Microsoft Edge, Edge Beta, Standalone Chromium, Brave, Opera, Opera GX, Vivaldi, Mozilla Firefox, Firefox Developer Edition, Waterfox, LibreWolf, Zen Browser |
| **Expected** | Chrome Beta / Dev / Canary, Edge Dev / Canary, Brave Beta / Nightly, Arc, Thorium, Floorp, Mullvad Browser, Tor Browser, and additional installed Windows Chromium or Gecko browsers registered as system browsers |
| **Unsupported (ordinary window capture)** | WebView2-based shells (such as DuckDuckGo for Windows), Electron apps, legacy Internet Explorer, and non-browser Gecko apps (such as Thunderbird or Zotero). Whenever reliable content boundaries cannot be determined, Stillpoint falls back cleanly to ordinary window detection |

With **Quick: Adjust** in the tray menu, the area stays open for changes until you confirm it.

## Capture a long page

Tray menu → **More ways to capture** → **Scrolling Capture**. Click a webpage or window, or drag over the part that scrolls. In supported browsers, hovering inside the rendered webpage selects the webpage content area directly without toolbars, sidebars, docked developer tools, or verified native scrollbars. A small bar appears:

| | |
|---|---|
| **Automatic** | Stillpoint scrolls down to the end and joins the parts. It then goes back to where you were |
| **Manual** | You scroll with the wheel, not too fast. **Finish** when you have enough |
| **Start from top** | Goes to the beginning first |

While it runs, the bar shows the size so far and has **Pause**, **Finish**, and **Cancel**. **Finish** keeps what is there; **Cancel** keeps nothing. The picture opens in the editor, and is copied and saved as you have set it. The bar is never in the picture, and other windows in front do not matter. A shortcut can be set in Settings → **Hotkeys**; pressed again, it starts and finishes.

**If parts do not fit together,** it stops and says why. Nothing is joined by guessing. Choose **Try again**, or **Manual** to go on from there yourself, or **Finish** with what is right so far.

Good to know:

- Mark only the part that scrolls, clearly higher than one turn of the wheel moves. If you mark more, such as the whole window, Stillpoint looks for the part that scrolls and leaves everything beside it as it was, once.
- **If several parts scroll,** such as a list and a page beside it, the one in the middle of the marked area is captured. To choose another one, mark that one. By hand, it is the one that you scroll.
- Headers, footers, and buttons that stay in place are shown once. A bar at the side is shown at the top, and its place below stays empty.
- "Something here does not scroll" means that Stillpoint could not tell the two apart, and that the picture would be damaged. Cancel, and mark only the part that scrolls.
- Programs running as administrator can only be scrolled by you.
- Pages in which every row looks the same are refused.
- A page that changes while it is scrolled, such as a film or a feed, can contain older parts. A note says so if Stillpoint notices.
- Pictures that load only when they come into view can arrive too late and leave an empty place. Scroll through such a page once before you capture it.
- It ends at 60,000 pixels of height, or earlier for very wide areas (120 million pixels).

## Annotate

`Shift+PrintScreen` captures and shows the tools at once. **Edit** in the tray menu opens the latest capture in the editor. You can also open, drop, or paste a picture there. Your original stays as it is: **Save** suggests a new file.

## Record

See [From key to recording](../README.md#from-key-to-recording). During a recording, the small bar and the tray menu have **Pause** and **Stop**. The usual limit is 30 minutes; Settings → **Recording** changes it, and also quality, sound, and pointer.

## Edit a recording

| To | Do this |
|---|---|
| Shorten it | Pull the blue ends of the film strip |
| Cut something out | Drag over the strip, then **Cut out**. Click the grey part to bring it back |
| Drop dull moments | **Remove still parts** |
| Show a mark only for a while | Pull the ends of its bar under the strip |
| Get a GIF | Choose GIF in the menu beside **Copy** |

A new mark is shown for 3 seconds. **Hide** lasts for the whole recording until you change it.

## Shortcuts in the editor

| | |
|---|---|
| `V` `C` | Select, Crop |
| `A` `L` `R` `E` `H` `P` `T` `N` `X` | Arrow, Line, Box, Ellipse, Marker, Pen, Text, Step, Hide |
| `Ctrl+C` `Ctrl+S` | Copy, Save |
| `Ctrl+Z` `Ctrl+Y` `Ctrl+D` | Undo, Redo, Duplicate |
| `Ctrl+0` `Ctrl+1` | Whole picture, 100% |
| `Space`, arrows, `Home`, `End` | In a recording: play, one picture on or back, start, end |

## When something does not work

### PrintScreen does nothing

- **Another program uses the key.** Settings → **Hotkeys** shows it. Choose another shortcut or free the key there. In Windows 11, also check Settings → Accessibility → Keyboard → "Use the Print screen key to open screen capture".
- **A program running as administrator is in front.** Windows withholds the key. Click the taskbar first, or set a second shortcut under Settings → **Hotkeys** → **Suggest Second Shortcuts**.

### Recording is refused

The graphics card cannot encode H.264. Allow the processor to do it in Settings → **Recording**.

### Installing is refused

The message names the reason, for example an editor with unsaved edits. If it says that files are missing or were changed, unpack the zip again; if Windows refuses to create a file, look at the history of your security software.

### Security software reports Stillpoint

Compare the checksum. If it matches, please report it with the name of the detection. Do not switch your protection off.
