Stillpoint — Everyday Windows Screenshot Utility
=================================================

Installed Location (Per-User, No Admin Required)
------------------------------------------------
- Application folder : %LOCALAPPDATA%\Programs\Stillpoint\
  - stillpoint.exe          : Lightweight system-tray host (~4-5 MB idle),
                               on-demand DXGI capture worker, Aperture overlay,
                               confirmation HUD, and native Direct2D Image Editor.
  - stillpoint-settings.exe : On-demand Settings UI (Slint software renderer).
  - tools\                   : Self-contained status, restart, rollback, and uninstall scripts.
  - install-manifest.json    : Installed version and the hash of every installed file.
- Backups of earlier versions: %LOCALAPPDATA%\Programs\StillpointBackups\

- User data folder (preserved across updates, rollbacks, and uninstalls):
  - %LOCALAPPDATA%\Stillpoint\config.toml
  - %LOCALAPPDATA%\Stillpoint\captures\
  - %LOCALAPPDATA%\Stillpoint\lifecycle.json : the last 20 starts and why Stillpoint ended
  - Plus any custom save_directory configured in Settings -> Output.

Everyday Usage
--------------
- Start Menu: Search "Stillpoint", "Stillpoint Image Editor", "Stillpoint Settings",
  or "Restart Stillpoint".
- Single-Instance: Launching Stillpoint while it is already running notifies the active
  tray instance instead of starting a duplicate process.
- Optional Windows Startup: Toggle "Start Stillpoint when Windows starts" in
  Settings -> General.
- Tray flyout (right-click the tray icon): Capture and Record, "More ways to capture" for
  windows, monitors, scrolling, delay, and repeats, and the latest result with Edit or Play,
  Copy, and Folder. While recording it shows the time, Pause, and Stop. Arrow keys and Enter work too.
- Quick Capture (Left-click tray icon or PrintScreen):
  Hover a window to snap and click, or drag for any custom region.
- Annotated Capture (Shift+PrintScreen, or press Space mid-capture):
  Annotate with Arrow, Rect, Ellipse, Line, Pen, Text, Step, Highlight, or Redact.
- Screen recording (Tray -> Record, or the shortcut in Settings). Without sound, unless you
  switch on "Sound" (what the computer plays) or "Mic" next to Record. That counts for one
  recording; Settings -> Recording changes it for all:
  Choose Region, Window, or Screen, then Start. Stop with the same shortcut, the bar, or the
  tray icon. The MP4 is saved in the same folder as your captures.
  The shortcut is Ctrl+PrintScreen; while another program uses that, Ctrl+Alt+PrintScreen.
- Scrolling capture (Tray -> More ways to capture): click a window or drag over the part that
  scrolls. Automatic scrolls to the end by itself; with Manual you scroll. The parts become one
  picture. If they do not fit together, it stops and says so.
- Standalone Image Editor (Tray -> More ways to capture ->
  Open Editor, or Edit beside the latest capture):
  Supports PNG, JPEG, BMP, GIF, WebP, TIFF. Ctrl+S saves an edited copy
  (<name>-edited.<ext>) without modifying your original screenshot unless you
  explicitly choose Overwrite and confirm.
- Crop (C in the editor): drag edges or corners inward, drag inside to move, drag
  outside to draw a new region; arrow keys nudge. Enter applies, Esc cancels.
  Copy and Save output exactly the highlighted region: Copy keeps the selection
  adjustable, Save applies the crop. Ctrl+Z / Ctrl+Y undo and redo crops.

Self-Service Maintenance & Recovery Commands
--------------------------------------------
Check installed version:
  & "$env:LOCALAPPDATA\Programs\Stillpoint\stillpoint.exe" --version

Check that the installation is complete (security software can remove files later):
  pwsh -NoProfile -File "$env:LOCALAPPDATA\Programs\Stillpoint\tools\status.ps1"

Restart Stillpoint cleanly:
  pwsh -NoProfile -File "$env:LOCALAPPDATA\Programs\Stillpoint\tools\restart.ps1"

Exit Stillpoint gracefully from terminal:
  & "$env:LOCALAPPDATA\Programs\Stillpoint\stillpoint.exe" --quit

See when Stillpoint started and why it ended:
  & "$env:LOCALAPPDATA\Programs\Stillpoint\stillpoint.exe" --history

List previous backed-up versions:
  pwsh -NoProfile -File "$env:LOCALAPPDATA\Programs\Stillpoint\tools\rollback.ps1" -List

Roll back to the previous installed version (preserves config & captures):
  pwsh -NoProfile -File "$env:LOCALAPPDATA\Programs\Stillpoint\tools\rollback.ps1"

Uninstall Stillpoint (preserves config & captures by default):
  pwsh -NoProfile -File "$env:LOCALAPPDATA\Programs\Stillpoint\tools\uninstall.ps1"

Install or update:
  Unpack the setup package and run "Install or update.cmd". Save your work in the Image Editor
  first; the installer never closes it, and does not start while it has unsaved edits.
  The installer is a PowerShell script and follows this computer's execution policy. If the
  policy does not allow it, nothing is installed. The portable package needs no scripts.

Change from Aetherlight, the name until version 0.3.2:
  The installer copies settings, hotkeys, and captures, and takes over Windows Startup.
  Your save folder and file name prefix stay as set. Aetherlight stays installed, without
  shortcuts, until you remove it under Installed Apps. To go back to it:
  pwsh -NoProfile -File "$env:LOCALAPPDATA\Programs\Stillpoint\tools\uninstall.ps1" -ReturnToAetherlight

Update a portable copy:
  Quit it and unpack the new zip over its folder. Settings and captures stay in "data".

Privacy & Safety
----------------
- Zero telemetry, zero accounts, zero network traffic.
- Normal-user privileges only; never requires Administrator rights.
- No keyboard monitoring: Windows reports only the shortcuts set in Settings.
- The record of starts and ends holds times, versions, and fixed words. No paths or titles.
- Opaque redaction irreversibly overwrites underlying pixels before export.
- PNG/JPEG/BMP exports contain zero trailing data or metadata chunks.
