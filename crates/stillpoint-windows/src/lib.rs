//! Windows desktop primitives: PerMonitorV2 DPI, monitor topology, freeze-time
//! Z-order window snapshot (with DWM extended bounds, cloaked filtering, and
//! UIPI-safe elevation audit), focus save/restore, hotkey registration/conflict
//! diagnostics, process metrics, and Job Object child process ownership.

pub mod browser;
pub use browser::{
    BROWSER_REGISTRY, BrowserEngine, BrowserSpec, BrowserViewport, ResolverStrategy, SupportTier,
    classify_browser, lookup_browser_spec, native_scrollbar_thickness, resolve_browser_viewports,
    resolve_browser_viewports_with_registered,
};

use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

use stillpoint_core::{HotkeySpec, MonitorInfo, Rect};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_HOTKEY_ALREADY_REGISTERED, HANDLE, HWND, INVALID_HANDLE_VALUE,
    LPARAM, RECT, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmFlush,
    DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, OpenFileMappingW,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_DWORD,
    RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW,
    RegSetValueExW,
};
use windows::Win32::System::StationsAndDesktops::{
    GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
};
use windows::Win32::System::Threading::{
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess,
    GetGuiResources, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow,
    GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog,
    FileSaveDialog, IFileOpenDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName,
    NOTIFYICONIDENTIFIER, SIGDN_FILESYSPATH, Shell_NotifyIconGetRect, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, EnumWindows, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow,
    GetLayeredWindowAttributes, GetSystemMetrics, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HICON, ICON_BIG, ICON_SMALL,
    IDNO, IDYES, IMAGE_ICON, IsHungAppWindow, IsIconic, MB_SETFOREGROUND, MB_YESNOCANCEL,
    IsWindowVisible, IsZoomed, LR_DEFAULTCOLOR, LWA_ALPHA, LoadImageW, MB_DEFBUTTON2,
    MB_ICONWARNING, MB_YESNO, MessageBoxW, SM_CXICON, SM_CXSMICON, SM_CXVIRTUALSCREEN,
    SM_CYICON, SM_CYSMICON, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SW_SHOWNORMAL, SendMessageW, SetForegroundWindow, WM_SETICON, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT,
};
use windows::Win32::Foundation::WPARAM;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::core::{BOOL, PCWSTR, PWSTR, w};

pub fn enable_per_monitor_v2_dpi() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn flush_dwm() {
    unsafe {
        let _ = DwmFlush();
    }
}

pub fn current_foreground_window() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

pub fn restore_foreground_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe { SetForegroundWindow(HWND(hwnd as *mut _)).as_bool() }
}

#[derive(Debug, Clone, Copy)]
pub struct ProcessMetrics {
    pub working_set_mb: f64,
    pub private_mb: f64,
    pub gdi_objects: u32,
    pub user_objects: u32,
}

pub fn sample_process_metrics() -> ProcessMetrics {
    unsafe {
        let proc = GetCurrentProcess();
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
        let _ = GetProcessMemoryInfo(
            proc,
            &mut pmc as *mut _ as *mut _,
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        );
        ProcessMetrics {
            working_set_mb: pmc.WorkingSetSize as f64 / (1024.0 * 1024.0),
            private_mb: pmc.PrivateUsage as f64 / (1024.0 * 1024.0),
            gdi_objects: GetGuiResources(proc, GR_GDIOBJECTS),
            user_objects: GetGuiResources(proc, GR_USEROBJECTS),
        }
    }
}

pub fn get_virtual_screen_bounds() -> Rect {
    unsafe {
        Rect::from_xywh(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn callback(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<MonitorInfo>) };
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let _ = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
            list.push(MonitorInfo {
                bounds: Rect::new(
                    mi.rcMonitor.left,
                    mi.rcMonitor.top,
                    mi.rcMonitor.right,
                    mi.rcMonitor.bottom,
                ),
                work_area: Rect::new(
                    mi.rcWork.left,
                    mi.rcWork.top,
                    mi.rcWork.right,
                    mi.rcWork.bottom,
                ),
                dpi_x,
                dpi_y,
                is_primary: (mi.dwFlags & 1) != 0,
            });
        }
        BOOL(1)
    }

    let mut monitors = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut monitors as *mut Vec<MonitorInfo> as isize),
        );
    }
    monitors
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevationStatus {
    Normal,
    Elevated,
    AccessRestricted,
}

#[derive(Debug, Clone)]
pub struct DetectedWindow {
    pub hwnd: isize,
    pub pid: u32,
    pub bounds: Rect,
    pub raw_rect: Rect,
    pub used_dwm_bounds: bool,
    pub is_maximized: bool,
    pub elevation: ElevationStatus,
}

#[derive(Debug, Default, Clone)]
pub struct WindowSnapshotStats {
    pub total_enumerated: usize,
    pub visible_non_minimized: usize,
    pub skipped_cloaked: usize,
    pub skipped_tool_or_transparent: usize,
    pub skipped_shell_or_self: usize,
    pub kept_windows: usize,
    pub elevated_or_restricted_detected: usize,
}

#[derive(Debug, Clone)]
pub struct WindowSnapshot {
    pub windows: Vec<DetectedWindow>,
    pub stats: WindowSnapshotStats,
}

impl WindowSnapshot {
    pub fn hits_at(&self, x: i32, y: i32) -> Vec<&DetectedWindow> {
        self.windows
            .iter()
            .filter(|w| w.bounds.contains(x, y))
            .collect()
    }

    pub fn hit_at(&self, x: i32, y: i32, cycle_index: usize) -> Option<&DetectedWindow> {
        let hits = self.hits_at(x, y);
        if hits.is_empty() {
            None
        } else {
            Some(hits[cycle_index % hits.len()])
        }
    }

    /// Finds the topmost visible window containing the center of `rect` and covering
    /// at least half of `rect`'s area (used strictly when the user explicitly opts in
    /// to `{window_title}` or `{process_name}` filename tokens).
    pub fn best_window_for_rect(&self, rect: Rect) -> Option<&DetectedWindow> {
        let cx = rect.left + rect.width() / 2;
        let cy = rect.top + rect.height() / 2;
        let area = (rect.width() as i64) * (rect.height() as i64);
        if area <= 0 {
            return None;
        }
        for w in &self.windows {
            if w.bounds.contains(cx, cy) {
                if let Some(inter) = w.bounds.intersect(rect) {
                    let inter_area = (inter.width() as i64) * (inter.height() as i64);
                    if inter_area * 2 >= area {
                        return Some(w);
                    }
                }
            }
        }
        None
    }
}

fn query_elevation(pid: u32) -> ElevationStatus {
    unsafe {
        let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return ElevationStatus::AccessRestricted;
        };
        let mut token = HANDLE::default();
        let res = if OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token).is_ok() {
            let mut elev = TOKEN_ELEVATION::default();
            let mut ret_len = 0u32;
            let status = if GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut elev as *mut _ as *mut _),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok()
            {
                if elev.TokenIsElevated != 0 {
                    ElevationStatus::Elevated
                } else {
                    ElevationStatus::Normal
                }
            } else {
                ElevationStatus::AccessRestricted
            };
            let _ = CloseHandle(token);
            status
        } else {
            ElevationStatus::AccessRestricted
        };
        let _ = CloseHandle(proc_handle);
        res
    }
}

fn is_shell_desktop_class(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&buf[..len as usize]);
    matches!(
        name.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
    )
}

pub fn visible_bounds_for_hwnd(hwnd: HWND, virtual_bounds: Rect) -> Option<(Rect, Rect, bool, bool)> {
    let mut raw = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut raw).is_err() } {
        return None;
    }
    let raw_rect = Rect::new(raw.left, raw.top, raw.right, raw.bottom);

    let mut dwm_rect = RECT::default();
    let used_dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut dwm_rect as *mut _ as *mut _,
            size_of::<RECT>() as u32,
        )
        .is_ok()
    };

    let mut bounds = if used_dwm {
        Rect::new(dwm_rect.left, dwm_rect.top, dwm_rect.right, dwm_rect.bottom)
    } else {
        raw_rect
    };

    let is_maximized = unsafe { IsZoomed(hwnd).as_bool() };
    if is_maximized {
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
            let work = Rect::new(
                mi.rcWork.left,
                mi.rcWork.top,
                mi.rcWork.right,
                mi.rcWork.bottom,
            );
            if let Some(clipped) = bounds.intersect(work) {
                bounds = clipped;
            }
        }
    }

    let visible = bounds.intersect(virtual_bounds)?;
    if visible.width() < 16 || visible.height() < 16 {
        return None;
    }
    Some((visible, raw_rect, used_dwm, is_maximized))
}

/// Returns the visible physical-pixel bounds, HWND, and PID of the current foreground window.
pub fn active_window_target() -> Option<(Rect, isize, u32)> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    if is_shell_desktop_class(hwnd) {
        return None;
    }
    let vb = get_virtual_screen_bounds();
    let bounds = visible_bounds_for_hwnd(hwnd, vb).map(|(b, _, _, _)| b)?;
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    Some((bounds, hwnd.0 as isize, pid))
}

/// Returns the visible physical-pixel bounds of the current foreground window (if valid).
pub fn active_window_bounds() -> Option<Rect> {
    active_window_target().map(|(b, _, _)| b)
}

/// Optional target window metadata queried strictly on-demand when the user's
/// filename pattern explicitly includes `{window_title}` or `{process_name}`.
/// Never logged or persisted outside the user-chosen local filename.
#[derive(Debug, Default, Clone)]
pub struct WindowNamingMetadata {
    pub window_title: Option<String>,
    pub process_name: Option<String>,
}

/// Queries optional window title and/or process executable stem for filename
/// formatting ONLY when explicitly requested by `want_title` / `want_process`.
pub fn query_window_naming_metadata(
    hwnd_raw: isize,
    pid: u32,
    want_title: bool,
    want_process: bool,
) -> WindowNamingMetadata {
    let mut meta = WindowNamingMetadata::default();
    if !want_title && !want_process {
        return meta;
    }

    if want_title && hwnd_raw != 0 {
        let hwnd = HWND(hwnd_raw as *mut _);
        unsafe {
            let len = GetWindowTextLengthW(hwnd);
            if len > 0 {
                let cap = (len as usize).min(256) + 1;
                let mut buf = vec![0u16; cap];
                let copied = GetWindowTextW(hwnd, &mut buf);
                if copied > 0 {
                    let s = String::from_utf16_lossy(&buf[..copied as usize])
                        .trim()
                        .to_string();
                    if !s.is_empty() {
                        meta.window_title = Some(s);
                    }
                }
            }
        }
    }

    if want_process && pid != 0 {
        unsafe {
            if let Ok(proc_h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let mut buf = vec![0u16; 512];
                let mut size = buf.len() as u32;
                if QueryFullProcessImageNameW(
                    proc_h,
                    PROCESS_NAME_WIN32,
                    PWSTR(buf.as_mut_ptr()),
                    &mut size,
                )
                .is_ok()
                    && size > 0
                {
                    let full = String::from_utf16_lossy(&buf[..size as usize]);
                    let leaf = full
                        .rsplit(|c| c == '\\' || c == '/')
                        .next()
                        .unwrap_or(&full)
                        .trim();
                    let stem = leaf
                        .strip_suffix(".exe")
                        .or_else(|| leaf.strip_suffix(".EXE"))
                        .unwrap_or(leaf)
                        .trim()
                        .to_string();
                    if !stem.is_empty() {
                        meta.process_name = Some(stem);
                    }
                }
                let _ = CloseHandle(proc_h);
            }
        }
    }

    meta
}

/// Freeze-time Z-order window snapshot. Never reads or logs window titles.
pub fn snapshot_windows(exclude_own_pid: bool) -> WindowSnapshot {
    struct Ctx {
        own_pid: u32,
        exclude_own_pid: bool,
        virtual_bounds: Rect,
        snapshot: WindowSnapshot,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        ctx.snapshot.stats.total_enumerated += 1;

        if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
            return BOOL(1);
        }
        ctx.snapshot.stats.visible_non_minimized += 1;

        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if ctx.exclude_own_pid && pid == ctx.own_pid {
            ctx.snapshot.stats.skipped_shell_or_self += 1;
            return BOOL(1);
        }

        let mut cloaked: u32 = 0;
        if unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut _ as *mut _,
                size_of::<u32>() as u32,
            )
            .is_ok()
        } && cloaked != 0
        {
            ctx.snapshot.stats.skipped_cloaked += 1;
            return BOOL(1);
        }

        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 };
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            ctx.snapshot.stats.skipped_tool_or_transparent += 1;
            return BOOL(1);
        }
        if (ex_style & WS_EX_LAYERED.0) != 0 {
            if (ex_style & WS_EX_TRANSPARENT.0) != 0 {
                ctx.snapshot.stats.skipped_tool_or_transparent += 1;
                return BOOL(1);
            }
            let mut alpha = 255u8;
            let mut flags =
                windows::Win32::UI::WindowsAndMessaging::LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            if unsafe {
                GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok()
            } && (flags.0 & LWA_ALPHA.0) != 0
                && alpha == 0
            {
                ctx.snapshot.stats.skipped_tool_or_transparent += 1;
                return BOOL(1);
            }
        }

        if is_shell_desktop_class(hwnd) {
            ctx.snapshot.stats.skipped_shell_or_self += 1;
            return BOOL(1);
        }

        let Some((visible, raw_rect, used_dwm_bounds, is_maximized)) =
            visible_bounds_for_hwnd(hwnd, ctx.virtual_bounds)
        else {
            return BOOL(1);
        };

        let elevation = query_elevation(pid);
        if matches!(
            elevation,
            ElevationStatus::Elevated | ElevationStatus::AccessRestricted
        ) {
            ctx.snapshot.stats.elevated_or_restricted_detected += 1;
        }

        ctx.snapshot.stats.kept_windows += 1;
        ctx.snapshot.windows.push(DetectedWindow {
            hwnd: hwnd.0 as isize,
            pid,
            bounds: visible,
            raw_rect,
            used_dwm_bounds,
            is_maximized,
            elevation,
        });

        BOOL(1)
    }

    let mut ctx = Ctx {
        own_pid: unsafe { GetCurrentProcessId() },
        exclude_own_pid,
        virtual_bounds: get_virtual_screen_bounds(),
        snapshot: WindowSnapshot {
            windows: Vec::with_capacity(32),
            stats: WindowSnapshotStats::default(),
        },
    };

    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
    }

    ctx.snapshot
}

/// Trims idle working-set pages for the current process (used by the capture
/// worker after GPU trim to keep warm resident RAM as compact as possible).
pub fn trim_process_working_set() {
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Read-only check of Windows 11's system app theme (`AppsUseLightTheme`).
/// Returns `true` when Windows is in Dark mode (or if the registry value is absent).
pub fn is_system_dark_mode() -> bool {
    let mut val: u32 = 0;
    let mut size: u32 = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut _ as *mut _),
            Some(&mut size),
        )
    };
    if status.is_ok() {
        val == 0
    } else {
        true
    }
}

/// Matches an executable basename against a curated allowlist of known screenshot
/// and global-hotkey tools. Never records or exposes arbitrary user processes.
fn match_known_hotkey_holder(exe_lower: &str) -> Option<(&'static str, bool)> {
    // (friendly display name, is_primary_screenshot_tool)
    match exe_lower {
        "greenshot.exe" => Some(("Greenshot", true)),
        "aquashot.exe" => Some(("Aquashot", true)),
        "snagit32.exe" | "snagit64.exe" | "snagitcapture.exe" | "snagiteditor.exe" => {
            Some(("Snagit", true))
        }
        "snippingtool.exe" | "screenclippinghost.exe" | "screensketch.exe" => {
            Some(("Windows Snipping Tool", true))
        }
        "sharex.exe" => Some(("ShareX", true)),
        "flameshot.exe" => Some(("Flameshot", true)),
        "lightshot.exe" => Some(("Lightshot", true)),
        "snipaste.exe" => Some(("Snipaste", true)),
        "picpick.exe" => Some(("PicPick", true)),
        "fscapture.exe" => Some(("FastStone Capture", true)),
        "screentogif.exe" => Some(("ScreenToGif", true)),
        "screenpresso.exe" => Some(("Screenpresso", true)),
        "monosnap.exe" => Some(("Monosnap", true)),
        "gyazo.exe" | "gyazowin.exe" => Some(("Gyazo", true)),
        "powertoys.exe" => Some(("Microsoft PowerToys", true)),
        "onedrive.exe" => Some(("OneDrive (screenshot capture setting)", false)),
        "dropbox.exe" => Some(("Dropbox (screenshot sharing setting)", false)),
        _ => None,
    }
}

/// Inspects running processes via documented `CreateToolhelp32Snapshot` against a
/// strict curated allowlist of known screenshot/hotkey applications.
///
/// Windows `RegisterHotKey` does not expose the exact owning PID/HWND, so this
/// returns likely candidates currently running to help the user identify conflicts
/// without reading window titles or logging arbitrary processes.
pub fn detect_likely_hotkey_conflict_apps() -> Vec<String> {
    let mut primary: Vec<String> = Vec::new();
    let mut secondary: Vec<String> = Vec::new();

    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return primary;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_ascii_lowercase();
                if let Some((friendly, is_primary)) = match_known_hotkey_holder(&name) {
                    let target = if is_primary {
                        &mut primary
                    } else {
                        &mut secondary
                    };
                    if !target.iter().any(|existing| existing == friendly) {
                        target.push(friendly.to_string());
                    }
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }

    if !primary.is_empty() {
        primary
    } else {
        secondary
    }
}

/// Read-only inspection of Windows 11's Print Screen Snipping Tool toggle.
/// Never modifies the registry.
pub fn is_windows_snipping_prtscr_enabled() -> Option<bool> {
    let mut val: u32 = 0;
    let mut size: u32 = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\Keyboard"),
            w!("PrintScreenKeyForSnippingEnabled"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut _ as *mut _),
            Some(&mut size),
        )
    };
    if status.is_ok() {
        Some(val != 0)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub enum HotkeyRegistrationError {
    AlreadyRegistered {
        spec: String,
        snipping_tool_enabled: Option<bool>,
        detected_apps: Vec<String>,
    },
    Win32 {
        spec: String,
        code: u32,
        detail: String,
    },
}

impl HotkeyRegistrationError {
    pub fn user_message(&self) -> String {
        match self {
            HotkeyRegistrationError::AlreadyRegistered {
                spec,
                snipping_tool_enabled: Some(true),
                detected_apps,
            } if spec.eq_ignore_ascii_case("PrintScreen") => {
                let extra = if detected_apps.is_empty() {
                    String::new()
                } else {
                    format!(" Also running: {}.", detected_apps.join(", "))
                };
                format!(
                    "{spec} is bound by Windows Snipping Tool (Settings > Accessibility > Keyboard).{extra} Stillpoint did not change system settings; change your hotkey in Settings or disable that Windows toggle."
                )
            }
            HotkeyRegistrationError::AlreadyRegistered {
                spec,
                detected_apps,
                ..
            } => {
                if !detected_apps.is_empty() {
                    format!(
                        "{spec} is already in use by another app. Likely holder running: {}. Change your hotkey in Settings or unbind {spec} there.",
                        detected_apps.join(", ")
                    )
                } else {
                    format!(
                        "{spec} is already registered by another application (Windows does not expose which app owns a hotkey). Change your binding in Settings."
                    )
                }
            }
            HotkeyRegistrationError::Win32 { spec, code, detail } => {
                format!("Failed to register {spec} (error {code}): {detail}")
            }
        }
    }
}

pub fn register_hotkey(
    hwnd: HWND,
    id: i32,
    spec: &HotkeySpec,
) -> Result<(), HotkeyRegistrationError> {
    let mut mods = MOD_NOREPEAT;
    if spec.modifiers.alt {
        mods |= MOD_ALT;
    }
    if spec.modifiers.ctrl {
        mods |= MOD_CONTROL;
    }
    if spec.modifiers.shift {
        mods |= MOD_SHIFT;
    }
    if spec.modifiers.win {
        mods |= MOD_WIN;
    }

    match unsafe { RegisterHotKey(Some(hwnd), id, mods, spec.vk) } {
        Ok(()) => Ok(()),
        Err(e) => {
            let code = (e.code().0 as u32) & 0xFFFF;
            if code == ERROR_HOTKEY_ALREADY_REGISTERED.0 {
                Err(HotkeyRegistrationError::AlreadyRegistered {
                    spec: spec.display.clone(),
                    snipping_tool_enabled: is_windows_snipping_prtscr_enabled(),
                    detected_apps: detect_likely_hotkey_conflict_apps(),
                })
            } else {
                Err(HotkeyRegistrationError::Win32 {
                    spec: spec.display.clone(),
                    code,
                    detail: e.to_string(),
                })
            }
        }
    }
}

/// Probes whether a hotkey can currently be registered (register + immediate unregister)
/// without keeping the binding or changing any other app's settings.
pub fn probe_hotkey_availability(spec: &HotkeySpec) -> Result<(), HotkeyRegistrationError> {
    let mut mods = MOD_NOREPEAT;
    if spec.modifiers.alt {
        mods |= MOD_ALT;
    }
    if spec.modifiers.ctrl {
        mods |= MOD_CONTROL;
    }
    if spec.modifiers.shift {
        mods |= MOD_SHIFT;
    }
    if spec.modifiers.win {
        mods |= MOD_WIN;
    }
    const PROBE_ID: i32 = 0x7AEE;
    match unsafe { RegisterHotKey(None, PROBE_ID, mods, spec.vk) } {
        Ok(()) => {
            unsafe {
                let _ = UnregisterHotKey(None, PROBE_ID);
            }
            Ok(())
        }
        Err(e) => {
            let code = (e.code().0 as u32) & 0xFFFF;
            if code == ERROR_HOTKEY_ALREADY_REGISTERED.0 {
                Err(HotkeyRegistrationError::AlreadyRegistered {
                    spec: spec.display.clone(),
                    snipping_tool_enabled: is_windows_snipping_prtscr_enabled(),
                    detected_apps: detect_likely_hotkey_conflict_apps(),
                })
            } else {
                Err(HotkeyRegistrationError::Win32 {
                    spec: spec.display.clone(),
                    code,
                    detail: e.to_string(),
                })
            }
        }
    }
}

pub fn unregister_hotkey(hwnd: HWND, id: i32) {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), id);
    }
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            should_uninit: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Opens the native Windows 11 folder picker dialog (`IFileOpenDialog` + `FOS_PICKFOLDERS`).
pub fn pick_folder_dialog(owner: Option<HWND>, title: &str) -> Option<PathBuf> {
    let _com = ComGuard::init();
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let opts = dlg.GetOptions().ok()?;
        let _ = dlg.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
        let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = dlg.SetTitle(PCWSTR(wide_title.as_ptr()));
        if dlg.Show(owner).is_err() {
            return None;
        }
        let item = dlg.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pwstr.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(pwstr.0 as *const _));
        path
    }
}

/// Returns `true` if a Windows process with `pid` is currently running.
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let alive = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE;
        let _ = CloseHandle(h);
        alive
    }
}

/// Opens a local folder in Windows File Explorer using `ShellExecuteW` (never spawns cmd).
pub fn open_folder_in_explorer(dir: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Could not access folder {}: {e}", dir.display()))?;
    let full = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let wide: Vec<u16> = full.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) > 32 {
        Ok(())
    } else {
        Err(format!("Explorer failed to open {}", dir.display()))
    }
}

/// Opens a file with the user's default program.
pub fn open_file(path: &std::path::Path) -> Result<(), String> {
    let file = windows::core::HSTRING::from(path);
    let res = unsafe { ShellExecuteW(None, w!("open"), &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if (res.0 as isize) > 32 { Ok(()) } else { Err(format!("No program could open {}", path.display())) }
}

/// Whether a process with this PID runs and its program has this file name.
/// Processes whose program lies in this folder or below it.
pub fn processes_in(dir: &std::path::Path) -> Vec<(u32, PathBuf)> {
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    let mut found = Vec::new();
    unsafe {
        let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return found };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(list, &mut entry).is_ok();
        while more {
            if let Some(path) = process_path(entry.th32ProcessID) {
                let (path_text, dir_text) = (path.to_string_lossy().to_lowercase(), dir.to_string_lossy().to_lowercase());
                if path_text.strip_prefix(dir_text.trim_end_matches('\\')).is_some_and(|rest| rest.starts_with('\\')) {
                    found.push((entry.th32ProcessID, path));
                }
            }
            more = Process32NextW(list, &mut entry).is_ok();
        }
        let _ = CloseHandle(list);
    }
    found
}

/// The program a process runs, if it may be asked.
pub fn process_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        ok.then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

/// Asks the windows of a process on this desktop to close, as a click on the X would. Tool windows
/// are left out: the window library of Settings wakes itself through one that Windows counts as
/// visible, and without it Settings would never end.
pub fn ask_to_close(pid: u32) {
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GWL_EXSTYLE, GetWindowLongPtrW, PostMessageW, WM_CLOSE, WS_EX_TOOLWINDOW};
    unsafe extern "system" fn each(hwnd: HWND, pid: LPARAM) -> BOOL {
        let mut owner = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            let tool = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
            if owner == pid.0 as u32 && IsWindowVisible(hwnd).as_bool() && !tool {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(pid as isize));
    }
}

pub fn is_process_named(pid: u32, expected_exe_name: &str) -> bool {
    unsafe {
        let Ok(proc) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let named = QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok()
            && PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]))
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(expected_exe_name));
        let running = named && WaitForSingleObject(proc, 0) != WAIT_OBJECT_0;
        let _ = CloseHandle(proc);
        running
    }
}

/// Asks for explicit user confirmation before overwriting an original screenshot file.
/// Defaults to **No** (`MB_DEFBUTTON2`) so accidental Enter presses preserve the original.
pub fn confirm_overwrite_original_dialog(owner: Option<HWND>, file_name: &str) -> bool {
    let body = format!(
        "Overwrite the original file?\n\n{file_name}\n\nThis permanently replaces the original file. Choose No to keep the original untouched and save an edited copy instead."
    );
    let w_body: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
    let w_title = w!("Overwrite the Original — Stillpoint");
    let ans = unsafe {
        MessageBoxW(
            owner,
            PCWSTR(w_body.as_ptr()),
            w_title,
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        )
    };
    ans == IDYES
}

/// Shell item for `dir`. The shell rejects forward slashes (`E_INVALIDARG`) and relative
/// paths that every other file API accepts, so the path is made absolute and native first.
fn shell_folder_item(dir: &std::path::Path) -> Option<IShellItem> {
    // `absolute` rewrites separators and resolves `.`/`..` without touching the disk.
    let full = std::path::absolute(dir).ok()?;
    let wide: Vec<u16> = full.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }.ok()
}

/// Opens the native Windows 11 Open File dialog supporting common image formats
/// (PNG, JPEG, BMP, GIF, WebP, TIFF).
pub fn pick_open_image_dialog(
    owner: Option<HWND>,
    title: &str,
    initial_dir: Option<&std::path::Path>,
) -> Option<PathBuf> {
    let _com = ComGuard::init();
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let opts = dlg.GetOptions().ok()?;
        let _ = dlg.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
        let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = dlg.SetTitle(PCWSTR(wide_title.as_ptr()));
        let filters = [
            COMDLG_FILTERSPEC {
                pszName: w!("Pictures and Recordings (*.png;*.jpg;*.bmp;*.webp;*.gif;*.tif;*.mp4)"),
                pszSpec: w!("*.png;*.jpg;*.jpeg;*.bmp;*.webp;*.gif;*.tif;*.tiff;*.mp4"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("Recordings (*.mp4)"),
                pszSpec: w!("*.mp4"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("PNG Images (*.png)"),
                pszSpec: w!("*.png"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("JPEG Images (*.jpg;*.jpeg)"),
                pszSpec: w!("*.jpg;*.jpeg"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("BMP Images (*.bmp)"),
                pszSpec: w!("*.bmp"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("WebP & GIF (*.webp;*.gif)"),
                pszSpec: w!("*.webp;*.gif"),
            },
        ];
        let _ = dlg.SetFileTypes(&filters);
        let _ = dlg.SetFileTypeIndex(1);
        if let Some(dir) = initial_dir.filter(|d| d.exists()) {
            if let Some(folder_item) = shell_folder_item(dir) {
                let _ = dlg.SetFolder(&folder_item);
            }
        }
        if dlg.Show(owner).is_err() {
            return None;
        }
        let item = dlg.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pwstr.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(pwstr.0 as *const _));
        path
    }
}

/// Opens the native Windows 11 Save As dialog supporting PNG, JPEG, and BMP.
pub fn pick_save_image_dialog(
    owner: Option<HWND>,
    title: &str,
    default_filename: &str,
    initial_dir: Option<&std::path::Path>,
) -> Option<PathBuf> {
    let filters = [
        COMDLG_FILTERSPEC {
            pszName: w!("PNG Image — Lossless (*.png)"),
            pszSpec: w!("*.png"),
        },
        COMDLG_FILTERSPEC {
            pszName: w!("JPEG Image (*.jpg)"),
            pszSpec: w!("*.jpg;*.jpeg"),
        },
        COMDLG_FILTERSPEC {
            pszName: w!("Bitmap Image (*.bmp)"),
            pszSpec: w!("*.bmp"),
        },
    ];
    pick_save_dialog(owner, title, default_filename, initial_dir, &filters)
}

/// The same for a recording: the kind of file follows from the suggested name.
pub fn pick_save_recording_dialog(
    owner: Option<HWND>,
    title: &str,
    default_filename: &str,
    initial_dir: Option<&std::path::Path>,
) -> Option<PathBuf> {
    let gif = default_filename.to_ascii_lowercase().ends_with(".gif");
    let filters = [if gif {
        COMDLG_FILTERSPEC { pszName: w!("Animated GIF (*.gif)"), pszSpec: w!("*.gif") }
    } else {
        COMDLG_FILTERSPEC { pszName: w!("MP4 Video (*.mp4)"), pszSpec: w!("*.mp4") }
    }];
    pick_save_dialog(owner, title, default_filename, initial_dir, &filters)
}

fn pick_save_dialog(
    owner: Option<HWND>,
    title: &str,
    default_filename: &str,
    initial_dir: Option<&std::path::Path>,
    filters: &[COMDLG_FILTERSPEC],
) -> Option<PathBuf> {
    let _com = ComGuard::init();
    unsafe {
        let dlg: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL).ok()?;
        let opts = dlg.GetOptions().ok()?;
        let _ = dlg.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT);
        let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = dlg.SetTitle(PCWSTR(wide_title.as_ptr()));
        let wide_name: Vec<u16> = default_filename
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = dlg.SetFileName(PCWSTR(wide_name.as_ptr()));
        let _ = dlg.SetFileTypes(filters);
        let ext_lower = std::path::Path::new(default_filename)
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "png".into());
        match ext_lower.as_str() {
            "jpg" | "jpeg" => {
                let _ = dlg.SetFileTypeIndex(2);
                let _ = dlg.SetDefaultExtension(w!("jpg"));
            }
            "mp4" => {
                let _ = dlg.SetFileTypeIndex(1);
                let _ = dlg.SetDefaultExtension(w!("mp4"));
            }
            "gif" => {
                let _ = dlg.SetFileTypeIndex(1);
                let _ = dlg.SetDefaultExtension(w!("gif"));
            }
            "bmp" => {
                let _ = dlg.SetFileTypeIndex(3);
                let _ = dlg.SetDefaultExtension(w!("bmp"));
            }
            _ => {
                let _ = dlg.SetFileTypeIndex(1);
                let _ = dlg.SetDefaultExtension(w!("png"));
            }
        }
        if let Some(dir) = initial_dir.filter(|d| d.exists()) {
            if let Some(folder_item) = shell_folder_item(dir) {
                let _ = dlg.SetFolder(&folder_item);
            }
        }
        if dlg.Show(owner).is_err() {
            return None;
        }
        let item = dlg.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pwstr.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(pwstr.0 as *const _));
        path
    }
}

/// Opens the native Windows 11 Open File dialog filtered to PNG images.
pub fn pick_open_png_dialog(owner: Option<HWND>, title: &str) -> Option<PathBuf> {
    pick_open_image_dialog(owner, title, None)
}

/// Opens the native Windows 11 Save As dialog for PNG images.
pub fn pick_save_png_dialog(
    owner: Option<HWND>,
    title: &str,
    default_filename: &str,
) -> Option<PathBuf> {
    let _com = ComGuard::init();
    unsafe {
        let dlg: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL).ok()?;
        let opts = dlg.GetOptions().ok()?;
        let _ = dlg.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT);
        let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = dlg.SetTitle(PCWSTR(wide_title.as_ptr()));
        let wide_name: Vec<u16> = default_filename
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = dlg.SetFileName(PCWSTR(wide_name.as_ptr()));
        let _ = dlg.SetDefaultExtension(w!("png"));
        let filters = [COMDLG_FILTERSPEC {
            pszName: w!("PNG Image (*.png)"),
            pszSpec: w!("*.png"),
        }];
        let _ = dlg.SetFileTypes(&filters);
        if dlg.Show(owner).is_err() {
            return None;
        }
        let item = dlg.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pwstr.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(pwstr.0 as *const _));
        path
    }
}

/// The desktop interactive programs run on. A process started by a sandbox or a
/// service can sit on another desktop, where its windows and tray icon are never visible.
pub const USER_DESKTOP: &str = r"WinSta0\Default";

/// Window station and desktop of the calling thread, e.g. `WinSta0\Default`.
pub fn current_desktop_name() -> Option<String> {
    fn name(obj: HANDLE) -> Option<String> {
        let mut buf = [0u16; 256];
        unsafe {
            GetUserObjectInformationW(
                obj,
                UOI_NAME,
                Some(buf.as_mut_ptr() as *mut _),
                size_of::<[u16; 256]>() as u32,
                None,
            )
        }
        .ok()?;
        let len = buf.iter().position(|&c| c == 0)?;
        Some(String::from_utf16_lossy(&buf[..len]))
    }
    unsafe {
        let station = name(HANDLE(GetProcessWindowStation().ok()?.0))?;
        let desktop = name(HANDLE(GetThreadDesktop(GetCurrentThreadId()).ok()?.0))?;
        Some(format!(r"{station}\{desktop}"))
    }
}

/// Lets automated tests run a separate copy on a hidden desktop; the value names the copy.
pub const HIDDEN_DESKTOP_TEST_ENV: &str = "STILLPOINT_TEST_HIDDEN_DESKTOP";

/// The name of the test copy this is. Always `None` on the user's desktop.
pub fn hidden_desktop_test() -> Option<String> {
    current_desktop_name().filter(|n| !is_user_desktop(n))?;
    std::env::var(HIDDEN_DESKTOP_TEST_ENV).ok().filter(|t| !t.is_empty())
}

pub fn is_user_desktop(name: &str) -> bool {
    name.eq_ignore_ascii_case(USER_DESKTOP)
}

/// Whether the taskbar currently holds the notification icon `id` owned by `hwnd`.
pub fn is_tray_icon_registered(hwnd: HWND, id: u32) -> bool {
    let ident = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: id,
        ..Default::default()
    };
    unsafe { Shell_NotifyIconGetRect(&ident) }.is_ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowPresence {
    /// A visible window was brought to the front.
    Raised,
    /// A visible window exists but its thread has stopped answering.
    Hung,
    /// The process shows no window.
    None,
}

/// Brings the topmost visible window of process `pid` to the foreground.
pub fn raise_process_window(pid: u32) -> WindowPresence {
    struct Ctx {
        pid: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        let mut owner = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
        if owner == ctx.pid && unsafe { IsWindowVisible(hwnd).as_bool() } {
            ctx.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut ctx = Ctx { pid, found: None };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
        match ctx.found {
            Some(hwnd) if IsHungAppWindow(hwnd).as_bool() => WindowPresence::Hung,
            Some(hwnd) => {
                let _ = SetForegroundWindow(hwnd);
                WindowPresence::Raised
            }
            None => WindowPresence::None,
        }
    }
}

/// Ends process `pid`, but only if it runs an image named `expected_exe_name`. Waits for it.
pub fn terminate_process_named(pid: u32, expected_exe_name: &str) -> bool {
    unsafe {
        let Ok(proc) = OpenProcess(
            PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        ) else {
            return false;
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let named = QueryFullProcessImageNameW(
            proc,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
            && PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]))
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(expected_exe_name));
        let ended = named
            && TerminateProcess(proc, 1).is_ok()
            && WaitForSingleObject(proc, 5000) == WAIT_OBJECT_0;
        let _ = CloseHandle(proc);
        ended
    }
}

/// This process's PID in named session-wide memory, for as long as the value lives. Unlike a
/// window it can be read from any desktop, and unlike a file it cannot go stale.
pub struct PublishedPid {
    map: HANDLE,
}

impl PublishedPid {
    pub fn publish(name: &str) -> Option<Self> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let map = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                size_of::<u32>() as u32,
                PCWSTR(wide.as_ptr()),
            )
            .ok()?;
            let view = MapViewOfFile(map, FILE_MAP_WRITE, 0, 0, size_of::<u32>());
            if view.Value.is_null() {
                let _ = CloseHandle(map);
                return None;
            }
            (view.Value as *mut u32).write_volatile(GetCurrentProcessId());
            let _ = UnmapViewOfFile(view);
            Some(Self { map })
        }
    }

    pub fn read(name: &str) -> Option<u32> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let map = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(wide.as_ptr())).ok()?;
            let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, size_of::<u32>());
            let pid = (!view.Value.is_null()).then(|| {
                let pid = (view.Value as *const u32).read_volatile();
                let _ = UnmapViewOfFile(view);
                pid
            });
            let _ = CloseHandle(map);
            pid.filter(|&p| p != 0)
        }
    }
}

impl Drop for PublishedPid {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.map);
        }
    }
}

/// Asks whether to replace a running instance that does not answer.
pub fn confirm_replace_unresponsive_dialog() -> bool {
    let ans = unsafe {
        MessageBoxW(
            None,
            w!("Stillpoint is running but not responding, or it was started where its window cannot be seen.\n\nRestart it now? Open Image Editor windows are not affected."),
            w!("Stillpoint"),
            MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND,
        )
    };
    ans == IDYES
}

/// Asks what to do with unsaved edits. `Some(true)` = save, `Some(false)` = discard,
/// `None` = keep the editor open.
pub fn confirm_unsaved_edits_dialog(owner: Option<HWND>, question: PCWSTR) -> Option<bool> {
    let ans = unsafe {
        MessageBoxW(
            owner,
            question,
            w!("Unsaved Edits — Stillpoint"),
            MB_YESNOCANCEL | MB_ICONWARNING,
        )
    };
    match ans {
        IDYES => Some(true),
        IDNO => Some(false),
        _ => None,
    }
}

/// Applies Windows 11 dark or light immersive titlebar chrome to `hwnd`.
pub fn apply_window_dark_titlebar(hwnd: HWND, dark: bool) {
    let val: i32 = if dark { 1 } else { 0 };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &val as *const _ as *const _,
            size_of::<i32>() as u32,
        );
    }
}

/// Loads the embedded multi-resolution Stillpoint icon (resource ID 1) at `cx x cy` pixels.
/// Returns `None` if the current module has no embedded icon resource (e.g., `cargo test`).
pub fn load_embedded_app_icon(cx: i32, cy: i32) -> Option<HICON> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let res = LoadImageW(
            Some(hinst.into()),
            PCWSTR(1usize as *const u16),
            IMAGE_ICON,
            cx.max(16),
            cy.max(16),
            LR_DEFAULTCOLOR,
        )
        .ok()?;
        if res.is_invalid() {
            None
        } else {
            Some(HICON(res.0))
        }
    }
}

/// Sets crisp DPI-appropriate `ICON_SMALL` and `ICON_BIG` on `hwnd` from the embedded PE icon
/// resource (ID 1). Returns `(small, big)` handles (caller may destroy them on window teardown).
pub fn apply_embedded_window_icons(hwnd: HWND) -> (Option<HICON>, Option<HICON>) {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let sm_cx = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }.max(16);
    let sm_cy = unsafe { GetSystemMetricsForDpi(SM_CYSMICON, dpi) }.max(16);
    let lg_cx = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) }.max(32);
    let lg_cy = unsafe { GetSystemMetricsForDpi(SM_CYICON, dpi) }.max(32);

    let small = load_embedded_app_icon(sm_cx, sm_cy);
    let big = load_embedded_app_icon(lg_cx, lg_cy);
    unsafe {
        if let Some(h) = small {
            let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(h.0 as isize)));
        }
        if let Some(h) = big {
            let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(h.0 as isize)));
        }
    }
    (small, big)
}

/// Finds the first visible top-level window owned by the current thread.
pub fn find_current_thread_visible_window() -> Option<HWND> {
    struct Ctx {
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        if unsafe { IsWindowVisible(hwnd).as_bool() } {
            ctx.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut ctx = Ctx { found: None };
    unsafe {
        let _ = EnumThreadWindows(
            GetCurrentThreadId(),
            Some(cb),
            LPARAM(&mut ctx as *mut Ctx as isize),
        );
    }
    ctx.found
}

/// Formats the quoted command string stored under
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Stillpoint`.
pub fn format_windows_startup_command(exe_path: &std::path::Path) -> String {
    format!("\"{}\"", exe_path.display())
}

/// Normalizes a Run-key command string to its executable path (stripping outer quotes
/// and optional trailing arguments) for case-insensitive comparison.
pub fn parse_windows_startup_exe(command: &str) -> String {
    let trimmed = command.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return rest[..end].trim().to_string();
        }
    }
    trimmed
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Stillpoint`, if configured.
pub fn get_windows_startup_command() -> Option<String> {
    let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value_name = &windows::core::HSTRING::from(stillpoint_core::version::scoped("Stillpoint"));
    let mut byte_len: u32 = 0;
    let st = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            value_name,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut byte_len),
        )
    };
    if st.is_err() || byte_len < 2 {
        return None;
    }
    let mut buf = vec![0u16; (byte_len as usize / 2) + 1];
    let mut out_len = (buf.len() * 2) as u32;
    let st2 = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            value_name,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut out_len),
        )
    };
    if st2.is_err() {
        return None;
    }
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..nul]).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Returns `true` if `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Stillpoint`
/// is configured (optionally matching `expected_exe` if provided).
pub fn is_windows_startup_enabled(expected_exe: Option<&std::path::Path>) -> bool {
    let Some(cmd) = get_windows_startup_command() else {
        return false;
    };
    match expected_exe {
        Some(expected) => {
            let parsed = parse_windows_startup_exe(&cmd);
            parsed.eq_ignore_ascii_case(&expected.display().to_string())
        }
        None => true,
    }
}

/// Enables or disables optional per-user Windows Startup under
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Stillpoint` (zero elevation required).
pub fn set_windows_startup(exe_path: &std::path::Path, enabled: bool) -> Result<(), String> {
    let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value_name = &windows::core::HSTRING::from(stillpoint_core::version::scoped("Stillpoint"));
    unsafe {
        if enabled {
            let mut hkey = HKEY::default();
            let status = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey,
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            );
            if status.is_err() {
                return Err(format!("Failed opening HKCU Run key: {:?}", status));
            }
            let cmd = format_windows_startup_command(exe_path);
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let set_res = RegSetValueExW(hkey, value_name, None, REG_SZ, Some(bytes));
            let _ = RegCloseKey(hkey);
            if set_res.is_err() {
                return Err(format!("Failed setting Windows Startup value: {:?}", set_res));
            }
            Ok(())
        } else {
            let mut hkey = HKEY::default();
            let open_res = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey,
                None,
                KEY_SET_VALUE,
                &mut hkey,
            );
            if open_res.is_err() {
                // Key does not exist -> already disabled
                return Ok(());
            }
            let del_res = RegDeleteValueW(hkey, value_name);
            let _ = RegCloseKey(hkey);
            // ERROR_FILE_NOT_FOUND (2) means already removed -> treat as success
            if del_res.is_err() && del_res.0 != 2 {
                return Err(format!("Failed removing Windows Startup value: {:?}", del_res));
            }
            Ok(())
        }
    }
}

/// RAII Windows Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
/// Guarantees spawned capture workers can never outlive a crashed tray host.
pub struct KillOnCloseJob {
    handle: HANDLE,
}

// Kernel Job Object handles are process-wide and safe to send across threads.
unsafe impl Send for KillOnCloseJob {}

impl KillOnCloseJob {
    pub fn create() -> Result<Self, String> {
        unsafe {
            let job = CreateJobObjectW(None, None)
                .map_err(|e| format!("CreateJobObjectW failed: {e}"))?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(|e| {
                let _ = CloseHandle(job);
                format!("SetInformationJobObject failed: {e}")
            })?;
            Ok(Self { handle: job })
        }
    }

    pub fn assign_process_raw(&self, process_handle: isize) -> Result<(), String> {
        unsafe {
            AssignProcessToJobObject(self.handle, HANDLE(process_handle as *mut _))
                .map_err(|e| format!("AssignProcessToJobObject failed: {e}"))
        }
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// For self-tests: runs `f` on a thread of its own on an invisible desktop of its own. Its windows
/// are never seen, and the user's real keyboard and mouse cannot reach them.
pub fn on_private_desktop<T: Send>(f: impl FnOnce() -> T + Send) -> Result<T, String> {
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, DESKTOP_CONTROL_FLAGS, SetThreadDesktop};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!("StillpointSelfTest{}-{}\0", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let wide: Vec<u16> = name.encode_utf16().collect();
    let run = || unsafe {
        const GENERIC_ALL: u32 = 0x1000_0000;
        let desktop = CreateDesktopW(PCWSTR(wide.as_ptr()), None, None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL, None)
            .map_err(|e| format!("CreateDesktopW: {e}"))?;
        // Never go on where the user could see it.
        SetThreadDesktop(desktop).map_err(|e| format!("SetThreadDesktop: {e}"))?;
        let result = f();
        let _ = CloseDesktop(desktop); // in use until the thread ends; Windows then removes it
        Ok(result)
    };
    std::thread::scope(|s| s.spawn(run).join()).unwrap_or_else(|p| std::panic::resume_unwind(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_conflict_allowlist_identifies_known_screenshot_apps_only() {
        assert_eq!(
            match_known_hotkey_holder("greenshot.exe"),
            Some(("Greenshot", true))
        );
        assert_eq!(
            match_known_hotkey_holder("aquashot.exe"),
            Some(("Aquashot", true))
        );
        assert_eq!(
            match_known_hotkey_holder("snagitcapture.exe"),
            Some(("Snagit", true))
        );
        assert_eq!(
            match_known_hotkey_holder("snippingtool.exe"),
            Some(("Windows Snipping Tool", true))
        );
        // Arbitrary user apps must never be matched/reported
        assert_eq!(match_known_hotkey_holder("notepad.exe"), None);
        assert_eq!(match_known_hotkey_holder("chrome.exe"), None);
    }

    /// Regression: `C:/...` made the shell return `E_INVALIDARG`, so the Save and Open
    /// dialogs ignored the configured folder.
    #[test]
    fn dialog_folder_accepts_forward_slashes() {
        let _com = ComGuard::init();
        let dir = std::env::temp_dir();
        let forward = dir.to_string_lossy().replace('\\', "/");
        assert!(forward.contains('/'));
        assert!(shell_folder_item(&dir).is_some());
        assert!(shell_folder_item(std::path::Path::new(&forward)).is_some());
        assert!(shell_folder_item(&dir.join("stillpoint-no-such-folder")).is_none());
    }

    #[test]
    fn published_pid_is_readable_until_dropped() {
        let name = format!("Local\\Stillpoint.Test.Pid.{}", std::process::id());
        assert_eq!(PublishedPid::read(&name), None);
        let published = PublishedPid::publish(&name).unwrap();
        assert_eq!(PublishedPid::read(&name), Some(std::process::id()));
        drop(published);
        assert_eq!(PublishedPid::read(&name), None);
    }

    #[test]
    fn terminate_requires_the_expected_image_name() {
        let mut child = std::process::Command::new("ping.exe")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(!terminate_process_named(child.id(), "stillpoint.exe"));
        assert!(child.try_wait().unwrap().is_none(), "ended the wrong process");
        assert!(terminate_process_named(child.id(), "PING.EXE"));
        let _ = child.wait();
    }

    #[test]
    fn only_the_default_desktop_counts_as_the_users() {
        assert!(is_user_desktop("winsta0\\default"));
        assert!(!is_user_desktop("WinSta0\\exebox-ABC"));
        assert!(!is_user_desktop("Service-0x0-3e7$\\Default"));
        assert!(current_desktop_name().is_some_and(|n| n.contains('\\')));
    }

    #[test]
    fn windows_startup_command_formatting_and_parsing_roundtrip() {
        let p = std::path::Path::new(r"C:\Users\Alice\AppData\Local\Programs\Stillpoint\stillpoint.exe");
        let cmd = format_windows_startup_command(p);
        assert_eq!(
            cmd,
            r#""C:\Users\Alice\AppData\Local\Programs\Stillpoint\stillpoint.exe""#
        );
        assert_eq!(
            parse_windows_startup_exe(&cmd),
            r"C:\Users\Alice\AppData\Local\Programs\Stillpoint\stillpoint.exe"
        );
        assert_eq!(
            parse_windows_startup_exe(r#""C:\Path With Spaces\stillpoint.exe" --portable"#),
            r"C:\Path With Spaces\stillpoint.exe"
        );
        assert_eq!(
            parse_windows_startup_exe(r"C:\Stillpoint\stillpoint.exe --portable"),
            r"C:\Stillpoint\stillpoint.exe"
        );
    }
}
