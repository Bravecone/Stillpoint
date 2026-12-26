//! Core platform-independent domain types: physical-pixel geometry, unified
//! hover-window/drag-region selection engine, cursor-aware toolbar placement,
//! hotkey specification parsing, and local-first TOML configuration.

/// Tests set this so that Stillpoint never reads the real screen: screenshots show a colour
/// gradient, and an area is recorded from the window whose handle this is, not from the screen.
pub const SYNTHETIC_DESKTOP_TEST_ENV: &str = "STILLPOINT_TEST_SYNTHETIC_DESKTOP";

pub mod config;
pub mod geometry;
pub mod hotkey_spec;
pub mod naming;
pub mod protocol;
pub mod recording;
pub mod scrolling;
pub mod version;

pub use config::{
    ANNOTATE_ADMIN_SLOT, AppConfig, DEFAULT_RECORD_HOTKEY, EditorToolbarPosition, FALLBACK_RECORD_HOTKEY, HotkeyRuntimeState, HotkeySlotStatus,
    PORTABLE_MARKER, QUICK_ADMIN_SLOT, QuickCaptureBehavior, RuntimeEvent, RuntimeStatus, ThemePreference,
    is_portable_dir,
};
pub use geometry::{
    MonitorInfo, Point, Rect, SelectionEngine, SelectionState, ToolbarPlacement,
    ToolbarPlacementEdge, place_toolbar,
};
pub use hotkey_spec::{HotkeyModifiers, HotkeySpec};
pub use naming::{
    DEFAULT_FILENAME_PATTERN, FILENAME_PRESETS, FilenameContext, FilenamePreset, LocalTimestamp,
    format_filename_stem, pattern_uses_counter, pattern_uses_process_name,
    pattern_uses_window_metadata, pattern_uses_window_title, preview_filename_pattern,
};
pub use protocol::{CaptureMode, CaptureTarget, WorkerRequest, WorkerResponse};
