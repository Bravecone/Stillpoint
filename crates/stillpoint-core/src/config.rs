//! Local-first TOML configuration with safe defaults:
//! - Quick capture: PrintScreen
//! - Annotated capture: Shift+PrintScreen
//! - Clipboard: enabled
//! - Auto-save: disabled by default (never defaults to OneDrive/cloud folders)
//! - Worker idle retention: 180 seconds (configurable)

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::naming::DEFAULT_FILENAME_PATTERN;
use crate::recording::{RecordingFormat, RecordingOptions, RecordingQuality};

/// Used by the editor up to 0.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditorToolbarPosition {
    Top,
    Bottom,
}

impl Default for EditorToolbarPosition {
    fn default() -> Self {
        Self::Top
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    System,
    Dark,
    Light,
}

impl Default for ThemePreference {
    fn default() -> Self {
        Self::System
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuickCaptureBehavior {
    /// Immediate toolbar-free capture on click or drag release (default).
    Instant,
    /// Keeps selection active after click/drag with movable/resizable boundaries
    /// and compact confirmation controls (without the full annotation toolbar).
    Adjustable,
}

impl Default for QuickCaptureBehavior {
    fn default() -> Self {
        Self::Instant
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub quick_capture_hotkey: String,
    pub annotate_capture_hotkey: String,
    pub active_window_hotkey: Option<String>,
    pub repeat_region_hotkey: Option<String>,
    /// Optional second shortcuts, for use while an administrator window has the focus. Off
    /// unless the user sets them. See docs/HOTKEYS.md.
    pub quick_capture_admin_hotkey: Option<String>,
    pub annotate_capture_admin_hotkey: Option<String>,
    pub clipboard_enabled: bool,
    pub auto_save_enabled: bool,
    /// Optional explicit user-chosen save folder. Empty/None when auto-save is off.
    pub save_directory: Option<String>,
    pub filename_prefix: String,
    /// Customizable filename pattern (stem only; `.png` appended on save).
    /// Privacy-safe default: `{prefix}_{date}_{time}` (no window title or process name).
    pub filename_pattern: String,
    pub theme: ThemePreference,
    pub quick_capture_behavior: QuickCaptureBehavior,
    /// No longer has an effect. Kept in the file, so that a rollback to 0.5 finds its setting.
    pub editor_toolbar_position: EditorToolbarPosition,
    pub show_magnifier_by_default: bool,
    pub show_shortcut_hints: bool,
    pub show_completion_notification: bool,
    /// Default ink color hex for annotations (e.g., "#EF4444").
    pub default_annotation_color: String,
    /// Legacy stroke preset (`"S"`, `"M"`, `"L"`) kept for backward-compatible config parsing.
    pub default_stroke_size: String,
    /// Precise default stroke width in px for arrows, lines, shapes, and pen (1..=24).
    pub default_stroke_width_px: f32,
    /// Precise default font size in px for text annotations (12..=64).
    pub default_font_size_px: f32,
    /// Precise default highlighter marker width in px (8..=48).
    pub default_highlight_width_px: f32,
    /// Default redaction mode: "opaque" (irreversible, default) or "blur" (visual only).
    pub default_redaction_mode: String,
    /// Idle retention for the on-demand capture worker in seconds.
    /// 0 = unload immediately after each capture completes.
    pub worker_idle_timeout_secs: u64,
    pub drag_threshold_dip: f32,
    /// Starts choosing what to record; the same key stops a recording.
    pub record_hotkey: String,
    pub repeat_recording_hotkey: Option<String>,
    /// Starts a scrolling capture, and finishes it. Not set at first.
    pub scrolling_hotkey: Option<String>,
    pub recording_quality: RecordingQuality,
    pub recording_format: RecordingFormat,
    /// 30 or 60.
    pub recording_fps: u32,
    pub recording_show_pointer: bool,
    /// A frame around what is being recorded. It is never in the video.
    pub recording_show_frame: bool,
    /// Lets the processor encode when the graphics card cannot. Expensive, so off.
    pub recording_allow_software: bool,
    /// 0 = no limit.
    pub recording_max_minutes: u32,
    /// Where the switches for sound start. A choice in the selection bar counts for one recording
    /// only, so that a microphone switched on once does not stay on unnoticed.
    pub recording_system_sound: bool,
    pub recording_microphone: bool,
}

pub const DEFAULT_RECORD_HOTKEY: &str = "Ctrl+PrintScreen";
/// Taken instead while the default is in use by another program, unless the user chose a shortcut.
pub const FALLBACK_RECORD_HOTKEY: &str = "Ctrl+Alt+PrintScreen";

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            quick_capture_hotkey: "PrintScreen".into(),
            annotate_capture_hotkey: "Shift+PrintScreen".into(),
            active_window_hotkey: None,
            repeat_region_hotkey: None,
            quick_capture_admin_hotkey: None,
            annotate_capture_admin_hotkey: None,
            clipboard_enabled: true,
            auto_save_enabled: false,
            save_directory: None,
            filename_prefix: "Stillpoint".into(),
            filename_pattern: DEFAULT_FILENAME_PATTERN.into(),
            theme: ThemePreference::System,
            quick_capture_behavior: QuickCaptureBehavior::Instant,
            editor_toolbar_position: EditorToolbarPosition::Top,
            show_magnifier_by_default: false,
            show_shortcut_hints: true,
            show_completion_notification: true,
            default_annotation_color: "#EF4444".into(),
            default_stroke_size: "M".into(),
            default_stroke_width_px: 4.0,
            default_font_size_px: 20.0,
            default_highlight_width_px: 22.0,
            default_redaction_mode: "opaque".into(),
            worker_idle_timeout_secs: 180,
            drag_threshold_dip: 4.0,
            record_hotkey: DEFAULT_RECORD_HOTKEY.into(),
            repeat_recording_hotkey: None,
            scrolling_hotkey: None,
            recording_quality: RecordingQuality::Standard,
            recording_format: RecordingFormat::Compatible,
            recording_fps: 60,
            recording_show_pointer: true,
            recording_show_frame: true,
            recording_system_sound: false,
            recording_microphone: false,
            recording_allow_software: false,
            recording_max_minutes: 30,
        }
    }
}

/// A file with this name next to the `.exe` makes that copy portable.
pub const PORTABLE_MARKER: &str = "portable.txt";

/// Whether the copy in `exe_dir` keeps its data beside itself instead of in `%LOCALAPPDATA%`.
pub fn is_portable_dir(exe_dir: &Path) -> bool {
    exe_dir.join(PORTABLE_MARKER).is_file() || exe_dir.join("config.toml").is_file()
}

impl AppConfig {
    /// Resolves the config path. Everything the app writes on its own (captures, cache,
    /// runtime status) lives in the config file's folder.
    /// 1. `<exe_dir>/config.toml` if present (portable copies made before 0.3).
    /// 2. `<exe_dir>/data/config.toml` if portable (`portable.txt` marker or `--portable`).
    /// 3. `%LOCALAPPDATA%\Stillpoint\config.toml` otherwise.
    pub fn resolve_path(exe_dir: &Path, portable_mode: bool) -> PathBuf {
        let legacy = exe_dir.join("config.toml");
        if legacy.is_file() {
            return legacy;
        }
        let portable_path = exe_dir.join("data").join("config.toml");
        if portable_mode || is_portable_dir(exe_dir) {
            return portable_path;
        }
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(local_app_data)
                .join(crate::version::scoped("Stillpoint"))
                .join("config.toml");
        }
        portable_path
    }

    /// Resolves the effective local capture folder: user-configured `save_directory`
    /// if non-empty, otherwise `<config_dir>/captures`. Never points to OneDrive/cloud.
    /// A relative `save_directory` is relative to the config folder, so a portable copy
    /// keeps working when its drive letter changes.
    pub fn effective_capture_dir(&self, config_path: &Path) -> PathBuf {
        let base = config_path.parent().unwrap_or_else(|| Path::new("."));
        match self.save_directory.as_deref().map(str::trim) {
            Some(dir) if !dir.is_empty() => base.join(dir.replace('/', "\\")),
            _ => base.join("captures"),
        }
    }

    pub fn recording_options(&self) -> RecordingOptions {
        RecordingOptions {
            quality: self.recording_quality,
            format: self.recording_format,
            fps: self.recording_fps,
            show_pointer: self.recording_show_pointer,
            allow_software: self.recording_allow_software,
            system_sound: self.recording_system_sound,
            microphone: self.recording_microphone,
        }
    }

    /// Path to the tray host's ephemeral non-sensitive runtime status file
    /// (live hotkey ownership + worker summary; deleted cleanly on exit).
    pub fn runtime_status_path(config_path: &Path) -> PathBuf {
        config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("runtime_status.json")
    }

    /// Path to the private ephemeral last-capture snapshot used when Auto-Save is
    /// disabled so `Edit Last Capture` works seamlessly for clipboard-only workflows.
    pub fn ephemeral_last_capture_path(config_path: &Path) -> PathBuf {
        config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("cache")
            .join("last_capture.png")
    }

    pub fn load_or_default(path: &Path) -> (Self, Option<String>) {
        match std::fs::read_to_string(path) {
            Ok(raw) => match toml::from_str::<AppConfig>(&raw) {
                Ok(cfg) => (cfg, None),
                Err(e) => (
                    Self::default(),
                    Some(format!("Config parse error ({}); using safe defaults", e)),
                ),
            },
            Err(_) => (Self::default(), None),
        }
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating config dir {}: {e}", parent.display()))?;
        }
        let body = toml::to_string_pretty(self)
            .map_err(|e| format!("Failed serializing config: {e}"))?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, body).map_err(|e| format!("Failed writing temp config: {e}"))?;
        std::fs::rename(&tmp, path).or_else(|_| {
            std::fs::copy(&tmp, path).map(|_| ())
                .and_then(|_| std::fs::remove_file(&tmp))
        })
        .map_err(|e| format!("Failed replacing config file {}: {e}", path.display()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HotkeyRuntimeState {
    Disabled,
    RegisteredByStillpoint,
    ExternalConflict {
        message: String,
        #[serde(default)]
        detected_apps: Vec<String>,
    },
    DuplicateInStillpoint {
        other_slot: String,
    },
    Invalid {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeySlotStatus {
    pub configured: String,
    pub normalized_display: String,
    pub state: HotkeyRuntimeState,
}

/// Names of the optional second shortcuts, as shown in Settings and in conflict messages.
pub const QUICK_ADMIN_SLOT: &str = "Quick Capture, administrator windows";
pub const ANNOTATE_ADMIN_SLOT: &str = "Annotated Capture, administrator windows";

/// Something that happened, with the local time, for the diagnostics in Settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeEvent {
    pub what: String,
    pub at: String,
}

impl HotkeySlotStatus {
    pub fn disabled() -> Self {
        Self {
            configured: String::new(),
            normalized_display: String::new(),
            state: HotkeyRuntimeState::Disabled,
        }
    }

    pub fn is_registered(&self) -> bool {
        matches!(self.state, HotkeyRuntimeState::RegisteredByStillpoint)
    }

    pub fn is_conflict(&self) -> bool {
        matches!(
            self.state,
            HotkeyRuntimeState::ExternalConflict { .. }
                | HotkeyRuntimeState::DuplicateInStillpoint { .. }
                | HotkeyRuntimeState::Invalid { .. }
        )
    }
}

/// Authoritative non-sensitive runtime state published by the active tray host so
/// `stillpoint-settings.exe` can distinguish Stillpoint-owned hotkeys from
/// genuine external conflicts and display live worker/capture status accurately.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeStatus {
    pub tray_pid: u32,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub pe_version: String,
    pub quick: HotkeySlotStatus,
    pub annotate: HotkeySlotStatus,
    pub active_window: HotkeySlotStatus,
    pub repeat_region: HotkeySlotStatus,
    #[serde(default = "HotkeySlotStatus::disabled")]
    pub record: HotkeySlotStatus,
    #[serde(default = "HotkeySlotStatus::disabled")]
    pub repeat_recording: HotkeySlotStatus,
    #[serde(default = "HotkeySlotStatus::disabled")]
    pub scrolling: HotkeySlotStatus,
    #[serde(default = "HotkeySlotStatus::disabled")]
    pub quick_admin: HotkeySlotStatus,
    #[serde(default = "HotkeySlotStatus::disabled")]
    pub annotate_admin: HotkeySlotStatus,
    pub worker_summary: String,
    /// Window station and desktop the tray host runs on (`WinSta0\Default` for the user's).
    #[serde(default)]
    pub desktop: String,
    /// Whether the notification-area icon is registered.
    #[serde(default)]
    pub tray_icon: bool,
    /// The last shortcut Windows delivered since the tray host started.
    #[serde(default)]
    pub last_hotkey: Option<RuntimeEvent>,
    /// The last capture that failed since the tray host started.
    #[serde(default)]
    pub last_failure: Option<RuntimeEvent>,
}

impl RuntimeStatus {
    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating runtime dir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed serializing runtime status: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, body).map_err(|e| format!("Failed writing temp runtime status: {e}"))?;
        std::fs::rename(&tmp, path)
            .or_else(|_| {
                std::fs::copy(&tmp, path)
                    .map(|_| ())
                    .and_then(|_| std::fs::remove_file(&tmp))
            })
            .map_err(|e| format!("Failed saving runtime status: {e}"))
    }

    pub fn load(path: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// Returns true if the running tray host currently owns the exact normalized
    /// hotkey chord `normalized_display` in any slot.
    pub fn owns_hotkey_display(&self, normalized_display: &str) -> Option<&'static str> {
        let slots = [
            ("Quick Capture", &self.quick),
            ("Annotated Capture", &self.annotate),
            ("Active Window", &self.active_window),
            ("Repeat Region", &self.repeat_region),
            ("Record", &self.record),
            ("Repeat Recording Area", &self.repeat_recording),
            ("Scrolling Capture", &self.scrolling),
            (QUICK_ADMIN_SLOT, &self.quick_admin),
            (ANNOTATE_ADMIN_SLOT, &self.annotate_admin),
        ];
        for (name, slot) in slots {
            if slot.is_registered() && slot.normalized_display.eq_ignore_ascii_case(normalized_display)
            {
                return Some(name);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_approved_privacy_and_workflow_policy() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.quick_capture_hotkey, "PrintScreen");
        assert_eq!(cfg.annotate_capture_hotkey, "Shift+PrintScreen");
        // Second shortcuts are never set without the user.
        assert!(cfg.quick_capture_admin_hotkey.is_none() && cfg.annotate_capture_admin_hotkey.is_none());
        assert_eq!(cfg.quick_capture_behavior, QuickCaptureBehavior::Instant);
        assert_eq!(cfg.editor_toolbar_position, EditorToolbarPosition::Top);
        assert_eq!(cfg.filename_pattern, DEFAULT_FILENAME_PATTERN);
        assert!(!crate::naming::pattern_uses_window_metadata(&cfg.filename_pattern));
        assert_eq!(cfg.default_stroke_width_px, 4.0);
        assert_eq!(cfg.default_font_size_px, 20.0);
        assert_eq!(cfg.default_highlight_width_px, 22.0);
        assert!(cfg.clipboard_enabled);
        assert!(!cfg.auto_save_enabled);
        assert!(cfg.save_directory.is_none());
        assert_eq!(cfg.worker_idle_timeout_secs, 180);
        assert_eq!(cfg.record_hotkey, "Ctrl+PrintScreen");
        assert!(cfg.repeat_recording_hotkey.is_none() && cfg.scrolling_hotkey.is_none());
        assert_eq!(cfg.recording_options(), RecordingOptions::default());
        assert!(!cfg.recording_allow_software);
    }

    #[test]
    fn data_location_follows_marker_flag_and_legacy_config() {
        let dir = std::env::temp_dir().join(format!("stillpoint_paths_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data_cfg = dir.join("data").join("config.toml");

        assert!(!AppConfig::resolve_path(&dir, false).starts_with(&dir));
        assert_eq!(AppConfig::resolve_path(&dir, true), data_cfg);
        std::fs::write(dir.join(PORTABLE_MARKER), "").unwrap();
        assert!(is_portable_dir(&dir));
        assert_eq!(AppConfig::resolve_path(&dir, false), data_cfg);
        std::fs::write(dir.join("config.toml"), "").unwrap();
        assert_eq!(AppConfig::resolve_path(&dir, false), dir.join("config.toml"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn capture_folder_accepts_relative_and_forward_slash_paths() {
        let cfg_path = Path::new(r"E:\Stillpoint\data\config.toml");
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.effective_capture_dir(cfg_path), Path::new(r"E:\Stillpoint\data\captures"));
        for (raw, want) in [
            ("shots", r"E:\Stillpoint\data\shots"),
            ("C:/Users/me/Pictures", r"C:\Users\me\Pictures"),
            (r"D:\Shots", r"D:\Shots"),
        ] {
            cfg.save_directory = Some(raw.into());
            // Compared as text: `Path` equality would hide forward slashes.
            assert_eq!(cfg.effective_capture_dir(cfg_path).to_str().unwrap(), want);
        }
    }

    #[test]
    fn settings_of_older_versions_get_recording_defaults_and_keep_their_values() {
        let cfg: AppConfig = toml::from_str("quick_capture_hotkey = \"F9\"\nauto_save_enabled = true\n").unwrap();
        assert_eq!((cfg.quick_capture_hotkey.as_str(), cfg.auto_save_enabled), ("F9", true));
        assert_eq!((cfg.record_hotkey.as_str(), cfg.recording_max_minutes), (DEFAULT_RECORD_HOTKEY, 30));
        assert!(cfg.recording_show_frame);
        assert!(!cfg.recording_system_sound && !cfg.recording_microphone);
        let raw = toml::to_string_pretty(&cfg).unwrap();
        assert!(raw.contains("recording_quality = \"standard\""), "{raw}");
    }

    #[test]
    fn runtime_status_of_an_older_version_loads_and_second_shortcuts_count_as_owned() {
        let slot = r#"{"configured":"PrintScreen","normalized_display":"PrintScreen","state":{"kind":"registered_by_stillpoint"}}"#;
        let off = r#"{"configured":"","normalized_display":"","state":{"kind":"disabled"}}"#;
        let raw = format!(
            r#"{{"tray_pid":1,"quick":{slot},"annotate":{off},"active_window":{off},"repeat_region":{off},"worker_summary":""}}"#
        );
        let mut status: RuntimeStatus = serde_json::from_str(&raw).unwrap();
        assert!(status.last_hotkey.is_none() && status.last_failure.is_none());
        assert_eq!(status.owns_hotkey_display("Ctrl+Alt+PrintScreen"), None);
        assert_eq!(status.owns_hotkey_display(""), None);
        assert_eq!(status.quick_admin.state, HotkeyRuntimeState::Disabled);
        status.quick_admin = HotkeySlotStatus {
            configured: "Ctrl+Alt+PrintScreen".into(),
            normalized_display: "Ctrl+Alt+PrintScreen".into(),
            state: HotkeyRuntimeState::RegisteredByStillpoint,
        };
        assert_eq!(status.owns_hotkey_display("Ctrl+Alt+PrintScreen"), Some(QUICK_ADMIN_SLOT));
        assert_eq!(status.owns_hotkey_display("PrintScreen"), Some("Quick Capture"));
    }

    #[test]
    fn toml_roundtrip_preserves_settings() {
        let mut cfg = AppConfig::default();
        cfg.worker_idle_timeout_secs = 45;
        cfg.auto_save_enabled = true;
        cfg.quick_capture_behavior = QuickCaptureBehavior::Adjustable;
        cfg.editor_toolbar_position = EditorToolbarPosition::Bottom;
        cfg.filename_pattern = "{date}_{process_name}_{window_title}".into();
        cfg.default_stroke_width_px = 6.0;
        cfg.default_font_size_px = 24.0;
        cfg.default_highlight_width_px = 28.0;
        cfg.save_directory = Some("C:\\Temp\\Shots".into());
        let raw = toml::to_string_pretty(&cfg).unwrap();
        let parsed: AppConfig = toml::from_str(&raw).unwrap();
        assert_eq!(parsed.worker_idle_timeout_secs, 45);
        assert!(parsed.auto_save_enabled);
        assert_eq!(parsed.quick_capture_behavior, QuickCaptureBehavior::Adjustable);
        assert_eq!(parsed.editor_toolbar_position, EditorToolbarPosition::Bottom);
        assert_eq!(parsed.filename_pattern, "{date}_{process_name}_{window_title}");
        assert_eq!(parsed.default_stroke_width_px, 6.0);
        assert_eq!(parsed.default_font_size_px, 24.0);
        assert_eq!(parsed.default_highlight_width_px, 28.0);
        assert_eq!(parsed.save_directory.as_deref(), Some("C:\\Temp\\Shots"));
    }
}
