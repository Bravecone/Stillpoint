# Shortcuts and administrator windows

Stillpoint receives shortcuts only through `RegisterHotKey`: Windows reports the registered combinations and nothing else. This has one limit. **While a program running as administrator is in front, Windows does not deliver a shortcut without Ctrl or Alt.** That includes plain `PrintScreen`.

Stillpoint therefore offers second shortcuts with Ctrl or Alt for quick and annotated capture (Settings → **Hotkeys**). They are off until the user sets them.

## Measured

Windows 11, build 26300, December 2026. Shortcuts of a program with normal rights:

| Shortcut | Normal window | Administrator window |
|---|---|---|
| No modifier (`F24`, `Pause`) | Arrives | **Never** |
| Shift only | Arrives | **Never** |
| Ctrl, Alt, or both, with or without Shift | Arrives | Arrives |

Registering succeeds in every case, and Windows reports no loss. Other ways to notice a key do not help either:

| Way | Normal window | Administrator window |
|---|---|---|
| Keyboard hook (`WH_KEYBOARD_LL`) | 3 of 3 | **0 of 3** |
| Raw input in the background (`RIDEV_INPUTSINK`) | 3 of 3 | **0 of 3** |
| Key state (`GetAsyncKeyState`) | 3 of 3 | **0 of 3** |

Microsoft documents the separation of rights between windows (UIPI), but not this rule for `RegisterHotKey`. It is an observation, and an update of Windows may change it. `scripts\hotkey-admin-test.py` repeats the measurement. Shortcuts with the Windows key were not measured.

## Why not another way

| Way | Reason against it |
|---|---|
| Keyboard hook, raw input, key state | Would see every key that is pressed on the computer, and does not even help here |
| `uiAccess` | Needs a trusted signature and a protected folder, and Microsoft reserves it for assistive technology. It would let a program that reads files of the user work across the separation of rights |
| Administrator rights, a helper, or a service | The same risk, more directly |

**Please keep this in changes:** no keyboard hook, no raw keyboard input, no `uiAccess`, and no administrator rights.
