Stillpoint - screenshots and screen recording for Windows
=========================================================

Start     stillpoint.exe. Its icon appears in the taskbar, perhaps under the arrow ^.
Capture   PrintScreen, then click a window or drag an area.
Annotate  Shift+PrintScreen, or "Edit" in the menu of the icon.
Scroll    "Scrolling Capture" in the menu of the icon makes one picture of a long page.
Record    Ctrl+PrintScreen. The same shortcut stops and saves the recording.
          If another program uses a shortcut, choose a different one in Settings.

Stillpoint is not code-signed. Depending on its settings, Windows or other security software
may warn about it or block it. Compare the checksum of the download with SHA256SUMS.txt of the
release before you start it.

Your files
  Settings, captures, and recordings are in the folder "data" beside the program, unless you
  choose another folder in Settings -> Output. An installed copy keeps them in
  %LOCALAPPDATA%\Stillpoint instead. No administrator rights are needed.
Update    Exit in the menu of the icon, then unpack the new zip over this folder. "data" stays.
Remove    Exit, save what you need from "data", delete this folder.

Install (optional)
  Settings -> General -> "Install on this computer" copies Stillpoint into your user account:
  Start menu, start with Windows if you want, a way back after updates. Your settings and
  captures are copied along; this folder stays as it is.
  Update an installed copy: unpack the new zip into a new folder, start stillpoint-settings.exe
  there, and choose "Update".
  Remove it: Settings -> General, or Windows Settings -> Apps. Captures and recordings stay.

Privacy   No account, no telemetry, no function that uses the network, no keyboard monitoring.
          Microphone and sound are off until you switch them on for a recording.
          For private details use "Hide" with "Solid", not "Blur".

Licence   Open source under the MIT licence, see LICENSE.txt.
          Source: https://github.com/Bravecone/Stillpoint
          THIRD-PARTY-NOTICES.txt lists the libraries in Stillpoint and their licences.
