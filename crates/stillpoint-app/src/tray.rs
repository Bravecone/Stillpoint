//! Lightweight resident system-tray host (~3-5 MB private RAM when idle).
//!
//! - Never loads D3D11/DXGI or Slint in-process; delegates capture work to the
//!   Job-Object-owned capture worker and spawns `stillpoint-settings.exe` /
//!   `stillpoint.exe --editor` on demand.
//! - Uses a lightweight, non-focus-stealing capture confirmation HUD (`toast.rs`)
//!   that accurately communicates output results, provides one-click Edit / Open
//!   Folder access, and hides immediately on consecutive captures.
//! - Publishes authoritative hotkey registration state (`runtime_status.json`)
//!   so Settings and Tray menus always agree and distinguish Stillpoint-owned
//!   hotkeys from genuine external conflicts.

use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use stillpoint_core::recording::{
    FinishedRecording, RecorderCommand, RecorderEvent, RecordingJob, RecordingJournal, RecordingTarget, clock,
};
use stillpoint_core::protocol::Preview;
use stillpoint_core::scrolling::{ScrollCommand, ScrollEvent, ScrollJob};
use stillpoint_core::{
    ANNOTATE_ADMIN_SLOT, AppConfig, CaptureMode, CaptureTarget, DEFAULT_RECORD_HOTKEY, FALLBACK_RECORD_HOTKEY, HotkeyRuntimeState,
    HotkeySlotStatus, HotkeySpec, QUICK_ADMIN_SLOT, QuickCaptureBehavior, Rect, RuntimeEvent, RuntimeStatus,
    ThemePreference, WorkerRequest, WorkerResponse,
    version,
};
use stillpoint_ipc::{WorkerManager, WorkerState};
use stillpoint_windows::{
    HotkeyRegistrationError, PublishedPid, WindowPresence, confirm_replace_unresponsive_dialog,
    current_desktop_name, is_process_named, open_file, is_tray_icon_registered, is_user_desktop, open_folder_in_explorer,
    raise_process_window, register_hotkey, sample_process_metrics, terminate_process_named,
    unregister_hotkey,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, FindWindowW,
    GWLP_USERDATA, GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId, HICON, KillTimer, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, SetTimer, SetWindowLongPtrW, TranslateMessage, WM_APP, WM_CLOSE,
    ENDSESSION_CLOSEAPP, ENDSESSION_LOGOFF, WM_COMMAND, WM_DESTROY, WM_ENDSESSION, WM_HOTKEY, WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::icon::{create_recording_icon, create_tray_icon};
use crate::lifecycle;
use crate::recorder_host::{HostEvent, ProcessHost};
use crate::toast::{CaptureToast, ToastContent, ToastKind};
use crate::tray_menu::{
    CMD_CAPTURE_ACTIVE_WIN, CMD_CAPTURE_ALL, CMD_CAPTURE_ANNOTATE, CMD_CAPTURE_DELAY_3S,
    CMD_CAPTURE_MONITOR, CMD_CAPTURE_QUICK, CMD_EDIT_LAST, CMD_EXIT, CMD_OPEN_EDITOR,
    CMD_OPEN_FOLDER, CMD_OPEN_SETTINGS, CMD_REPEAT_REGION, CMD_TOGGLE_AUTOSAVE,
    CMD_PAUSE_RECORDING, CMD_RECORD, CMD_REPEAT_RECORDING, CMD_STOP_RECORDING,
    CMD_SCROLLING, CMD_COPY_LAST, CMD_LAST_FOLDER, CMD_PLAY_LAST, CMD_EDIT_RECORDING, CMD_TOGGLE_CLIPBOARD, CMD_TOGGLE_QUICK_BEHAVIOR, LatestResult, RecordingNow,
    TrayMenu, TrayMenuSnapshot,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_CAPTURE_RESULT: u32 = WM_APP + 2;
/// Posted by `toast.rs` when the user clicks "Edit" on the confirmation HUD.
const WM_TOAST_EDIT_LAST: u32 = WM_APP + 3;
/// Posted by `toast.rs` when the user clicks "Open Folder" on the confirmation HUD.
const WM_TOAST_OPEN_FOLDER: u32 = WM_APP + 4;
/// Posted by a recorder's reader thread; `WPARAM` names the recorder.
const WM_RECORDER_EVENT: u32 = WM_APP + 5;
/// The same from the process of a scrolling capture.
const WM_SCROLLER_EVENT: u32 = WM_APP + 6;
/// Sent by `stillpoint-settings.exe` when the user clicks Save & Apply.
const WM_RELOAD_CONFIG: u32 = WM_APP + 10;
/// Sent by `stillpoint-settings.exe` from Settings > Advanced > Unload Worker.
const WM_UNLOAD_WORKER_CMD: u32 = WM_APP + 11;
/// Sent by `stillpoint-settings.exe` while recording a keyboard shortcut so global
/// hotkeys cannot trigger captures or intercept the recorded keypress.
const WM_SUSPEND_HOTKEYS: u32 = WM_APP + 12;
/// Sent by `stillpoint-settings.exe` immediately when shortcut recording finishes/cancels.
const WM_RESUME_HOTKEYS: u32 = WM_APP + 13;
/// Sent by a duplicate `stillpoint.exe` launch when single-instance mutex is already held.
const WM_ALREADY_RUNNING_PING: u32 = WM_APP + 14;
/// Sent by install/restart health checks to confirm the tray window message loop is responsive.
const WM_PING_ALIVE: u32 = WM_APP + 15;
const PING_ALIVE_MAGIC: isize = 0x4145_5448; // "AETH"

struct SingleInstanceGuard(HANDLE);
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// The process of the tray host on this desktop.
pub fn running_tray() -> Option<u32> {
    let hwnd = unsafe { FindWindowW(&tray_class(), None) }.ok().filter(|h| !h.0.is_null())?;
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

fn tray_class() -> HSTRING {
    version::scoped("StillpointTrayHostClass").into()
}

/// Sends a graceful shutdown signal (`WM_CLOSE`) to a running Stillpoint tray host so
/// it removes its tray icon cleanly, deletes `runtime_status.json`, and unloads any worker.
/// `reason` is one of the words the scripts use and only ends up in the lifecycle record.
/// Returns `true` if a running tray host was found and signaled.
pub fn request_tray_shutdown(reason: Option<&str>) -> bool {
    unsafe {
        if let Ok(hwnd) = FindWindowW(&tray_class(), None) {
            if !hwnd.0.is_null() {
                let mut result: usize = 0;
                let ok = SendMessageTimeoutW(
                    hwnd,
                    WM_CLOSE,
                    WPARAM(lifecycle::quit_message(reason)),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    2000,
                    Some(&mut result),
                );
                return ok.0 != 0;
            }
        }
    }
    false
}

fn notify_existing_tray_instance() -> bool {
    // Brief retry in case the first instance just created its mutex and is finishing window init.
    for attempt in 0..8 {
        unsafe {
            if let Ok(hwnd) = FindWindowW(&tray_class(), None) {
                if !hwnd.0.is_null() {
                    let mut result: usize = 0;
                    let ok = SendMessageTimeoutW(
                        hwnd,
                        WM_ALREADY_RUNNING_PING,
                        WPARAM(0),
                        LPARAM(0),
                        SMTO_ABORTIFHUNG,
                        1500,
                        Some(&mut result),
                    );
                    if ok.0 != 0 {
                        return true;
                    }
                }
            }
        }
        if attempt < 7 {
            std::thread::sleep(Duration::from_millis(60));
        }
    }
    false
}

const TIMER_IDLE_CHECK: usize = 1;
const TIMER_HOTKEY_RESUME_SAFETY: usize = 2;
const TIMER_TRAY_ICON_RETRY: usize = 3;
const TIMER_RECORDING: usize = 4;
const TIMER_RECOVERY: usize = 5;
const TRAY_ICON_ID: u32 = 1;
/// A capture that shows no window for this long is stuck, not waiting for the user.
const CAPTURE_STUCK_AFTER: Duration = Duration::from_secs(15);

/// Why the tray host did not start.
#[derive(Debug)]
pub enum TrayError {
    /// Started on a desktop the user cannot see; launch through Explorer instead.
    HiddenDesktop(String),
    AlreadyRunning,
    Failed(String),
}

impl TrayError {
    /// Exit codes the deployment scripts rely on.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Failed(_) => 1,
            Self::AlreadyRunning => 3,
            Self::HiddenDesktop(_) => 4,
        }
    }
}

impl std::fmt::Display for TrayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HiddenDesktop(d) => write!(
                f,
                "started on desktop '{d}', where its tray icon and windows cannot be seen; start it from the user's desktop"
            ),
            Self::AlreadyRunning => f.write_str("already running, but not responding"),
            Self::Failed(e) => f.write_str(e),
        }
    }
}

impl From<String> for TrayError {
    fn from(e: String) -> Self {
        Self::Failed(e)
    }
}

const HK_QUICK: i32 = 1;
const HK_ANNOTATE: i32 = 2;
const HK_ACTIVE_WINDOW: i32 = 3;
const HK_REPEAT_REGION: i32 = 4;
const HK_RECORD: i32 = 5;
const HK_REPEAT_RECORDING: i32 = 6;
const HK_SCROLLING: i32 = 7;
/// Same action as the ID without this bit, for the optional second shortcut.
const HK_ADMIN: i32 = 0x100;
const HK_QUICK_ADMIN: i32 = HK_QUICK | HK_ADMIN;
const HK_ANNOTATE_ADMIN: i32 = HK_ANNOTATE | HK_ADMIN;
const ALL_HOTKEYS: [i32; 9] = [
    HK_QUICK,
    HK_ANNOTATE,
    HK_ACTIVE_WINDOW,
    HK_REPEAT_REGION,
    HK_RECORD,
    HK_REPEAT_RECORDING,
    HK_SCROLLING,
    HK_QUICK_ADMIN,
    HK_ANNOTATE_ADMIN,
];

/// Free space that a recording never touches.
const RECORDING_RESERVE_MB: u64 = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordingPhase {
    /// The user chooses the area; the recorder warms up meanwhile.
    Selecting,
    Starting,
    Recording,
    Paused,
    /// Recording has ended; the file is being finished.
    Finishing,
    /// The outcome was shown; only the process still has to exit.
    Done,
}

/// The one recording that can run at a time.
struct ActiveRecording {
    host: ProcessHost,
    id: usize,
    phase: RecordingPhase,
    /// Length up to `since`, which is when the clock last started.
    seconds: f64,
    since: Instant,
    icon: Option<HICON>,
    /// Size and frame rate, and the file being written, for the flyout.
    label: String,
    fragment: Option<PathBuf>,
    /// What is heard, for the flyout.
    sound: Option<&'static str>,
    /// A new recording was asked for while the file was being finished: its area, and when.
    again: Option<(Option<Rect>, Instant)>,
}

impl ActiveRecording {
    fn time(&self) -> f64 {
        let running = self.phase == RecordingPhase::Recording;
        self.seconds + if running { self.since.elapsed().as_secs_f64() } else { 0.0 }
    }

    fn is_running(&self) -> bool {
        matches!(self.phase, RecordingPhase::Starting | RecordingPhase::Recording | RecordingPhase::Paused)
    }
}

/// The one scrolling capture that can be open at a time.
struct ActiveScrolling {
    host: ProcessHost,
    id: usize,
    /// No longer waiting for Start.
    started: bool,
}

struct CaptureCompletion {
    response: Result<(WorkerResponse, Duration, bool), String>,
}

#[derive(Debug, Clone)]
struct LastCaptureRef {
    path: PathBuf,
    is_ephemeral: bool,
}

/// What the flyout offers under "latest". Its picture exists only here, in memory.
struct LastResult {
    path: PathBuf,
    title: String,
    video: bool,
    saved: bool,
    preview: Option<Preview>,
}

struct RegisteredHotkeys {
    quick: HotkeySlotStatus,
    annotate: HotkeySlotStatus,
    active_window: HotkeySlotStatus,
    repeat_region: HotkeySlotStatus,
    record: HotkeySlotStatus,
    repeat_recording: HotkeySlotStatus,
    scrolling: HotkeySlotStatus,
    quick_admin: HotkeySlotStatus,
    annotate_admin: HotkeySlotStatus,
    conflict_notes: Vec<String>,
}

struct TrayState {
    hwnd: HWND,
    icon: HICON,
    toast: Option<CaptureToast>,
    menu: Option<TrayMenu>,
    exe_path: PathBuf,
    config_path: PathBuf,
    runtime_status_path: PathBuf,
    ephemeral_cache_path: PathBuf,
    config: AppConfig,
    worker: Arc<Mutex<WorkerManager>>,
    worker_pid: Arc<AtomicU32>,
    capture_in_flight: Arc<AtomicBool>,
    capture_started: Instant,
    capture_delay: Duration,
    desktop: String,
    tray_icon: bool,
    last_region: Option<Rect>,
    last_capture: Option<LastCaptureRef>,
    last_result: Option<LastResult>,
    last_toast_folder: Option<PathBuf>,
    /// Set while the confirmation belongs to a recording: its first button plays this.
    last_toast_video: Option<PathBuf>,
    recording: Option<ActiveRecording>,
    /// Finishes a recording that was interrupted earlier.
    recovery: Option<(usize, ProcessHost)>,
    scrolling: Option<ActiveScrolling>,
    recorder_ids: usize,
    last_recording_area: Option<Rect>,
    hotkeys: RegisteredHotkeys,
    hotkeys_suspended: bool,
    last_hotkey: Option<RuntimeEvent>,
    last_failure: Option<RuntimeEvent>,
    wm_taskbar_created: u32,
}

fn event_now(what: String) -> RuntimeEvent {
    let t = stillpoint_output::current_local_timestamp();
    let at = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    );
    RuntimeEvent { what, at }
}

fn copy_wide(dst: &mut [u16], text: &str) {
    dst.fill(0);
    for (i, ch) in text.encode_utf16().take(dst.len().saturating_sub(1)).enumerate() {
        dst[i] = ch;
    }
}

fn dark_theme_override(pref: ThemePreference) -> Option<bool> {
    match pref {
        ThemePreference::System => None,
        ThemePreference::Dark => Some(true),
        ThemePreference::Light => Some(false),
    }
}

fn register_single_slot(
    hwnd: HWND,
    id: i32,
    slot_label: &str,
    raw: &str,
    already_claimed: &mut Vec<(String, String)>,
    conflict_notes: &mut Vec<String>,
) -> HotkeySlotStatus {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return HotkeySlotStatus::disabled();
    }
    let spec = match HotkeySpec::parse(trimmed) {
        Ok(s) => s,
        Err(e) => {
            conflict_notes.push(format!("{slot_label}: {e}"));
            return HotkeySlotStatus {
                configured: trimmed.to_string(),
                normalized_display: trimmed.to_string(),
                state: HotkeyRuntimeState::Invalid { message: e },
            };
        }
    };

    if let Some((_, other_slot)) = already_claimed
        .iter()
        .find(|(disp, _)| disp.eq_ignore_ascii_case(&spec.display))
    {
        let msg = format!(
            "{} is already assigned to {} in Stillpoint.",
            spec.display, other_slot
        );
        conflict_notes.push(msg);
        return HotkeySlotStatus {
            configured: trimmed.to_string(),
            normalized_display: spec.display,
            state: HotkeyRuntimeState::DuplicateInStillpoint {
                other_slot: other_slot.clone(),
            },
        };
    }

    match register_hotkey(hwnd, id, &spec) {
        Ok(()) => {
            already_claimed.push((spec.display.clone(), slot_label.to_string()));
            HotkeySlotStatus {
                configured: trimmed.to_string(),
                normalized_display: spec.display,
                state: HotkeyRuntimeState::RegisteredByStillpoint,
            }
        }
        Err(err) => {
            let msg = err.user_message();
            let detected_apps = match &err {
                HotkeyRegistrationError::AlreadyRegistered { detected_apps, .. } => {
                    detected_apps.clone()
                }
                _ => Vec::new(),
            };
            conflict_notes.push(msg.clone());
            HotkeySlotStatus {
                configured: trimmed.to_string(),
                normalized_display: spec.display,
                state: HotkeyRuntimeState::ExternalConflict {
                    message: msg,
                    detected_apps,
                },
            }
        }
    }
}

fn unregister_all_hotkeys(hwnd: HWND) {
    for id in ALL_HOTKEYS {
        unregister_hotkey(hwnd, id);
    }
}

fn register_all_hotkeys(hwnd: HWND, config: &AppConfig) -> RegisteredHotkeys {
    unregister_all_hotkeys(hwnd);

    let mut claimed = Vec::new();
    let mut conflict_notes = Vec::new();

    let quick = register_single_slot(
        hwnd,
        HK_QUICK,
        "Quick Capture",
        &config.quick_capture_hotkey,
        &mut claimed,
        &mut conflict_notes,
    );
    let annotate = register_single_slot(
        hwnd,
        HK_ANNOTATE,
        "Annotated Capture",
        &config.annotate_capture_hotkey,
        &mut claimed,
        &mut conflict_notes,
    );
    let active_window = register_single_slot(
        hwnd,
        HK_ACTIVE_WINDOW,
        "Active Window",
        config.active_window_hotkey.as_deref().unwrap_or(""),
        &mut claimed,
        &mut conflict_notes,
    );
    let repeat_region = register_single_slot(
        hwnd,
        HK_REPEAT_REGION,
        "Repeat Region",
        config.repeat_region_hotkey.as_deref().unwrap_or(""),
        &mut claimed,
        &mut conflict_notes,
    );

    // The default is only taken if it is free: nobody chose it, so a conflict is no news, and
    // another shortcut serves as well. The menu and Settings show which one works.
    let mut quiet = Vec::new();
    let is_default = config.record_hotkey == DEFAULT_RECORD_HOTKEY;
    let mut record = register_single_slot(
        hwnd,
        HK_RECORD,
        "Record",
        &config.record_hotkey,
        &mut claimed,
        if is_default { &mut quiet } else { &mut conflict_notes },
    );
    if is_default && !record.is_registered() {
        let other = register_single_slot(hwnd, HK_RECORD, "Record", FALLBACK_RECORD_HOTKEY, &mut claimed, &mut quiet);
        if other.is_registered() {
            record = other;
        }
    }
    let repeat_recording = register_single_slot(
        hwnd,
        HK_REPEAT_RECORDING,
        "Repeat Recording Area",
        config.repeat_recording_hotkey.as_deref().unwrap_or(""),
        &mut claimed,
        &mut conflict_notes,
    );
    let scrolling = register_single_slot(
        hwnd,
        HK_SCROLLING,
        "Scrolling Capture",
        config.scrolling_hotkey.as_deref().unwrap_or(""),
        &mut claimed,
        &mut conflict_notes,
    );
    // Optional second shortcuts for administrator windows. Off unless the user set them.
    let quick_admin = register_single_slot(
        hwnd,
        HK_QUICK_ADMIN,
        QUICK_ADMIN_SLOT,
        config.quick_capture_admin_hotkey.as_deref().unwrap_or(""),
        &mut claimed,
        &mut conflict_notes,
    );
    let annotate_admin = register_single_slot(
        hwnd,
        HK_ANNOTATE_ADMIN,
        ANNOTATE_ADMIN_SLOT,
        config.annotate_capture_admin_hotkey.as_deref().unwrap_or(""),
        &mut claimed,
        &mut conflict_notes,
    );

    RegisteredHotkeys {
        record,
        repeat_recording,
        scrolling,
        quick,
        annotate,
        active_window,
        repeat_region,
        quick_admin,
        annotate_admin,
        conflict_notes,
    }
}

fn build_worker_summary(worker: &Arc<Mutex<WorkerManager>>, timeout_secs: u64) -> String {
    let host_m = sample_process_metrics();
    // Never wait here: a capture holds this lock until the user finishes it, and this runs on
    // the UI thread. Blocking froze the icon, menu, and hotkeys for as long as a capture was
    // open or stuck.
    let Ok(mgr) = worker.try_lock() else {
        return format!(
            "Tray host: {:.1} MB private · Capture worker: Capturing",
            host_m.private_mb
        );
    };
    match mgr.state() {
        WorkerState::Unloaded => format!(
            "Tray host: {:.1} MB private · Capture worker: Unloaded (0 MB) · Spawns: {}, idle unloads: {}",
            host_m.private_mb, mgr.total_spawns, mgr.idle_unloads
        ),
        WorkerState::Warm { pid, idle_secs } => format!(
            "Tray host: {:.1} MB private · Capture worker: Warm (PID {pid}, idle {idle_secs}s / {timeout_secs}s) · Recoveries: {}",
            host_m.private_mb, mgr.crash_recoveries
        ),
        WorkerState::Busy { pid } => format!(
            "Tray host: {:.1} MB private · Capture worker: Capturing (PID {pid})",
            host_m.private_mb
        ),
    }
}

fn publish_runtime_status(state: &TrayState) {
    let status = RuntimeStatus {
        tray_pid: std::process::id(),
        version: version::DISPLAY_VERSION.to_string(),
        pe_version: version::PE_VERSION.to_string(),
        quick: state.hotkeys.quick.clone(),
        annotate: state.hotkeys.annotate.clone(),
        active_window: state.hotkeys.active_window.clone(),
        repeat_region: state.hotkeys.repeat_region.clone(),
        record: state.hotkeys.record.clone(),
        repeat_recording: state.hotkeys.repeat_recording.clone(),
        scrolling: state.hotkeys.scrolling.clone(),
        quick_admin: state.hotkeys.quick_admin.clone(),
        annotate_admin: state.hotkeys.annotate_admin.clone(),
        worker_summary: build_worker_summary(&state.worker, state.config.worker_idle_timeout_secs),
        desktop: state.desktop.clone(),
        tray_icon: state.tray_icon,
        last_hotkey: state.last_hotkey.clone(),
        last_failure: state.last_failure.clone(),
    };
    let _ = status.save_atomic(&state.runtime_status_path);
}

fn tray_icon_data(hwnd: HWND, icon: HICON, quick: &HotkeySlotStatus) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: icon,
        ..Default::default()
    };
    let tip = version::tray_tooltip(
        quick
            .is_registered()
            .then_some(quick.normalized_display.as_str()),
    );
    copy_wide(&mut nid.szTip, &tip);
    nid
}

/// The icon and its tooltip, which also show a recording.
fn current_tray_icon(state: &TrayState) -> NOTIFYICONDATAW {
    let mut nid = tray_icon_data(state.hwnd, state.icon, &state.hotkeys.quick);
    if let Some(r) = state.recording.as_ref().filter(|r| r.icon.is_some()) {
        nid.hIcon = r.icon.unwrap_or(state.icon);
        let time = clock(r.time());
        let tip = match r.phase {
            RecordingPhase::Paused => format!("Recording paused at {time} — Click to stop · Right-click for menu"),
            RecordingPhase::Finishing | RecordingPhase::Done => "Saving the recording…".into(),
            _ => format!("Recording {time} — Click to stop · Right-click for menu"),
        };
        copy_wide(&mut nid.szTip, &tip);
    }
    nid
}

fn update_tray_tooltip(state: &TrayState) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &current_tray_icon(state));
    }
}

/// Adds the notification icon. The taskbar can be missing or busy during sign-in and Explorer
/// restarts, so a failure is retried on a timer instead of ending the app.
fn add_tray_icon(state: &mut TrayState) {
    let nid = current_tray_icon(state);
    unsafe {
        // NIM_ADD also reports failure when a slow taskbar accepted the icon too late.
        state.tray_icon = Shell_NotifyIconW(NIM_ADD, &nid).as_bool()
            || is_tray_icon_registered(state.hwnd, TRAY_ICON_ID);
        if state.tray_icon {
            let _ = KillTimer(Some(state.hwnd), TIMER_TRAY_ICON_RETRY);
        } else {
            let _ = SetTimer(Some(state.hwnd), TIMER_TRAY_ICON_RETRY, 2000, None);
        }
    }
}

fn show_toast(state: &mut TrayState, content: ToastContent) {
    state.last_toast_video = None;
    show_toast_with(state, content, "Edit");
}

fn show_toast_with(state: &mut TrayState, content: ToastContent, action: &'static str) {
    let hide = is_recording(state);
    if let Some(ref mut toast) = state.toast {
        toast.show_with(content, action, hide);
    }
}

fn hide_toast(state: &mut TrayState) {
    if let Some(ref mut toast) = state.toast {
        toast.hide();
    }
}

fn is_recording(state: &TrayState) -> bool {
    state.recording.as_ref().is_some_and(ActiveRecording::is_running)
}

fn dispatch_capture(state: &mut TrayState, mode: CaptureMode, target: CaptureTarget, delay_ms: u32) {
    if !begin_worker_request(state, delay_ms) {
        return;
    }

    let auto_save_dir = if state.config.auto_save_enabled {
        Some(
            state
                .config
                .effective_capture_dir(&state.config_path)
                .display()
                .to_string(),
        )
    } else {
        None
    };

    let req = WorkerRequest::Capture {
        mode,
        target,
        delay_ms,
        clipboard_enabled: state.config.clipboard_enabled,
        auto_save_dir,
        filename_prefix: state.config.filename_prefix.clone(),
        filename_pattern: Some(state.config.filename_pattern.clone()),
        show_magnifier: state.config.show_magnifier_by_default,
        drag_threshold_dip: state.config.drag_threshold_dip,
        show_shortcut_hints: state.config.show_shortcut_hints,
        dark_theme: dark_theme_override(state.config.theme),
        default_color_hex: Some(state.config.default_annotation_color.clone()),
        default_stroke_size: Some(state.config.default_stroke_size.clone()),
        default_stroke_width_px: Some(state.config.default_stroke_width_px),
        default_font_size_px: Some(state.config.default_font_size_px),
        default_highlight_width_px: Some(state.config.default_highlight_width_px),
        default_redaction_mode: Some(state.config.default_redaction_mode.clone()),
        ephemeral_last_capture_path: Some(state.ephemeral_cache_path.display().to_string()),
        quick_capture_adjustable: state.config.quick_capture_behavior
            == QuickCaptureBehavior::Adjustable,
        hide_from_capture: is_recording(state),
    };
    send_to_worker(state, req);
}

/// Claims the worker for one request. If it is busy, its window comes to the front instead.
fn begin_worker_request(state: &mut TrayState, delay_ms: u32) -> bool {
    if state
        .capture_in_flight
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        reveal_or_recover_capture(state);
        return false;
    }
    state.capture_started = Instant::now();
    state.capture_delay = Duration::from_millis(delay_ms as u64);

    // Immediately hide any active confirmation toast so consecutive captures are
    // never delayed and never include the toast in the frozen desktop frame!
    hide_toast(state);
    true
}

/// Sends a request on a separate thread; the answer arrives as `WM_CAPTURE_RESULT`.
fn send_to_worker(state: &TrayState, req: WorkerRequest) {
    let worker = Arc::clone(&state.worker);
    let in_flight = Arc::clone(&state.capture_in_flight);
    let hwnd_raw = state.hwnd.0 as isize;
    let immediate_unload = state.config.worker_idle_timeout_secs == 0;

    std::thread::spawn(move || {
        let result = {
            let mut mgr = worker.lock().unwrap();
            let res = mgr.request(&req);
            if immediate_unload {
                let _ = mgr.unload_graceful();
            }
            res
        };
        in_flight.store(false, Ordering::SeqCst);

        let boxed = Box::new(CaptureCompletion { response: result });
        let ptr = Box::into_raw(boxed) as isize;
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut _)),
                WM_CAPTURE_RESULT,
                WPARAM(0),
                LPARAM(ptr),
            );
        }
    });
}

/// A capture is requested while another is open: bring that one to the front, or end its
/// worker if it is stuck. The manager then respawns the worker and repeats the capture.
fn reveal_or_recover_capture(state: &TrayState) {
    let pid = state.worker_pid.load(Ordering::SeqCst);
    if pid == 0 {
        return;
    }
    let overdue =
        state.capture_started.elapsed() > state.capture_delay + CAPTURE_STUCK_AFTER;
    let stuck = match raise_process_window(pid) {
        WindowPresence::Raised => false,
        WindowPresence::Hung => true,
        WindowPresence::None => overdue,
    };
    if stuck {
        terminate_process_named(pid, "stillpoint.exe");
    }
}

fn launch_settings_window(state: &TrayState) {
    // Refresh live status right before launching Settings
    publish_runtime_status(state);

    let settings_exe = state
        .exe_path
        .parent()
        .map(|d| d.join("stillpoint-settings.exe"))
        .unwrap_or_else(|| PathBuf::from("stillpoint-settings.exe"));

    let worker_summary = build_worker_summary(&state.worker, state.config.worker_idle_timeout_secs);

    if settings_exe.exists() {
        let _ = std::process::Command::new(&settings_exe)
            .arg("--config")
            .arg(&state.config_path)
            .arg("--worker-status")
            .arg(&worker_summary)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    } else {
        if !state.config_path.exists() {
            let _ = state.config.save_atomic(&state.config_path);
        }
        let _ = std::process::Command::new("notepad.exe")
            .arg(&state.config_path)
            .spawn();
    }
}

fn launch_editor_window(
    state: &TrayState,
    file_path: Option<&Path>,
    delete_after_load: bool,
    ephemeral_source: bool,
) {
    let mut cmd = std::process::Command::new(&state.exe_path);
    cmd.arg("--editor");
    cmd.arg("--config").arg(&state.config_path);
    if let Some(p) = file_path {
        cmd.arg("--file").arg(p);
    }
    if delete_after_load {
        cmd.arg("--delete-after-load");
    }
    if ephemeral_source {
        cmd.arg("--ephemeral");
    }
    let _ = cmd.creation_flags(CREATE_NO_WINDOW).spawn();
}

fn open_last_capture_in_editor(state: &mut TrayState) {
    if let Some(ref last) = state.last_capture {
        if last.path.exists() {
            launch_editor_window(state, Some(&last.path), false, last.is_ephemeral);
            return;
        }
    }
    show_toast(
        state,
        ToastContent {
            kind: ToastKind::Warning,
            title: "No recent capture available".into(),
            subtitle: "Take a screenshot first, or open any image in the Editor.".into(),
            can_edit: false,
            folder_path: None,
            dark_theme: dark_theme_override(state.config.theme),
            duration_ms: 3200,
        },
    );
}

fn open_capture_folder(state: &mut TrayState, explicit: Option<PathBuf>) {
    let dir = explicit.unwrap_or_else(|| state.config.effective_capture_dir(&state.config_path));
    if let Err(e) = open_folder_in_explorer(&dir) {
        show_toast(
            state,
            ToastContent {
                kind: ToastKind::Error,
                title: "Could not open capture folder".into(),
                subtitle: e,
                can_edit: false,
                folder_path: None,
                dark_theme: dark_theme_override(state.config.theme),
                duration_ms: 4800,
            },
        );
    }
}

fn megabytes(bytes: u64) -> String {
    if bytes < 10_000_000 { format!("{:.1} MB", bytes as f64 / 1e6) } else { format!("{} MB", bytes / 1_000_000) }
}

fn tray_menu_snapshot(state: &mut TrayState) -> TrayMenuSnapshot {
    if state.last_result.as_ref().is_some_and(|r| !r.path.exists()) {
        state.last_result = None; // deleted by the user: its picture goes too
    }
    let recording = state.recording.as_ref().filter(|r| r.is_running()).map(|r| {
        let size = r.fragment.as_ref().and_then(|p| std::fs::metadata(p).ok()).map(|m| megabytes(m.len()));
        RecordingNow {
            time: clock(r.time()),
            paused: r.phase == RecordingPhase::Paused,
            detail: [Some(r.label.clone()).filter(|l| !l.is_empty()), size].into_iter().flatten().collect::<Vec<_>>().join(" · "),
        }
    });
    let latest = state.last_result.as_ref().filter(|_| recording.is_none());
    TrayMenuSnapshot {
        latest: latest.map(|r| LatestResult { title: r.title.clone(), video: r.video, saved: r.saved, preview: r.preview.clone() }),
        quick: state.hotkeys.quick.clone(),
        annotate: state.hotkeys.annotate.clone(),
        active_window: state.hotkeys.active_window.clone(),
        repeat_region: state.hotkeys.repeat_region.clone(),
        record: state.hotkeys.record.clone(),
        repeat_recording: state.hotkeys.repeat_recording.clone(),
        scrolling: state.hotkeys.scrolling.clone(),
        scrolling_now: state.scrolling.as_ref().map(|s| s.started),
        has_last_recording_area: state.last_recording_area.is_some(),
        recording,
        has_last_region: state.last_region.is_some(),
        has_last_capture: state
            .last_capture
            .as_ref()
            .is_some_and(|c| c.path.exists()),
        clipboard_enabled: state.config.clipboard_enabled,
        auto_save_enabled: state.config.auto_save_enabled,
        quick_behavior: state.config.quick_capture_behavior,
        dark_theme: dark_theme_override(state.config.theme),
    }
}

/// Keeps an open flyout true: the time, a recording that began or ended, a new result.
fn update_tray_menu(state: &mut TrayState) {
    if state.menu.as_ref().is_some_and(TrayMenu::is_visible) {
        let snap = tray_menu_snapshot(state);
        if let Some(ref mut menu) = state.menu {
            menu.update(snap);
        }
    }
}

/// Copies the latest result again: a recording as a file, a capture as a picture.
fn copy_last_result(state: &mut TrayState) {
    let Some(last) = state.last_result.as_ref() else { return };
    if last.video {
        match stillpoint_output::write_file_to_clipboard(&last.path) {
            Ok(()) => copied_toast(state, "Recording copied", "Paste it as a file"),
            Err(e) => recording_toast(state, ToastKind::Error, "Clipboard copy failed", e),
        }
        return;
    }
    let path = last.path.display().to_string();
    // The worker has the code for pictures.
    if begin_worker_request(state, 0) {
        send_to_worker(state, WorkerRequest::CopyImage { path });
    }
}

fn copied_toast(state: &mut TrayState, title: &str, subtitle: &str) {
    if state.config.show_completion_notification {
        let content = ToastContent {
            kind: ToastKind::Success, title: title.into(), subtitle: subtitle.into(), can_edit: false, folder_path: None,
            dark_theme: dark_theme_override(state.config.theme), duration_ms: 2800,
        };
        show_toast(state, content);
    }
}

fn play_recording(state: &mut TrayState, video: &Path) {
    if let Err(e) = open_file(video) {
        recording_toast(state, ToastKind::Error, "The recording could not be opened", e);
    }
}

fn show_themed_tray_menu(state: &mut TrayState) {
    let snap = tray_menu_snapshot(state);
    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    if let Some(ref mut menu) = state.menu {
        menu.show_at(pt, snap);
    }
}

/// Remembers a delivered shortcut for Settings. Written to disk only with the next status, so
/// that the capture is not delayed.
fn note_hotkey(state: &mut TrayState, id: i32) {
    let slot = match id {
        HK_QUICK => &state.hotkeys.quick,
        HK_ANNOTATE => &state.hotkeys.annotate,
        HK_ACTIVE_WINDOW => &state.hotkeys.active_window,
        HK_QUICK_ADMIN => &state.hotkeys.quick_admin,
        HK_ANNOTATE_ADMIN => &state.hotkeys.annotate_admin,
        HK_RECORD => &state.hotkeys.record,
        HK_REPEAT_RECORDING => &state.hotkeys.repeat_recording,
        HK_SCROLLING => &state.hotkeys.scrolling,
        _ => &state.hotkeys.repeat_region,
    };
    state.last_hotkey = Some(event_now(slot.normalized_display.clone()));
}

fn suspend_hotkeys_for_recording(state: &mut TrayState) {
    unregister_all_hotkeys(state.hwnd);
    state.hotkeys_suspended = true;
    unsafe {
        // 30-second safety auto-resume so hotkeys recover even if Settings exits abnormally
        let _ = SetTimer(Some(state.hwnd), TIMER_HOTKEY_RESUME_SAFETY, 30_000, None);
    }
}

fn resume_hotkeys_after_recording(state: &mut TrayState) {
    unsafe {
        let _ = KillTimer(Some(state.hwnd), TIMER_HOTKEY_RESUME_SAFETY);
    }
    if !state.hotkeys_suspended {
        return;
    }
    state.hotkeys_suspended = false;
    state.hotkeys = register_all_hotkeys(state.hwnd, &state.config);
    update_tray_tooltip(state);
    publish_runtime_status(state);
}

fn handle_capture_result(state: &mut TrayState, completion: CaptureCompletion) {
    let dark_override = dark_theme_override(state.config.theme);
    let selecting = state.recording.as_ref().is_some_and(|r| r.phase == RecordingPhase::Selecting);
    if selecting && !matches!(completion.response, Ok((WorkerResponse::RecordingSelected { .. }, ..))) {
        // Cancelled or failed: the waiting recorder is not needed.
        end_recording(state);
    }

    match completion.response {
        Ok((WorkerResponse::RecordingSelected { target, options, stem }, _, _)) => {
            start_recording(state, target, options, stem);
        }
        Ok((WorkerResponse::ScrollingSelected { window, area }, _, _)) => start_scrolling(state, window, area),
        Ok((
            WorkerResponse::Captured {
                rect,
                width,
                height,
                backend,
                clipboard_ok,
                clipboard_error,
                save_error,
                saved_path,
                open_editor_path,
                last_capture_cache_path,
                preview,
                ..
            },
            _spawn_d,
            _recovered,
        )) => {
            // After scrolling, the place of the area says little.
            let scrolled = backend == SCROLLING;
            if !scrolled {
                state.last_region = Some(rect);
            }

            let in_editor = open_editor_path.is_some();
            if let Some(editor_file) = open_editor_path {
                launch_editor_window(state, Some(Path::new(&editor_file)), true, true);
                if !scrolled {
                    return;
                }
            }

            // Track latest capture for one-click "Edit Last Capture" (from Tray or Toast)
            if let Some(ref sp) = saved_path {
                state.last_capture = Some(LastCaptureRef {
                    path: PathBuf::from(sp),
                    is_ephemeral: false,
                });
            } else if let Some(ref cp) = last_capture_cache_path {
                state.last_capture = Some(LastCaptureRef {
                    path: PathBuf::from(cp),
                    is_ephemeral: true,
                });
            }

            state.last_result = saved_path.as_ref().or(last_capture_cache_path.as_ref()).map(|path| LastResult {
                path: path.into(),
                title: format!("Capture, {width} × {height}"),
                video: false,
                saved: saved_path.is_some(),
                preview,
            });

            let saved_file_name = saved_path
                .as_ref()
                .and_then(|p| Path::new(p).file_name())
                .and_then(|s| s.to_str())
                .map(|s| s.to_string());
            let saved_folder = saved_path
                .as_ref()
                .and_then(|p| Path::new(p).parent())
                .map(|p| p.to_path_buf());
            state.last_toast_folder = saved_folder.clone();

            let can_edit = state
                .last_capture
                .as_ref()
                .is_some_and(|c| c.path.exists());

            // Always communicate failures clearly, even if success confirmations are turned off!
            match (clipboard_error, save_error) {
                (Some(ce), Some(se)) => {
                    show_toast(
                        state,
                        ToastContent {
                            kind: ToastKind::Error,
                            title: "Capture output failed".into(),
                            subtitle: format!("Clipboard: {ce} · Save: {se}"),
                            can_edit,
                            folder_path: None,
                            dark_theme: dark_override,
                            duration_ms: 6000,
                        },
                    );
                }
                (Some(ce), None) => {
                    let title = if saved_path.is_some() {
                        "Saved, but clipboard failed"
                    } else {
                        "Clipboard copy failed"
                    };
                    show_toast(
                        state,
                        ToastContent {
                            kind: ToastKind::Warning,
                            title: title.into(),
                            subtitle: ce,
                            can_edit,
                            folder_path: saved_folder,
                            dark_theme: dark_override,
                            duration_ms: 5200,
                        },
                    );
                }
                (None, Some(se)) => {
                    let title = if clipboard_ok {
                        "Copied, but file save failed"
                    } else {
                        "File save failed"
                    };
                    show_toast(
                        state,
                        ToastContent {
                            kind: ToastKind::Warning,
                            title: title.into(),
                            subtitle: se,
                            can_edit,
                            folder_path: None,
                            dark_theme: dark_override,
                            duration_ms: 5200,
                        },
                    );
                }
                (None, None) => {
                    if in_editor && !clipboard_ok && saved_path.is_none() {
                        // It is there to see.
                    } else if !clipboard_ok && saved_path.is_none() {
                        show_toast(
                            state,
                            ToastContent {
                                kind: ToastKind::Warning,
                                title: "Captured (no output enabled)".into(),
                                subtitle: format!(
                                    "{width} × {height} px — Enable Clipboard or Auto-Save in Settings"
                                ),
                                can_edit,
                                folder_path: None,
                                dark_theme: dark_override,
                                duration_ms: 4200,
                            },
                        );
                    } else if state.config.show_completion_notification {
                        let (title, subtitle) = match (clipboard_ok, saved_file_name) {
                            (true, Some(fname)) => (
                                "Copied & saved".to_string(),
                                format!("{width} × {height} px · {fname}"),
                            ),
                            (true, None) => (
                                "Copied to clipboard".to_string(),
                                format!("{width} × {height} px"),
                            ),
                            (false, Some(fname)) => (
                                "Saved locally".to_string(),
                                format!("{width} × {height} px · {fname}"),
                            ),
                            (false, None) => (
                                "Captured".to_string(),
                                format!("{width} × {height} px"),
                            ),
                        };
                        show_toast(
                            state,
                            ToastContent {
                                kind: ToastKind::Success,
                                title,
                                subtitle,
                                can_edit,
                                folder_path: saved_folder,
                                dark_theme: dark_override,
                                duration_ms: 2800,
                            },
                        );
                    }
                }
            }
        }
        Ok((WorkerResponse::Cancelled { .. }, _, _)) => {}
        Ok((WorkerResponse::Copied, _, _)) => copied_toast(state, "Copied to clipboard", "Paste it as a picture"),
        Ok((WorkerResponse::Error { stage, message }, _, _)) => {
            state.last_failure = Some(event_now(format!("{stage}: {message}")));
            show_toast(
                state,
                ToastContent {
                    kind: ToastKind::Error,
                    title: if stage == "copy" { "Clipboard copy failed".into() } else if stage == SCROLLING { "Scrolling capture could not start".into() } else { format!("Capture failed ({stage})") },
                    subtitle: message,
                    can_edit: false,
                    folder_path: None,
                    dark_theme: dark_override,
                    duration_ms: 5500,
                },
            );
        }
        Ok(_) => {}
        Err(e) => {
            state.last_failure = Some(event_now(e.clone()));
            show_toast(
                state,
                ToastContent {
                    kind: ToastKind::Error,
                    title: "Capture worker error".into(),
                    subtitle: e,
                    can_edit: false,
                    folder_path: None,
                    dark_theme: dark_override,
                    duration_ms: 5500,
                },
            );
        }
    }
    publish_runtime_status(state);
}

fn recording_area_path(config_path: &Path) -> PathBuf {
    AppConfig::ephemeral_last_capture_path(config_path).with_file_name("last_recording_area.json")
}

/// Starts a recorder process whose events arrive as `WM_RECORDER_EVENT` with the returned id.
fn spawn_recorder(state: &mut TrayState) -> Result<(usize, ProcessHost), String> {
    state.recorder_ids += 1;
    let (id, hwnd) = (state.recorder_ids, state.hwnd.0 as isize);
    let host = ProcessHost::start(&state.exe_path, "--recorder", move |event: HostEvent<RecorderEvent>| {
        let ptr = Box::into_raw(Box::new(event));
        let sent = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_RECORDER_EVENT, WPARAM(id), LPARAM(ptr as isize)) };
        if sent.is_err() {
            drop(unsafe { Box::from_raw(ptr) });
        }
    })?;
    Ok((id, host))
}

fn recording_toast(state: &mut TrayState, kind: ToastKind, title: &str, subtitle: String) {
    let dark_theme = dark_theme_override(state.config.theme);
    let content = ToastContent {
        kind, title: title.into(), subtitle, can_edit: false, folder_path: None, dark_theme, duration_ms: 6500,
    };
    show_toast(state, content);
}

/// Stops a running recording; otherwise lets the user choose what to record.
fn toggle_recording(state: &mut TrayState, preselected: Option<Rect>, delay_ms: u32) {
    match state.recording.as_mut() {
        Some(r) if r.is_running() => {
            if r.host.send(&RecorderCommand::Stop).is_err() {
                r.host.release();
            }
            return;
        }
        Some(r) if r.phase == RecordingPhase::Selecting => return reveal_or_recover_capture(state),
        // Its file is saved; it only needs to exit, which can take a second on a busy computer.
        Some(r) if r.phase == RecordingPhase::Done => end_recording(state),
        // The file is being finished. The selection opens right after that, see `record_again`.
        Some(r) if r.phase == RecordingPhase::Finishing => {
            r.again = Some((preselected, Instant::now()));
            return;
        }
        Some(_) => return,
        None => {}
    }
    if !begin_worker_request(state, delay_ms) {
        return;
    }
    match spawn_recorder(state) {
        Ok((id, host)) => {
            let phase = RecordingPhase::Selecting;
            state.recording = Some(ActiveRecording { host, id, phase, seconds: 0.0, since: Instant::now(), icon: None, label: String::new(), fragment: None, sound: None, again: None });
        }
        Err(e) => {
            state.capture_in_flight.store(false, Ordering::SeqCst);
            return recording_toast(state, ToastKind::Error, "Recording could not start", e);
        }
    }
    let c = &state.config;
    let request = WorkerRequest::SelectRecording {
        options: c.recording_options(),
        preselected,
        filename_prefix: c.filename_prefix.clone(),
        filename_pattern: c.filename_pattern.clone(),
        delay_ms,
        show_magnifier: c.show_magnifier_by_default,
        drag_threshold_dip: c.drag_threshold_dip,
        show_shortcut_hints: c.show_shortcut_hints,
        dark_theme: dark_theme_override(c.theme),
    };
    send_to_worker(state, request);
}

fn start_recording(
    state: &mut TrayState,
    target: RecordingTarget,
    options: stillpoint_core::recording::RecordingOptions,
    stem: String,
) {
    state.last_recording_area = Some(target.bounds());
    let cache = recording_area_path(&state.config_path);
    let _ = std::fs::create_dir_all(cache.parent().unwrap_or(Path::new(".")));
    let _ = serde_json::to_string(&target.bounds()).map(|json| std::fs::write(&cache, json));
    let usual = state.config.recording_options();
    let chosen = stillpoint_core::recording::RecordingOptions { system_sound: usual.system_sound, microphone: usual.microphone, ..options };
    if usual != chosen {
        // What was chosen in the bar is the starting point next time, except for sound: that
        // stays as in Settings, so that a microphone never stays on unnoticed.
        let c = &mut state.config;
        c.recording_quality = options.quality;
        c.recording_format = options.format;
        c.recording_fps = options.fps;
        c.recording_show_pointer = options.show_pointer;
        let _ = state.config.save_atomic(&state.config_path);
    }
    let Some(r) = state.recording.as_mut() else { return };
    let job = RecordingJob {
        target,
        options,
        directory: state.config.effective_capture_dir(&state.config_path).display().to_string(),
        stem,
        journal: cache.with_file_name(format!("recording-{}.json", r.host.pid())).display().to_string(),
        max_minutes: state.config.recording_max_minutes,
        reserve_mb: RECORDING_RESERVE_MB,
        show_frame: state.config.recording_show_frame,
        dark_theme: dark_theme_override(state.config.theme),
    };
    r.sound = options.sound_label();
    r.phase = RecordingPhase::Starting;
    if let Err(e) = r.host.send(&RecorderCommand::Start { job: Box::new(job) }) {
        end_recording(state);
        recording_toast(state, ToastKind::Error, "Recording could not start", e);
    }
}

/// `backend` of its result, and the stage of its errors
const SCROLLING: &str = "scrolling";

/// Lets the user mark an area. While a scrolling capture is open: starts it, or finishes it.
fn scrolling_capture(state: &mut TrayState, delay_ms: u32) {
    if let Some(s) = state.scrolling.as_mut() {
        let _ = s.host.send(&ScrollCommand::Advance);
        return;
    }
    if !begin_worker_request(state, delay_ms) {
        return;
    }
    let c = &state.config;
    let request = WorkerRequest::SelectScrolling {
        delay_ms,
        show_magnifier: c.show_magnifier_by_default,
        drag_threshold_dip: c.drag_threshold_dip,
        show_shortcut_hints: c.show_shortcut_hints,
        dark_theme: dark_theme_override(c.theme),
        hide_from_capture: is_recording(state),
    };
    send_to_worker(state, request);
}

/// The unfinished picture of a scrolling capture that ended unexpectedly: of one process, or all.
fn remove_scrolling_leftovers(cache: &Path, pid: Option<u32>) {
    let begins = pid.map_or("scroll_".into(), |pid| format!("scroll_{pid}_"));
    for file in std::fs::read_dir(cache.with_file_name("handoff")).into_iter().flatten().flatten() {
        if file.file_name().to_string_lossy().starts_with(&begins) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

fn start_scrolling(state: &mut TrayState, window: isize, area: Rect) {
    state.recorder_ids += 1;
    let (id, hwnd) = (state.recorder_ids, state.hwnd.0 as isize);
    let host = ProcessHost::start(&state.exe_path, "--scroller", move |event: HostEvent<ScrollEvent>| {
        let ptr = Box::into_raw(Box::new(event));
        let sent = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_SCROLLER_EVENT, WPARAM(id), LPARAM(ptr as isize)) };
        if sent.is_err() {
            drop(unsafe { Box::from_raw(ptr) });
        }
    });
    let c = &state.config;
    let job = ScrollJob {
        window,
        area,
        folder: state.ephemeral_cache_path.with_file_name("handoff").display().to_string(),
        cache: state.ephemeral_cache_path.display().to_string(),
        clipboard_enabled: c.clipboard_enabled,
        auto_save_dir: c.auto_save_enabled.then(|| c.effective_capture_dir(&state.config_path).display().to_string()),
        filename_prefix: c.filename_prefix.clone(),
        filename_pattern: c.filename_pattern.clone(),
        dark_theme: dark_theme_override(c.theme),
    };
    let started = host.and_then(|mut host| host.send(&ScrollCommand::Start { job: Box::new(job) }).map(|()| host));
    match started {
        Ok(host) => state.scrolling = Some(ActiveScrolling { host, id, started: false }),
        Err(e) => recording_toast(state, ToastKind::Error, "Scrolling capture could not start", e),
    }
}

fn handle_scroller_event(state: &mut TrayState, id: usize, event: HostEvent<ScrollEvent>) {
    if state.scrolling.as_ref().is_none_or(|s| s.id != id) {
        return; // its outcome is known already
    }
    let event = match event {
        HostEvent::Says(ScrollEvent::Started) => {
            if let Some(s) = state.scrolling.as_mut() {
                s.started = true;
            }
            return update_tray_menu(state);
        }
        HostEvent::Says(e) => e,
        HostEvent::Gone => {
            if let Some(s) = &state.scrolling {
                remove_scrolling_leftovers(&state.ephemeral_cache_path, Some(s.host.pid()));
            }
            ScrollEvent::Failed { message: "It ended unexpectedly. Nothing was saved.".into() }
        }
    };
    // The process scrolls back now, and then ends by itself.
    state.scrolling = None;
    match event {
        ScrollEvent::Captured { result, note } => {
            handle_capture_result(state, CaptureCompletion { response: Ok((*result, Duration::ZERO, false)) });
            if let Some(note) = note {
                recording_toast(state, ToastKind::Warning, "About this scrolling capture", note);
            }
        }
        ScrollEvent::Failed { message } => {
            state.last_failure = Some(event_now(format!("{SCROLLING}: {message}")));
            publish_runtime_status(state);
            recording_toast(state, ToastKind::Error, "Scrolling capture failed", message);
        }
        ScrollEvent::Cancelled | ScrollEvent::Started => {}
    }
    update_tray_menu(state);
}

fn pause_or_resume(state: &mut TrayState) {
    if let Some(r) = state.recording.as_mut().filter(|r| r.is_running()) {
        let paused = r.phase == RecordingPhase::Paused;
        let _ = r.host.send(if paused { &RecorderCommand::Resume } else { &RecorderCommand::Pause });
    }
}

/// Shows the state of the recording in the tray; `running` starts or stops its clock there.
fn set_recording_phase(state: &mut TrayState, phase: RecordingPhase) {
    let Some(r) = state.recording.as_mut() else { return };
    r.seconds = r.time();
    r.since = Instant::now();
    r.phase = phase;
    let old = r.icon.take();
    r.icon = create_recording_icon(phase != RecordingPhase::Recording).ok();
    unsafe {
        let _ = SetTimer(Some(state.hwnd), TIMER_RECORDING, 1000, None);
    }
    update_tray_tooltip(state);
    if let Some(icon) = old {
        let _ = unsafe { DestroyIcon(icon) };
    }
    update_tray_menu(state);
}

/// Forgets the recording and shows the ordinary icon again. A recorder that still works
/// finishes its file by itself.
fn end_recording(state: &mut TrayState) {
    let Some(mut r) = state.recording.take() else { return };
    r.host.release();
    unsafe {
        let _ = KillTimer(Some(state.hwnd), TIMER_RECORDING);
    }
    if let Some(icon) = r.icon {
        update_tray_tooltip(state);
        let _ = unsafe { DestroyIcon(icon) };
    }
    update_tray_menu(state);
}

fn handle_recorder_event(state: &mut TrayState, id: usize, event: HostEvent<RecorderEvent>) {
    let recovering = state.recovery.as_ref().is_some_and(|r| r.0 == id);
    if !recovering && state.recording.as_ref().is_none_or(|r| r.id != id) {
        return; // of a recorder that is no longer of interest
    }
    let event = match event {
        HostEvent::Says(e) => e,
        HostEvent::Gone if recovering => {
            state.recovery = None;
            return recover_interrupted(state); // there may be another one
        }
        HostEvent::Gone => {
            let phase = state.recording.as_ref().map(|r| r.phase);
            end_recording(state);
            if !matches!(phase, Some(RecordingPhase::Done | RecordingPhase::Selecting)) {
                // It died. Whatever it had written is recovered now.
                recording_toast(state, ToastKind::Warning, "Recording was interrupted", "Recovering what was recorded so far…".into());
                recover_interrupted(state);
            }
            return;
        }
    };
    match event {
        RecorderEvent::Ready { .. } => {}
        RecorderEvent::Started { plan, .. } => {
            if let Some(r) = state.recording.as_mut() {
                let journal = recording_area_path(&state.config_path).with_file_name(format!("recording-{}.json", r.host.pid()));
                let journal = std::fs::read_to_string(journal).ok().and_then(|j| serde_json::from_str::<RecordingJournal>(&j).ok());
                // What is heard matters more than the size, which was shown before the start.
                r.label = r.sound.map_or_else(|| plan.label(), |s| format!("With {s}"));
                r.fragment = journal.map(|j| j.fragment.into());
            }
            set_recording_phase(state, RecordingPhase::Recording)
        }
        RecorderEvent::Resumed => set_recording_phase(state, RecordingPhase::Recording),
        RecorderEvent::Paused { reason } => {
            set_recording_phase(state, RecordingPhase::Paused);
            if let Some(reason) = reason {
                recording_toast(state, ToastKind::Warning, "Recording paused", format!("{reason}. Resume it in the recording bar."));
            }
        }
        RecorderEvent::Warning { message } => recording_toast(state, ToastKind::Warning, "Recording continues", message),
        RecorderEvent::Finishing => set_recording_phase(state, RecordingPhase::Finishing),
        RecorderEvent::Finished { file } => {
            set_done(state, recovering);
            state.last_result = Some(LastResult {
                path: PathBuf::from(&file.path),
                title: format!("Recording, {}", clock(file.seconds)),
                video: true,
                saved: true,
                preview: None,
            });
            show_finished_recording(state, &file);
            update_tray_menu(state);
            record_again(state, recovering);
        }
        RecorderEvent::Preview { preview } => {
            if let Some(r) = state.last_result.as_mut().filter(|r| r.video) {
                r.preview = Some(preview);
            }
            update_tray_menu(state);
        }
        RecorderEvent::Discarded => {
            set_done(state, recovering);
            record_again(state, recovering);
        }
        RecorderEvent::Failed { message } => {
            set_done(state, recovering);
            recording_toast(state, ToastKind::Error, "Recording failed", message);
        }
    }
}

fn set_done(state: &mut TrayState, recovering: bool) {
    if let Some(r) = state.recording.as_mut().filter(|_| !recovering) {
        r.phase = RecordingPhase::Done;
        if let Some(icon) = r.icon.take() {
            update_tray_tooltip(state);
            let _ = unsafe { DestroyIcon(icon) };
        }
    }
}

/// Carries out a shortcut that came while the file was being finished. After a long recording
/// that takes seconds, and a selection opening so late would only surprise.
fn record_again(state: &mut TrayState, recovering: bool) {
    let again = state.recording.as_mut().filter(|_| !recovering).and_then(|r| r.again.take());
    if let Some((area, _)) = again.filter(|(_, asked)| asked.elapsed() < Duration::from_secs(2)) {
        toggle_recording(state, area, 0);
    }
}

fn show_finished_recording(state: &mut TrayState, file: &FinishedRecording) {
    let path = PathBuf::from(&file.path);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let size = megabytes(file.bytes);
    // One lost frame in a hundred can be seen. The estimate of late frames never warns.
    let lost = file.frames.lost();
    let shaky = lost as f64 > file.seconds * 0.6;
    let attention = file.reason.message().is_some() || file.note.is_some() || shaky;
    if !attention && !state.config.show_completion_notification {
        return;
    }
    let mut subtitle = format!("{} · {size} · {name}", clock(file.seconds));
    if shaky {
        subtitle = format!("The computer was busy, {lost} frames are missing · {subtitle}");
    }
    if let Some(note) = &file.note {
        subtitle = format!("{note} · {subtitle}");
    }
    let title = file.reason.message().unwrap_or("Recording saved").into();
    state.last_toast_folder = path.parent().map(Path::to_path_buf);
    state.last_toast_video = Some(path);
    let content = ToastContent {
        kind: if attention { ToastKind::Warning } else { ToastKind::Success },
        title,
        subtitle,
        can_edit: true,
        folder_path: state.last_toast_folder.clone(),
        dark_theme: dark_theme_override(state.config.theme),
        duration_ms: if attention { 9000 } else { 5000 },
    };
    show_toast_with(state, content, "Edit");
}

/// Finishes recordings that were interrupted by a crash or a power failure, one after the
/// other. A recorder that is still working on its own file is left alone and asked again later.
fn recover_interrupted(state: &mut TrayState) {
    unsafe {
        let _ = KillTimer(Some(state.hwnd), TIMER_RECOVERY);
    }
    if state.recovery.is_some() {
        return;
    }
    let cache = recording_area_path(&state.config_path);
    let Some(Ok(dir)) = cache.parent().map(std::fs::read_dir) else { return };
    let mut busy = false;
    for path in dir.flatten().map(|e| e.path()) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if !name.starts_with("recording-") || !name.ends_with(".json") {
            continue;
        }
        let journal = std::fs::read_to_string(&path).ok().and_then(|raw| serde_json::from_str::<RecordingJournal>(&raw).ok());
        match journal {
            Some(j) if is_process_named(j.pid, "stillpoint.exe") => busy = true,
            Some(_) => {
                if let Ok((id, mut host)) = spawn_recorder(state) {
                    let _ = host.send(&RecorderCommand::Recover { journal: path.display().to_string() });
                    state.recovery = Some((id, host));
                }
                return;
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    if busy {
        unsafe {
            let _ = SetTimer(Some(state.hwnd), TIMER_RECOVERY, 3000, None);
        }
    }
}

unsafe extern "system" fn tray_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut TrayState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let res = catch_unwind(AssertUnwindSafe(|| {
        let state = unsafe { &mut *ptr };

        if state.wm_taskbar_created != 0 && msg == state.wm_taskbar_created {
            add_tray_icon(state);
            publish_runtime_status(state);
            return LRESULT(0);
        }

        match msg {
            WM_HOTKEY => {
                if state.hotkeys_suspended {
                    return LRESULT(0);
                }
                if let Some(ref mut menu) = state.menu {
                    menu.hide();
                }
                let id = wparam.0 as i32;
                note_hotkey(state, id);
                match id & !HK_ADMIN {
                    HK_QUICK => {
                        dispatch_capture(state, CaptureMode::Quick, CaptureTarget::Interactive, 0)
                    }
                    HK_ANNOTATE => {
                        dispatch_capture(state, CaptureMode::Annotate, CaptureTarget::Interactive, 0)
                    }
                    HK_ACTIVE_WINDOW => {
                        dispatch_capture(state, CaptureMode::Quick, CaptureTarget::ActiveWindow, 0)
                    }
                    HK_REPEAT_REGION => {
                        if let Some(r) = state.last_region {
                            dispatch_capture(state, CaptureMode::Quick, CaptureTarget::Region(r), 0);
                        }
                    }
                    HK_RECORD => toggle_recording(state, None, 0),
                    HK_SCROLLING => scrolling_capture(state, 0),
                    HK_REPEAT_RECORDING => {
                        let area = state.last_recording_area;
                        toggle_recording(state, area, 0)
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TRAY_CALLBACK => {
                let ev = (lparam.0 as u32) & 0xFFFF;
                if ev == WM_LBUTTONUP {
                    if let Some(ref mut menu) = state.menu {
                        menu.hide();
                    }
                    if is_recording(state) {
                        toggle_recording(state, None, 0);
                    } else {
                        dispatch_capture(state, CaptureMode::Quick, CaptureTarget::Interactive, 0);
                    }
                } else if ev == WM_RBUTTONUP {
                    show_themed_tray_menu(state);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let cmd = wparam.0 & 0xFFFF;
                match cmd {
                    // Brief 120ms dismiss grace ONLY for popup-menu triggers so the popup
                    // menu finishes fading out of DWM before the desktop freezes
                    CMD_CAPTURE_QUICK => {
                        dispatch_capture(state, CaptureMode::Quick, CaptureTarget::Interactive, 120)
                    }
                    CMD_CAPTURE_ANNOTATE => dispatch_capture(
                        state,
                        CaptureMode::Annotate,
                        CaptureTarget::Interactive,
                        120,
                    ),
                    CMD_CAPTURE_ACTIVE_WIN => dispatch_capture(
                        state,
                        CaptureMode::Quick,
                        CaptureTarget::ActiveWindow,
                        120,
                    ),
                    CMD_CAPTURE_MONITOR => dispatch_capture(
                        state,
                        CaptureMode::Quick,
                        CaptureTarget::PrimaryMonitor,
                        120,
                    ),
                    CMD_CAPTURE_ALL => {
                        dispatch_capture(state, CaptureMode::Quick, CaptureTarget::AllMonitors, 120)
                    }
                    CMD_REPEAT_REGION => {
                        if let Some(r) = state.last_region {
                            dispatch_capture(
                                state,
                                CaptureMode::Quick,
                                CaptureTarget::Region(r),
                                120,
                            );
                        }
                    }
                    CMD_CAPTURE_DELAY_3S => dispatch_capture(
                        state,
                        CaptureMode::Quick,
                        CaptureTarget::Interactive,
                        3000,
                    ),
                    CMD_RECORD => toggle_recording(state, None, 120),
                    CMD_SCROLLING => scrolling_capture(state, 120),
                    CMD_REPEAT_RECORDING => {
                        let area = state.last_recording_area;
                        toggle_recording(state, area, 120)
                    }
                    CMD_STOP_RECORDING if is_recording(state) => toggle_recording(state, None, 0),
                    CMD_PAUSE_RECORDING => pause_or_resume(state),
                    CMD_COPY_LAST => copy_last_result(state),
                    CMD_PLAY_LAST => {
                        if let Some(video) = state.last_result.as_ref().map(|r| r.path.clone()) {
                            play_recording(state, &video);
                        }
                    }
                    CMD_EDIT_RECORDING => {
                        if let Some(video) = state.last_result.as_ref().map(|r| r.path.clone()) {
                            launch_editor_window(state, Some(&video), false, false);
                        }
                    }
                    CMD_LAST_FOLDER => {
                        let folder = state.last_result.as_ref().and_then(|r| r.path.parent()).map(Path::to_path_buf);
                        open_capture_folder(state, folder)
                    }
                    CMD_EDIT_LAST => open_last_capture_in_editor(state),
                    CMD_OPEN_EDITOR => launch_editor_window(state, None, false, false),
                    CMD_OPEN_FOLDER => open_capture_folder(state, None),
                    CMD_TOGGLE_CLIPBOARD => {
                        state.config.clipboard_enabled = !state.config.clipboard_enabled;
                        let _ = state.config.save_atomic(&state.config_path);
                    }
                    CMD_TOGGLE_AUTOSAVE => {
                        state.config.auto_save_enabled = !state.config.auto_save_enabled;
                        let _ = state.config.save_atomic(&state.config_path);
                    }
                    CMD_TOGGLE_QUICK_BEHAVIOR => {
                        state.config.quick_capture_behavior = match state.config.quick_capture_behavior {
                            QuickCaptureBehavior::Instant => QuickCaptureBehavior::Adjustable,
                            QuickCaptureBehavior::Adjustable => QuickCaptureBehavior::Instant,
                        };
                        let _ = state.config.save_atomic(&state.config_path);
                    }
                    CMD_OPEN_SETTINGS => launch_settings_window(state),
                    CMD_EXIT => {
                        lifecycle::finish("exit_in_menu");
                        unsafe { PostQuitMessage(0) }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_RECORDER_EVENT => {
                let event = unsafe { Box::from_raw(lparam.0 as *mut HostEvent<RecorderEvent>) };
                handle_recorder_event(state, wparam.0, *event);
                LRESULT(0)
            }
            WM_SCROLLER_EVENT => {
                let event = unsafe { Box::from_raw(lparam.0 as *mut HostEvent<ScrollEvent>) };
                handle_scroller_event(state, wparam.0, *event);
                LRESULT(0)
            }
            WM_TOAST_EDIT_LAST if state.last_toast_video.is_some() => {
                let video = state.last_toast_video.clone().unwrap_or_default();
                // It can be played there too.
                launch_editor_window(state, Some(&video), false, false);
                LRESULT(0)
            }
            WM_TOAST_EDIT_LAST => {
                open_last_capture_in_editor(state);
                LRESULT(0)
            }
            WM_TOAST_OPEN_FOLDER => {
                let fld = state.last_toast_folder.clone();
                open_capture_folder(state, fld);
                LRESULT(0)
            }
            WM_RELOAD_CONFIG => {
                unsafe {
                    let _ = KillTimer(Some(state.hwnd), TIMER_HOTKEY_RESUME_SAFETY);
                }
                state.hotkeys_suspended = false;
                let (new_cfg, warn) = AppConfig::load_or_default(&state.config_path);
                state.config = new_cfg;
                state.hotkeys = register_all_hotkeys(state.hwnd, &state.config);
                update_tray_tooltip(state);
                publish_runtime_status(state);

                let mut notes = state.hotkeys.conflict_notes.clone();
                if let Some(w) = warn {
                    notes.push(w);
                }
                if !notes.is_empty() {
                    show_toast(
                        state,
                        ToastContent {
                            kind: ToastKind::Warning,
                            title: "Hotkey conflict detected".into(),
                            subtitle: notes.join(" "),
                            can_edit: false,
                            folder_path: None,
                            dark_theme: dark_theme_override(state.config.theme),
                            duration_ms: 5200,
                        },
                    );
                }
                LRESULT(1)
            }
            WM_SUSPEND_HOTKEYS => {
                suspend_hotkeys_for_recording(state);
                LRESULT(1)
            }
            WM_RESUME_HOTKEYS => {
                resume_hotkeys_after_recording(state);
                LRESULT(1)
            }
            WM_ALREADY_RUNNING_PING => {
                let hint = if state.hotkeys.quick.is_registered() {
                    format!(
                        "Active in the system tray · Press {} to capture or right-click the tray icon.",
                        state.hotkeys.quick.normalized_display
                    )
                } else {
                    "Active in the system tray · Click the tray icon to capture or open Settings."
                        .into()
                };
                show_toast(
                    state,
                    ToastContent {
                        kind: ToastKind::Success,
                        title: "Stillpoint is already running".into(),
                        subtitle: hint,
                        can_edit: false,
                        folder_path: None,
                        dark_theme: dark_theme_override(state.config.theme),
                        duration_ms: 3400,
                    },
                );
                LRESULT(1)
            }
            WM_PING_ALIVE => LRESULT(PING_ALIVE_MAGIC),
            WM_UNLOAD_WORKER_CMD => {
                if !state.capture_in_flight.load(Ordering::SeqCst) {
                    if let Ok(mut mgr) = state.worker.try_lock() {
                        let _ = mgr.unload_graceful();
                    }
                    publish_runtime_status(state);
                }
                LRESULT(1)
            }
            WM_TIMER => {
                if wparam.0 == TIMER_HOTKEY_RESUME_SAFETY {
                    resume_hotkeys_after_recording(state);
                } else if wparam.0 == TIMER_TRAY_ICON_RETRY {
                    add_tray_icon(state);
                    if state.tray_icon {
                        publish_runtime_status(state);
                    }
                } else if wparam.0 == TIMER_RECORDING {
                    update_tray_tooltip(state);
                    update_tray_menu(state);
                } else if wparam.0 == TIMER_RECOVERY {
                    recover_interrupted(state);
                } else if wparam.0 == TIMER_IDLE_CHECK
                    && !state.capture_in_flight.load(Ordering::SeqCst)
                    && state.config.worker_idle_timeout_secs > 0
                {
                    if let Ok(mut mgr) = state.worker.try_lock() {
                        let timeout = Duration::from_secs(state.config.worker_idle_timeout_secs);
                        if mgr.check_idle_unload(timeout) {
                            drop(mgr);
                            publish_runtime_status(state);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_CAPTURE_RESULT => {
                let completion = unsafe { Box::from_raw(lparam.0 as *mut CaptureCompletion) };
                handle_capture_result(state, *completion);
                LRESULT(0)
            }
            WM_CLOSE => {
                lifecycle::finish(lifecycle::close_reason(wparam.0));
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            // Windows may end the process as soon as this returns.
            WM_ENDSESSION if wparam.0 != 0 => {
                let how = lparam.0 as u32;
                lifecycle::finish(if how & ENDSESSION_LOGOFF != 0 {
                    "sign_out"
                } else if how & ENDSESSION_CLOSEAPP != 0 {
                    "closed_by_an_installer"
                } else {
                    "shut_down_or_restart_of_windows"
                });
                LRESULT(0)
            }
            WM_DESTROY => {
                lifecycle::finish_if_open("window_destroyed");
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }));

    res.unwrap_or(LRESULT(0))
}

/// Takes the single-instance lock. If another instance holds it and answers, it shows its
/// "already running" toast and `Ok(None)` is returned. If it doesn't answer (frozen, or on a
/// desktop nobody can see), the user may replace it; its process number is then returned too.
fn acquire_single_instance(
    lock_name: &str,
    pid_name: &str,
    runtime_status_path: &Path,
) -> Result<Option<(SingleInstanceGuard, Option<u32>)>, TrayError> {
    let wide: Vec<u16> = lock_name.encode_utf16().chain(std::iter::once(0)).collect();
    let try_lock = || -> Result<Option<SingleInstanceGuard>, TrayError> {
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) };
        let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let guard = SingleInstanceGuard(handle.map_err(|e| format!("CreateMutexW failed: {e}"))?);
        Ok((!exists).then_some(guard))
    };
    if let Some(guard) = try_lock()? {
        return Ok(Some((guard, None)));
    }
    if notify_existing_tray_instance() {
        return Ok(None);
    }
    // Versions before 0.3 only recorded their PID in the status file.
    let Some(pid) = PublishedPid::read(pid_name)
        .or_else(|| RuntimeStatus::load(runtime_status_path).map(|s| s.tray_pid))
    else {
        return Err(TrayError::AlreadyRunning);
    };
    if !confirm_replace_unresponsive_dialog() {
        return Ok(None);
    }
    terminate_process_named(pid, "stillpoint.exe");
    for _ in 0..30 {
        if let Some(guard) = try_lock()? {
            return Ok(Some((guard, Some(pid))));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(TrayError::AlreadyRunning)
}

/// Reports from the caller's desktop whether a tray host is reachable there, as one JSON
/// object. Deployment scripts run this through Explorer so the answer reflects what the user
/// sees, not what the deploying shell sees. Open editors and captures are listed so that an
/// update can wait for unsaved work.
pub fn health_report() -> (serde_json::Value, bool) {
    let hwnd = unsafe { FindWindowW(&tray_class(), None) }
        .ok()
        .filter(|h| !h.0.is_null());
    let mut tray_pid = 0u32;
    let mut responsive = false;
    let mut tray_icon = false;
    if let Some(hwnd) = hwnd {
        let mut result = 0usize;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut tray_pid));
            let sent = SendMessageTimeoutW(
                hwnd,
                WM_PING_ALIVE,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                2000,
                Some(&mut result),
            );
            responsive = sent.0 != 0 && result as isize == PING_ALIVE_MAGIC;
        }
        tray_icon = is_tray_icon_registered(hwnd, TRAY_ICON_ID);
    }
    let desktop = current_desktop_name().unwrap_or_default();
    let healthy = is_user_desktop(&desktop) && responsive && tray_icon;
    let editors: Vec<_> = stillpoint_overlay::open_editors()
        .iter()
        .map(|e| serde_json::json!({ "pid": e.pid, "unsaved": e.unsaved }))
        .collect();
    let report = serde_json::json!({
        "healthy": healthy,
        "desktop": desktop,
        "tray_pid": tray_pid,
        "responsive": responsive,
        "tray_icon": tray_icon,
        "version": version::DISPLAY_VERSION,
        "editors": editors,
        "capturing": stillpoint_overlay::capture_in_progress() || crate::recorder_ui::recording_in_progress()
            || crate::scroller_ui::scrolling_in_progress(),
    });
    (report, healthy)
}

pub fn run_tray_host(portable_mode: bool) -> Result<(), TrayError> {
    // Refuse before taking the lock or hotkeys, so a misplaced copy cannot block a visible one.
    let desktop = current_desktop_name();
    let mut instance = version::scoped("Local\\Stillpoint.TrayHost");
    if let Some(name) = desktop.as_deref().filter(|n| !is_user_desktop(n)) {
        match stillpoint_windows::hidden_desktop_test() {
            Some(test) => instance = format!("{instance}.{test}"),
            None => return Err(TrayError::HiddenDesktop(name.into())),
        }
    }
    let (lock_name, pid_name) = (format!("{instance}.SingleInstance"), format!("{instance}.Pid"));

    let exe_path =
        std::env::current_exe().map_err(|e| format!("Failed resolving current_exe: {e}"))?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| "Failed resolving executable directory".to_string())?;
    let config_path = AppConfig::resolve_path(exe_dir, portable_mode);
    let runtime_status_path = AppConfig::runtime_status_path(&config_path);
    let Some((_mutex_guard, replaced)) = acquire_single_instance(&lock_name, &pid_name, &runtime_status_path)?
    else {
        return Ok(());
    };
    let _published_pid = PublishedPid::publish(&pid_name);
    // What an update moved aside while it was in use, perhaps by the program that made the update.
    if exe_dir.join("install-manifest.json").is_file() {
        let dir = exe_dir.to_path_buf();
        std::thread::spawn(move || {
            for wait in [0, 30, 300] {
                std::thread::sleep(Duration::from_secs(wait));
                stillpoint_setup::remove_leftovers(&dir);
            }
        });
    }
    lifecycle::begin(config_path.parent().unwrap_or(exe_dir), replaced);
    let ephemeral_cache_path = AppConfig::ephemeral_last_capture_path(&config_path);
    // Only one tray host runs, so nobody is working on them.
    remove_scrolling_leftovers(&ephemeral_cache_path, None);
    let (config, cfg_warn) = AppConfig::load_or_default(&config_path);
    if cfg_warn.is_some() {
        lifecycle::problem("settings_not_read_completely");
    }

    let hinst = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };
    let class_name = tray_class();
    let cls = PCWSTR(class_name.as_ptr());
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wndproc),
            hInstance: hinst.into(),
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassW(&wc);
    }

    let created = unsafe {
        CreateWindowExW(
            Default::default(),
            cls,
            w!("Stillpoint"),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW(tray) failed: {e}"))
    };
    let hwnd = lifecycle::step("tray_window", created)?;

    let icon = lifecycle::step("tray_icon_image", create_tray_icon())?;
    let worker_mgr = lifecycle::step("capture_worker_job", WorkerManager::new(exe_path.clone()))?;
    let worker_pid = worker_mgr.live_pid();
    let hotkeys = register_all_hotkeys(hwnd, &config);
    let toast = CaptureToast::new(hwnd, WM_TOAST_EDIT_LAST, WM_TOAST_OPEN_FOLDER).ok();
    let menu = TrayMenu::new(hwnd).ok();
    for (failed, what) in [
        (toast.is_none(), "confirmation_window_missing"),
        (menu.is_none(), "tray_menu_missing"),
        (!hotkeys.conflict_notes.is_empty(), "a_shortcut_is_not_available"),
    ] {
        if failed {
            lifecycle::problem(what);
        }
    }

    let mut startup_notes = hotkeys.conflict_notes.clone();
    if let Some(warn) = cfg_warn {
        startup_notes.push(warn);
    }

    let wm_taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };

    let last_recording_area = std::fs::read_to_string(recording_area_path(&config_path))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok());

    let mut state = Box::new(TrayState {
        hwnd,
        icon,
        toast,
        menu,
        exe_path,
        config_path,
        runtime_status_path: runtime_status_path.clone(),
        ephemeral_cache_path: ephemeral_cache_path.clone(),
        config,
        worker: Arc::new(Mutex::new(worker_mgr)),
        worker_pid,
        capture_in_flight: Arc::new(AtomicBool::new(false)),
        capture_started: Instant::now(),
        capture_delay: Duration::ZERO,
        desktop: desktop.unwrap_or_default(),
        tray_icon: false,
        last_region: None,
        last_capture: None,
        last_result: None,
        last_toast_folder: None,
        last_toast_video: None,
        recording: None,
        recovery: None,
        scrolling: None,
        recorder_ids: 0,
        last_recording_area,
        hotkeys,
        hotkeys_suspended: false,
        last_hotkey: None,
        last_failure: None,
        wm_taskbar_created,
    });

    add_tray_icon(&mut state);
    if !state.tray_icon {
        lifecycle::problem("tray_icon_not_shown_at_once");
    }
    publish_runtime_status(&state);
    recover_interrupted(&mut state);

    if !startup_notes.is_empty() {
        let dark_override = dark_theme_override(state.config.theme);
        show_toast(
            &mut state,
            ToastContent {
                kind: ToastKind::Warning,
                title: "Hotkey in use by another app".into(),
                subtitle: startup_notes.join(" "),
                can_edit: false,
                folder_path: None,
                dark_theme: dark_override,
                duration_ms: 5500,
            },
        );
    }

    let raw = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        let _ = SetTimer(Some(hwnd), TIMER_IDLE_CHECK, 2000, None);
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        lifecycle::finish_if_open("message_loop_ended");
        let _ = KillTimer(Some(hwnd), TIMER_IDLE_CHECK);
        let _ = KillTimer(Some(hwnd), TIMER_HOTKEY_RESUME_SAFETY);
        for timer in [TIMER_TRAY_ICON_RETRY, TIMER_RECORDING, TIMER_RECOVERY] {
            let _ = KillTimer(Some(hwnd), timer);
        }
        unregister_all_hotkeys(hwnd);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let mut state = Box::from_raw(raw);
        let nid = tray_icon_data(hwnd, icon, &state.hotkeys.quick);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        state.menu = None;
        state.toast = None;
        // A recording in progress is saved by the recorder itself once we are gone.
        end_recording(&mut state);
        state.recovery = None;
        // Without us, an open scrolling capture is given up.
        state.scrolling = None;
        let _ = DestroyIcon(icon);
        let _ = DestroyWindow(hwnd);

        // Clean up ephemeral runtime files on clean exit
        let _ = std::fs::remove_file(&runtime_status_path);
        let _ = std::fs::remove_file(&ephemeral_cache_path);

        let wait_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while state.capture_in_flight.load(Ordering::SeqCst)
            && std::time::Instant::now() < wait_deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        // A capture still open here ends with this process: its worker is in our kill-on-close job.
        if let Ok(mut mgr) = state.worker.try_lock() {
            let _ = mgr.unload_graceful();
        }
    }

    Ok(())
}
