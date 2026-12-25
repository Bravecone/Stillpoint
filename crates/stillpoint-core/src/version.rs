//! Canonical build identity shared across `stillpoint.exe`, `stillpoint-settings.exe`,
//! Windows PE `VS_VERSION_INFO` resources, tray tooltip, Settings About page, and `--version`.

pub const APP_NAME: &str = "Stillpoint";
pub const SEMVER: &str = env!("STILLPOINT_SEMVER");
pub const PE_VERSION: &str = env!("STILLPOINT_PE_VERSION");
pub const BUILD_NUMBER: &str = env!("STILLPOINT_BUILD_NUMBER");
pub const REV_TAG: &str = env!("STILLPOINT_REV_TAG");
pub const GIT_REVISION: &str = env!("STILLPOINT_GIT_REVISION");
pub const DISPLAY_VERSION: &str = env!("STILLPOINT_VERSION_DISPLAY");
pub const FULL_VERSION: &str = env!("STILLPOINT_VERSION_FULL");
pub const BUILD_PROFILE: &str = env!("STILLPOINT_BUILD_PROFILE");
pub const BUILD_TARGET: &str = env!("STILLPOINT_BUILD_TARGET");

/// Set at build time (`STILLPOINT_CHANNEL`) for a test build that must live beside the installed
/// Stillpoint: it gets its own instance lock, windows, data folder, and startup entry.
pub const CHANNEL: Option<&str> = option_env!("STILLPOINT_CHANNEL");

/// A system-wide name, distinct for each channel. Unchanged in ordinary builds.
pub fn scoped(name: &str) -> String {
    match CHANNEL.filter(|c| !c.is_empty()) {
        Some(c) => format!("{name}-{c}"),
        None => name.to_string(),
    }
}

/// Formats the canonical single-line `--version` output for a given binary name.
pub fn cli_version_line(binary_name: &str) -> String {
    format!(
        "{binary_name} {DISPLAY_VERSION} (PE {PE_VERSION}, {GIT_REVISION}, {BUILD_PROFILE}, {BUILD_TARGET})"
    )
}

/// Formats the system-tray hover tooltip (always <= 127 UTF-16 code units for `NOTIFYICONDATAW::szTip`).
pub fn tray_tooltip(quick_hotkey_display: Option<&str>) -> String {
    let app = scoped(APP_NAME);
    let tip = match quick_hotkey_display.filter(|s| !s.trim().is_empty()) {
        Some(hk) => format!("{app} v{DISPLAY_VERSION} — Click or press {hk} to capture"),
        None => format!("{app} v{DISPLAY_VERSION} — Click to capture · Right-click for menu"),
    };
    if tip.encode_utf16().count() <= 127 {
        tip
    } else {
        let short = match quick_hotkey_display.filter(|s| !s.trim().is_empty()) {
            Some(hk) => format!("{app} v{DISPLAY_VERSION} ({hk})"),
            None => format!("{app} v{DISPLAY_VERSION}"),
        };
        short.chars().take(127).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pe_version_is_four_part_numeric_and_never_zero() {
        let parts: Vec<u16> = PE_VERSION
            .split('.')
            .map(|p| p.parse::<u16>().expect("PE version part must be u16"))
            .collect();
        assert_eq!(parts.len(), 4, "PE_VERSION must have 4 numeric parts: {PE_VERSION}");
        assert_ne!(parts, vec![0, 0, 0, 0], "PE_VERSION must never be 0.0.0.0");
        assert!(parts[3] > 0, "4th build component must be non-zero: {PE_VERSION}");
    }

    #[test]
    fn display_version_and_tooltip_are_consistent_and_bounded() {
        assert!(DISPLAY_VERSION.starts_with(SEMVER));
        assert!(DISPLAY_VERSION.contains('+'));
        let line = cli_version_line("stillpoint");
        assert!(line.contains(DISPLAY_VERSION));
        assert!(line.contains(PE_VERSION));

        let tip = tray_tooltip(Some("Shift+Alt+PrintScreen"));
        assert!(tip.contains(DISPLAY_VERSION));
        assert!(tip.encode_utf16().count() <= 127);
    }
}
