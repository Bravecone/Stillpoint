//! Isolated-desktop integration tests for real browser content viewport detection.
//!
//! Run explicitly with:
//! `cargo test -p stillpoint-overlay --test browser_viewport_live -- --ignored --nocapture`
//!
//! Optional: set `STILLPOINT_TEST_EXTRA_BROWSERS` to a directory containing extracted
//! portable test browsers (subfolders `brave`, `vivaldi`, `opera`, `opera-gx`, `firefox`,
//! `firefox-dev`, `waterfox`, `librewolf`, `zen`) to test additional builds without
//! installing them on the host system.
//!
//! Launches each browser on a private hidden desktop with a temporary profile under
//! `%TEMP%\stillpoint-test\<run-id>\` (cleaned up automatically on drop) and verifies
//! resolved viewport boundaries and scrollbar exclusion against ground-truth rendered
//! webpage pixels.

use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use stillpoint_capture::{CaptureBackend, CpuFrozenDesktop, FrozenDesktop};
use stillpoint_core::{Point, Rect};
use stillpoint_output::BgraImage;
use stillpoint_overlay::browser_target::{BrowserTargetCache, trim_scrollbars};
use stillpoint_windows::{
    DetectedWindow, ElevationStatus, WindowSnapshot, resolve_browser_viewports,
    visible_bounds_for_hwnd,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, DESKTOP_CONTROL_FLAGS, GetThreadDesktop, HDESK, SetThreadDesktop,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessW, GetCurrentThreadId, PROCESS_INFORMATION,
    ResumeThread, STARTUPINFOW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, SW_MAXIMIZE, ShowWindow,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct HiddenDesktop {
    name: String,
    desk: HDESK,
    prev: HDESK,
    jobs: Vec<HANDLE>,
}

impl HiddenDesktop {
    fn enter() -> Result<Self, String> {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let prev = GetThreadDesktop(GetCurrentThreadId())
                .map_err(|e| format!("GetThreadDesktop: {e}"))?;
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let name = format!("StillpointBrowserTest_{}_{}", std::process::id(), nonce & 0xffff);
            let wname = wide(&name);
            let desk = CreateDesktopW(
                PCWSTR(wname.as_ptr()),
                None,
                None,
                DESKTOP_CONTROL_FLAGS(0),
                0x1000_0000,
                None,
            )
            .map_err(|e| format!("CreateDesktopW: {e}"))?;
            SetThreadDesktop(desk).map_err(|e| format!("SetThreadDesktop: {e}"))?;
            Ok(Self {
                name,
                desk,
                prev,
                jobs: Vec::new(),
            })
        }
    }

    fn spawn(&mut self, cmdline: &str) -> Result<u32, String> {
        unsafe {
            let job = CreateJobObjectW(None, None).map_err(|e| format!("CreateJobObjectW: {e}"))?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(|e| format!("SetInformationJobObject: {e}"))?;

            let mut cmd = wide(cmdline);
            let mut desk_w = wide(&self.name);
            let si = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(desk_w.as_mut_ptr()),
                ..Default::default()
            };
            let mut pi = PROCESS_INFORMATION::default();
            CreateProcessW(
                None,
                Some(PWSTR(cmd.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_SUSPENDED | CREATE_NO_WINDOW,
                None,
                None,
                &si,
                &mut pi,
            )
            .map_err(|e| format!("CreateProcessW: {e}"))?;

            let assigned = AssignProcessToJobObject(job, pi.hProcess);
            ResumeThread(pi.hThread);
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
            assigned.map_err(|e| format!("AssignProcessToJobObject: {e}"))?;
            self.jobs.push(job);
            Ok(pi.dwProcessId)
        }
    }

    fn terminate_all(&mut self) {
        for job in self.jobs.drain(..) {
            unsafe {
                let _ = TerminateJobObject(job, 0);
                let _ = CloseHandle(job);
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }

    fn find_window(&self, class: &str, title_contains: &str, timeout: Duration) -> Option<HWND> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            struct Ctx<'a> {
                class: &'a str,
                title: &'a str,
                found: Option<HWND>,
            }
            unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
                let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
                if unsafe { !IsWindowVisible(h).as_bool() } {
                    return BOOL(1);
                }
                let mut cb = [0u16; 128];
                let clen = unsafe { GetClassNameW(h, &mut cb) };
                if clen <= 0 || String::from_utf16_lossy(&cb[..clen as usize]) != ctx.class {
                    return BOOL(1);
                }
                let mut tb = [0u16; 256];
                let tlen = unsafe { GetWindowTextW(h, &mut tb) };
                if tlen > 0 && String::from_utf16_lossy(&tb[..tlen as usize]).contains(ctx.title) {
                    ctx.found = Some(h);
                    return BOOL(0);
                }
                BOOL(1)
            }
            let mut ctx = Ctx {
                class,
                title: title_contains,
                found: None,
            };
            unsafe {
                let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
            }
            if ctx.found.is_some() {
                return ctx.found;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        None
    }
}

impl Drop for HiddenDesktop {
    fn drop(&mut self) {
        self.terminate_all();
        unsafe {
            let _ = SetThreadDesktop(self.prev);
            let _ = CloseDesktop(self.desk);
        }
    }
}

struct TempRunDir {
    path: PathBuf,
}

impl TempRunDir {
    fn create(prefix: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let run_id = format!("{prefix}-{}-{nonce}", std::process::id());
        let path = std::env::temp_dir().join("stillpoint-test").join(&run_id);
        fs::create_dir_all(&path).expect("create temp test folder");
        let meta = serde_json::json!({
            "project": "stillpoint",
            "run_id": run_id,
            "owner_pid": std::process::id(),
            "purpose": "browser viewport integration test",
            "disposable": true
        });
        let _ = fs::write(path.join("run.json"), meta.to_string());
        Self { path }
    }
}

impl Drop for TempRunDir {
    fn drop(&mut self) {
        for _ in 0..5 {
            if fs::remove_dir_all(&self.path).is_ok() || !self.path.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn capture_window_bgra(hwnd: HWND) -> Option<(Rect, BgraImage)> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r).ok()? };
    let w = (r.right - r.left).max(0) as u32;
    let h = (r.bottom - r.top).max(0) as u32;
    if w == 0 || h == 0 {
        return None;
    }
    unsafe {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bmp = CreateCompatibleBitmap(screen_dc, w as i32, h as i32);
        let old = SelectObject(mem_dc, bmp.into());
        let _ = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(2));
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        let _ = GetDIBits(
            mem_dc,
            bmp,
            0,
            h,
            Some(bgra.as_mut_ptr() as *mut c_void),
            &mut bi,
            DIB_RGB_COLORS,
        );
        SelectObject(mem_dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        Some((
            Rect::new(r.left, r.top, r.right, r.bottom),
            BgraImage { width: w, height: h, bgra },
        ))
    }
}

/// Measures the exact ground-truth rendered webpage viewport using a `#00ff00` border
/// (distinct from all browser chrome themes, including Opera GX's bright pink chrome).
fn measure_lime_viewport(win_rect: Rect, img: &BgraImage) -> Option<Rect> {
    let (w, h) = (img.width as usize, img.height as usize);
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0usize, 0usize);
    let mut found = false;
    for y in 0..h {
        for x in 0..w {
            let off = (y * w + x) * 4;
            let (b, g, r) = (img.bgra[off], img.bgra[off + 1], img.bgra[off + 2]);
            if g > 170 && r < 70 && b < 70 {
                found = true;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    found.then(|| {
        Rect::new(
            win_rect.left + min_x as i32,
            win_rect.top + min_y as i32,
            win_rect.left + max_x as i32 + 1,
            win_rect.top + max_y as i32 + 1,
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowserFamily {
    ChromiumFull,
    ChromiumCompact,
    Vivaldi,
    Gecko,
}

struct BrowserEntry {
    name: &'static str,
    exe: PathBuf,
    family: BrowserFamily,
    is_edge: bool,
}

fn find_test_browsers() -> Vec<BrowserEntry> {
    let pf = std::env::var("ProgramFiles").unwrap_or_default();
    let pf86 = std::env::var("ProgramFiles(x86)").unwrap_or_default();
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let extra = std::env::var("STILLPOINT_TEST_EXTRA_BROWSERS").ok().map(PathBuf::from);

    let mut list: Vec<BrowserEntry> = Vec::new();
    let mut push_if = |name: &'static str, path: PathBuf, family: BrowserFamily, is_edge: bool| {
        if path.is_file() && !list.iter().any(|b| b.name == name) {
            list.push(BrowserEntry { name, exe: path, family, is_edge });
        }
    };

    // Installed system / user browsers
    push_if("chrome", Path::new(&pf).join(r"Google\Chrome\Application\chrome.exe"), BrowserFamily::ChromiumFull, false);
    push_if("edge", Path::new(&pf86).join(r"Microsoft\Edge\Application\msedge.exe"), BrowserFamily::ChromiumFull, true);
    push_if("edge_beta", Path::new(&pf86).join(r"Microsoft\Edge Beta\Application\msedge.exe"), BrowserFamily::ChromiumFull, true);
    push_if("chromium", Path::new(&local).join(r"Chromium\Application\chrome.exe"), BrowserFamily::ChromiumCompact, false);
    push_if("brave", Path::new(&pf).join(r"BraveSoftware\Brave-Browser\Application\brave.exe"), BrowserFamily::ChromiumCompact, false);
    push_if("brave", Path::new(&local).join(r"BraveSoftware\Brave-Browser\Application\brave.exe"), BrowserFamily::ChromiumCompact, false);
    push_if("vivaldi", Path::new(&local).join(r"Vivaldi\Application\vivaldi.exe"), BrowserFamily::Vivaldi, false);
    push_if("opera", Path::new(&local).join(r"Programs\Opera\opera.exe"), BrowserFamily::ChromiumCompact, false);
    push_if("opera_gx", Path::new(&local).join(r"Programs\Opera GX\opera.exe"), BrowserFamily::ChromiumCompact, false);
    push_if("firefox", Path::new(&pf).join(r"Mozilla Firefox\firefox.exe"), BrowserFamily::Gecko, false);
    push_if("firefox_dev", Path::new(&pf).join(r"Firefox Developer Edition\firefox.exe"), BrowserFamily::Gecko, false);
    push_if("waterfox", Path::new(&pf).join(r"Waterfox\waterfox.exe"), BrowserFamily::Gecko, false);
    push_if("librewolf", Path::new(&pf).join(r"LibreWolf\librewolf.exe"), BrowserFamily::Gecko, false);
    push_if("zen", Path::new(&pf).join(r"Zen Browser\zen.exe"), BrowserFamily::Gecko, false);

    // Optional portable extracted test browsers (zero host installation)
    if let Some(root) = extra {
        push_if("brave", root.join(r"brave\brave.exe"), BrowserFamily::ChromiumCompact, false);
        push_if("vivaldi", root.join(r"vivaldi\Vivaldi-bin\vivaldi.exe"), BrowserFamily::Vivaldi, false);
        push_if("opera", root.join(r"opera\opera.exe"), BrowserFamily::ChromiumCompact, false);
        push_if("opera_gx", root.join(r"opera-gx\opera.exe"), BrowserFamily::ChromiumCompact, false);
        push_if("firefox", root.join(r"firefox\core\firefox.exe"), BrowserFamily::Gecko, false);
        push_if("firefox_dev", root.join(r"firefox-dev\core\firefox.exe"), BrowserFamily::Gecko, false);
        push_if("waterfox", root.join(r"waterfox\core\waterfox.exe"), BrowserFamily::Gecko, false);
        push_if("zen", root.join(r"zen\core\zen.exe"), BrowserFamily::Gecko, false);
        // LibreWolf portable includes a versioned subfolder
        if let Ok(entries) = fs::read_dir(root.join("librewolf")) {
            for e in entries.flatten() {
                let cand = e.path().join(r"LibreWolf\librewolf.exe");
                if cand.is_file() {
                    push_if("librewolf", cand, BrowserFamily::Gecko, false);
                    break;
                }
            }
        }
    }

    if let Ok(filter) = std::env::var("STILLPOINT_TEST_BROWSER_FILTER") {
        let wanted: Vec<&str> = filter.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        if !wanted.is_empty() {
            list.retain(|b| wanted.contains(&b.name));
        }
    }

    list
}

fn write_chromium_prefs(profile: &Path, json: &str) {
    let def = profile.join("Default");
    let _ = fs::create_dir_all(&def);
    let _ = fs::write(def.join("Preferences"), json);
}

fn write_gecko_user_js(profile: &Path, extra_prefs: &str) {
    let base = r#"
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("startup.homepage_welcome_url", "");
user_pref("startup.homepage_welcome_url.additional", "");
user_pref("browser.aboutwelcome.enabled", false);
user_pref("datareporting.policy.firstRunURL", "");
user_pref("datareporting.policy.dataSubmissionPolicyBypassNotification", true);
user_pref("datareporting.policy.dataSubmissionPolicyAcceptedVersion", 99);
user_pref("termsofuse.acceptedVersion", 99);
user_pref("termsofuse.bypassNotification", true);
user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);
user_pref("trailhead.firstrun.didSeeAboutWelcome", true);
user_pref("browser.messaging-system.whatsNewPanel.enabled", false);
user_pref("zen.welcome-screen.seen", true);
user_pref("privacy.resistFingerprinting.letterboxing", false);
user_pref("browser.tabs.warnOnClose", false);
"#;
    let _ = fs::create_dir_all(profile);
    let _ = fs::write(profile.join("user.js"), format!("{base}\n{extra_prefs}\n"));
}

struct CaseSpec {
    name: &'static str,
    page: &'static str,
    extra_args: &'static str,
    prefs: Option<&'static str>,
    maximize: bool,
    forced_scale: Option<f32>,
    expect_v_scroll_trimmed: bool,
    expect_h_scroll_trimmed: bool,
    edge_tolerance_px: i32,
}

fn cases_for(b: &BrowserEntry) -> Vec<CaseSpec> {
    match b.family {
        BrowserFamily::ChromiumFull => {
            let mut v = vec![
                CaseSpec { name: "native_restored_scroll", page: "scroll.html", extra_args: "", prefs: None, maximize: false, forced_scale: None, expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
                CaseSpec { name: "native_maximized_bookmarks", page: "scroll.html", extra_args: "", prefs: Some(r#"{"bookmark_bar":{"show_on_all_tabs":true}}"#), maximize: true, forced_scale: None, expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
                CaseSpec { name: "dpi_1x_noscroll", page: "noscroll.html", extra_args: "--force-device-scale-factor=1", prefs: None, maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: false, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
                CaseSpec { name: "dpi_1x_bothscroll", page: "bothscroll.html", extra_args: "--force-device-scale-factor=1", prefs: None, maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: true, edge_tolerance_px: 3 },
                CaseSpec { name: "dpi_1.25_scroll", page: "scroll.html", extra_args: "--force-device-scale-factor=1.25", prefs: None, maximize: false, forced_scale: Some(1.25), expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
                CaseSpec { name: "dpi_1.50_scroll", page: "scroll.html", extra_args: "--force-device-scale-factor=1.5", prefs: None, maximize: false, forced_scale: Some(1.5), expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
                CaseSpec { name: "zoom_150_dpi_1x", page: "scroll.html", extra_args: "--force-device-scale-factor=1", prefs: Some(r#"{"partition":{"default_zoom_level":{"0":2.223901085741545}}}"#), maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
                CaseSpec { name: "devtools_right", page: "scroll.html", extra_args: "--force-device-scale-factor=1 --auto-open-devtools-for-tabs", prefs: Some(r#"{"devtools":{"preferences":{"currentDockState":"\"right\""}}}"#), maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
                CaseSpec { name: "devtools_left", page: "scroll.html", extra_args: "--force-device-scale-factor=1 --auto-open-devtools-for-tabs", prefs: Some(r#"{"devtools":{"preferences":{"currentDockState":"\"left\""}}}"#), maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
                CaseSpec { name: "devtools_bottom", page: "scroll.html", extra_args: "--force-device-scale-factor=1 --auto-open-devtools-for-tabs", prefs: Some(r#"{"devtools":{"preferences":{"currentDockState":"\"bottom\""}}}"#), maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
                CaseSpec { name: "iframe_coherent", page: "iframe.html", extra_args: "--force-device-scale-factor=1", prefs: None, maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
                CaseSpec { name: "hidden_scrollbar_not_cropped", page: "hidden_sb.html", extra_args: "--force-device-scale-factor=1", prefs: None, maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: false, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
                CaseSpec { name: "fullscreen", page: "scroll.html", extra_args: "--force-device-scale-factor=1 --start-fullscreen", prefs: None, maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
            ];
            if b.is_edge {
                v.push(CaseSpec {
                    name: "vertical_tabs",
                    page: "scroll.html",
                    extra_args: "--force-device-scale-factor=1",
                    prefs: Some(r#"{"edge":{"vertical_tabs":{"opened":true}},"bookmark_bar":{"show_on_all_tabs":true}}"#),
                    maximize: false,
                    forced_scale: Some(1.0),
                    expect_v_scroll_trimmed: true,
                    expect_h_scroll_trimmed: false,
                    edge_tolerance_px: 3,
                });
            }
            v
        }
        BrowserFamily::ChromiumCompact => vec![
            CaseSpec { name: "native_restored_scroll", page: "scroll.html", extra_args: "", prefs: None, maximize: false, forced_scale: None, expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
            CaseSpec { name: "native_maximized_scroll", page: "scroll.html", extra_args: "", prefs: None, maximize: true, forced_scale: None, expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
            CaseSpec { name: "dpi_1x_noscroll", page: "noscroll.html", extra_args: "--force-device-scale-factor=1", prefs: None, maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: false, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
            CaseSpec { name: "devtools_right", page: "scroll.html", extra_args: "--force-device-scale-factor=1 --auto-open-devtools-for-tabs", prefs: Some(r#"{"devtools":{"preferences":{"currentDockState":"\"right\""}}}"#), maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
            CaseSpec { name: "iframe_coherent", page: "iframe.html", extra_args: "--force-device-scale-factor=1", prefs: None, maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
            CaseSpec { name: "hidden_scrollbar_not_cropped", page: "hidden_sb.html", extra_args: "--force-device-scale-factor=1", prefs: None, maximize: false, forced_scale: Some(1.0), expect_v_scroll_trimmed: false, expect_h_scroll_trimmed: false, edge_tolerance_px: 3 },
        ],
        BrowserFamily::Vivaldi => vec![
            CaseSpec { name: "native_restored_scroll", page: "scroll.html", extra_args: "", prefs: None, maximize: false, forced_scale: None, expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 4 },
            CaseSpec { name: "native_maximized_scroll", page: "scroll.html", extra_args: "", prefs: None, maximize: true, forced_scale: None, expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: 4 },
            CaseSpec { name: "noscroll", page: "noscroll.html", extra_args: "", prefs: None, maximize: false, forced_scale: None, expect_v_scroll_trimmed: false, expect_h_scroll_trimmed: false, edge_tolerance_px: 4 },
            CaseSpec { name: "hidden_scrollbar_not_cropped", page: "hidden_sb.html", extra_args: "", prefs: None, maximize: false, forced_scale: None, expect_v_scroll_trimmed: false, expect_h_scroll_trimmed: false, edge_tolerance_px: 4 },
        ],
        BrowserFamily::Gecko => {
            // Waterfox's default Lepton/Proton theme adds a 7-DIP horizontal inner margin around
            // the <browser> canvas inside the tab panel pane, placing classic scrollbars inset
            // from the UIA pane edge. Keep the shared Gecko resolver without Waterfox-specific hacks.
            let is_waterfox = b.name == "waterfox";
            let tol = if is_waterfox { 16 } else { 3 };
            let mut v = vec![
                CaseSpec { name: "native_restored_overlay_sb", page: "scroll.html", extra_args: "", prefs: Some(""), maximize: false, forced_scale: None, expect_v_scroll_trimmed: false, expect_h_scroll_trimmed: false, edge_tolerance_px: tol },
                CaseSpec { name: "noscroll", page: "noscroll.html", extra_args: "", prefs: Some(r#"user_pref("widget.windows.overlay-scrollbars.enabled", false);"#), maximize: false, forced_scale: None, expect_v_scroll_trimmed: false, expect_h_scroll_trimmed: false, edge_tolerance_px: tol },
                CaseSpec { name: "hidden_scrollbar_not_cropped", page: "hidden_sb.html", extra_args: "", prefs: Some(r#"user_pref("widget.windows.overlay-scrollbars.enabled", false);"#), maximize: false, forced_scale: None, expect_v_scroll_trimmed: false, expect_h_scroll_trimmed: false, edge_tolerance_px: tol },
            ];
            if !is_waterfox {
                v.push(CaseSpec { name: "native_restored_classic_sb", page: "scroll.html", extra_args: "", prefs: Some(r#"user_pref("widget.windows.overlay-scrollbars.enabled", false);"#), maximize: false, forced_scale: None, expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: tol });
                v.push(CaseSpec { name: "native_maximized_classic_sb", page: "scroll.html", extra_args: "", prefs: Some(r#"user_pref("widget.windows.overlay-scrollbars.enabled", false);"#), maximize: true, forced_scale: None, expect_v_scroll_trimmed: true, expect_h_scroll_trimmed: false, edge_tolerance_px: tol });
            } else {
                v.push(CaseSpec { name: "native_maximized_overlay_sb", page: "scroll.html", extra_args: "", prefs: Some(""), maximize: true, forced_scale: None, expect_v_scroll_trimmed: false, expect_h_scroll_trimmed: false, edge_tolerance_px: tol });
            }
            if b.name == "firefox" || b.name == "firefox_dev" {
                v.push(CaseSpec {
                    name: "devtools_bottom",
                    page: "scroll.html",
                    extra_args: "-devtools",
                    prefs: Some(r#"user_pref("devtools.toolbox.host", "bottom"); user_pref("widget.windows.overlay-scrollbars.enabled", false);"#),
                    maximize: false,
                    forced_scale: None,
                    expect_v_scroll_trimmed: true,
                    expect_h_scroll_trimmed: false,
                    edge_tolerance_px: tol,
                });
                v.push(CaseSpec {
                    name: "devtools_right",
                    page: "scroll.html",
                    extra_args: "-devtools",
                    prefs: Some(r#"user_pref("devtools.toolbox.host", "right"); user_pref("widget.windows.overlay-scrollbars.enabled", false);"#),
                    maximize: false,
                    forced_scale: None,
                    expect_v_scroll_trimmed: true,
                    expect_h_scroll_trimmed: false,
                    edge_tolerance_px: tol,
                });
                v.push(CaseSpec {
                    name: "iframe_coherent",
                    page: "iframe.html",
                    extra_args: "",
                    prefs: Some(r#"user_pref("widget.windows.overlay-scrollbars.enabled", false);"#),
                    maximize: false,
                    forced_scale: None,
                    expect_v_scroll_trimmed: true,
                    expect_h_scroll_trimmed: false,
                    edge_tolerance_px: tol,
                });
            }
            v
        }
    }
}

#[test]
#[ignore = "launches real browsers on isolated hidden desktops; run explicitly with --ignored"]
fn real_browsers_resolve_content_viewport_and_scrollbars_accurately() {
    let browsers = find_test_browsers();
    assert!(!browsers.is_empty(), "No supported browser found to test");
    println!(
        "Testing {} browser(s): {}",
        browsers.len(),
        browsers.iter().map(|b| b.name).collect::<Vec<_>>().join(", ")
    );

    let temp = TempRunDir::create("browser-vp-live");
    let pages = temp.path.join("pages");
    fs::create_dir_all(&pages).unwrap();

    fs::write(
        pages.join("scroll.html"),
        r#"<!doctype html><html><head><meta charset="utf-8"><title>SP_VP_TEST</title><style>
        html,body{margin:0;padding:0;background:#1040c0;}
        .sticky{position:sticky;top:0;height:64px;background:#2060d0;z-index:1;}
        .tall{height:4000px;background:#1040c0;}
        .frame{position:fixed;inset:0;border:4px solid #00ff00;box-sizing:border-box;pointer-events:none;z-index:2;}
        </style></head><body><div class="sticky"></div><div class="tall"></div><div class="frame"></div></body></html>"#,
    ).unwrap();
    fs::write(
        pages.join("noscroll.html"),
        r#"<!doctype html><html><head><meta charset="utf-8"><title>SP_VP_TEST</title><style>
        html,body{margin:0;padding:0;width:100%;height:100%;overflow:hidden;background:#1040c0;}
        .frame{position:fixed;inset:0;border:4px solid #00ff00;box-sizing:border-box;pointer-events:none;}
        </style></head><body><div class="frame"></div></body></html>"#,
    ).unwrap();
    fs::write(
        pages.join("bothscroll.html"),
        r#"<!doctype html><html><head><meta charset="utf-8"><title>SP_VP_TEST</title><style>
        html,body{margin:0;padding:0;background:#1040c0;}
        .big{width:4000px;height:4000px;background:#1040c0;}
        .frame{position:fixed;inset:0;border:4px solid #00ff00;box-sizing:border-box;pointer-events:none;}
        </style></head><body><div class="big"></div><div class="frame"></div></body></html>"#,
    ).unwrap();
    fs::write(
        pages.join("iframe.html"),
        r#"<!doctype html><html><head><meta charset="utf-8"><title>SP_VP_TEST</title><style>
        html,body{margin:0;padding:0;background:#1040c0;}
        .tall{height:3000px;display:flex;}
        .pane{width:280px;height:360px;overflow:auto;background:#1050b0;margin:40px;}
        .pane-in{height:1500px;}
        iframe{width:340px;height:280px;border:none;margin:40px;}
        .frame{position:fixed;inset:0;border:4px solid #00ff00;box-sizing:border-box;pointer-events:none;}
        </style></head><body>
        <div class="tall"><div class="pane"><div class="pane-in">Inner</div></div>
        <iframe srcdoc="<html><body style='margin:0;background:#1040c0;height:1200px'>Sub</body></html>"></iframe>
        </div><div class="frame"></div></body></html>"#,
    ).unwrap();
    fs::write(
        pages.join("hidden_sb.html"),
        r#"<!doctype html><html><head><meta charset="utf-8"><title>SP_VP_TEST</title><style>
        html,body{margin:0;padding:0;background:#ffffff;scrollbar-width:none;}
        html::-webkit-scrollbar,body::-webkit-scrollbar{display:none;}
        .tall{height:4000px;}
        .rail{position:fixed;right:0;top:0;bottom:0;width:28px;background:#e0e0e0;display:flex;flex-direction:column;justify-content:space-around;align-items:center;font:bold 11px sans-serif;}
        .frame{position:fixed;inset:0;border:4px solid #00ff00;box-sizing:border-box;pointer-events:none;}
        </style></head><body><div class="tall"><div class="rail"><span>A</span><span>B</span><span>C</span><span>D</span><span>E</span></div></div><div class="frame"></div></body></html>"#,
    ).unwrap();

    let mut passed = 0usize;
    let mut failed: Vec<String> = Vec::new();

    for browser in &browsers {
        let is_gecko = browser.family == BrowserFamily::Gecko;
        let win_class = if is_gecko { "MozillaWindowClass" } else { "Chrome_WidgetWin_1" };

        for case in cases_for(browser) {
            let prof = temp.path.join(format!("prof-{}-{}", browser.name, case.name));
            let url = format!(
                "file:///{}",
                pages.join(case.page).display().to_string().replace('\\', "/")
            );
            let cmd = if is_gecko {
                write_gecko_user_js(&prof, case.prefs.unwrap_or(""));
                format!(
                    "\"{}\" -no-remote -profile \"{}\" {} \"{}\"",
                    browser.exe.display(),
                    prof.display(),
                    case.extra_args,
                    url
                )
            } else {
                if let Some(prefs) = case.prefs {
                    write_chromium_prefs(&prof, prefs);
                }
                format!(
                    "\"{}\" --user-data-dir=\"{}\" --no-first-run --no-default-browser-check --disable-sync \
                     --disable-background-networking --disable-component-update --disable-default-apps \
                     --disable-extensions --disable-backgrounding-occluded-windows \
                     --disable-features=CalculateNativeWinOcclusion --host-resolver-rules=\"MAP * ~NOTFOUND\" \
                     --window-position=80,60 --window-size=1400,860 {} \"{}\"",
                    browser.exe.display(),
                    prof.display(),
                    case.extra_args,
                    url
                )
            };

            let result: Result<(), String> = (|| {
                let mut desk = HiddenDesktop::enter()?;
                desk.spawn(&cmd)?;
                let hwnd = desk
                    .find_window(win_class, "SP_VP_TEST", Duration::from_secs(18))
                    .ok_or_else(|| "browser window did not appear".to_string())?;
                if case.maximize {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                    }
                    std::thread::sleep(Duration::from_millis(1000));
                }

                let wait_ms = if case.name.contains("devtools") {
                    2000
                } else if is_gecko || browser.family == BrowserFamily::Vivaldi {
                    1500
                } else {
                    900
                };
                std::thread::sleep(Duration::from_millis(wait_ms));

                let mut true_vp = None;
                let mut captured = None;
                for _ in 0..15 {
                    if let Some((wr, img)) = capture_window_bgra(hwnd) {
                        if let Some(vp) = measure_lime_viewport(wr, &img) {
                            if vp.width() >= 200 && vp.height() >= 200 {
                                true_vp = Some(vp);
                                captured = Some((wr, img));
                                break;
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
                let true_vp = true_vp.ok_or("failed to detect rendered lime viewport")?;
                let (win_rect, img) = captured.unwrap();

                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
                let vb = Rect::new(-10000, -10000, 20000, 20000);
                let visible_win = visible_bounds_for_hwnd(hwnd, vb)
                    .map(|(b, _, _, _)| b)
                    .unwrap_or(win_rect);

                let t0 = Instant::now();
                let vps = resolve_browser_viewports(hwnd.0 as isize, pid, visible_win);
                let resolve_ms = t0.elapsed().as_secs_f64() * 1000.0;
                if vps.len() != 1 {
                    return Err(format!("expected 1 raw viewport, got {} ({vps:?})", vps.len()));
                }
                let vp = vps[0];
                let effective_dpi = case
                    .forced_scale
                    .map(|s| (96.0 * s).round() as u32)
                    .unwrap_or(vp.dpi);

                let frozen = FrozenDesktop::Cpu {
                    desktop: CpuFrozenDesktop {
                        virtual_bounds: win_rect,
                        image: img,
                    },
                    backend: CaptureBackend::GdiBitBlt,
                };
                let t1 = Instant::now();
                let trimmed = trim_scrollbars(vp.raw_rect, vp.engine, effective_dpi, &frozen);
                let trim_ms = t1.elapsed().as_secs_f64() * 1000.0;

                let v_trimmed = trimmed.right < vp.raw_rect.right;
                let h_trimmed = trimmed.bottom < vp.raw_rect.bottom;
                if v_trimmed != case.expect_v_scroll_trimmed {
                    return Err(format!(
                        "vertical scrollbar trim mismatch: got {v_trimmed}, expected {} (raw={:?}, trimmed={:?}, true_vp={:?})",
                        case.expect_v_scroll_trimmed, vp.raw_rect, trimmed, true_vp
                    ));
                }
                if h_trimmed != case.expect_h_scroll_trimmed {
                    return Err(format!(
                        "horizontal scrollbar trim mismatch: got {h_trimmed}, expected {} (raw={:?}, trimmed={:?}, true_vp={:?})",
                        case.expect_h_scroll_trimmed, vp.raw_rect, trimmed, true_vp
                    ));
                }

                let dl = (trimmed.left - true_vp.left).abs();
                let dt = (trimmed.top - true_vp.top).abs();
                let dr = (trimmed.right - true_vp.right).abs();
                let db = (trimmed.bottom - true_vp.bottom).abs();
                let tol = case.edge_tolerance_px;
                if dl > tol || dt > tol || dr > tol || db > tol {
                    return Err(format!(
                        "edge mismatch (dl={dl}, dt={dt}, dr={dr}, db={db}, tol={tol}): trimmed={trimmed:?} vs true_vp={true_vp:?} (raw={:?})",
                        vp.raw_rect
                    ));
                }

                // Verify cached hover transitions on real BrowserTargetCache (1000 mouse moves)
                let snap = WindowSnapshot {
                    windows: vec![DetectedWindow {
                        hwnd: hwnd.0 as isize,
                        pid,
                        bounds: visible_win,
                        raw_rect: win_rect,
                        used_dwm_bounds: true,
                        is_maximized: case.maximize,
                        elevation: ElevationStatus::Normal,
                    }],
                    stats: Default::default(),
                };
                let mut cache = BrowserTargetCache::new(&frozen);
                let cx = (trimmed.left + trimmed.right) / 2;
                let cy = (trimmed.top + trimmed.bottom) / 2;
                let t_first = Instant::now();
                let first_hit = cache.resolve_target(&snap, win_rect, Point::new(cx, cy), 0, true);
                let first_ms = t_first.elapsed().as_secs_f64() * 1000.0;
                let t_cached = Instant::now();
                for i in 0..1000i32 {
                    let _ = cache.resolve_target(&snap, win_rect, Point::new(cx + (i % 5), cy), 0, true);
                }
                let cached_1000_ms = t_cached.elapsed().as_secs_f64() * 1000.0;
                if first_hit.is_none() {
                    return Err("cache returned None inside browser".into());
                }

                println!(
                    "PASS [{:11} {:28}] raw={:?} -> trimmed={:?} (true={:?}, err={dl},{dt},{dr},{db}) | resolve={resolve_ms:.2}ms trim={trim_ms:.2}ms first={first_ms:.2}ms 1000x_cached={cached_1000_ms:.3}ms",
                    browser.name, case.name, vp.raw_rect, trimmed, true_vp
                );
                Ok(())
            })();

            let _ = fs::remove_dir_all(&prof);
            match result {
                Ok(()) => passed += 1,
                Err(e) => {
                    println!("FAIL [{:11} {:28}] {e}", browser.name, case.name);
                    failed.push(format!("{}/{} -> {e}", browser.name, case.name));
                }
            }
        }
    }

    println!("\nSummary: {passed} passed, {} failed", failed.len());
    assert!(
        failed.is_empty(),
        "Browser viewport live tests failed:\n{}",
        failed.join("\n")
    );
}
