# Changes

## 0.12.2

- **The editor shows pictures sharp at 100 %.** In most window sizes the picture lay between the pixels of the screen, and everything looked slightly blurred. Saved and copied pictures were never affected
- Very long pictures, zoomed out: the last row and column end exactly where the picture ends
- The tests of the editor no longer depend on the size of the screen, and also pass on computers without a graphics card

## 0.12.1

Not published.

- **Scrolling capture** no longer stops on pages with a header, or a bar at the lower edge, that lets the content shine through. Such a bar is recognised by what stays on it, and everything beside it has to agree more strictly than usual
- When a wide step does not fit, scrolling capture goes back to the last good place by itself and continues in small steps before it asks for scrolling by hand
- Images that arrive after their part of the page was captured no longer stop it. Its last picture is then taken again

## 0.12.0

Not published.

- **Scrolling capture:** a long page or list becomes one picture. Stillpoint scrolls by itself, or you scroll and it joins. If two parts do not fit together, it says so instead of guessing
- The editor opens, marks, crops, and saves pictures up to 60,000 pixels high
- The tray menu groups its commands into Capture, Repeat, and Tools, with icons. Shortcuts no longer change the order. On a low screen the list scrolls
- An optional shortcut for scrolling capture, not set at first

## 0.11.0

First public version.

- **Install on this computer** in Settings: Start menu, starting with Windows, updating, going back, and removing, without administrator rights
- Open source under the [MIT licence](LICENSE.txt)
- Settings: longer explanations no longer run out of their cards

## Earlier versions, not published

- **0.10.0** Marks that appear for part of a recording, checked hiding, removal of still parts, GIF
- **0.9.0** Recordings open in the editor: play, trim, cut, crop, annotate
- **0.8.0** Recording with the computer's sound and the microphone
- **0.7.0** New tray menu with the latest capture, new look of Settings
- **0.6.0** New editor; a frame around what is recorded; a question before unsaved edits are lost
- **0.5.0** Screen recording; optional shortcuts for use over administrator windows
- **0.4.0** The program gets the name Stillpoint
