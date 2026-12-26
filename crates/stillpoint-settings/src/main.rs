//! On-demand Slint (software renderer) Settings UI process (`stillpoint-settings.exe`).
//!
//! - Launched by `stillpoint.exe` when the user opens Settings so the resident
//!   tray host never loads Slint or GPU drivers and remains ~4-5 MB idle.
//! - Uses interactive keyboard shortcut recording (window-local Win32 `WndProc` subclass
//!   with zero global hooks) coordinated with the tray host via `WM_SUSPEND_HOTKEYS` /
//!   `WM_RESUME_HOTKEYS` so captures never trigger while recording a shortcut.
//! - Reads the tray host's authoritative `runtime_status.json` to distinguish
//!   Stillpoint-owned hotkeys from genuine external conflicts accurately.
//! - Applies the embedded multi-res Stillpoint icon and Windows 11 dark/light DWM
//!   titlebar to keep every surface visually cohesive.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use stillpoint_core::{
    ANNOTATE_ADMIN_SLOT, AppConfig, is_portable_dir, DEFAULT_FILENAME_PATTERN, DEFAULT_RECORD_HOTKEY, HotkeyModifiers,
    HotkeyRuntimeState, HotkeySlotStatus, HotkeySpec, QUICK_ADMIN_SLOT, QuickCaptureBehavior,
    RuntimeStatus, ThemePreference, pattern_uses_window_metadata, preview_filename_pattern, version,
};
use stillpoint_windows::{
    apply_embedded_window_icons, apply_window_dark_titlebar, enable_per_monitor_v2_dpi,
    find_current_thread_visible_window, get_windows_startup_command, is_process_alive,
    is_system_dark_mode, is_windows_startup_enabled, open_folder_in_explorer, pick_folder_dialog,
    probe_hotkey_availability, set_windows_startup,
};
use slint::{ComponentHandle, Timer, TimerMode, Weak};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DestroyIcon, FindWindowW, GWLP_WNDPROC, HICON, IsIconic, SMTO_ABORTIFHUNG,
    SW_RESTORE, SendMessageTimeoutW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow,
    WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_SYSCHAR,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WNDPROC,
};
use windows::core::{HSTRING, PCWSTR};

use stillpoint_core::recording::{RecordingFormat, RecordingQuality};

mod setup;

slint::include_modules!();

/// Must stay in sync with `crates/stillpoint-app/src/tray.rs`.
const WM_RELOAD_CONFIG: u32 = WM_APP + 10;
const WM_UNLOAD_WORKER_CMD: u32 = WM_APP + 11;
const WM_SUSPEND_HOTKEYS: u32 = WM_APP + 12;
const WM_RESUME_HOTKEYS: u32 = WM_APP + 13;

fn notify_tray_host_sync(msg: u32) -> bool {
    unsafe {
        if let Ok(hwnd) = FindWindowW(&HSTRING::from(version::scoped("StillpointTrayHostClass")), None) {
            if !hwnd.0.is_null() {
                let mut result: usize = 0;
                let ok = SendMessageTimeoutW(
                    hwnd,
                    msg,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    1500,
                    Some(&mut result),
                );
                return ok.0 != 0;
            }
        }
    }
    false
}

/// Thread-local state for the Settings HWND's window-local shortcut recorder subclass
/// (never installs any system-wide keyboard hook).
struct RecorderHostState {
    hwnd: Option<HWND>,
    orig_wndproc: WNDPROC,
    ui_weak: Option<Weak<SettingsWindow>>,
    config_path: PathBuf,
    recording_slot: i32, // -1 = idle, otherwise the active slot
    hotkeys_suspended: bool,
    owned_icons: (Option<HICON>, Option<HICON>),
}

thread_local! {
    static RECORDER: RefCell<RecorderHostState> = RefCell::new(RecorderHostState {
        hwnd: None,
        orig_wndproc: None,
        ui_weak: None,
        config_path: PathBuf::new(),
        recording_slot: -1,
        hotkeys_suspended: false,
        owned_icons: (None, None),
    });
}

fn current_modifiers() -> HotkeyModifiers {
    let down = |vk: i32| unsafe { (GetKeyState(vk) as u16 & 0x8000) != 0 };
    HotkeyModifiers {
        ctrl: down(VK_CONTROL.0 as i32),
        alt: down(VK_MENU.0 as i32),
        shift: down(VK_SHIFT.0 as i32),
        win: down(VK_LWIN.0 as i32) || down(VK_RWIN.0 as i32),
    }
}

fn ensure_window_chrome_and_subclass(dark: bool) {
    let already_installed = RECORDER.with(|r| r.borrow().hwnd.is_some());
    if already_installed {
        if let Some(hwnd) = RECORDER.with(|r| r.borrow().hwnd) {
            apply_window_dark_titlebar(hwnd, dark);
        }
        return;
    }

    let Some(hwnd) = find_current_thread_visible_window() else {
        return;
    };

    apply_window_dark_titlebar(hwnd, dark);
    let icons = apply_embedded_window_icons(hwnd);

    let prev_raw = unsafe {
        SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            settings_recorder_wndproc as *const () as isize,
        )
    };
    let orig_proc: WNDPROC = if prev_raw != 0 {
        unsafe { std::mem::transmute::<isize, WNDPROC>(prev_raw) }
    } else {
        None
    };

    RECORDER.with(|r| {
        let mut st = r.borrow_mut();
        st.hwnd = Some(hwnd);
        st.orig_wndproc = orig_proc;
        st.owned_icons = icons;
    });
}

fn teardown_recorder_and_resume_hotkeys() {
    let (was_suspended, hwnd, orig_proc, icons) = RECORDER.with(|r| {
        let mut st = r.borrow_mut();
        let susp = st.hotkeys_suspended;
        st.hotkeys_suspended = false;
        st.recording_slot = -1;
        let hw = st.hwnd.take();
        let op = st.orig_wndproc.take();
        let ic = (st.owned_icons.0.take(), st.owned_icons.1.take());
        (susp, hw, op, ic)
    });

    if let (Some(h), Some(proc_fn)) = (hwnd, orig_proc) {
        unsafe {
            SetWindowLongPtrW(h, GWLP_WNDPROC, proc_fn as usize as isize);
        }
    }
    unsafe {
        if let Some(h) = icons.0 {
            let _ = DestroyIcon(h);
        }
        if let Some(h) = icons.1 {
            let _ = DestroyIcon(h);
        }
    }
    if was_suspended {
        let _ = notify_tray_host_sync(WM_RESUME_HOTKEYS);
    }
}

fn begin_recording_slot(w: &SettingsWindow, slot: i32) {
    ensure_window_chrome_and_subclass(w.get_dark());
    let need_suspend = RECORDER.with(|r| {
        let mut st = r.borrow_mut();
        st.recording_slot = slot;
        if !st.hotkeys_suspended {
            st.hotkeys_suspended = true;
            true
        } else {
            false
        }
    });
    if need_suspend {
        let _ = notify_tray_host_sync(WM_SUSPEND_HOTKEYS);
    }
    w.set_recording_slot(slot);
    w.set_recording_preview("".into());
    let opt_hint = if slot >= 2 {
        "Press your desired shortcut (Esc to cancel, Backspace to clear). Captures are paused while recording."
    } else {
        "Press your desired shortcut (e.g. PrintScreen, Shift+PrintScreen, Ctrl+Shift+S · Esc to cancel). Captures are paused while recording."
    };
    w.set_recording_hint(opt_hint.into());
}

fn end_recording_mode(w: &SettingsWindow, clear_hint: bool) {
    let need_resume = RECORDER.with(|r| {
        let mut st = r.borrow_mut();
        st.recording_slot = -1;
        if st.hotkeys_suspended {
            st.hotkeys_suspended = false;
            true
        } else {
            false
        }
    });
    if need_resume {
        let _ = notify_tray_host_sync(WM_RESUME_HOTKEYS);
    }
    w.set_recording_slot(-1);
    w.set_recording_preview("".into());
    if clear_hint {
        w.set_recording_hint("".into());
    }
}

fn assign_slot_hotkey(w: &SettingsWindow, slot: i32, value: &str, config_path: &Path) {
    match slot {
        0 => w.set_quick_hotkey(value.into()),
        1 => w.set_annotate_hotkey(value.into()),
        2 => w.set_active_window_hotkey(value.into()),
        3 => w.set_repeat_region_hotkey(value.into()),
        4 => w.set_record_hotkey(value.into()),
        5 => w.set_repeat_recording_hotkey(value.into()),
        6 => w.set_quick_admin_hotkey(value.into()),
        7 => w.set_annotate_admin_hotkey(value.into()),
        8 => w.set_scrolling_hotkey(value.into()),
        _ => {}
    }
    refresh_all_hotkey_statuses(w, config_path);
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RecorderKeyOutcome {
    PassThrough,
    Cancel,
    ClearOptional,
    UpdatePreview(String),
    Captured(String),
    Rejected(String),
}

/// Pure, unit-testable keystroke classifier for shortcut recording.
fn classify_recorded_key(
    slot: i32,
    vk: u32,
    is_key_up: bool,
    mods: HotkeyModifiers,
) -> RecorderKeyOutcome {
    if slot < 0 {
        return RecorderKeyOutcome::PassThrough;
    }

    // PrintScreen (VK_SNAPSHOT) frequently fires WM_KEYUP without WM_KEYDOWN on Windows!
    if is_key_up {
        if vk == VK_SNAPSHOT.0 as u32 {
            return match HotkeySpec::from_recorded_vk(vk, mods) {
                Ok(spec) => RecorderKeyOutcome::Captured(spec.display),
                Err(e) => RecorderKeyOutcome::Rejected(e),
            };
        }
        if HotkeySpec::is_modifier_vk(vk) {
            return RecorderKeyOutcome::UpdatePreview(mods.format_prefix());
        }
        return RecorderKeyOutcome::UpdatePreview(mods.format_prefix());
    }

    // KeyDown / SysKeyDown
    if vk == VK_ESCAPE.0 as u32 && !mods.any() {
        return RecorderKeyOutcome::Cancel;
    }

    if (vk == VK_BACK.0 as u32 || vk == VK_DELETE.0 as u32) && !mods.any() && slot >= 2 {
        return RecorderKeyOutcome::ClearOptional;
    }

    if HotkeySpec::is_modifier_vk(vk) {
        return RecorderKeyOutcome::UpdatePreview(mods.format_prefix());
    }

    match HotkeySpec::from_recorded_vk(vk, mods) {
        Ok(spec) => RecorderKeyOutcome::Captured(spec.display),
        Err(msg) => RecorderKeyOutcome::Rejected(msg),
    }
}

unsafe extern "system" fn settings_recorder_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let orig_proc = RECORDER.with(|r| r.borrow().orig_wndproc);
    let active_slot = RECORDER.with(|r| r.borrow().recording_slot);

    if active_slot >= 0 {
        let handled = catch_unwind(AssertUnwindSafe(|| -> Option<LRESULT> {
            match msg {
                WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
                    let ui_weak = RECORDER.with(|r| r.borrow().ui_weak.clone());
                    if let Some(w) = ui_weak.and_then(|wk| wk.upgrade()) {
                        end_recording_mode(&w, true);
                    } else {
                        let _ = notify_tray_host_sync(WM_RESUME_HOTKEYS);
                    }
                    None // Let winit still receive WM_ACTIVATE
                }
                WM_KILLFOCUS => {
                    let ui_weak = RECORDER.with(|r| r.borrow().ui_weak.clone());
                    if let Some(w) = ui_weak.and_then(|wk| wk.upgrade()) {
                        end_recording_mode(&w, true);
                    }
                    None
                }
                WM_CHAR | WM_SYSCHAR => Some(LRESULT(0)),
                WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                    let vk = (wparam.0 & 0xFFFF) as u32;
                    let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
                    let mods = current_modifiers();
                    let outcome = classify_recorded_key(active_slot, vk, is_up, mods);
                    let (ui_weak, cfg_path) = RECORDER.with(|r| {
                        let st = r.borrow();
                        (st.ui_weak.clone(), st.config_path.clone())
                    });
                    if let Some(w) = ui_weak.and_then(|wk| wk.upgrade()) {
                        match outcome {
                            RecorderKeyOutcome::PassThrough => return None,
                            RecorderKeyOutcome::Cancel => {
                                end_recording_mode(&w, true);
                            }
                            RecorderKeyOutcome::ClearOptional => {
                                end_recording_mode(&w, true);
                                assign_slot_hotkey(&w, active_slot, "", &cfg_path);
                                w.set_save_banner(
                                    "Optional shortcut cleared — click Save & Apply.".into(),
                                );
                            }
                            RecorderKeyOutcome::UpdatePreview(prefix) => {
                                w.set_recording_preview(prefix.into());
                            }
                            RecorderKeyOutcome::Captured(chord) => {
                                end_recording_mode(&w, true);
                                assign_slot_hotkey(&w, active_slot, &chord, &cfg_path);
                                w.set_save_banner(
                                    format!("Recorded {chord} — click Save & Apply to activate.")
                                        .into(),
                                );
                            }
                            RecorderKeyOutcome::Rejected(hint) => {
                                w.set_recording_hint(hint.into());
                            }
                        }
                    }
                    Some(LRESULT(0))
                }
                _ => None,
            }
        }))
        .ok()
        .flatten();

        if let Some(res) = handled {
            return res;
        }
    }

    unsafe { CallWindowProcW(orig_proc, hwnd, msg, wparam, lparam) }
}

fn load_live_runtime_status(config_path: &Path) -> Option<RuntimeStatus> {
    let status_path = AppConfig::runtime_status_path(config_path);
    let st = RuntimeStatus::load(&status_path)?;
    if is_process_alive(st.tray_pid) {
        Some(st)
    } else {
        None
    }
}

/// Evaluates a hotkey chord against:
/// 1) duplicate chords within Stillpoint's own Settings form,
/// 2) authoritative live registrations owned by the running tray host, and
/// 3) Win32 `RegisterHotKey` probing ONLY for chords not currently owned by Stillpoint.
///
/// Returns `(status_text, state_code)` where:
/// `0 = Neutral/Disabled`, `1 = OK / Active in Stillpoint`, `2 = Conflict / Error`.
fn evaluate_hotkey_field(
    slot_name: &str,
    raw: &str,
    other_fields: &[(&str, &str)],
    live_status: Option<&RuntimeStatus>,
    live_slot: Option<&HotkeySlotStatus>,
) -> (String, i32) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ("Not assigned".into(), 0);
    }
    let spec = match HotkeySpec::parse(trimmed) {
        Ok(s) => s,
        Err(e) => return (format!("Invalid syntax: {e}"), 2),
    };

    // 1. Check duplicate within Stillpoint's own form
    for (other_name, other_raw) in other_fields {
        if let Ok(other_spec) = HotkeySpec::parse(other_raw.trim()) {
            if other_spec.display.eq_ignore_ascii_case(&spec.display) {
                return (
                    format!("Duplicate — already used by {other_name} in Stillpoint"),
                    2,
                );
            }
        }
    }

    // 2. If running tray host currently owns this exact chord, NEVER report a false conflict!
    if let Some(st) = live_status {
        if let Some(owner_slot) = st.owns_hotkey_display(&spec.display) {
            if owner_slot.eq_ignore_ascii_case(slot_name) {
                let mut text = format!("Active in Stillpoint ({})", spec.display);
                if !spec.works_over_admin_windows() {
                    text.push_str(". Does not work over administrator windows.");
                }
                return (text, 1);
            } else {
                return (
                    format!(
                        "Currently active in Stillpoint ({owner_slot}) — click Save & Apply to reassign"
                    ),
                    1,
                );
            }
        }

        if let Some(ls) = live_slot {
            if spec.display == DEFAULT_RECORD_HOTKEY && ls.is_registered() {
                return (format!("Used by another program. {} works instead.", ls.normalized_display), 1);
            }
            if ls.normalized_display.eq_ignore_ascii_case(&spec.display) {
                if let HotkeyRuntimeState::ExternalConflict { ref message, .. } = ls.state {
                    return (message.clone(), 2);
                }
            }
        }
    }

    // 3. Chord is NOT currently owned by Stillpoint -> probe cleanly for external availability
    match probe_hotkey_availability(&spec) {
        Ok(()) => (format!("Available ({}) — click Save & Apply", spec.display), 1),
        Err(e) => (e.user_message(), 2),
    }
}

/// What reached the tray host lately. It tells a shortcut that Windows never delivered from a
/// capture that failed.
fn hotkey_diagnostics(live: Option<&RuntimeStatus>) -> String {
    let Some(st) = live else {
        return "Stillpoint is not running in the tray, so no shortcut works.".into();
    };
    let mut text = match &st.last_hotkey {
        Some(e) => format!("Last shortcut received: {}, {}", e.what, e.at),
        None => "No shortcut received since Stillpoint started".into(),
    };
    if let Some(e) = &st.last_failure {
        text.push_str(&format!("\nLast capture that failed: {}, {}", e.what, e.at));
    }
    text
}

/// Second shortcuts are only useful with Ctrl or Alt; otherwise Windows withholds them too.
fn check_admin_shortcut(raw: &str) -> Result<(), String> {
    let raw = raw.trim();
    if raw.is_empty() || HotkeySpec::parse(raw)?.works_over_admin_windows() {
        return Ok(());
    }
    Err("Needs Ctrl or Alt, otherwise Windows withholds it over administrator windows".into())
}

fn refresh_all_hotkey_statuses(w: &SettingsWindow, config_path: &Path) {
    let live = load_live_runtime_status(config_path);
    // Name, value, live state, and where the result is shown.
    type Show = fn(&SettingsWindow, slint::SharedString, i32);
    let slots: [(&str, String, Option<&HotkeySlotStatus>, Show); 9] = [
        ("Quick Capture", w.get_quick_hotkey().into(), live.as_ref().map(|s| &s.quick), |w, t, c| {
            w.set_quick_hk_status(t);
            w.set_quick_hk_state(c);
        }),
        ("Annotated Capture", w.get_annotate_hotkey().into(), live.as_ref().map(|s| &s.annotate), |w, t, c| {
            w.set_annotate_hk_status(t);
            w.set_annotate_hk_state(c);
        }),
        ("Active Window", w.get_active_window_hotkey().into(), live.as_ref().map(|s| &s.active_window), |w, t, c| {
            w.set_active_win_hk_status(t);
            w.set_active_win_hk_state(c);
        }),
        ("Repeat Region", w.get_repeat_region_hotkey().into(), live.as_ref().map(|s| &s.repeat_region), |w, t, c| {
            w.set_repeat_hk_status(t);
            w.set_repeat_hk_state(c);
        }),
        ("Record", w.get_record_hotkey().into(), live.as_ref().map(|s| &s.record), |w, t, c| {
            w.set_record_hk_status(t);
            w.set_record_hk_state(c);
        }),
        ("Repeat Recording Area", w.get_repeat_recording_hotkey().into(), live.as_ref().map(|s| &s.repeat_recording), |w, t, c| {
            w.set_repeat_recording_hk_status(t);
            w.set_repeat_recording_hk_state(c);
        }),
        ("Scrolling Capture", w.get_scrolling_hotkey().into(), live.as_ref().map(|s| &s.scrolling), |w, t, c| {
            w.set_scrolling_hk_status(t);
            w.set_scrolling_hk_state(c);
        }),
        (QUICK_ADMIN_SLOT, w.get_quick_admin_hotkey().into(), live.as_ref().map(|s| &s.quick_admin), |w, t, c| {
            w.set_quick_admin_hk_status(t);
            w.set_quick_admin_hk_state(c);
        }),
        (ANNOTATE_ADMIN_SLOT, w.get_annotate_admin_hotkey().into(), live.as_ref().map(|s| &s.annotate_admin), |w, t, c| {
            w.set_annotate_admin_hk_status(t);
            w.set_annotate_admin_hk_state(c);
        }),
    ];
    for (name, value, live_slot, show) in &slots {
        let others: Vec<_> = slots.iter().filter(|s| s.0 != *name).map(|s| (s.0, s.1.as_str())).collect();
        let is_second = [QUICK_ADMIN_SLOT, ANNOTATE_ADMIN_SLOT].contains(name);
        let (text, code) = match check_admin_shortcut(value) {
            Err(e) if is_second => (e, 2),
            _ => evaluate_hotkey_field(name, value, &others, live.as_ref(), *live_slot),
        };
        show(w, text.into(), code);
    }
    w.set_hotkey_diagnostics(hotkey_diagnostics(live.as_ref()).into());

    if let Some(ref st) = live {
        w.set_worker_diag_summary(st.worker_summary.clone().into());
    }
}

fn refresh_filename_preview(w: &SettingsWindow) {
    let pattern = w.get_filename_pattern().to_string();
    let prefix = w.get_filename_prefix().to_string();
    let (normal, fallback) = preview_filename_pattern(&pattern, &prefix);
    w.set_filename_preview(normal.into());
    w.set_filename_fallback_preview(fallback.into());
    w.set_filename_uses_window_meta(pattern_uses_window_metadata(&pattern));
}

fn resolve_dark(theme_index: i32) -> bool {
    match theme_index {
        1 => true,
        2 => false,
        _ => is_system_dark_mode(),
    }
}

struct HotkeyResumeGuard;
impl Drop for HotkeyResumeGuard {
    fn drop(&mut self) {
        teardown_recorder_and_resume_hotkeys();
    }
}

struct SettingsSingleInstanceGuard(HANDLE);
impl Drop for SettingsSingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn bring_existing_settings_to_front() {
    unsafe {
        let title: Vec<u16> = format!("{} Settings", version::scoped("Stillpoint")).encode_utf16().chain([0]).collect();
        if let Ok(hwnd) = FindWindowW(None, PCWSTR(title.as_ptr())) {
            if !hwnd.0.is_null() {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "--version" || a == "-V") {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
        println!("{}", version::cli_version_line("stillpoint-settings"));
        return;
    }

    // Single-instance enforcement for Settings UI: focus existing window instead of opening duplicates.
    let single_instance = unsafe {
        let mut name = version::scoped("Local\\Stillpoint.Settings.SingleInstance");
        if let Some(test) = stillpoint_windows::hidden_desktop_test() {
            name = format!("{name}.{test}");
        }
        match CreateMutexW(None, false, &HSTRING::from(name)) {
            Ok(h) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    bring_existing_settings_to_front();
                    let _ = CloseHandle(h);
                    return;
                }
                Some(SettingsSingleInstanceGuard(h))
            }
            Err(_) => None,
        }
    };

    enable_per_monitor_v2_dpi();

    // Force Slint's lightweight software renderer explicitly so Settings never loads D3D11/OpenGL.
    // SAFETY: called at process startup on main thread before spawning any threads.
    unsafe {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }

    let config_path = args
        .windows(2)
        .find(|w| w[0] == "--config")
        .map(|w| PathBuf::from(&w[1]))
        .unwrap_or_else(|| {
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                .unwrap_or_else(|| PathBuf::from("."));
            AppConfig::resolve_path(&exe_dir, false)
        });

    let worker_summary = args
        .windows(2)
        .find(|w| w[0] == "--worker-status")
        .map(|w| w[1].clone())
        .or_else(|| load_live_runtime_status(&config_path).map(|s| s.worker_summary))
        .unwrap_or_else(|| {
            "Tray host stays lightweight (~4-5 MB idle); capture worker loads on demand and unloads automatically when idle.".into()
        });

    let (cfg, _) = AppConfig::load_or_default(&config_path);

    let ui = match SettingsWindow::new() {
        Ok(w) => w,
        Err(e) => {
            eprintln!("Failed initializing Slint Settings UI: {e}");
            std::process::exit(1);
        }
    };

    let _resume_guard = HotkeyResumeGuard;

    RECORDER.with(|r| {
        let mut st = r.borrow_mut();
        st.ui_weak = Some(ui.as_weak());
        st.config_path = config_path.clone();
    });

    let theme_idx = match cfg.theme {
        ThemePreference::System => 0,
        ThemePreference::Dark => 1,
        ThemePreference::Light => 2,
    };
    let initial_dark = resolve_dark(theme_idx);
    ui.set_theme_index(theme_idx);
    ui.set_dark(initial_dark);

    // Optional per-user Windows Startup (HKCU\...\Run\Stillpoint)
    let sibling_tray_exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("stillpoint.exe")))
        .unwrap_or_else(|| PathBuf::from("stillpoint.exe"));
    // A portable copy leaves no trace in the registry, and the Run entry belongs to the
    // installed copy, so Settings hides the startup toggle there.
    ui.set_portable(sibling_tray_exe.parent().is_some_and(is_portable_dir));
    let initial_startup_enabled = is_windows_startup_enabled(None);
    ui.set_start_with_windows(initial_startup_enabled);
    if let Some(existing_cmd) = get_windows_startup_command() {
        ui.set_startup_subtitle(
            format!("Starts automatically on sign-in ({existing_cmd}). Per-user HKCU Run key; no admin required.").into(),
        );
    } else {
        ui.set_startup_subtitle(
            format!(
                "Automatically launch {} in the system tray when you sign in to Windows (per-user; no admin required).",
                sibling_tray_exe.display()
            )
            .into(),
        );
    }
    setup::connect(&ui);
    let last_applied_startup = std::rc::Rc::new(std::cell::Cell::new(initial_startup_enabled));
    ui.set_show_shortcut_hints(cfg.show_shortcut_hints);
    ui.set_show_notifications(cfg.show_completion_notification);
    ui.set_show_magnifier(cfg.show_magnifier_by_default);
    ui.set_quick_behavior_index(match cfg.quick_capture_behavior {
        QuickCaptureBehavior::Instant => 0,
        QuickCaptureBehavior::Adjustable => 1,
    });
    let editor_toolbar_position = cfg.editor_toolbar_position;
    ui.set_default_color_hex(cfg.default_annotation_color.clone().into());
    ui.set_default_stroke_px(cfg.default_stroke_width_px.round().clamp(1.0, 24.0) as i32);
    ui.set_default_font_px(cfg.default_font_size_px.round().clamp(12.0, 64.0) as i32);
    ui.set_default_highlight_px(cfg.default_highlight_width_px.round().clamp(8.0, 48.0) as i32);
    ui.set_default_redaction_mode(cfg.default_redaction_mode.clone().into());
    ui.set_drag_threshold_dip(format!("{}", cfg.drag_threshold_dip.round() as i32).into());

    ui.set_quick_hotkey(cfg.quick_capture_hotkey.clone().into());
    ui.set_annotate_hotkey(cfg.annotate_capture_hotkey.clone().into());
    ui.set_active_window_hotkey(cfg.active_window_hotkey.clone().unwrap_or_default().into());
    ui.set_repeat_region_hotkey(cfg.repeat_region_hotkey.clone().unwrap_or_default().into());
    ui.set_quick_admin_hotkey(cfg.quick_capture_admin_hotkey.clone().unwrap_or_default().into());
    ui.set_annotate_admin_hotkey(cfg.annotate_capture_admin_hotkey.clone().unwrap_or_default().into());

    ui.set_window_title(format!("{} Settings", version::scoped("Stillpoint")).into());
    ui.set_record_hotkey(cfg.record_hotkey.clone().into());
    ui.set_repeat_recording_hotkey(cfg.repeat_recording_hotkey.clone().unwrap_or_default().into());
    ui.set_scrolling_hotkey(cfg.scrolling_hotkey.clone().unwrap_or_default().into());
    ui.set_rec_quality(cfg.recording_quality as i32);
    ui.set_rec_format(cfg.recording_format as i32);
    ui.set_rec_fps(if cfg.recording_fps <= 30 { 30 } else { 60 });
    ui.set_rec_pointer(cfg.recording_show_pointer);
    ui.set_rec_frame(cfg.recording_show_frame);
    ui.set_rec_sound(cfg.recording_system_sound);
    ui.set_rec_microphone(cfg.recording_microphone);
    ui.set_rec_software(cfg.recording_allow_software);
    ui.set_rec_max_minutes(cfg.recording_max_minutes as i32);

    ui.set_clipboard_enabled(cfg.clipboard_enabled);
    ui.set_auto_save_enabled(cfg.auto_save_enabled);
    ui.set_save_directory(cfg.save_directory.clone().unwrap_or_default().into());
    ui.set_filename_prefix(cfg.filename_prefix.clone().into());
    ui.set_filename_pattern(cfg.filename_pattern.clone().into());
    refresh_filename_preview(&ui);
    ui.set_worker_timeout_secs(cfg.worker_idle_timeout_secs.to_string().into());
    ui.set_config_path_display(config_path.display().to_string().into());
    ui.set_worker_diag_summary(worker_summary.into());

    // Build identity for Privacy & About page
    let exe_display = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "stillpoint-settings.exe".into());
    ui.set_app_version_display(format!("v{}", version::DISPLAY_VERSION).into());
    ui.set_app_build_details(
        format!(
            "Windows PE Version: {}   ·   Revision: {}   ·   Profile: {} ({})",
            version::PE_VERSION,
            version::GIT_REVISION,
            version::BUILD_PROFILE,
            version::BUILD_TARGET
        )
        .into(),
    );
    ui.set_app_exe_path(exe_display.into());

    refresh_all_hotkey_statuses(&ui, &config_path);

    // Apply embedded multi-res Stillpoint icon + DWM titlebar + window-local recorder subclass
    // immediately after winit realizes the Settings HWND.
    let init_timer = Timer::default();
    let weak_init = ui.as_weak();
    init_timer.start(TimerMode::SingleShot, Duration::from_millis(30), move || {
        if let Some(w) = weak_init.upgrade() {
            ensure_window_chrome_and_subclass(w.get_dark());
        }
    });

    // Callbacks
    let weak = ui.as_weak();
    ui.on_theme_changed(move |idx| {
        if let Some(w) = weak.upgrade() {
            let dark = resolve_dark(idx);
            w.set_dark(dark);
            ensure_window_chrome_and_subclass(dark);
        }
    });

    let weak = ui.as_weak();
    ui.on_tab_changed(move |_tab| {
        if let Some(w) = weak.upgrade() {
            if w.get_recording_slot() >= 0 {
                end_recording_mode(&w, true);
            }
        }
    });

    let weak = ui.as_weak();
    ui.on_start_record_hotkey(move |slot| {
        if let Some(w) = weak.upgrade() {
            begin_recording_slot(&w, slot);
        }
    });

    let weak = ui.as_weak();
    ui.on_cancel_record_hotkey(move || {
        if let Some(w) = weak.upgrade() {
            end_recording_mode(&w, true);
        }
    });

    let weak = ui.as_weak();
    let cfg_clear = config_path.clone();
    ui.on_clear_hotkey(move |slot| {
        if let Some(w) = weak.upgrade() {
            if w.get_recording_slot() >= 0 {
                end_recording_mode(&w, true);
            }
            if slot >= 2 {
                assign_slot_hotkey(&w, slot, "", &cfg_clear);
                w.set_save_banner("Optional shortcut cleared — click Save & Apply.".into());
            }
        }
    });

    let weak = ui.as_weak();
    let cfg_probe = config_path.clone();
    ui.on_probe_hotkeys(move || {
        if let Some(w) = weak.upgrade() {
            if w.get_recording_slot() >= 0 {
                end_recording_mode(&w, true);
            }
            refresh_all_hotkey_statuses(&w, &cfg_probe);
        }
    });

    let weak = ui.as_weak();
    let cfg_suggest = config_path.clone();
    ui.on_suggest_admin_hotkeys(move || {
        if let Some(w) = weak.upgrade() {
            if w.get_recording_slot() >= 0 {
                end_recording_mode(&w, true);
            }
            let suggest = |raw: String| {
                let spec = HotkeySpec::parse(raw.trim()).ok()?;
                spec.admin_suggestion().map(|s| s.display)
            };
            // Only fills empty fields, and nothing is active before Save & Apply.
            if w.get_quick_admin_hotkey().is_empty() {
                w.set_quick_admin_hotkey(suggest(w.get_quick_hotkey().into()).unwrap_or_default().into());
            }
            if w.get_annotate_admin_hotkey().is_empty() {
                w.set_annotate_admin_hotkey(suggest(w.get_annotate_hotkey().into()).unwrap_or_default().into());
            }
            refresh_all_hotkey_statuses(&w, &cfg_suggest);
            w.set_save_banner("Suggestions filled in — click Save & Apply to use them.".into());
        }
    });

    let weak = ui.as_weak();
    let cfg_reset = config_path.clone();
    ui.on_reset_hotkeys(move || {
        if let Some(w) = weak.upgrade() {
            if w.get_recording_slot() >= 0 {
                end_recording_mode(&w, true);
            }
            w.set_quick_hotkey("PrintScreen".into());
            w.set_annotate_hotkey("Shift+PrintScreen".into());
            w.set_active_window_hotkey("".into());
            w.set_repeat_region_hotkey("".into());
            w.set_quick_admin_hotkey("".into());
            w.set_annotate_admin_hotkey("".into());
            refresh_all_hotkey_statuses(&w, &cfg_reset);
            w.set_save_banner("Defaults restored — click Save & Apply.".into());
        }
    });

    let weak = ui.as_weak();
    ui.on_browse_save_folder(move || {
        if let Some(folder) = pick_folder_dialog(None, "Choose Local Screenshot Folder") {
            if let Some(w) = weak.upgrade() {
                w.set_save_directory(folder.display().to_string().into());
            }
        }
    });

    let weak = ui.as_weak();
    let cfg_open_folder = config_path.clone();
    ui.on_open_save_folder(move || {
        if let Some(w) = weak.upgrade() {
            let raw = w.get_save_directory().trim().to_string();
            let shown = AppConfig {
                save_directory: Some(raw),
                ..Default::default()
            };
            let dir = shown.effective_capture_dir(&cfg_open_folder);
            if let Err(e) = open_folder_in_explorer(&dir) {
                w.set_save_banner(format!("Could not open folder: {e}").into());
            }
        }
    });

    let weak = ui.as_weak();
    ui.on_update_filename_preview(move || {
        if let Some(w) = weak.upgrade() {
            refresh_filename_preview(&w);
        }
    });

    let weak = ui.as_weak();
    ui.on_select_filename_preset(move |pat| {
        if let Some(w) = weak.upgrade() {
            w.set_filename_pattern(pat);
            refresh_filename_preview(&w);
        }
    });

    let weak = ui.as_weak();
    ui.on_insert_filename_token(move |tok| {
        if let Some(w) = weak.upgrade() {
            let mut cur = w.get_filename_pattern().to_string();
            let trimmed = cur.trim_end();
            if !trimmed.is_empty() && !trimmed.ends_with('_') && !trimmed.ends_with('-') {
                cur.push('_');
            }
            cur.push_str(&tok);
            w.set_filename_pattern(cur.into());
            refresh_filename_preview(&w);
        }
    });

    let cfg_path_open = config_path.clone();
    ui.on_open_config_file(move || {
        if !cfg_path_open.exists() {
            let _ = AppConfig::default().save_atomic(&cfg_path_open);
        }
        let _ = std::process::Command::new("notepad.exe")
            .arg(&cfg_path_open)
            .spawn();
    });

    let weak = ui.as_weak();
    let cfg_unload = config_path.clone();
    ui.on_unload_worker_now(move || {
        if let Some(w) = weak.upgrade() {
            if notify_tray_host_sync(WM_UNLOAD_WORKER_CMD) {
                if let Some(st) = load_live_runtime_status(&cfg_unload) {
                    w.set_worker_diag_summary(st.worker_summary.into());
                }
                w.set_save_banner("Capture worker unloaded cleanly.".into());
            } else {
                w.set_save_banner("Stillpoint tray host is not currently running.".into());
            }
        }
    });

    let weak = ui.as_weak();
    let cfg_path_save = config_path.clone();
    let startup_exe_save = sibling_tray_exe.clone();
    let startup_state_save = std::rc::Rc::clone(&last_applied_startup);
    ui.on_save_and_apply(move || {
        let Some(w) = weak.upgrade() else { return };
        if w.get_recording_slot() >= 0 {
            end_recording_mode(&w, true);
        }
        let quick_s = w.get_quick_hotkey().trim().to_string();
        let ann_s = w.get_annotate_hotkey().trim().to_string();
        if let Err(e) = HotkeySpec::parse(&quick_s) {
            w.set_save_banner(format!("Quick hotkey error: {e}").into());
            return;
        }
        if let Err(e) = HotkeySpec::parse(&ann_s) {
            w.set_save_banner(format!("Annotate hotkey error: {e}").into());
            return;
        }
        let active_s = w.get_active_window_hotkey().trim().to_string();
        if !active_s.is_empty() {
            if let Err(e) = HotkeySpec::parse(&active_s) {
                w.set_save_banner(format!("Active window hotkey error: {e}").into());
                return;
            }
        }
        let repeat_s = w.get_repeat_region_hotkey().trim().to_string();
        if !repeat_s.is_empty() {
            if let Err(e) = HotkeySpec::parse(&repeat_s) {
                w.set_save_banner(format!("Repeat region hotkey error: {e}").into());
                return;
            }
        }

        let record_s = w.get_record_hotkey().trim().to_string();
        let repeat_rec_s = w.get_repeat_recording_hotkey().trim().to_string();
        let scrolling_s = w.get_scrolling_hotkey().trim().to_string();
        for (name, value) in [("Record", &record_s), ("Repeat recording area", &repeat_rec_s), ("Scrolling capture", &scrolling_s)] {
            if let Some(e) = HotkeySpec::parse(value).err().filter(|_| !value.is_empty()) {
                w.set_save_banner(format!("{name} hotkey error: {e}").into());
                return;
            }
        }

        let quick_admin_s = w.get_quick_admin_hotkey().trim().to_string();
        let ann_admin_s = w.get_annotate_admin_hotkey().trim().to_string();
        for (name, raw) in [(QUICK_ADMIN_SLOT, &quick_admin_s), (ANNOTATE_ADMIN_SLOT, &ann_admin_s)] {
            if let Err(e) = check_admin_shortcut(raw) {
                w.set_save_banner(format!("{name}: {e}").into());
                return;
            }
        }

        let save_dir_raw = w.get_save_directory().trim().to_string();
        let timeout_secs = w
            .get_worker_timeout_secs()
            .trim()
            .parse::<u64>()
            .unwrap_or(180)
            .min(3600);
        let drag_dip = w
            .get_drag_threshold_dip()
            .trim()
            .parse::<f32>()
            .unwrap_or(4.0)
            .clamp(2.0, 16.0);

        let new_cfg = AppConfig {
            quick_capture_hotkey: quick_s,
            annotate_capture_hotkey: ann_s,
            active_window_hotkey: if active_s.is_empty() { None } else { Some(active_s) },
            repeat_region_hotkey: if repeat_s.is_empty() { None } else { Some(repeat_s) },
            quick_capture_admin_hotkey: Some(quick_admin_s).filter(|s| !s.is_empty()),
            annotate_capture_admin_hotkey: Some(ann_admin_s).filter(|s| !s.is_empty()),
            clipboard_enabled: w.get_clipboard_enabled(),
            auto_save_enabled: w.get_auto_save_enabled(),
            save_directory: if save_dir_raw.is_empty() {
                None
            } else {
                Some(save_dir_raw)
            },
            filename_prefix: {
                let p = w.get_filename_prefix().trim().to_string();
                if p.is_empty() { "Stillpoint".into() } else { p }
            },
            filename_pattern: {
                let pat = w.get_filename_pattern().trim().to_string();
                if pat.is_empty() {
                    DEFAULT_FILENAME_PATTERN.into()
                } else {
                    pat
                }
            },
            theme: match w.get_theme_index() {
                1 => ThemePreference::Dark,
                2 => ThemePreference::Light,
                _ => ThemePreference::System,
            },
            quick_capture_behavior: match w.get_quick_behavior_index() {
                1 => QuickCaptureBehavior::Adjustable,
                _ => QuickCaptureBehavior::Instant,
            },
            editor_toolbar_position,
            show_magnifier_by_default: w.get_show_magnifier(),
            show_shortcut_hints: w.get_show_shortcut_hints(),
            show_completion_notification: w.get_show_notifications(),
            default_annotation_color: w.get_default_color_hex().to_string(),
            default_stroke_size: {
                let px = w.get_default_stroke_px();
                if px <= 3 {
                    "S".into()
                } else if px >= 6 {
                    "L".into()
                } else {
                    "M".into()
                }
            },
            default_stroke_width_px: (w.get_default_stroke_px() as f32).clamp(1.0, 24.0),
            default_font_size_px: (w.get_default_font_px() as f32).clamp(12.0, 64.0),
            default_highlight_width_px: (w.get_default_highlight_px() as f32).clamp(8.0, 48.0),
            default_redaction_mode: w.get_default_redaction_mode().to_string(),
            worker_idle_timeout_secs: timeout_secs,
            drag_threshold_dip: drag_dip,
            record_hotkey: record_s,
            repeat_recording_hotkey: (!repeat_rec_s.is_empty()).then_some(repeat_rec_s),
            scrolling_hotkey: (!scrolling_s.is_empty()).then_some(scrolling_s),
            recording_quality: RecordingQuality::ALL[w.get_rec_quality().clamp(0, 2) as usize],
            recording_format: match w.get_rec_format() {
                1 => RecordingFormat::FullSize,
                _ => RecordingFormat::Compatible,
            },
            recording_fps: w.get_rec_fps() as u32,
            recording_show_pointer: w.get_rec_pointer(),
            recording_show_frame: w.get_rec_frame(),
            recording_system_sound: w.get_rec_sound(),
            recording_microphone: w.get_rec_microphone(),
            recording_allow_software: w.get_rec_software(),
            recording_max_minutes: w.get_rec_max_minutes().max(0) as u32,
        };

        let desired_startup = w.get_start_with_windows();
        let startup_err = if desired_startup != startup_state_save.get() {
            match set_windows_startup(&startup_exe_save, desired_startup) {
                Ok(()) => {
                    startup_state_save.set(desired_startup);
                    if desired_startup {
                        w.set_startup_subtitle(
                            format!(
                                "Starts automatically on sign-in (\"{}\"). Per-user HKCU Run key; no admin required.",
                                startup_exe_save.display()
                            )
                            .into(),
                        );
                    } else {
                        w.set_startup_subtitle(
                            format!(
                                "Automatically launch {} in the system tray when you sign in to Windows (per-user; no admin required).",
                                startup_exe_save.display()
                            )
                            .into(),
                        );
                    }
                    None
                }
                Err(e) => Some(e),
            }
        } else {
            None
        };

        match new_cfg.save_atomic(&cfg_path_save) {
            Ok(()) => {
                let reloaded = notify_tray_host_sync(WM_RELOAD_CONFIG);
                refresh_all_hotkey_statuses(&w, &cfg_path_save);
                if let Some(se) = startup_err {
                    w.set_save_banner(format!("Saved config, but startup update failed: {se}").into());
                } else if reloaded {
                    let any_conflict = w.get_quick_hk_state() == 2
                        || w.get_annotate_hk_state() == 2
                        || w.get_active_win_hk_state() == 2
                        || w.get_repeat_hk_state() == 2
                        || w.get_record_hk_state() == 2
                        || w.get_repeat_recording_hk_state() == 2
                        || w.get_scrolling_hk_state() == 2
                        || w.get_quick_admin_hk_state() == 2
                        || w.get_annotate_admin_hk_state() == 2;
                    if any_conflict {
                        w.set_save_banner(
                            "Saved & applied — review highlighted hotkey conflict.".into(),
                        );
                    } else {
                        w.set_save_banner("Saved & applied — all configured hotkeys active.".into());
                    }
                } else {
                    w.set_save_banner("Saved to config.toml.".into());
                }
            }
            Err(e) => {
                w.set_save_banner(format!("Save failed: {e}").into());
            }
        }
    });

    let weak = ui.as_weak();
    ui.on_close_window(move || {
        if let Some(w) = weak.upgrade() {
            if w.get_recording_slot() >= 0 {
                end_recording_mode(&w, true);
            }
            let _ = w.hide();
        }
    });

    if let Err(e) = ui.run() {
        eprintln!("Slint Settings UI exited with error: {e}");
        std::process::exit(1);
    }
    drop(single_instance);
    setup::open_next();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorder_captures_printscreen_on_keyup_and_modifiers_on_keydown() {
        // PrintScreen delivered as WM_KEYUP only (standard Windows quirk)
        assert_eq!(
            classify_recorded_key(0, VK_SNAPSHOT.0 as u32, true, HotkeyModifiers::default()),
            RecorderKeyOutcome::Captured("PrintScreen".into())
        );
        // Shift+PrintScreen
        assert_eq!(
            classify_recorded_key(
                1,
                VK_SNAPSHOT.0 as u32,
                true,
                HotkeyModifiers {
                    shift: true,
                    ..Default::default()
                }
            ),
            RecorderKeyOutcome::Captured("Shift+PrintScreen".into())
        );
        // Modifier held shows live preview
        assert_eq!(
            classify_recorded_key(
                0,
                VK_CONTROL.0 as u32,
                false,
                HotkeyModifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                }
            ),
            RecorderKeyOutcome::UpdatePreview("Ctrl+Shift+".into())
        );
        // Ctrl+Shift+S captures cleanly
        assert_eq!(
            classify_recorded_key(
                2,
                0x53,
                false,
                HotkeyModifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                }
            ),
            RecorderKeyOutcome::Captured("Ctrl+Shift+S".into())
        );
        // Esc cancels
        assert_eq!(
            classify_recorded_key(0, VK_ESCAPE.0 as u32, false, HotkeyModifiers::default()),
            RecorderKeyOutcome::Cancel
        );
        // Backspace clears optional slots (2, 3), rejected on required slots (0, 1)
        assert_eq!(
            classify_recorded_key(2, VK_BACK.0 as u32, false, HotkeyModifiers::default()),
            RecorderKeyOutcome::ClearOptional
        );
        assert!(matches!(
            classify_recorded_key(0, VK_BACK.0 as u32, false, HotkeyModifiers::default()),
            RecorderKeyOutcome::Rejected(_)
        ));
        // Bare 'A' rejected so normal typing isn't hijacked
        assert!(matches!(
            classify_recorded_key(0, 0x41, false, HotkeyModifiers::default()),
            RecorderKeyOutcome::Rejected(_)
        ));
    }

    #[test]
    fn second_shortcuts_need_ctrl_or_alt_and_may_be_empty() {
        for ok in ["", "  ", "Ctrl+Alt+PrintScreen", "Alt+F9", "Ctrl+F9"] {
            assert!(check_admin_shortcut(ok).is_ok(), "{ok}");
        }
        for bad in ["PrintScreen", "Shift+PrintScreen", "nonsense"] {
            assert!(check_admin_shortcut(bad).is_err(), "{bad}");
        }
    }
}
