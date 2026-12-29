//! Native browser content viewport detection and centralized browser registry.
//!
//! Identifies supported desktop browsers via a centralized compatibility registry
//! (`BROWSER_REGISTRY`) keyed by top-level window class and executable stem, plus
//! a conservative fallback for other installed Chromium/Gecko browsers registered
//! under Windows `StartMenuInternet` (with structural verification so Electron,
//! WebView2, CEF, and mail/reference applications remain untouched).
//!
//! Three maintainable resolver strategies cover mainstream Windows browsers:
//! - `ChromiumNative`: fast native `Chrome_RenderWidgetHostHWND` child-window
//!   geometry, geometric docked DevTools filtering, and bounded UI Automation
//!   Views-tree disambiguation when browser sidebars/side panels are open.
//! - `ChromiumWebUi`: for HTML-chrome Chromium browsers (Vivaldi) whose outer
//!   `Chrome_RenderWidgetHostHWND` spans tabs and toolbars; resolves the active
//!   webpage `Document` inside `webview-container` via bounded UIA.
//! - `Gecko`: fast depth-1 UI Automation lookup of `#tabbrowser-tabpanels` ->
//!   active `deck-selected` tab container -> non-DevTools content `Pane`,
//!   without descending into webpage DOM trees.
//!
//! Never reads or logs window titles, URLs, or webpage text.

use std::collections::HashSet;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use stillpoint_core::Rect;
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND, LPARAM, RECT, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE,
    RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationElement, IUIAutomationTreeWalker,
    TreeScope_Children, TreeScope_Descendants, UIA_AutomationIdPropertyId,
    UIA_DocumentControlTypeId, UIA_PaneControlTypeId,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, GetWindowRect, IsWindowVisible, SM_CXVSCROLL, SM_CYHSCROLL,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

/// Supported browser engine families (used for engine-specific scrollbar metrics).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserEngine {
    /// Chromium / Blink desktop browsers.
    Chromium,
    /// Mozilla Gecko desktop browsers (Firefox, Firefox Developer Edition, Waterfox, LibreWolf, Zen, etc.).
    Gecko,
}

/// Strategy used to resolve a browser's rendered webpage viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolverStrategy {
    /// Native Chromium Views shell hosting webpage `Chrome_RenderWidgetHostHWND` child windows.
    ChromiumNative,
    /// HTML-chrome Chromium browser (Vivaldi) hosting webpage `<webview>` inside `webview-container`.
    ChromiumWebUi,
    /// Mozilla Gecko XUL shell hosting active tab panes inside `#tabbrowser-tabpanels`.
    Gecko,
}

/// Verification tier recorded in the compatibility registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportTier {
    /// Empirically verified against live browser builds on isolated desktops.
    Verified,
    /// Shares class, executable, and engine architecture with verified browsers; falls back cleanly if uncertain.
    Expected,
}

/// Declarative entry in the centralized browser compatibility registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub window_class: &'static str,
    pub exe_stems: &'static [&'static str],
    pub engine: BrowserEngine,
    pub strategy: ResolverStrategy,
    pub tier: SupportTier,
}

/// Centralized Windows browser compatibility registry.
///
/// Matches BOTH top-level window class and executable stem so non-browser
/// Electron (`Chrome_WidgetWin_1`), WebView2 (host app window class), and
/// non-browser Gecko apps (`MozillaWindowClass`, e.g. Thunderbird/Zotero)
/// are never matched.
///
/// Release channels (Beta, Dev, Canary, Developer Edition, Nightly, ESR, Snapshot)
/// share their family's executable stem on Windows (`chrome`, `msedge`, `brave`,
/// `opera`, `vivaldi`, `firefox`).
pub const BROWSER_REGISTRY: &[BrowserSpec] = &[
    // --- Verified ChromiumNative browsers ---
    BrowserSpec {
        id: "chrome",
        display_name: "Google Chrome (Stable, Beta, Dev, Canary) & Standalone Chromium",
        window_class: "Chrome_WidgetWin_1",
        exe_stems: &["chrome", "chromium"],
        engine: BrowserEngine::Chromium,
        strategy: ResolverStrategy::ChromiumNative,
        tier: SupportTier::Verified,
    },
    BrowserSpec {
        id: "edge",
        display_name: "Microsoft Edge (Stable, Beta, Dev, Canary)",
        window_class: "Chrome_WidgetWin_1",
        exe_stems: &["msedge"],
        engine: BrowserEngine::Chromium,
        strategy: ResolverStrategy::ChromiumNative,
        tier: SupportTier::Verified,
    },
    BrowserSpec {
        id: "brave",
        display_name: "Brave (Release, Beta, Nightly)",
        window_class: "Chrome_WidgetWin_1",
        exe_stems: &["brave"],
        engine: BrowserEngine::Chromium,
        strategy: ResolverStrategy::ChromiumNative,
        tier: SupportTier::Verified,
    },
    BrowserSpec {
        id: "opera",
        display_name: "Opera & Opera GX",
        window_class: "Chrome_WidgetWin_1",
        exe_stems: &["opera"],
        engine: BrowserEngine::Chromium,
        strategy: ResolverStrategy::ChromiumNative,
        tier: SupportTier::Verified,
    },
    // --- Verified ChromiumWebUi browser ---
    BrowserSpec {
        id: "vivaldi",
        display_name: "Vivaldi",
        window_class: "Chrome_WidgetWin_1",
        exe_stems: &["vivaldi"],
        engine: BrowserEngine::Chromium,
        strategy: ResolverStrategy::ChromiumWebUi,
        tier: SupportTier::Verified,
    },
    // --- Verified Gecko browsers ---
    BrowserSpec {
        id: "firefox",
        display_name: "Mozilla Firefox (Release, Beta, Developer Edition, Nightly, ESR)",
        window_class: "MozillaWindowClass",
        exe_stems: &["firefox"],
        engine: BrowserEngine::Gecko,
        strategy: ResolverStrategy::Gecko,
        tier: SupportTier::Verified,
    },
    BrowserSpec {
        id: "waterfox",
        display_name: "Waterfox",
        window_class: "MozillaWindowClass",
        exe_stems: &["waterfox"],
        engine: BrowserEngine::Gecko,
        strategy: ResolverStrategy::Gecko,
        tier: SupportTier::Verified,
    },
    BrowserSpec {
        id: "librewolf",
        display_name: "LibreWolf",
        window_class: "MozillaWindowClass",
        exe_stems: &["librewolf"],
        engine: BrowserEngine::Gecko,
        strategy: ResolverStrategy::Gecko,
        tier: SupportTier::Verified,
    },
    BrowserSpec {
        id: "zen",
        display_name: "Zen Browser",
        window_class: "MozillaWindowClass",
        exe_stems: &["zen"],
        engine: BrowserEngine::Gecko,
        strategy: ResolverStrategy::Gecko,
        tier: SupportTier::Verified,
    },
    // --- Expected (not live-verified on this workstation; reuses ChromiumNative / Gecko cleanly) ---
    BrowserSpec {
        id: "arc",
        display_name: "Arc",
        window_class: "Chrome_WidgetWin_1",
        exe_stems: &["arc"],
        engine: BrowserEngine::Chromium,
        strategy: ResolverStrategy::ChromiumNative,
        tier: SupportTier::Expected,
    },
    BrowserSpec {
        id: "thorium",
        display_name: "Thorium",
        window_class: "Chrome_WidgetWin_1",
        exe_stems: &["thorium"],
        engine: BrowserEngine::Chromium,
        strategy: ResolverStrategy::ChromiumNative,
        tier: SupportTier::Expected,
    },
    BrowserSpec {
        id: "floorp",
        display_name: "Floorp",
        window_class: "MozillaWindowClass",
        exe_stems: &["floorp"],
        engine: BrowserEngine::Gecko,
        strategy: ResolverStrategy::Gecko,
        tier: SupportTier::Expected,
    },
    BrowserSpec {
        id: "mullvad",
        display_name: "Mullvad Browser",
        window_class: "MozillaWindowClass",
        exe_stems: &["mullvadbrowser"],
        engine: BrowserEngine::Gecko,
        strategy: ResolverStrategy::Gecko,
        tier: SupportTier::Expected,
    },
];

/// Raw webpage content viewport resolved for a browser window before scrollbar trimming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserViewport {
    pub raw_rect: Rect,
    pub engine: BrowserEngine,
    pub dpi: u32,
}

/// Minimum dimensions (physical pixels) for a candidate content viewport.
const MIN_VIEWPORT_DIM: i32 = 64;
/// Tight UIA transaction timeout so an unresponsive browser never stalls selection.
const UIA_TIMEOUT_MS: u32 = 120;
/// Maximum ancestor hops when classifying a Chromium child window in the Views tree.
const MAX_ANCESTOR_HOPS: usize = 16;
/// Maximum depth / node budget for shallow UIA walks (never enters webpage DOM trees).
const MAX_WALK_DEPTH: usize = 12;
const MAX_WALK_NODES: usize = 250;

/// Looks up a browser specification from the centralized registry.
pub fn lookup_browser_spec(class_name: &str, exe_stem_lower: &str) -> Option<&'static BrowserSpec> {
    BROWSER_REGISTRY
        .iter()
        .find(|spec| spec.window_class == class_name && spec.exe_stems.contains(&exe_stem_lower))
}

/// Classifies a top-level window into a supported browser engine using the centralized registry.
///
/// Non-browser Chromium/Electron/WebView2 applications (editors, chat clients, etc.)
/// and non-browser Gecko applications (mail clients, reference managers) are rejected.
pub fn classify_browser(class_name: &str, exe_stem_lower: &str) -> Option<BrowserEngine> {
    lookup_browser_spec(class_name, exe_stem_lower).map(|s| s.engine)
}

/// Expected native scrollbar thickness `(vertical_width, horizontal_height)` in physical pixels.
pub fn native_scrollbar_thickness(engine: BrowserEngine, dpi: u32) -> (i32, i32) {
    let dpi = if dpi >= 96 { dpi } else { 96 };
    let scale = (dpi as f32 / 96.0).max(1.0);
    match engine {
        // Chromium browsers render 15 DIP scrollbars scaled by OS DPI.
        BrowserEngine::Chromium => {
            let px = (15.0 * scale).round().max(12.0) as i32;
            (px, px)
        }
        // Gecko browsers use Windows system scrollbar metrics scaled by window DPI.
        BrowserEngine::Gecko => {
            let v = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) };
            let h = unsafe { GetSystemMetricsForDpi(SM_CYHSCROLL, dpi) };
            let fallback = (17.0 * scale).round().max(12.0) as i32;
            (
                if v >= 10 { v } else { fallback },
                if h >= 10 { h } else { fallback },
            )
        }
    }
}

/// Resolves coherent webpage content viewport(s) for a top-level window.
///
/// Convenience wrapper that creates a single-use cache for registered Windows browsers.
/// Callers caching across multiple windows in one capture session should prefer
/// [`resolve_browser_viewports_with_registered`].
pub fn resolve_browser_viewports(
    hwnd_raw: isize,
    pid: u32,
    window_bounds: Rect,
) -> Vec<BrowserViewport> {
    let mut reg_cache = None;
    resolve_browser_viewports_with_registered(hwnd_raw, pid, window_bounds, &mut reg_cache)
}

/// Resolves coherent webpage content viewport(s) for a top-level window, reusing
/// `registered_stems` across the capture session if an unregistered `Chrome_WidgetWin_1`
/// or `MozillaWindowClass` window is hovered.
///
/// Returns an empty vector for non-browser windows or whenever reliable content
/// boundaries cannot be determined (never guesses).
pub fn resolve_browser_viewports_with_registered(
    hwnd_raw: isize,
    pid: u32,
    window_bounds: Rect,
    registered_stems: &mut Option<HashSet<String>>,
) -> Vec<BrowserViewport> {
    if hwnd_raw == 0
        || pid == 0
        || window_bounds.width() < MIN_VIEWPORT_DIM
        || window_bounds.height() < MIN_VIEWPORT_DIM
    {
        return Vec::new();
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);

    // Fast pre-filter by window class before opening any process handle.
    // Excludes all WebView2 host apps and native Win32/WinUI apps immediately.
    let class = window_class_name(hwnd);
    if class != "Chrome_WidgetWin_1" && class != "MozillaWindowClass" {
        return Vec::new();
    }

    let Some(exe_stem) = process_exe_stem_lower(pid) else {
        return Vec::new();
    };

    // 1. Primary path: centralized static compatibility registry (covers installed & portable).
    let (engine, strategy, strict_structural_verify) =
        if let Some(spec) = lookup_browser_spec(&class, &exe_stem) {
            (spec.engine, spec.strategy, false)
        } else {
            // 2. Safe generalization for additional installed Chromium/Gecko browsers:
            //    require BOTH a Windows `StartMenuInternet` browser registration AND
            //    strict structural verification (Chromium Views `BrowserView`/`MultiContentsView`
            //    ancestry, or Gecko `#tabbrowser-tabpanels`). Electron apps, WebView2 apps,
            //    CEF apps, and mail clients (Thunderbird) never register under `StartMenuInternet`,
            //    so they exit here with zero child-window or UIA queries.
            let stems = registered_stems.get_or_insert_with(query_registered_browser_stems);
            if !stems.contains(&exe_stem) {
                return Vec::new();
            }
            if class == "Chrome_WidgetWin_1" {
                (BrowserEngine::Chromium, ResolverStrategy::ChromiumNative, true)
            } else {
                (BrowserEngine::Gecko, ResolverStrategy::Gecko, true)
            }
        };

    let dpi = effective_window_dpi(hwnd);
    let rects = match strategy {
        ResolverStrategy::ChromiumNative => {
            resolve_chromium_native_viewports(hwnd, window_bounds, strict_structural_verify)
        }
        ResolverStrategy::ChromiumWebUi => resolve_chromium_webui_viewports(hwnd, window_bounds),
        ResolverStrategy::Gecko => resolve_gecko_viewports(hwnd, window_bounds),
    };

    rects
        .into_iter()
        .filter_map(|r| r.intersect(window_bounds))
        .filter(|r| r.width() >= MIN_VIEWPORT_DIM && r.height() >= MIN_VIEWPORT_DIM)
        .map(|raw_rect| BrowserViewport {
            raw_rect,
            engine,
            dpi,
        })
        .collect()
}

/// Extracts the lowercased executable stem from a `StartMenuInternet\...\shell\open\command` string.
pub(crate) fn parse_command_exe_stem(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let exe_path = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else {
        // Handle unquoted paths that may contain spaces before `.exe`.
        let lower = trimmed.to_ascii_lowercase();
        if let Some(pos) = lower.find(".exe") {
            &trimmed[..pos + 4]
        } else {
            trimmed.split_whitespace().next().unwrap_or("")
        }
    };
    let leaf = exe_path
        .rsplit(|c| c == '\\' || c == '/')
        .next()
        .unwrap_or("")
        .trim();
    let lower = leaf.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower).trim();
    if stem.is_empty() || stem == "iexplore" {
        return None;
    }
    Some(stem.to_string())
}

/// Reads installed web browser executable stems registered under Windows `StartMenuInternet`.
///
/// Only actual web browsers register here; Electron, WebView2, CEF, and Mail clients do not.
fn query_registered_browser_stems() -> HashSet<String> {
    let mut stems = HashSet::new();
    let roots = [
        (HKEY_LOCAL_MACHINE, "SOFTWARE\\Clients\\StartMenuInternet"),
        (
            HKEY_LOCAL_MACHINE,
            "SOFTWARE\\WOW6432Node\\Clients\\StartMenuInternet",
        ),
        (HKEY_CURRENT_USER, "SOFTWARE\\Clients\\StartMenuInternet"),
    ];

    for (hive, subkey) in roots {
        let subkey_w: Vec<u16> = subkey.encode_utf16().chain([0]).collect();
        let mut hkey = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                hive,
                PCWSTR(subkey_w.as_ptr()),
                Some(0),
                KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
                &mut hkey,
            )
        };
        if status != ERROR_SUCCESS {
            continue;
        }

        let mut idx = 0u32;
        loop {
            let mut name_buf = [0u16; 256];
            let mut name_len = name_buf.len() as u32;
            let enum_status = unsafe {
                RegEnumKeyExW(
                    hkey,
                    idx,
                    Some(PWSTR(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if enum_status != ERROR_SUCCESS {
                break;
            }
            idx += 1;

            let child_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let cmd_subkey = format!("{child_name}\\shell\\open\\command");
            let cmd_subkey_w: Vec<u16> = cmd_subkey.encode_utf16().chain([0]).collect();
            let mut val_buf = [0u16; 512];
            let mut val_bytes = (val_buf.len() * 2) as u32;
            let val_status = unsafe {
                RegGetValueW(
                    hkey,
                    PCWSTR(cmd_subkey_w.as_ptr()),
                    PCWSTR::null(),
                    RRF_RT_REG_SZ,
                    None,
                    Some(val_buf.as_mut_ptr() as *mut c_void),
                    Some(&mut val_bytes),
                )
            };
            if val_status == ERROR_SUCCESS && val_bytes >= 2 {
                let u16_len = (val_bytes as usize / 2).saturating_sub(1);
                let cmd = String::from_utf16_lossy(&val_buf[..u16_len]);
                if let Some(stem) = parse_command_exe_stem(&cmd) {
                    stems.insert(stem);
                }
            }
        }
        let _ = unsafe { RegCloseKey(hkey) };
    }

    stems
}

fn effective_window_dpi(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi >= 96 { dpi } else { 96 }
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

fn process_exe_stem_lower(pid: u32) -> Option<String> {
    unsafe {
        let proc_h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc_h,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(proc_h);
        if !ok || size == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        let leaf = full
            .rsplit(|c| c == '\\' || c == '/')
            .next()
            .unwrap_or(&full)
            .trim();
        let lower = leaf.to_ascii_lowercase();
        let stem = lower.strip_suffix(".exe").unwrap_or(&lower).trim().to_string();
        (!stem.is_empty()).then_some(stem)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChildCandidate {
    hwnd: isize,
    rect: Rect,
}

/// Eliminates outer container candidates that strictly enclose a smaller inner candidate.
///
/// In Chromium browsers (Chrome, Edge, Brave, Opera, Opera GX, Standalone Chromium),
/// docked developer tools (left, right, or bottom) host a `Chrome_RenderWidgetHostHWND`
/// spanning the combined area behind the webpage's `Chrome_RenderWidgetHostHWND`.
/// Removing strictly enclosing containers isolates the actual webpage viewport without UIA.
fn filter_enclosing_containers(candidates: Vec<ChildCandidate>) -> Vec<ChildCandidate> {
    const TOL: i32 = 4;
    let area = |r: Rect| (r.width() as i64) * (r.height() as i64);

    // Deduplicate nearly-identical rectangles first (keep topmost Z-order entry).
    let mut unique: Vec<ChildCandidate> = Vec::with_capacity(candidates.len());
    for c in candidates {
        let dup = unique.iter().any(|u| {
            (u.rect.left - c.rect.left).abs() <= 2
                && (u.rect.top - c.rect.top).abs() <= 2
                && (u.rect.right - c.rect.right).abs() <= 2
                && (u.rect.bottom - c.rect.bottom).abs() <= 2
        });
        if !dup {
            unique.push(c);
        }
    }

    unique
        .iter()
        .copied()
        .filter(|outer| {
            let outer_area = area(outer.rect);
            let encloses_smaller = unique.iter().any(|inner| {
                if inner.hwnd == outer.hwnd && inner.rect == outer.rect {
                    return false;
                }
                let inner_area = area(inner.rect);
                inner_area > 0
                    && inner_area * 100 <= outer_area * 98
                    && outer.rect.left <= inner.rect.left + TOL
                    && outer.rect.top <= inner.rect.top + TOL
                    && outer.rect.right >= inner.rect.right - TOL
                    && outer.rect.bottom >= inner.rect.bottom - TOL
            });
            !encloses_smaller
        })
        .collect()
}

/// Classifies a Chromium Views ancestor class chain.
///
/// Returns `true` only when the chain passes through a known main-content host
/// (`MultiContentsView`, `BraveMultiContentsView`, `ContentsWebView`,
/// `ContentsContainerView`, `BraveContentsContainerView`, etc.) and does not pass
/// through a browser-owned sidebar, DevTools, or overlay container.
///
/// Note: `SidebarContentsSplitView` (Edge's outer split container) is intentionally
/// NOT excluded because it is an ancestor of `MultiContentsView`.
fn is_chromium_main_content_ancestry(ancestor_classes: &[String]) -> bool {
    let mut saw_contents_host = false;
    for cls in ancestor_classes {
        let low = cls.to_ascii_lowercase();
        if low.contains("sidepanel")
            || low.contains("sidepane")
            || low.contains("hubssidebar")
            || low.contains("bravesidebar")
            || low.contains("devtools")
            || low.contains("copilot")
            || low.contains("findbar")
            || low.contains("omnibox")
            || low.contains("lensoverlay")
        {
            return false;
        }
        if low.contains("multicontentsview")
            || low.contains("contentswebview")
            || low.contains("contentscontainerview")
            || low.contains("tabcontentscontainerview")
            || low.contains("browsercontentsview")
        {
            saw_contents_host = true;
        }
    }
    saw_contents_host
}

/// Returns `true` if a Gecko child element inside `browserSidebarContainer` represents
/// non-webpage chrome such as docked DevTools, a find bar, or a notification bar.
fn is_excluded_gecko_tab_child(class_name: &str, automation_id: &str) -> bool {
    for tok in [class_name, automation_id] {
        let low = tok.to_ascii_lowercase();
        if low.contains("devtools")
            || low.contains("toolbox")
            || low.contains("sidebar")
            || low.contains("findbar")
            || low.contains("notification")
            || low.contains("infobar")
            || low.contains("statuspanel")
            || low.contains("dialog")
        {
            return true;
        }
    }
    false
}

fn resolve_chromium_native_viewports(
    hwnd: HWND,
    window_bounds: Rect,
    require_views_ancestry: bool,
) -> Vec<Rect> {
    struct EnumCtx {
        window_bounds: Rect,
        found: Vec<ChildCandidate>,
    }

    unsafe extern "system" fn enum_child(child: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
        if unsafe { !IsWindowVisible(child).as_bool() } {
            return BOOL(1);
        }
        if window_class_name(child) != "Chrome_RenderWidgetHostHWND" {
            return BOOL(1);
        }
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(child, &mut wr).is_err() } {
            return BOOL(1);
        }
        let raw = Rect::new(wr.left, wr.top, wr.right, wr.bottom);
        if let Some(clipped) = raw.intersect(ctx.window_bounds) {
            if clipped.width() >= MIN_VIEWPORT_DIM && clipped.height() >= MIN_VIEWPORT_DIM {
                ctx.found.push(ChildCandidate {
                    hwnd: child.0 as isize,
                    rect: clipped,
                });
            }
        }
        BOOL(1)
    }

    let mut ctx = EnumCtx {
        window_bounds,
        found: Vec::new(),
    };
    unsafe {
        let _ = EnumChildWindows(
            Some(hwnd),
            Some(enum_child),
            LPARAM(&mut ctx as *mut EnumCtx as isize),
        );
    }

    let filtered = filter_enclosing_containers(ctx.found);
    if filtered.len() == 1 && !require_views_ancestry {
        return vec![filtered[0].rect];
    }

    if !filtered.is_empty() {
        // Either multiple non-enclosing render widget hosts (e.g. webpage + Chrome Side Panel /
        // Edge Sidebar / Brave Sidebar, or split-screen tabs) OR an unregistered StartMenuInternet
        // Chromium browser requiring structural Views ancestry verification.
        if let Some(main_only) = filter_chromium_rwh_via_uia(&filtered) {
            return main_only;
        }
        return Vec::new();
    }

    // Fallback when no `Chrome_RenderWidgetHostHWND` child is present: shallow UIA Views walk.
    resolve_chromium_via_shallow_uia(hwnd, window_bounds)
}

/// Resolves webpage viewports for HTML-chrome Chromium browsers (Vivaldi).
///
/// Vivaldi renders its tabs, address bar, and side panel in an outer full-window
/// `Chrome_RenderWidgetHostHWND`, while hosting rendered webpages inside a UIA
/// `webview-container` element. Never falls back to the outer `Chrome_RenderWidgetHostHWND`.
fn resolve_chromium_webui_viewports(hwnd: HWND, window_bounds: Rect) -> Vec<Rect> {
    let Some((_guard, ui)) = create_uia() else {
        return Vec::new();
    };
    let Ok(root) = (unsafe { ui.ElementFromHandle(hwnd) }) else {
        return Vec::new();
    };
    let Ok(cond) = (unsafe {
        ui.CreatePropertyCondition(UIA_AutomationIdPropertyId, &"webview-container".into())
    }) else {
        return Vec::new();
    };

    let t0 = Instant::now();
    let mut container = unsafe { root.FindFirst(TreeScope_Descendants, &cond) }.ok();
    // On a freshly launched cold Vivaldi window, the first UIA query wakes Blink's AXTree
    // asynchronously in ~15-95 ms; one bounded retry resolves `webview-container` cleanly.
    if container.is_none() && t0.elapsed() < Duration::from_millis(110) {
        std::thread::sleep(Duration::from_millis(65));
        container = unsafe { root.FindFirst(TreeScope_Descendants, &cond) }.ok();
    }
    let Some(container) = container else {
        return Vec::new();
    };
    let Ok(walker) = (unsafe { ui.ControlViewWalker() }) else {
        return Vec::new();
    };

    let mut docs: Vec<ChildCandidate> = Vec::new();
    let mut visited = 0usize;
    collect_webui_inner_documents(&walker, &container, window_bounds, 0, &mut visited, &mut docs);

    let filtered = filter_enclosing_containers(docs);
    filtered.into_iter().map(|c| c.rect).collect()
}

fn collect_webui_inner_documents(
    walker: &IUIAutomationTreeWalker,
    node: &IUIAutomationElement,
    window_bounds: Rect,
    depth: usize,
    visited: &mut usize,
    out: &mut Vec<ChildCandidate>,
) {
    if depth > 6 || *visited >= 80 {
        return;
    }
    *visited += 1;

    if depth > 0 {
        let Ok(ct) = (unsafe { node.CurrentControlType() }) else {
            return;
        };
        let cls = element_class_name(node);
        let aid = element_automation_id(node);
        let low_cls = cls.to_ascii_lowercase();
        let low_aid = aid.to_ascii_lowercase();
        if low_cls.contains("devtools") || low_aid.contains("devtools") {
            return;
        }
        let offscreen = unsafe { node.CurrentIsOffscreen() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        if offscreen {
            return;
        }
        if ct == UIA_DocumentControlTypeId {
            if let Some(r) = element_rect(node).and_then(|r| r.intersect(window_bounds)) {
                if r.width() >= MIN_VIEWPORT_DIM && r.height() >= MIN_VIEWPORT_DIM {
                    out.push(ChildCandidate {
                        hwnd: out.len() as isize + 1,
                        rect: r,
                    });
                }
            }
            // Stop at the webpage's top-level Document; never traverse page DOM or iframes.
            return;
        }
    }

    if let Ok(mut child) = unsafe { walker.GetFirstChildElement(node) } {
        let mut siblings = 0usize;
        while siblings < 25 && *visited < 80 {
            collect_webui_inner_documents(walker, &child, window_bounds, depth + 1, visited, out);
            siblings += 1;
            match unsafe { walker.GetNextSiblingElement(&child) } {
                Ok(next) => child = next,
                Err(_) => break,
            }
        }
    }
}

/// Resolves webpage viewports for Gecko browsers (Firefox, Firefox Developer Edition,
/// Waterfox, LibreWolf, Zen Browser, Floorp, Mullvad Browser).
///
/// Queries the top-level window's direct `#tabbrowser-tabpanels` child (~15-20 ms),
/// finds the active `deck-selected` tab container(s), and reads the non-DevTools
/// content `Pane` bounds directly — working immediately even when OOP `Document`
/// accessibility bounds are still cold, and never descending into webpage DOM trees.
fn resolve_gecko_viewports(hwnd: HWND, window_bounds: Rect) -> Vec<Rect> {
    let Some((_guard, ui)) = create_uia() else {
        return Vec::new();
    };
    let Ok(root) = (unsafe { ui.ElementFromHandle(hwnd) }) else {
        return Vec::new();
    };
    let Ok(cond) = (unsafe {
        ui.CreatePropertyCondition(UIA_AutomationIdPropertyId, &"tabbrowser-tabpanels".into())
    }) else {
        return Vec::new();
    };
    let Ok(tabpanels) = (unsafe { root.FindFirst(TreeScope_Children, &cond) }) else {
        return Vec::new();
    };
    let Ok(walker) = (unsafe { ui.ControlViewWalker() }) else {
        return Vec::new();
    };

    let mut selected_decks: Vec<IUIAutomationElement> = Vec::new();
    let mut visible_decks: Vec<IUIAutomationElement> = Vec::new();
    if let Ok(mut deck) = unsafe { walker.GetFirstChildElement(&tabpanels) } {
        let mut count = 0usize;
        while count < 32 {
            count += 1;
            let offscreen = unsafe { deck.CurrentIsOffscreen() }
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if !offscreen {
                let cls = element_class_name(&deck);
                let low = cls.to_ascii_lowercase();
                if low.contains("deck-selected") {
                    selected_decks.push(deck.clone());
                } else if low.contains("browsersidebarcontainer") {
                    visible_decks.push(deck.clone());
                }
            }
            match unsafe { walker.GetNextSiblingElement(&deck) } {
                Ok(next) => deck = next,
                Err(_) => break,
            }
        }
    }

    let active_decks = if !selected_decks.is_empty() {
        selected_decks
    } else {
        visible_decks
    };

    let mut panes: Vec<ChildCandidate> = Vec::new();
    for deck in active_decks {
        if let Ok(mut child) = unsafe { walker.GetFirstChildElement(&deck) } {
            let mut count = 0usize;
            while count < 20 {
                count += 1;
                let offscreen = unsafe { child.CurrentIsOffscreen() }
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                let ct = unsafe { child.CurrentControlType() }.ok();
                if !offscreen && ct == Some(UIA_PaneControlTypeId) {
                    let cls = element_class_name(&child);
                    let aid = element_automation_id(&child);
                    if !is_excluded_gecko_tab_child(&cls, &aid) {
                        if let Some(r) =
                            element_rect(&child).and_then(|r| r.intersect(window_bounds))
                        {
                            if r.width() >= MIN_VIEWPORT_DIM && r.height() >= MIN_VIEWPORT_DIM {
                                panes.push(ChildCandidate {
                                    hwnd: panes.len() as isize + 1,
                                    rect: r,
                                });
                            }
                        }
                    }
                }
                match unsafe { walker.GetNextSiblingElement(&child) } {
                    Ok(next) => child = next,
                    Err(_) => break,
                }
            }
        }
    }

    let filtered = filter_enclosing_containers(panes);
    filtered.into_iter().map(|c| c.rect).collect()
}

struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    fn enter() -> Option<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Some(Self { uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread already initialized COM in MTA; safe to use UIA without uninitializing.
            Some(Self { uninit: false })
        } else {
            None
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

fn create_uia() -> Option<(ComGuard, IUIAutomation2)> {
    let guard = ComGuard::enter()?;
    let ui: IUIAutomation2 =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()? };
    let _ = unsafe { ui.SetTransactionTimeout(UIA_TIMEOUT_MS) };
    Some((guard, ui))
}

fn element_class_name(el: &IUIAutomationElement) -> String {
    unsafe { el.CurrentClassName() }
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn element_automation_id(el: &IUIAutomationElement) -> String {
    unsafe { el.CurrentAutomationId() }
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn element_rect(el: &IUIAutomationElement) -> Option<Rect> {
    let r = unsafe { el.CurrentBoundingRectangle().ok()? };
    let rect = Rect::new(r.left, r.top, r.right, r.bottom);
    (!rect.is_empty()).then_some(rect)
}

fn filter_chromium_rwh_via_uia(candidates: &[ChildCandidate]) -> Option<Vec<Rect>> {
    let (_guard, ui) = create_uia()?;
    let walker = unsafe { ui.RawViewWalker().ok()? };

    let mut kept = Vec::new();
    for cand in candidates {
        let Ok(mut cur) = (unsafe { ui.ElementFromHandle(HWND(cand.hwnd as *mut c_void)) }) else {
            continue;
        };
        let mut classes = Vec::with_capacity(MAX_ANCESTOR_HOPS);
        for _ in 0..MAX_ANCESTOR_HOPS {
            let cls = element_class_name(&cur);
            if !cls.is_empty() {
                classes.push(cls);
            }
            let Ok(parent) = (unsafe { walker.GetParentElement(&cur) }) else {
                break;
            };
            let p_cls = element_class_name(&parent);
            if p_cls == "Chrome_WidgetWin_1" {
                break;
            }
            cur = parent;
        }
        if is_chromium_main_content_ancestry(&classes) {
            kept.push(cand.rect);
        }
    }

    (!kept.is_empty()).then_some(kept)
}

fn resolve_chromium_via_shallow_uia(hwnd: HWND, window_bounds: Rect) -> Vec<Rect> {
    let Some((_guard, ui)) = create_uia() else {
        return Vec::new();
    };
    let Ok(root) = (unsafe { ui.ElementFromHandle(hwnd) }) else {
        return Vec::new();
    };
    let Ok(walker) = (unsafe { ui.ControlViewWalker() }) else {
        return Vec::new();
    };

    let mut docs: Vec<ChildCandidate> = Vec::new();
    let mut visited = 0usize;
    let mut ancestors: Vec<String> = Vec::new();
    walk_chromium_top_documents(
        &walker,
        &root,
        window_bounds,
        0,
        &mut visited,
        &mut ancestors,
        &mut docs,
    );

    let filtered = filter_enclosing_containers(docs);
    filtered.into_iter().map(|c| c.rect).collect()
}

fn walk_chromium_top_documents(
    walker: &IUIAutomationTreeWalker,
    node: &IUIAutomationElement,
    window_bounds: Rect,
    depth: usize,
    visited: &mut usize,
    ancestors: &mut Vec<String>,
    out: &mut Vec<ChildCandidate>,
) {
    if depth > MAX_WALK_DEPTH || *visited >= MAX_WALK_NODES {
        return;
    }
    *visited += 1;

    let Ok(ct) = (unsafe { node.CurrentControlType() }) else {
        return;
    };
    let cls = element_class_name(node);
    let aid = element_automation_id(node);

    if ct == UIA_DocumentControlTypeId {
        let offscreen = unsafe { node.CurrentIsOffscreen() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        if !offscreen && is_chromium_main_content_ancestry(ancestors) {
            if let Some(r) = element_rect(node).and_then(|r| r.intersect(window_bounds)) {
                if r.width() >= MIN_VIEWPORT_DIM && r.height() >= MIN_VIEWPORT_DIM {
                    out.push(ChildCandidate {
                        hwnd: out.len() as isize + 1,
                        rect: r,
                    });
                }
            }
        }
        // Never descend into webpage DOM trees or nested iframes.
        return;
    }

    let token = if !cls.is_empty() { cls } else { aid };
    ancestors.push(token);

    if let Ok(mut child) = unsafe { walker.GetFirstChildElement(node) } {
        let mut siblings = 0usize;
        while siblings < 40 && *visited < MAX_WALK_NODES {
            walk_chromium_top_documents(
                walker,
                &child,
                window_bounds,
                depth + 1,
                visited,
                ancestors,
                out,
            );
            siblings += 1;
            match unsafe { walker.GetNextSiblingElement(&child) } {
                Ok(next) => child = next,
                Err(_) => break,
            }
        }
    }

    ancestors.pop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_registry_matches_all_mainstream_browsers_and_rejects_electron_and_mail_apps() {
        // Verified ChromiumNative browsers (incl. Beta/Dev/Canary/Standalone channels)
        for exe in ["chrome", "chromium", "msedge", "brave", "opera"] {
            let spec = lookup_browser_spec("Chrome_WidgetWin_1", exe).expect(exe);
            assert_eq!(spec.engine, BrowserEngine::Chromium);
            assert_eq!(spec.strategy, ResolverStrategy::ChromiumNative);
            assert_eq!(spec.tier, SupportTier::Verified);
        }

        // Verified ChromiumWebUi browser (Vivaldi)
        let vivaldi = lookup_browser_spec("Chrome_WidgetWin_1", "vivaldi").unwrap();
        assert_eq!(vivaldi.engine, BrowserEngine::Chromium);
        assert_eq!(vivaldi.strategy, ResolverStrategy::ChromiumWebUi);
        assert_eq!(vivaldi.tier, SupportTier::Verified);

        // Verified Gecko browsers (Firefox incl. Developer Edition, Waterfox, LibreWolf, Zen)
        for exe in ["firefox", "waterfox", "librewolf", "zen"] {
            let spec = lookup_browser_spec("MozillaWindowClass", exe).expect(exe);
            assert_eq!(spec.engine, BrowserEngine::Gecko);
            assert_eq!(spec.strategy, ResolverStrategy::Gecko);
            assert_eq!(spec.tier, SupportTier::Verified);
        }

        // Expected browsers
        for (cls, exe, engine) in [
            ("Chrome_WidgetWin_1", "arc", BrowserEngine::Chromium),
            ("Chrome_WidgetWin_1", "thorium", BrowserEngine::Chromium),
            ("MozillaWindowClass", "floorp", BrowserEngine::Gecko),
            ("MozillaWindowClass", "mullvadbrowser", BrowserEngine::Gecko),
        ] {
            let spec = lookup_browser_spec(cls, exe).expect(exe);
            assert_eq!(spec.engine, engine);
            assert_eq!(spec.tier, SupportTier::Expected);
        }

        // Non-browser Chromium/Electron/WebView2/Gecko/native windows must stay untouched.
        assert_eq!(classify_browser("Chrome_WidgetWin_1", "code"), None);
        assert_eq!(classify_browser("Chrome_WidgetWin_1", "discord"), None);
        assert_eq!(classify_browser("Chrome_WidgetWin_1", "slack"), None);
        assert_eq!(classify_browser("Chrome_WidgetWin_1", "spotify"), None);
        assert_eq!(classify_browser("Chrome_WidgetWin_1", "ms-teams"), None);
        assert_eq!(classify_browser("Chrome_WidgetWin_1", "chatgpt"), None);
        assert_eq!(classify_browser("Chrome_WidgetWin_1", "obsidian"), None);
        assert_eq!(classify_browser("ApplicationFrameWindow", "chrome"), None);
        assert_eq!(classify_browser("Notepad", "notepad"), None);
        assert_eq!(classify_browser("MozillaWindowClass", "thunderbird"), None);
        assert_eq!(classify_browser("MozillaWindowClass", "betterbird"), None);
        assert_eq!(classify_browser("MozillaWindowClass", "zotero"), None);
        assert_eq!(classify_browser("CabinetWClass", "explorer"), None);
    }

    #[test]
    fn command_line_exe_stem_parser_handles_start_menu_internet_formats() {
        assert_eq!(
            parse_command_exe_stem(r#""C:\Program Files\Google\Chrome\Application\chrome.exe""#),
            Some("chrome".into())
        );
        assert_eq!(
            parse_command_exe_stem(
                r#""C:\Program Files\Mozilla Firefox\firefox.exe" -osint -url "%1""#
            ),
            Some("firefox".into())
        );
        assert_eq!(
            parse_command_exe_stem(r#"C:\Program Files\Custom Browser\MyBrowser.exe --flag"#),
            Some("mybrowser".into())
        );
        assert_eq!(
            parse_command_exe_stem(r#"C:\Program Files\Internet Explorer\iexplore.exe"#),
            None
        );
        assert_eq!(parse_command_exe_stem("   "), None);
    }

    #[test]
    fn enclosing_container_filter_eliminates_docked_devtools_on_all_sides() {
        // Right-docked DevTools
        let page_right = ChildCandidate {
            hwnd: 1,
            rect: Rect::new(88, 203, 717, 872),
        };
        let devtools_host = ChildCandidate {
            hwnd: 2,
            rect: Rect::new(88, 203, 1272, 872),
        };
        let res = filter_enclosing_containers(vec![page_right, devtools_host]);
        assert_eq!(res, vec![page_right]);

        // Left-docked DevTools
        let page_left = ChildCandidate {
            hwnd: 3,
            rect: Rect::new(643, 203, 1272, 872),
        };
        let res_l = filter_enclosing_containers(vec![devtools_host, page_left]);
        assert_eq!(res_l, vec![page_left]);

        // Bottom-docked DevTools
        let page_bottom = ChildCandidate {
            hwnd: 4,
            rect: Rect::new(88, 203, 1272, 568),
        };
        let res_b = filter_enclosing_containers(vec![devtools_host, page_bottom]);
        assert_eq!(res_b, vec![page_bottom]);

        // Two disjoint side-by-side panes (e.g. webpage + sidebar) are both preserved for UIA filtering
        let sidebar = ChildCandidate {
            hwnd: 5,
            rect: Rect::new(900, 203, 1272, 872),
        };
        let main_pane = ChildCandidate {
            hwnd: 6,
            rect: Rect::new(88, 203, 896, 872),
        };
        let res_split = filter_enclosing_containers(vec![main_pane, sidebar]);
        assert_eq!(res_split, vec![main_pane, sidebar]);
    }

    #[test]
    fn chromium_ancestry_classifier_handles_chrome_edge_brave_and_rejects_electron_and_sidebars() {
        let edge_page = vec![
            "Chrome_RenderWidgetHostHWND".into(),
            "View".into(),
            "MultiContentsView".into(),
            "SidebarContentsSplitView".into(),
            "BrowserView".into(),
        ];
        assert!(is_chromium_main_content_ancestry(&edge_page));

        let brave_page = vec![
            "Chrome_RenderWidgetHostHWND".into(),
            "BraveContentsContainerView".into(),
            "BraveMultiContentsView".into(),
            "BraveBrowserView".into(),
        ];
        assert!(is_chromium_main_content_ancestry(&brave_page));

        let chrome_side_panel = vec![
            "Chrome_RenderWidgetHostHWND".into(),
            "SidePanel".into(),
            "BrowserView".into(),
        ];
        assert!(!is_chromium_main_content_ancestry(&chrome_side_panel));

        let edge_sidebar_pane = vec![
            "Chrome_RenderWidgetHostHWND".into(),
            "EdgeSidePane".into(),
            "SidebarContentsSplitView".into(),
            "BrowserView".into(),
        ];
        assert!(!is_chromium_main_content_ancestry(&edge_sidebar_pane));

        let devtools_pane = vec![
            "Chrome_RenderWidgetHostHWND".into(),
            "DevToolsWebView".into(),
            "MultiContentsView".into(),
        ];
        assert!(!is_chromium_main_content_ancestry(&devtools_pane));

        // Electron and HTML-chrome shells (no BrowserView/MultiContentsView) are rejected.
        let electron_shell = vec![
            "Chrome_RenderWidgetHostHWND".into(),
            "View".into(),
            "ClientView".into(),
            "WinFrameView".into(),
            "NonClientView".into(),
            "RootView".into(),
        ];
        assert!(!is_chromium_main_content_ancestry(&electron_shell));
    }

    #[test]
    fn gecko_tab_child_filter_keeps_webpage_pane_and_excludes_devtools() {
        assert!(!is_excluded_gecko_tab_child("", ""));
        assert!(is_excluded_gecko_tab_child(
            "devtools-toolbox-iframe bottom-host",
            "tabpanel-1-devtools-toolbox"
        ));
        assert!(is_excluded_gecko_tab_child(
            "devtools-toolbox-iframe side-host docked-right",
            "tabpanel-1-devtools-toolbox"
        ));
        assert!(is_excluded_gecko_tab_child("findbar-container", ""));
    }

    #[test]
    fn chromium_native_scrollbar_thickness_scales_with_dpi() {
        assert_eq!(native_scrollbar_thickness(BrowserEngine::Chromium, 96), (15, 15));
        assert_eq!(native_scrollbar_thickness(BrowserEngine::Chromium, 120), (19, 19));
        assert_eq!(native_scrollbar_thickness(BrowserEngine::Chromium, 144), (23, 23));
        assert_eq!(native_scrollbar_thickness(BrowserEngine::Chromium, 192), (30, 30));
    }
}
