//! Configurable hotkey specification parser and Win32 virtual-key formatter
//! (e.g., "PrintScreen", "Shift+PrintScreen", "Ctrl+Shift+PrintScreen", "Ctrl+Alt+S").
//!
//! Shared by config parsing, tray registration, and live keyboard shortcut recording.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HotkeyModifiers {
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub win: bool,
}

impl HotkeyModifiers {
    pub fn has_non_shift(&self) -> bool {
        self.ctrl || self.alt || self.win
    }

    pub fn any(&self) -> bool {
        self.ctrl || self.alt || self.shift || self.win
    }

    /// Formats currently held modifiers as a live recording preview (e.g., `"Ctrl+Shift+"`).
    pub fn format_prefix(&self) -> String {
        let mut parts = Vec::with_capacity(4);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.win {
            parts.push("Win");
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!("{}+", parts.join("+"))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeySpec {
    pub modifiers: HotkeyModifiers,
    /// Windows Virtual-Key code (e.g., 0x2C = VK_SNAPSHOT).
    pub vk: u32,
    pub display: String,
}

impl HotkeySpec {
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("Empty hotkey specification".into());
        }

        let mut mods = HotkeyModifiers::default();
        let mut key_part: Option<&str> = None;

        for token in trimmed.split('+').map(str::trim).filter(|s| !s.is_empty()) {
            match token.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "shift" => mods.shift = true,
                "alt" => mods.alt = true,
                "win" | "super" => mods.win = true,
                _ => {
                    if key_part.is_some() {
                        return Err(format!("Multiple non-modifier keys in hotkey '{trimmed}'"));
                    }
                    key_part = Some(token);
                }
            }
        }

        let key = key_part.ok_or_else(|| format!("Missing primary key in hotkey '{trimmed}'"))?;
        let (vk, canon_key) = parse_vk(key)?;
        Ok(Self::build(mods, vk, canon_key))
    }

    /// Returns `true` if `vk` is a pure modifier key (Ctrl, Shift, Alt, Win).
    pub fn is_modifier_vk(vk: u32) -> bool {
        matches!(
            vk,
            0x10 | 0x11 | 0x12 | 0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5 | 0x5B | 0x5C
        )
    }

    /// Returns `true` if `vk` is allowed as a standalone global hotkey without Ctrl/Alt/Win
    /// (such as PrintScreen, Function keys, Insert, Pause, ScrollLock).
    pub fn allows_bare_vk(vk: u32) -> bool {
        matches!(
            vk,
            0x2C | 0x13 | 0x2D | 0x91 | 0x70..=0x7B
        )
    }

    /// Constructs a canonical `HotkeySpec` from a recorded Win32 virtual key and modifiers.
    /// Rejects pure modifiers and unsafe bare typing keys (e.g., bare `A` or `Shift+A`).
    pub fn from_recorded_vk(vk: u32, mods: HotkeyModifiers) -> Result<Self, String> {
        if Self::is_modifier_vk(vk) {
            return Err("Hold a modifier and press a primary key".into());
        }
        let canon = vk_to_canonical_name(vk)
            .ok_or_else(|| "Unsupported key — try PrintScreen, F1–F12, or Ctrl/Alt/Win + key".to_string())?;
        if !Self::allows_bare_vk(vk) && !mods.has_non_shift() {
            return Err(format!(
                "Add Ctrl, Alt, or Win with '{canon}' (or press PrintScreen / F1–F12)."
            ));
        }
        Ok(Self::build(mods, vk, canon))
    }

    /// Whether Windows delivers this shortcut to a normal program while an administrator
    /// window has the focus. Without Ctrl or Alt it does not, although registering succeeds
    /// (measured, see docs/HOTKEYS.md). Win was not measured; Windows' own Win shortcuts work.
    pub fn works_over_admin_windows(&self) -> bool {
        self.modifiers.has_non_shift()
    }

    /// The same shortcut with Ctrl+Alt added, which Settings can suggest for administrator
    /// windows. `None` if it is not needed, or if the keyboard sends another key with Ctrl held.
    pub fn admin_suggestion(&self) -> Option<Self> {
        const PAUSE: u32 = 0x13;
        const SCROLL_LOCK: u32 = 0x91;
        if self.works_over_admin_windows() || matches!(self.vk, PAUSE | SCROLL_LOCK) {
            return None;
        }
        let mods = HotkeyModifiers { ctrl: true, alt: true, ..self.modifiers };
        Some(Self::build(mods, self.vk, vk_to_canonical_name(self.vk)?))
    }

    fn build(mods: HotkeyModifiers, vk: u32, canon_key: &'static str) -> Self {
        let mut parts = Vec::with_capacity(5);
        if mods.ctrl {
            parts.push("Ctrl");
        }
        if mods.alt {
            parts.push("Alt");
        }
        if mods.shift {
            parts.push("Shift");
        }
        if mods.win {
            parts.push("Win");
        }
        parts.push(canon_key);

        Self {
            modifiers: mods,
            vk,
            display: parts.join("+"),
        }
    }
}

pub fn vk_to_canonical_name(vk: u32) -> Option<&'static str> {
    let name = match vk {
        0x2C => "PrintScreen",
        0x13 => "Pause",
        0x2D => "Insert",
        0x2E => "Delete",
        0x24 => "Home",
        0x23 => "End",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x91 => "ScrollLock",
        0x20 => "Space",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x70 => "F1",
        0x71 => "F2",
        0x72 => "F3",
        0x73 => "F4",
        0x74 => "F5",
        0x75 => "F6",
        0x76 => "F7",
        0x77 => "F8",
        0x78 => "F9",
        0x79 => "F10",
        0x7A => "F11",
        0x7B => "F12",
        0x41 => "A",
        0x42 => "B",
        0x43 => "C",
        0x44 => "D",
        0x45 => "E",
        0x46 => "F",
        0x47 => "G",
        0x48 => "H",
        0x49 => "I",
        0x4A => "J",
        0x4B => "K",
        0x4C => "L",
        0x4D => "M",
        0x4E => "N",
        0x4F => "O",
        0x50 => "P",
        0x51 => "Q",
        0x52 => "R",
        0x53 => "S",
        0x54 => "T",
        0x55 => "U",
        0x56 => "V",
        0x57 => "W",
        0x58 => "X",
        0x59 => "Y",
        0x5A => "Z",
        0x30 => "0",
        0x31 => "1",
        0x32 => "2",
        0x33 => "3",
        0x34 => "4",
        0x35 => "5",
        0x36 => "6",
        0x37 => "7",
        0x38 => "8",
        0x39 => "9",
        0x60 => "Num0",
        0x61 => "Num1",
        0x62 => "Num2",
        0x63 => "Num3",
        0x64 => "Num4",
        0x65 => "Num5",
        0x66 => "Num6",
        0x67 => "Num7",
        0x68 => "Num8",
        0x69 => "Num9",
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        _ => return None,
    };
    Some(name)
}

fn parse_vk(token: &str) -> Result<(u32, &'static str), String> {
    let lower = token.to_ascii_lowercase();
    let res = match lower.as_str() {
        "printscreen" | "prtsc" | "prtscr" | "snapshot" | "print" => (0x2C, "PrintScreen"),
        "pause" | "break" => (0x13, "Pause"),
        "insert" | "ins" => (0x2D, "Insert"),
        "delete" | "del" => (0x2E, "Delete"),
        "home" => (0x24, "Home"),
        "end" => (0x23, "End"),
        "pageup" | "pgup" => (0x21, "PageUp"),
        "pagedown" | "pgdn" => (0x22, "PageDown"),
        "scrolllock" | "scrlk" => (0x91, "ScrollLock"),
        "space" => (0x20, "Space"),
        "left" => (0x25, "Left"),
        "up" => (0x26, "Up"),
        "right" => (0x27, "Right"),
        "down" => (0x28, "Down"),
        "f1" => (0x70, "F1"),
        "f2" => (0x71, "F2"),
        "f3" => (0x72, "F3"),
        "f4" => (0x73, "F4"),
        "f5" => (0x74, "F5"),
        "f6" => (0x75, "F6"),
        "f7" => (0x76, "F7"),
        "f8" => (0x77, "F8"),
        "f9" => (0x78, "F9"),
        "f10" => (0x79, "F10"),
        "f11" => (0x7A, "F11"),
        "f12" => (0x7B, "F12"),
        "a" => (0x41, "A"),
        "b" => (0x42, "B"),
        "c" => (0x43, "C"),
        "d" => (0x44, "D"),
        "e" => (0x45, "E"),
        "f" => (0x46, "F"),
        "g" => (0x47, "G"),
        "h" => (0x48, "H"),
        "i" => (0x49, "I"),
        "j" => (0x4A, "J"),
        "k" => (0x4B, "K"),
        "l" => (0x4C, "L"),
        "m" => (0x4D, "M"),
        "n" => (0x4E, "N"),
        "o" => (0x4F, "O"),
        "p" => (0x50, "P"),
        "q" => (0x51, "Q"),
        "r" => (0x52, "R"),
        "s" => (0x53, "S"),
        "t" => (0x54, "T"),
        "u" => (0x55, "U"),
        "v" => (0x56, "V"),
        "w" => (0x57, "W"),
        "x" => (0x58, "X"),
        "y" => (0x59, "Y"),
        "z" => (0x5A, "Z"),
        "0" => (0x30, "0"),
        "1" => (0x31, "1"),
        "2" => (0x32, "2"),
        "3" => (0x33, "3"),
        "4" => (0x34, "4"),
        "5" => (0x35, "5"),
        "6" => (0x36, "6"),
        "7" => (0x37, "7"),
        "8" => (0x38, "8"),
        "9" => (0x39, "9"),
        "num0" => (0x60, "Num0"),
        "num1" => (0x61, "Num1"),
        "num2" => (0x62, "Num2"),
        "num3" => (0x63, "Num3"),
        "num4" => (0x64, "Num4"),
        "num5" => (0x65, "Num5"),
        "num6" => (0x66, "Num6"),
        "num7" => (0x67, "Num7"),
        "num8" => (0x68, "Num8"),
        "num9" => (0x69, "Num9"),
        ";" => (0xBA, ";"),
        "=" => (0xBB, "="),
        "," => (0xBC, ","),
        "-" => (0xBD, "-"),
        "." => (0xBE, "."),
        "/" => (0xBF, "/"),
        "`" => (0xC0, "`"),
        "[" => (0xDB, "["),
        "\\" => (0xDC, "\\"),
        "]" => (0xDD, "]"),
        "'" => (0xDE, "'"),
        _ => return Err(format!("Unsupported key name '{token}'")),
    };
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_approved_default_hotkeys() {
        let quick = HotkeySpec::parse("PrintScreen").unwrap();
        assert_eq!(quick.vk, 0x2C);
        assert_eq!(quick.display, "PrintScreen");
        assert!(!quick.modifiers.shift);

        let ann = HotkeySpec::parse("Shift+PrintScreen").unwrap();
        assert_eq!(ann.vk, 0x2C);
        assert!(ann.modifiers.shift);
        assert_eq!(ann.display, "Shift+PrintScreen");

        let alt = HotkeySpec::parse("ctrl + shift + prtsc").unwrap();
        assert_eq!(alt.display, "Ctrl+Shift+PrintScreen");
        assert!(alt.modifiers.ctrl && alt.modifiers.shift);
    }

    #[test]
    fn shortcuts_without_ctrl_or_alt_get_a_suggestion_for_admin_windows() {
        for (configured, suggestion) in [
            ("PrintScreen", Some("Ctrl+Alt+PrintScreen")),
            ("Shift+PrintScreen", Some("Ctrl+Alt+Shift+PrintScreen")),
            ("F9", Some("Ctrl+Alt+F9")),
            ("Ctrl+PrintScreen", None),
            ("Alt+Shift+S", None),
            // With Ctrl held, these keys send VK_CANCEL instead.
            ("Pause", None),
            ("ScrollLock", None),
        ] {
            let spec = HotkeySpec::parse(configured).unwrap();
            assert_eq!(spec.admin_suggestion().map(|c| c.display).as_deref(), suggestion, "{configured}");
        }
        assert!(!HotkeySpec::parse("Shift+Pause").unwrap().works_over_admin_windows());
        assert!(HotkeySpec::parse("Alt+F9").unwrap().works_over_admin_windows());
    }

    #[test]
    fn recorded_vk_accepts_valid_chords_and_rejects_unsafe_bare_keys() {
        let prt = HotkeySpec::from_recorded_vk(0x2C, HotkeyModifiers::default()).unwrap();
        assert_eq!(prt.display, "PrintScreen");

        let f9 = HotkeySpec::from_recorded_vk(0x78, HotkeyModifiers::default()).unwrap();
        assert_eq!(f9.display, "F9");

        let combo = HotkeySpec::from_recorded_vk(
            0x53,
            HotkeyModifiers {
                ctrl: true,
                shift: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(combo.display, "Ctrl+Shift+S");

        // Bare letter or Shift+letter must be rejected to avoid breaking typing
        assert!(HotkeySpec::from_recorded_vk(0x41, HotkeyModifiers::default()).is_err());
        assert!(
            HotkeySpec::from_recorded_vk(
                0x41,
                HotkeyModifiers {
                    shift: true,
                    ..Default::default()
                }
            )
            .is_err()
        );
        // Pure modifier must be rejected
        assert!(HotkeySpec::from_recorded_vk(0x11, HotkeyModifiers { ctrl: true, ..Default::default() }).is_err());
    }
}
