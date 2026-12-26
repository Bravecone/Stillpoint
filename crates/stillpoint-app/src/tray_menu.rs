//! The flyout of the tray icon: two large buttons, and a drawer with the other ways to capture.
//!
//! - Drawn with GDI and [`crate::canvas`]. No Direct3D, Direct2D, or Slint in the tray program.
//! - Colours and icons are those of the image editor.
//! - The drawer has groups in a fixed order. On a low screen it scrolls; nothing gets smaller.
//! - Keyboard: arrows, `Home`, `End`, `Enter`, `Space`, `Esc`. It closes when it loses the focus.
//! - While a recording runs it shows the time, Pause, and Stop, and it is left out of the video.

use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};

use stillpoint_core::protocol::Preview;
use stillpoint_core::{HotkeyRuntimeState, HotkeySlotStatus, QuickCaptureBehavior};
use stillpoint_overlay::d2d_draw::IconKind;
use stillpoint_windows::{enumerate_monitors, is_system_dark_mode};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, DT_CENTER, DT_LEFT, DT_RIGHT, EndPaint, InvalidateRect, PAINTSTRUCT, ScreenToClient,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::canvas::{Canvas, Palette, STOP, STOP_HOVER, colorref, mono, ui};

const TRAY_MENU_CLASS: windows::core::PCWSTR = w!("StillpointThemedTrayFlyoutClass");
const WM_MOUSELEAVE: u32 = 0x02A3;
const WIDTH: f32 = 328.0;

/// Command IDs shared with `tray.rs`.
pub const CMD_CAPTURE_QUICK: usize = 1001;
pub const CMD_CAPTURE_ANNOTATE: usize = 1002;
pub const CMD_CAPTURE_ACTIVE_WIN: usize = 1003;
pub const CMD_CAPTURE_MONITOR: usize = 1004;
pub const CMD_CAPTURE_ALL: usize = 1005;
pub const CMD_REPEAT_REGION: usize = 1006;
pub const CMD_CAPTURE_DELAY_3S: usize = 1007;
pub const CMD_EDIT_LAST: usize = 1008;
pub const CMD_OPEN_EDITOR: usize = 1009;
pub const CMD_OPEN_FOLDER: usize = 1010;
pub const CMD_TOGGLE_CLIPBOARD: usize = 1011;
pub const CMD_TOGGLE_AUTOSAVE: usize = 1012;
pub const CMD_OPEN_SETTINGS: usize = 1013;
pub const CMD_TOGGLE_QUICK_BEHAVIOR: usize = 1014;
pub const CMD_RECORD: usize = 1015;
pub const CMD_REPEAT_RECORDING: usize = 1016;
pub const CMD_STOP_RECORDING: usize = 1017;
pub const CMD_PAUSE_RECORDING: usize = 1018;
pub const CMD_COPY_LAST: usize = 1019;
pub const CMD_LAST_FOLDER: usize = 1020;
pub const CMD_PLAY_LAST: usize = 1021;
pub const CMD_EDIT_RECORDING: usize = 1022;
pub const CMD_SCROLLING: usize = 1023;
pub const CMD_EXIT: usize = 1099;
/// Opens and closes the drawer; never sent to the tray host.
const CMD_DRAWER: usize = 1;

/// The latest capture or recording, while its file exists.
#[derive(Debug, Clone)]
pub struct LatestResult {
    /// `Capture, 400 × 260` or `Recording, 0:18`
    pub title: String,
    pub video: bool,
    /// Lies in a folder of the user, not only in the private cache.
    pub saved: bool,
    pub preview: Option<Preview>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingNow {
    pub time: String,
    pub paused: bool,
    /// `1920 × 1080 · 60 fps · 27 MB`, or with sound `With microphone · 27 MB`
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct TrayMenuSnapshot {
    pub quick: HotkeySlotStatus,
    pub annotate: HotkeySlotStatus,
    pub active_window: HotkeySlotStatus,
    pub repeat_region: HotkeySlotStatus,
    pub record: HotkeySlotStatus,
    pub repeat_recording: HotkeySlotStatus,
    pub scrolling: HotkeySlotStatus,
    /// A scrolling capture is open, and whether it has started.
    pub scrolling_now: Option<bool>,
    pub has_last_recording_area: bool,
    pub recording: Option<RecordingNow>,
    pub has_last_region: bool,
    pub has_last_capture: bool,
    pub latest: Option<LatestResult>,
    pub clipboard_enabled: bool,
    pub auto_save_enabled: bool,
    pub quick_behavior: QuickCaptureBehavior,
    pub dark_theme: Option<bool>,
}

impl Default for TrayMenuSnapshot {
    fn default() -> Self {
        let none = HotkeySlotStatus::disabled;
        Self {
            quick: none(), annotate: none(), active_window: none(), repeat_region: none(), record: none(),
            repeat_recording: none(), scrolling: none(), scrolling_now: None, has_last_recording_area: false, recording: None, has_last_region: false,
            has_last_capture: false, latest: None, clipboard_enabled: true, auto_save_enabled: false,
            quick_behavior: QuickCaptureBehavior::Instant, dark_theme: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The mode of quick capture, in the header.
    Chip,
    /// Icon above the word and the shortcut.
    Big(IconKind),
    Stop,
    Pause { paused: bool },
    Row,
    /// A row of the drawer, with its icon
    Command(IconKind),
    Drawer,
    Toggle(bool),
    /// Under the title of the latest result.
    Link,
    Footer,
}

#[derive(Debug, Clone)]
struct Item {
    cmd: usize,
    label: String,
    shortcut: String,
    conflict: bool,
    enabled: bool,
    kind: Kind,
    /// In the drawer, counted from its upper edge before it was scrolled.
    rect: RECT,
}

impl Item {
    fn in_drawer(&self) -> bool {
        matches!(self.kind, Kind::Command(_))
    }
}

/// Where everything is. On a low screen the open drawer shows only a part of itself.
#[derive(Debug, Default)]
struct Layout {
    width: i32,
    height: i32,
    header: i32,
    lines: Vec<i32>,
    items: Vec<Item>,
    time: Option<(RECT, RECT)>,
    preview: Option<RECT>,
    title: RECT,
    /// The visible part of the open drawer, and its whole height.
    drawer: Option<(RECT, i32)>,
    headings: Vec<(&'static str, RECT)>,
}

fn shortcut_for_slot(slot: &HotkeySlotStatus) -> (String, bool) {
    match &slot.state {
        HotkeyRuntimeState::RegisteredByStillpoint => (slot.normalized_display.clone(), false),
        HotkeyRuntimeState::ExternalConflict { .. }
        | HotkeyRuntimeState::DuplicateInStillpoint { .. } => {
            (format!("{} !", slot.normalized_display), true)
        }
        HotkeyRuntimeState::Invalid { .. } => ("Invalid".into(), true),
        HotkeyRuntimeState::Disabled => (String::new(), false),
    }
}

impl Layout {
    /// The drawer is never lower than this, in DIP: four rows and a heading.
    const LOWEST_DRAWER: f32 = 146.0;

    fn new(snap: &TrayMenuSnapshot, drawer: bool, scale: f32, room: i32) -> Self {
        let l = Self::build(snap, drawer, scale, room, true);
        // Only on a very low screen the latest result makes room for the open drawer.
        if l.height > room { Self::build(snap, drawer, scale, room, false) } else { l }
    }

    fn build(snap: &TrayMenuSnapshot, drawer: bool, scale: f32, room: i32, with_latest: bool) -> Self {
        let s = |dip: f32| (dip * scale).round() as i32;
        let mut l = Self { width: s(WIDTH), header: s(40.0), ..Default::default() };
        let (left, right) = (s(8.0), l.width - s(8.0));
        let row_h = s(30.0);
        let item = |cmd: usize, label: &str, slot: Option<&HotkeySlotStatus>, kind: Kind, rect: RECT| {
            let (shortcut, conflict) = slot.map(shortcut_for_slot).unwrap_or_default();
            Item { cmd, label: label.into(), shortcut, conflict, enabled: true, kind, rect }
        };
        let across = |y: i32, h: i32| RECT { left, top: y, right, bottom: y + h };

        let instant = snap.quick_behavior == QuickCaptureBehavior::Instant;
        let chip = RECT { left: right - s(100.0), top: s(9.0), right, bottom: s(31.0) };
        l.items.push(item(CMD_TOGGLE_QUICK_BEHAVIOR, if instant { "Quick: Instant" } else { "Quick: Adjust" }, None, Kind::Chip, chip));
        let mut y = l.header + s(10.0);

        // Two buttons side by side: capture and record, or pause and stop.
        let half = |i: i32, y: i32, h: i32| {
            let w = (right - left - s(8.0)) / 2;
            let x = left + i * (w + s(8.0));
            RECT { left: x, top: y, right: x + w, bottom: y + h }
        };
        if let Some(now) = &snap.recording {
            let clock = across(y, s(42.0));
            l.time = Some((clock, across(clock.bottom, s(18.0))));
            y = clock.bottom + s(28.0);
            let word = if now.paused { "Resume" } else { "Pause" };
            l.items.push(item(CMD_PAUSE_RECORDING, word, None, Kind::Pause { paused: now.paused }, half(0, y, s(38.0))));
            l.items.push(item(CMD_STOP_RECORDING, "Stop", None, Kind::Stop, half(1, y, s(38.0))));
            y += s(38.0) + s(10.0);
            l.lines.push(y);
            y += s(6.0);
            l.items.push(item(CMD_CAPTURE_QUICK, "Quick Capture", Some(&snap.quick), Kind::Row, across(y, row_h)));
        } else {
            let h = s(86.0);
            l.items.push(item(CMD_CAPTURE_QUICK, "Capture", Some(&snap.quick), Kind::Big(IconKind::Camera), half(0, y, h)));
            l.items.push(item(CMD_RECORD, "Record", Some(&snap.record), Kind::Big(IconKind::Record), half(1, y, h)));
            y += h + s(6.0);
            l.items.push(item(CMD_CAPTURE_ANNOTATE, "Annotated Capture", Some(&snap.annotate), Kind::Row, across(y, row_h)));
        }
        y += row_h;
        l.items.push(item(CMD_DRAWER, "More ways to capture", None, Kind::Drawer, across(y, row_h)));
        y += row_h;
        let latest = snap.latest.as_ref().filter(|_| snap.recording.is_none() && (with_latest || !drawer));
        let drawer_top = y;
        if drawer {
            use IconKind as I;
            // The order never changes. What is not possible at the moment is grey.
            let idle = snap.recording.is_none();
            let scrolling = match snap.scrolling_now {
                None => "Scrolling Capture",
                Some(false) => "Start Scrolling",
                Some(true) => "Finish Scrolling",
            };
            type Row<'a> = (usize, &'a str, Option<&'a HotkeySlotStatus>, IconKind, bool);
            let mut capture: Vec<Row> = Vec::new();
            if !idle {
                capture.push((CMD_CAPTURE_ANNOTATE, "Annotated Capture", Some(&snap.annotate), I::Editor, true));
            }
            capture.extend([
                (CMD_CAPTURE_ACTIVE_WIN, "Active Window", Some(&snap.active_window), I::Window, true),
                (CMD_CAPTURE_MONITOR, "Primary Monitor", None, I::Monitor, true),
                (CMD_CAPTURE_ALL, "All Monitors", None, I::Monitors, true),
                (CMD_SCROLLING, scrolling, Some(&snap.scrolling), I::Scrolling, true),
                (CMD_CAPTURE_DELAY_3S, "Delayed Capture (3 s)", None, I::Timer, true),
            ]);
            let repeat = vec![
                (CMD_REPEAT_REGION, "Last Capture Region", Some(&snap.repeat_region), I::Region, snap.has_last_region),
                (CMD_REPEAT_RECORDING, "Last Recording Area", Some(&snap.repeat_recording), I::Camcorder, idle && snap.has_last_recording_area),
            ];
            let mut tools = vec![
                (CMD_OPEN_EDITOR, "Open Editor", None, I::Picture, true),
                (CMD_OPEN_FOLDER, "Open Capture Folder", None, I::Open, true),
            ];
            // Where the latest result is a recording or not shown, the picture has no other place.
            if snap.has_last_capture && latest.is_none_or(|r| r.video) {
                tools.push((CMD_EDIT_LAST, "Edit Last Capture", None, I::Editor, true));
            }
            let mut at = 0;
            for (name, rows) in [("Capture", capture), ("Repeat", repeat), ("Tools", tools)] {
                l.headings.push((name, across(at, s(26.0))));
                at += s(26.0);
                for (cmd, label, slot, icon, enabled) in rows {
                    l.items.push(Item { enabled, ..item(cmd, label, slot, Kind::Command(icon), across(at, row_h)) });
                    at += row_h;
                }
            }
            l.drawer = Some((across(drawer_top, at), at));
            y += at;
        }
        let mut line = |lines: &mut Vec<i32>| {
            lines.push(y + s(4.0));
            y += s(10.0);
            y
        };

        if let Some(r) = latest {
            let top = line(&mut l.lines) + s(2.0);
            let inner = left + s(10.0);
            let preview = RECT { left: inner, top, right: inner + s(84.0), bottom: top + s(50.0) };
            l.preview = Some(preview);
            l.title = RECT { left: preview.right + s(10.0), top, right: right - s(6.0), bottom: top + s(22.0) };
            let mut x = l.title.left - s(10.5);
            let links = [
                (CMD_PLAY_LAST, "Play", 42.0),
                (if r.video { CMD_EDIT_RECORDING } else { CMD_EDIT_LAST }, "Edit", 42.0),
                (CMD_COPY_LAST, "Copy", 48.0),
                (CMD_LAST_FOLDER, "Folder", 54.0),
            ];
            for (cmd, label, w) in links.into_iter().filter(|(cmd, ..)| match *cmd {
                CMD_LAST_FOLDER => r.saved,
                CMD_PLAY_LAST => r.video,
                _ => true,
            }) {
                let rect = RECT { left: x, top: top + s(23.0), right: x + s(w), bottom: top + s(49.0) };
                l.items.push(item(cmd, label, None, Kind::Link, rect));
                x = rect.right;
            }
            y = preview.bottom + s(4.0);
        }

        let mut y = {
            l.lines.push(y + s(4.0));
            y + s(10.0)
        };
        for (cmd, label, on) in [
            (CMD_TOGGLE_CLIPBOARD, "Copy to Clipboard", snap.clipboard_enabled),
            (CMD_TOGGLE_AUTOSAVE, "Auto-Save Locally", snap.auto_save_enabled),
        ] {
            l.items.push(item(cmd, label, None, Kind::Toggle(on), across(y, row_h)));
            y += row_h;
        }
        l.lines.push(y + s(4.0));
        y += s(10.0);
        let h = s(30.0);
        l.items.push(item(CMD_OPEN_SETTINGS, "Settings", None, Kind::Footer, RECT { right: left + s(80.0), ..across(y, h) }));
        l.items.push(item(CMD_EXIT, "Exit", None, Kind::Footer, RECT { left: right - s(56.0), ..across(y, h) }));
        l.height = y + h + s(8.0);
        if let Some((view, all)) = l.drawer {
            // What does not fit is taken from the drawer, and everything below it moves up.
            let less = (l.height - room).clamp(0, (all - s(Self::LOWEST_DRAWER)).max(0));
            let up = |r: &mut RECT| (r.top, r.bottom) = (r.top - less, r.bottom - less);
            l.items.iter_mut().filter(|i| !i.in_drawer() && i.rect.top >= view.bottom).for_each(|i| up(&mut i.rect));
            l.lines.iter_mut().filter(|y| **y >= view.bottom).for_each(|y| *y -= less);
            l.preview.iter_mut().for_each(up);
            up(&mut l.title);
            l.height -= less;
            l.drawer = Some((RECT { bottom: view.bottom - less, ..view }, all));
        }
        l
    }
}

struct MenuInner {
    owner_hwnd: HWND,
    hwnd: HWND,
    snap: TrayMenuSnapshot,
    scale: f32,
    layout: Layout,
    drawer: bool,
    /// Rows of the drawer above its visible part
    scrolled: i32,
    /// Where the pointer took hold of the scroll bar, and `scrolled` then
    dragging: Option<(i32, i32)>,
    /// Not yet a whole notch of the wheel
    wheel: i32,
    /// Where the flyout may be, and whether its lower edge stays in place when it grows.
    work: RECT,
    upwards: bool,
    selected: Option<usize>,
    pointer_inside: bool,
    visible: bool,
}

pub struct TrayMenu {
    inner: Box<MenuInner>,
}

impl TrayMenu {
    pub fn new(owner_hwnd: HWND) -> Result<Self, String> {
        let hinst = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };
        let hwnd = unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(menu_wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: TRAY_MENU_CLASS,
                ..Default::default()
            });
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                TRAY_MENU_CLASS,
                w!("Stillpoint Menu"),
                WS_POPUP,
                0,
                0,
                328,
                420,
                Some(owner_hwnd),
                None,
                Some(hinst.into()),
                None,
            )
            .map_err(|e| format!("CreateWindowExW(tray_menu) failed: {e}"))?
        };
        let mut inner = Box::new(MenuInner {
            owner_hwnd,
            hwnd,
            snap: TrayMenuSnapshot::default(),
            scale: 1.0,
            layout: Layout::default(),
            drawer: false,
            scrolled: 0,
            dragging: None,
            wheel: 0,
            work: RECT { right: i32::MAX / 2, bottom: i32::MAX / 2, ..Default::default() },
            upwards: true,
            selected: None,
            pointer_inside: false,
            visible: false,
        });
        unsafe {
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as *const _, size_of::<u32>() as u32);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *inner as *mut MenuInner as isize);
        }
        Ok(Self { inner })
    }

    pub fn show_at(&mut self, anchor: POINT, snap: TrayMenuSnapshot) {
        let monitors = enumerate_monitors();
        let monitor = monitors
            .iter()
            .find(|m| m.bounds.contains(anchor.x, anchor.y))
            .or_else(|| monitors.iter().find(|m| m.is_primary))
            .or_else(|| monitors.first());
        let m = &mut *self.inner;
        m.scale = monitor.map(|m| m.scale()).unwrap_or(1.0);
        let margin = (8.0 * m.scale).round() as i32;
        if let Some(wa) = monitor.map(|m| m.work_area) {
            m.work = RECT { left: wa.left + margin, top: wa.top + margin, right: wa.right - margin, bottom: wa.bottom - margin };
        }
        m.snap = snap;
        (m.drawer, m.scrolled, m.dragging) = (false, 0, None);
        m.pointer_inside = false;
        m.visible = true;
        m.relayout();
        m.select_first();
        let (w, h) = (m.layout.width, m.layout.height);
        m.upwards = anchor.y - h - margin >= m.work.top;
        let y = if m.upwards { anchor.y - h - margin } else { anchor.y + margin };
        let border: COLORREF = colorref(Palette::new(m.is_dark()).line);
        unsafe {
            let _ = DwmSetWindowAttribute(m.hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, size_of::<COLORREF>() as u32);
        }
        m.keep_out_of_recording();
        m.place(anchor.x - w / 2, y);
        unsafe {
            let _ = ShowWindow(m.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(m.hwnd);
        }
    }

    /// Brings the open flyout up to date, for example the time of a recording.
    pub fn update(&mut self, snap: TrayMenuSnapshot) {
        let m = &mut *self.inner;
        if !m.visible {
            return;
        }
        let other = snap.recording.is_some() != m.snap.recording.is_some();
        m.snap = snap;
        if other {
            (m.drawer, m.scrolled) = (false, 0);
            m.keep_out_of_recording();
        }
        m.refresh();
        if other {
            m.select_first();
        }
    }

    pub fn hide(&mut self) {
        self.inner.hide();
    }

    pub fn is_visible(&self) -> bool {
        self.inner.visible
    }

    pub fn hwnd(&self) -> HWND {
        self.inner.hwnd
    }

    /// Draws the flyout without a window, after checking that nothing overlaps or leaves it.
    pub fn render_for_test(&mut self, snap: TrayMenuSnapshot, drawer: bool, scale: f32, room: i32) -> Result<(u32, u32, Vec<u8>), String> {
        let m = &mut *self.inner;
        (m.snap, m.drawer, m.scale, m.visible, m.scrolled) = (snap, drawer, scale, true, 0);
        m.work = RECT { left: 0, top: 0, right: i32::MAX / 2, bottom: room };
        m.relayout();
        m.select_first();
        let l = &m.layout;
        if l.height > room {
            return Err(format!("The tray flyout is {} high, but only {room} fit", l.height));
        }
        for (i, a) in l.items.iter().enumerate() {
            let (r, high) = (a.rect, if a.in_drawer() { l.drawer.map_or(0, |d| d.1) } else { l.height });
            if r.left < 0 || r.top < 0 || r.right > l.width || r.bottom > high || r.right <= r.left || r.bottom <= r.top {
                return Err(format!("'{}' leaves the tray flyout", a.label));
            }
            let under = l.drawer.is_some_and(|(v, _)| !a.in_drawer() && r.top < v.bottom && r.bottom > v.top);
            if under {
                return Err(format!("'{}' lies under the drawer", a.label));
            }
            for b in l.items[i + 1..].iter().filter(|b| b.in_drawer() == a.in_drawer()) {
                let q = b.rect;
                if r.left < q.right && r.right > q.left && r.top < q.bottom && r.bottom > q.top {
                    return Err(format!("Overlapping TrayMenu items: '{}' overlaps '{}'", a.label, b.label));
                }
            }
        }
        let mut canvas = m.draw()?;
        m.visible = false;
        Ok((canvas.width as u32, canvas.height as u32, canvas.pixels().to_vec()))
    }
}

impl Drop for TrayMenu {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.inner.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.inner.hwnd);
        }
    }
}

impl MenuInner {
    fn is_dark(&self) -> bool {
        self.snap.dark_theme.unwrap_or_else(is_system_dark_mode)
    }

    fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.pointer_inside = false;
        // The picture of the last capture is not needed while nobody looks.
        self.snap.latest = None;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// A flyout opened during a recording must not end up in the video.
    fn keep_out_of_recording(&self) {
        let affinity = if self.snap.recording.is_some() { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
        let _ = unsafe { SetWindowDisplayAffinity(self.hwnd, affinity) };
    }

    fn relayout(&mut self) {
        let selected = self.selected.and_then(|i| self.layout.items.get(i)).map(|i| i.cmd);
        self.layout = Layout::new(&self.snap, self.drawer, self.scale, self.work.bottom - self.work.top);
        self.scrolled = self.scrolled.clamp(0, self.hidden_rows());
        self.selected = selected.and_then(|cmd| self.layout.items.iter().position(|i| i.cmd == cmd));
    }

    /// Capture, or Stop while a recording runs.
    fn select_first(&mut self) {
        let first = if self.snap.recording.is_some() { CMD_STOP_RECORDING } else { CMD_CAPTURE_QUICK };
        self.selected = self.layout.items.iter().position(|i| i.cmd == first);
    }

    fn place(&self, x: i32, y: i32) {
        let (w, h) = (self.layout.width, self.layout.height);
        let x = x.min(self.work.right - w).max(self.work.left);
        let y = y.min(self.work.bottom - h).max(self.work.top);
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_NOCOPYBITS);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Lays out again and resizes the window; the edge at the tray icon stays where it is.
    fn refresh(&mut self) {
        let before = self.layout.height;
        self.relayout();
        if self.layout.height == before {
            return self.redraw();
        }
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut r) };
        self.place(r.left, if self.upwards { r.bottom - self.layout.height } else { r.top });
    }

    fn redraw(&self) {
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn hit_test(&self, pt: POINT) -> Option<usize> {
        let view = self.layout.drawer.map(|d| d.0).filter(|v| pt.y >= v.top && pt.y < v.bottom);
        // In the drawer, rows are counted from its own upper edge.
        let y = view.map_or(pt.y, |v| pt.y - v.top + self.scrolled);
        self.layout.items.iter().position(|i| {
            i.in_drawer() == view.is_some() && pt.x >= i.rect.left && pt.x < i.rect.right && y >= i.rect.top && y < i.rect.bottom
        })
    }

    /// So many pixels of the drawer have no room.
    fn hidden_rows(&self) -> i32 {
        self.layout.drawer.map_or(0, |(view, all)| (all - (view.bottom - view.top)).max(0))
    }

    fn scroll_to(&mut self, row: i32) {
        let row = row.clamp(0, self.hidden_rows());
        if row != self.scrolled {
            self.scrolled = row;
            self.redraw();
        }
    }

    /// Brings the selected command into view, with its heading if it is the first of a group.
    fn show_selected(&mut self) {
        let Some(r) = self.selected.and_then(|i| self.layout.items.get(i)).filter(|i| i.in_drawer()).map(|i| i.rect) else { return };
        let Some((view, _)) = self.layout.drawer else { return };
        let above = self.layout.headings.iter().find(|h| h.1.bottom == r.top).map_or(r.top, |h| h.1.top);
        let edge = (14.0 * self.scale) as i32;
        self.scroll_to(self.scrolled.min(above.max(edge) - edge).max(r.bottom + edge - (view.bottom - view.top)));
    }

    /// The scroll bar: where it runs, and its handle.
    fn scroll_bar(&self) -> Option<(RECT, RECT)> {
        let (view, all) = self.layout.drawer.filter(|_| self.hidden_rows() > 0)?;
        let s = |dip: f32| (dip * self.scale).round() as i32;
        let track = RECT { left: self.layout.width - s(6.0), top: view.top + s(4.0), right: self.layout.width - s(3.0), bottom: view.bottom - s(4.0) };
        let high = track.bottom - track.top;
        let handle = (high * (view.bottom - view.top) / all).max(s(24.0));
        let top = track.top + (high - handle) * self.scrolled / self.hidden_rows();
        Some((track, RECT { top, bottom: top + handle, ..track }))
    }

    /// Takes hold of the scroll bar, which is easier to hit than it is wide.
    fn grab(&mut self, p: POINT) -> bool {
        let Some((track, handle)) = self.scroll_bar() else { return false };
        if p.x < track.left - (4.0 * self.scale) as i32 || p.y < track.top || p.y >= track.bottom {
            return false;
        }
        if p.y < handle.top || p.y >= handle.bottom {
            let free = (track.bottom - track.top - (handle.bottom - handle.top)).max(1);
            self.scroll_to((p.y - track.top - (handle.bottom - handle.top) / 2) * self.hidden_rows() / free);
        }
        self.dragging = Some((p.y, self.scrolled));
        true
    }

    fn drag(&mut self, y: i32) {
        if let (Some((from, scrolled)), Some((track, handle))) = (self.dragging, self.scroll_bar()) {
            let free = (track.bottom - track.top - (handle.bottom - handle.top)).max(1);
            self.scroll_to(scrolled + (y - from) * self.hidden_rows() / free);
        }
    }

    fn move_selection(&mut self, delta: i32) {
        let enabled: Vec<usize> = (0..self.layout.items.len()).filter(|&i| self.layout.items[i].enabled).collect();
        let at = self.selected.and_then(|s| enabled.iter().position(|&i| i == s));
        let next = match at {
            Some(p) => (p as i32 + delta).rem_euclid(enabled.len() as i32) as usize,
            None if delta < 0 => enabled.len() - 1,
            None => 0,
        };
        self.selected = Some(enabled[next]);
        self.show_selected();
        self.redraw();
    }

    fn activate(&mut self, idx: usize) {
        let Some(item) = self.layout.items.get(idx).filter(|i| i.enabled) else { return };
        let (cmd, kind) = (item.cmd, item.kind);
        match cmd {
            CMD_DRAWER => {
                self.drawer = !self.drawer;
                return self.refresh();
            }
            // Switches stay in view, so that several can be changed at once.
            CMD_TOGGLE_CLIPBOARD => self.snap.clipboard_enabled ^= true,
            CMD_TOGGLE_AUTOSAVE => self.snap.auto_save_enabled ^= true,
            CMD_TOGGLE_QUICK_BEHAVIOR => {
                self.snap.quick_behavior = match self.snap.quick_behavior {
                    QuickCaptureBehavior::Instant => QuickCaptureBehavior::Adjustable,
                    QuickCaptureBehavior::Adjustable => QuickCaptureBehavior::Instant,
                };
            }
            _ => {}
        }
        // Pause too: the time shows whether it worked.
        if matches!(kind, Kind::Toggle(_) | Kind::Chip | Kind::Pause { .. }) {
            self.refresh();
        } else {
            self.hide();
        }
        let _ = unsafe { PostMessageW(Some(self.owner_hwnd), WM_COMMAND, WPARAM(cmd), LPARAM(0)) };
    }

    fn draw(&self) -> Result<Canvas, String> {
        let (l, snap) = (&self.layout, &self.snap);
        let p = Palette::new(self.is_dark());
        let s = |dip: f32| (dip * self.scale).round() as i32;
        let mut c = Canvas::new(l.width, l.height, self.scale, p.panel)?;
        c.fill(RECT { left: 0, top: 0, right: l.width, bottom: l.header }, 0.0, p.well);
        for y in &l.lines {
            c.fill(RECT { left: s(14.0), top: *y, right: l.width - s(14.0), bottom: y + s(1.0).max(1) }, 0.0, p.line);
        }

        let mark = RECT { left: s(12.0), top: 0, right: s(32.0), bottom: l.header };
        let name = match &snap.recording {
            Some(now) => {
                let (d, mid) = (s(5.0), (mark.left + mark.right) / 2);
                let dot = RECT { left: mid - d, top: l.header / 2 - d, right: mid + d, bottom: l.header / 2 + d };
                c.fill(dot, 9.0, if now.paused { p.amber } else { p.red });
                if now.paused { "Paused" } else { "Recording" }
            }
            None => {
                c.icon(IconKind::Mark, mark, 20.0, p.ink, p.accent);
                "Stillpoint"
            }
        };
        c.text(name, ui(13.5, 600), p.ink, RECT { left: s(40.0), top: 0, right: s(190.0), bottom: l.header }, DT_LEFT);
        if let (Some((clock, detail)), Some(now)) = (l.time, &snap.recording) {
            c.text(&now.time, mono(32.0), p.ink, clock, DT_CENTER);
            c.text(&now.detail, ui(12.0, 400), p.dim, detail, DT_CENTER);
        }
        if let (Some(r), Some(latest)) = (l.preview, &snap.latest) {
            c.fill(r, 4.0, p.well);
            match &latest.preview {
                Some(picture) => c.preview(picture, r, 4.0),
                None => c.icon(if latest.video { IconKind::Film } else { IconKind::Camera }, r, 22.0, p.dim, p.accent),
            }
            c.text(&latest.title, ui(12.5, 400), p.ink, l.title, DT_LEFT);
        }

        self.draw_items(&mut c, false);
        if let Some((view, all)) = l.drawer {
            // On a sheet of its own, of which a part is shown.
            let mut sheet = Canvas::new(l.width, all, self.scale, p.panel)?;
            for (name, r) in &l.headings {
                let r = RECT { left: r.left + s(10.0), top: r.top + s(6.0), ..*r };
                sheet.text(name, ui(11.5, 600), p.dim, r, DT_LEFT);
            }
            self.draw_items(&mut sheet, true);
            let part = RECT { left: 0, top: self.scrolled, right: l.width, bottom: self.scrolled + view.bottom - view.top };
            c.put(&mut sheet, part, (0, view.top));
            let edge = s(14.0);
            if self.scrolled > 0 {
                c.fade(RECT { left: 0, right: l.width, bottom: view.top + edge, ..view }, p.panel, true);
            }
            if self.scrolled < self.hidden_rows() {
                c.fade(RECT { left: 0, right: l.width, top: view.bottom - edge, ..view }, p.panel, false);
            }
            if let Some((_, handle)) = self.scroll_bar() {
                c.fill(handle, 2.0, if self.dragging.is_some() { p.dim } else { p.faint });
            }
        }
        Ok(c)
    }

    /// The longest shortcuts are written a little smaller, so that they fit beside or under the name.
    fn shortcut_size(&self, c: &Canvas, item: &Item) -> f32 {
        let s = |dip: f32| (dip * self.scale).round() as i32;
        let taken = match item.kind {
            Kind::Big(_) => s(8.0),
            Kind::Command(_) => s(60.0) + c.text_width(&item.label, ui(12.5, 400)),
            _ => s(32.0) + c.text_width(&item.label, ui(12.5, 400)),
        };
        let free = item.rect.right - item.rect.left - taken;
        [10.5, 10.0, 9.5, 9.0].into_iter().find(|size| c.text_width(&item.shortcut, mono(*size)) <= free).unwrap_or(8.5)
    }

    fn draw_items(&self, c: &mut Canvas, in_drawer: bool) {
        let l = &self.layout;
        let p = Palette::new(self.is_dark());
        let s = |dip: f32| (dip * self.scale).round() as i32;
        for (i, item) in l.items.iter().enumerate().filter(|(_, i)| i.in_drawer() == in_drawer) {
            let on = self.selected == Some(i) && item.enabled;
            let r = item.rect;
            let label = RECT { left: r.left + s(10.0), right: r.right - s(10.0), ..r };
            match item.kind {
                Kind::Chip => {
                    c.fill(r, 11.0, p.raise);
                    if on {
                        c.outline(r, 11.0, p.accent);
                    }
                    c.text(&item.label, ui(11.5, 400), if on { p.ink } else { p.dim }, r, DT_CENTER);
                }
                Kind::Big(icon) => {
                    c.fill(r, 9.0, p.raise);
                    if on {
                        c.outline(r, 9.0, p.accent);
                    }
                    let color = if item.cmd == CMD_RECORD { p.red } else { p.accent };
                    // Without a shortcut the icon and the word move to the middle.
                    let spare = (r.bottom - r.top - s(if item.shortcut.is_empty() { 48.0 } else { 64.0 })) / 2;
                    let line = |y: i32, h: f32| RECT { top: y, bottom: y + s(h), ..r };
                    let top = r.top + spare;
                    c.icon(icon, line(top, 26.0), 26.0, color, color);
                    c.text(&item.label, ui(13.5, 600), p.ink, line(top + s(28.0), 20.0), DT_CENTER);
                    let size = self.shortcut_size(c, item);
                    c.text(&item.shortcut, mono(size), if item.conflict { p.amber } else { p.dim }, line(top + s(48.0), 16.0), DT_CENTER);
                }
                Kind::Stop | Kind::Pause { .. } => {
                    let (icon, fill, ink) = match item.kind {
                        Kind::Stop => (IconKind::Stop, if on { STOP_HOVER } else { STOP }, 0xffffff),
                        Kind::Pause { paused: true } => (IconKind::Play, p.raise, p.ink),
                        _ => (IconKind::Pause, p.raise, p.ink),
                    };
                    c.fill(r, 7.0, fill);
                    if on {
                        c.outline(r, 7.0, if item.kind == Kind::Stop { p.ink } else { p.accent });
                    }
                    let start = r.left + (r.right - r.left - s(66.0)) / 2;
                    c.icon(icon, RECT { left: start, right: start + s(16.0), ..r }, 16.0, ink, ink);
                    c.text(&item.label, ui(13.0, 600), ink, RECT { left: start + s(22.0), ..r }, DT_LEFT);
                }
                Kind::Row | Kind::Command(_) | Kind::Drawer | Kind::Toggle(_) | Kind::Footer | Kind::Link => {
                    if on {
                        c.fill(r, 6.0, p.chosen());
                    }
                    let ink = if on { p.accent } else if item.enabled { p.ink } else { p.faint };
                    let mut label = label;
                    if let Kind::Command(icon) = item.kind {
                        let place = RECT { left: label.left, right: label.left + s(18.0), ..r };
                        c.icon(icon, place, 18.0, ink, ink);
                        label.left = place.right + s(10.0);
                    }
                    let size = self.shortcut_size(c, item);
                    let shortcut = c.text_width(&item.shortcut, mono(size));
                    let whole = label;
                    if shortcut > 0 {
                        // The name gives way, never the shortcut, and they never touch.
                        label.right -= shortcut + s(12.0);
                    }
                    match item.kind {
                        Kind::Footer => {
                            let color = if on { p.accent } else if item.cmd == CMD_OPEN_SETTINGS { p.ink } else { p.dim };
                            c.text(&item.label, ui(12.5, 400), color, label, if item.cmd == CMD_EXIT { DT_RIGHT } else { DT_LEFT });
                        }
                        Kind::Link => c.text(&item.label, ui(12.5, 400), p.accent, r, DT_CENTER),
                        _ => c.text(&item.label, ui(12.5, 400), ink, label, DT_LEFT),
                    }
                    let color = if item.conflict { p.amber } else if item.enabled { p.dim } else { p.faint };
                    c.text(&item.shortcut, mono(size), color, whole, DT_RIGHT);
                    if item.kind == Kind::Drawer {
                        let icon = if self.drawer { IconKind::ChevronUp } else { IconKind::ChevronDown };
                        c.icon(icon, RECT { left: r.right - s(28.0), right: r.right - s(8.0), ..r }, 16.0, p.dim, p.dim);
                    }
                    if let Kind::Toggle(checked) = item.kind {
                        let (w, h, pad) = (s(34.0), s(19.0), s(3.0));
                        let (x, y) = (r.right - s(9.0) - w, r.top + (r.bottom - r.top - h) / 2);
                        c.fill(RECT { left: x, top: y, right: x + w, bottom: y + h }, 10.0, if checked { p.accent } else { p.faint });
                        let d = h - 2 * pad;
                        let x = if checked { x + w - pad - d } else { x + pad };
                        c.fill(RECT { left: x, top: y + pad, right: x + d, bottom: y + pad + d }, 10.0, p.panel);
                    }
                }
            }
        }
    }

    fn paint(&self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        if self.visible {
            if let Ok(c) = self.draw() {
                c.show(hdc);
            }
        }
        let _ = unsafe { EndPaint(hwnd, &ps) };
    }
}

fn point(lparam: LPARAM) -> POINT {
    POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 }
}

unsafe extern "system" fn menu_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut MenuInner;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        let st = unsafe { &mut *ptr };
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => st.paint(hwnd),
            WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => st.hide(),
            WM_ACTIVATE => {}
            WM_SETCURSOR => {
                let over = st.pointer_inside && st.selected.and_then(|i| st.layout.items.get(i)).is_some_and(|i| i.enabled);
                unsafe {
                    if let Ok(cursor) = LoadCursorW(None, if over { IDC_HAND } else { IDC_ARROW }) {
                        SetCursor(Some(cursor));
                    }
                }
                return LRESULT(1);
            }
            WM_MOUSEMOVE => {
                if !st.pointer_inside {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    st.pointer_inside = unsafe { TrackMouseEvent(&mut t) }.is_ok();
                }
                if st.dragging.is_some() {
                    st.drag(point(lparam).y);
                    return LRESULT(0);
                }
                let hit = st.hit_test(point(lparam));
                if hit != st.selected {
                    st.selected = hit;
                    st.redraw();
                }
            }
            WM_MOUSELEAVE => st.pointer_inside = false,
            WM_LBUTTONDOWN => {
                if st.grab(point(lparam)) {
                    unsafe { SetCapture(hwnd) };
                    st.redraw();
                }
            }
            WM_CAPTURECHANGED => st.dragging = None,
            WM_MOUSEWHEEL => {
                st.wheel += (wparam.0 >> 16) as i16 as i32;
                // Two rows for a notch; a touchpad sends smaller parts.
                let by = (st.wheel as f32 / 120.0 * 60.0 * st.scale) as i32;
                if by != 0 {
                    st.wheel = 0;
                    st.scroll_to(st.scrolled - by);
                    let mut p = point(lparam);
                    let _ = unsafe { ScreenToClient(hwnd, &mut p) };
                    st.selected = st.hit_test(p);
                    st.redraw();
                }
            }
            WM_LBUTTONUP if st.dragging.take().is_some() => {
                let _ = unsafe { ReleaseCapture() };
                st.redraw();
            }
            WM_LBUTTONUP => {
                if let Some(i) = st.hit_test(point(lparam)) {
                    st.activate(i);
                }
            }
            WM_RBUTTONUP => st.hide(),
            WM_KEYDOWN => match VIRTUAL_KEY(wparam.0 as u16) {
                VK_ESCAPE => st.hide(),
                VK_DOWN | VK_TAB | VK_RIGHT => st.move_selection(1),
                VK_UP | VK_LEFT => st.move_selection(-1),
                VK_HOME | VK_END => {
                    st.selected = None;
                    st.move_selection(if wparam.0 as u16 == VK_HOME.0 { 1 } else { -1 });
                }
                VK_RETURN | VK_SPACE => {
                    if let Some(i) = st.selected {
                        st.activate(i);
                    }
                }
                _ => {}
            },
            _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
        LRESULT(0)
    }));
    result.unwrap_or(LRESULT(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(s: &str) -> HotkeySlotStatus {
        HotkeySlotStatus { configured: s.into(), normalized_display: s.into(), state: HotkeyRuntimeState::RegisteredByStillpoint }
    }

    fn latest(video: bool) -> LatestResult {
        LatestResult {
            title: if video { "Recording, 0:18" } else { "Capture, 5120 × 2160" }.into(),
            video,
            saved: true,
            preview: Preview::build(1600, 900, |x, y| {
                if (x / 200 + y / 180) % 2 == 0 { [180, 120, 60] } else { [240, 235, 230] }
            }),
        }
    }

    fn snap() -> TrayMenuSnapshot {
        TrayMenuSnapshot {
            quick: slot("PrintScreen"), annotate: slot("Shift+PrintScreen"), record: slot("Ctrl+PrintScreen"),
            has_last_recording_area: true, has_last_region: true, has_last_capture: true, latest: Some(latest(false)),
            dark_theme: Some(true), ..Default::default()
        }
    }

    fn recording(paused: bool) -> Option<RecordingNow> {
        Some(RecordingNow { time: "1:05".into(), paused, detail: "5120 × 2160 → 4096 × 1728 · 60 fps · 27 MB".into() })
    }

    /// Every state, drawn without a window. With `STILLPOINT_TEST_PICTURES` set to a folder, the
    /// pictures are saved there.
    #[test]
    fn every_state_fits_and_looks_different() {
        let mut menu = TrayMenu::new(HWND::default()).unwrap();
        let conflict = HotkeySlotStatus {
            state: HotkeyRuntimeState::ExternalConflict { message: String::new(), detected_apps: Vec::new() },
            ..slot("Ctrl+PrintScreen")
        };
        let states = [
            ("idle", snap(), false),
            ("drawer", snap(), true),
            ("video", TrayMenuSnapshot { latest: Some(latest(true)), auto_save_enabled: true, ..snap() }, false),
            ("video-drawer", TrayMenuSnapshot { latest: Some(latest(true)), ..snap() }, true),
            ("unsaved", TrayMenuSnapshot { latest: Some(LatestResult { saved: false, preview: None, ..latest(false) }), ..snap() }, false),
            ("long-drawer", with_long_shortcuts(), true),
            ("first", TrayMenuSnapshot { dark_theme: Some(true), record: conflict, ..Default::default() }, false),
            ("recording", TrayMenuSnapshot { recording: recording(false), ..snap() }, false),
            ("recording-drawer", TrayMenuSnapshot { recording: recording(false), ..snap() }, true),
            ("recording-sound", TrayMenuSnapshot {
                recording: recording(false).map(|r| RecordingNow { detail: "With sound and microphone · 27 MB".into(), ..r }), ..snap()
            }, false),
            ("paused", TrayMenuSnapshot { recording: recording(true), ..snap() }, false),
        ];
        let mut seen: Vec<Vec<u8>> = Vec::new();
        for (name, snap, drawer) in states {
            for (scale, dark) in [(1.0, true), (1.5, false), (2.0, true), (2.0, false), (3.0, true)] {
                let snap = TrayMenuSnapshot { dark_theme: Some(dark), ..snap.clone() };
                let (width, height, mut bgra) = menu.render_for_test(snap.clone(), drawer, scale, i32::MAX / 2).unwrap();
                // On a screen of 1366 x 768 at 125 %, and of 1920 x 1080 at 175 %.
                menu.render_for_test(snap, drawer, scale, (552.0 * scale) as i32).unwrap();
                bgra.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                assert!(!seen.contains(&bgra), "{name}");
                if let Ok(dir) = std::env::var("STILLPOINT_TEST_PICTURES") {
                    let image = stillpoint_output::BgraImage { width, height, bgra: bgra.clone() };
                    let file = format!("menu-{name}-{scale}-{}.png", if dark { "dark" } else { "light" });
                    std::fs::write(std::path::Path::new(&dir).join(file), image.encode_png().unwrap()).unwrap();
                }
                seen.push(bgra);
            }
        }
    }

    /// Whatever the state, every function can be reached with the drawer open.
    #[test]
    fn every_function_is_reachable() {
        let commands = |snap: &TrayMenuSnapshot, drawer: bool, (room, with_latest): (i32, bool)| -> Vec<usize> {
            Layout::build(snap, drawer, 1.0, room, with_latest).items.iter().filter(|i| i.enabled).map(|i| i.cmd).collect()
        };
        let always = [
            CMD_CAPTURE_QUICK, CMD_CAPTURE_ANNOTATE, CMD_CAPTURE_ACTIVE_WIN, CMD_CAPTURE_MONITOR, CMD_CAPTURE_ALL, CMD_REPEAT_REGION,
            CMD_SCROLLING, CMD_CAPTURE_DELAY_3S, CMD_EDIT_LAST, CMD_OPEN_EDITOR, CMD_OPEN_FOLDER, CMD_TOGGLE_CLIPBOARD, CMD_TOGGLE_AUTOSAVE,
            CMD_TOGGLE_QUICK_BEHAVIOR, CMD_OPEN_SETTINGS, CMD_EXIT,
        ];
        for tight in [(2000, true), (480, true), (480, false)] {
            for (snap, more) in [
                (snap(), &[CMD_RECORD, CMD_REPEAT_RECORDING][..]),
                (TrayMenuSnapshot { latest: Some(latest(true)), ..snap() }, &[CMD_RECORD, CMD_REPEAT_RECORDING]),
                (TrayMenuSnapshot { recording: recording(false), ..snap() }, &[CMD_STOP_RECORDING, CMD_PAUSE_RECORDING]),
            ] {
                let there = commands(&snap, true, tight);
                for cmd in always.iter().chain(more) {
                    assert_eq!(there.iter().filter(|c| *c == cmd).count(), 1, "{cmd} with {tight:?}: {there:?}");
                }
            }
        }
        // The latest result has the actions that fit it.
        let wide = (2000, true);
        let first = commands(&TrayMenuSnapshot { latest: Some(latest(true)), ..snap() }, false, wide);
        assert!(first.contains(&CMD_PLAY_LAST) && first.contains(&CMD_EDIT_RECORDING) && first.contains(&CMD_COPY_LAST) && first.contains(&CMD_LAST_FOLDER) && !first.contains(&CMD_EDIT_LAST));
        let cached = LatestResult { saved: false, ..latest(false) };
        let first = commands(&TrayMenuSnapshot { latest: Some(cached), ..snap() }, false, wide);
        assert!(first.contains(&CMD_EDIT_LAST) && first.contains(&CMD_COPY_LAST) && !first.contains(&CMD_LAST_FOLDER) && !first.contains(&CMD_PLAY_LAST));
        assert!(!commands(&snap(), false, wide).contains(&CMD_CAPTURE_ALL));
    }

    /// Every command with the longest shortcut that can be set.
    fn with_long_shortcuts() -> TrayMenuSnapshot {
        let long = || slot("Ctrl+Alt+Shift+PrintScreen");
        TrayMenuSnapshot {
            quick: long(), annotate: long(), record: long(), active_window: long(), repeat_region: long(), repeat_recording: long(), scrolling: long(),
            ..snap()
        }
    }

    #[test]
    fn no_text_is_cut_off() {
        let mut menu = TrayMenu::new(HWND::default()).unwrap();
        let states = [
            snap(),
            with_long_shortcuts(),
            TrayMenuSnapshot { latest: Some(latest(true)), ..with_long_shortcuts() },
            TrayMenuSnapshot { scrolling_now: Some(true), ..with_long_shortcuts() },
            TrayMenuSnapshot { recording: recording(true), ..with_long_shortcuts() },
        ];
        for (n, snap) in states.iter().enumerate() {
            for scale in [1.0, 1.25, 1.5, 2.0, 3.0] {
                for room in [i32::MAX / 2, (552.0 * scale) as i32] {
                    menu.render_for_test(snap.clone(), true, scale, room).unwrap();
                    let (m, c) = (&*menu.inner, menu.inner.draw().unwrap());
                    let l = &m.layout;
                    let s = |dip: f32| (dip * scale).round() as i32;
                    let what = |i: &Item| format!("{} in state {n} at {scale}", i.label);
                    // That the rectangles do not overlap is checked where they are drawn.
                    for i in &l.items {
                        let bold = matches!(i.kind, Kind::Big(_));
                        let label = c.text_width(&i.label, if bold { ui(13.5, 600) } else { ui(12.5, 400) });
                        let wide = i.rect.right - i.rect.left;
                        let shortcut = c.text_width(&i.shortcut, mono(m.shortcut_size(&c, i)));
                        let needed = match i.kind {
                            Kind::Big(_) => label.max(shortcut),
                            Kind::Command(_) => s(48.0) + label + if shortcut > 0 { shortcut + s(12.0) } else { 0 },
                            Kind::Row => s(20.0) + label + if shortcut > 0 { shortcut + s(12.0) } else { 0 },
                            Kind::Toggle(_) => s(62.0) + label,
                            Kind::Drawer => s(46.0) + label,
                            Kind::Link => label,
                            _ => 0,
                        };
                        assert!(needed <= wide, "{} needs {needed} of {wide}", what(i));
                    }
                    if let (Some(_), Some(r)) = (l.preview, &snap.latest) {
                        assert!(c.text_width(&r.title, ui(12.5, 400)) <= l.title.right - l.title.left, "{} at {scale}", r.title);
                        assert!(l.items.iter().filter(|i| i.kind == Kind::Link).all(|i| i.rect.top >= l.title.bottom), "links under the title");
                    }
                }
            }
        }
    }

    /// Neither a shortcut, nor what is possible at the moment, nor a low screen moves a command.
    #[test]
    fn commands_keep_their_places() {
        let order = |snap: &TrayMenuSnapshot, room: i32| -> Vec<(usize, i32)> {
            let l = Layout::new(snap, true, 1.0, room);
            l.items.iter().filter(|i| i.in_drawer()).map(|i| (i.cmd, i.rect.top)).collect()
        };
        let usual = order(&snap(), 2000);
        for snap in [
            with_long_shortcuts(),
            TrayMenuSnapshot { has_last_region: false, has_last_recording_area: false, ..snap() },
            TrayMenuSnapshot { scrolling_now: Some(false), ..snap() },
        ] {
            assert_eq!(order(&snap, 2000), usual);
        }
        assert_eq!(order(&snap(), 552), usual);
        // While something is recorded, annotated capture has no place above the list: it goes first.
        let recorded: Vec<usize> = order(&TrayMenuSnapshot { recording: recording(false), ..snap() }, 2000).iter().map(|c| c.0).collect();
        assert_eq!(recorded[0], CMD_CAPTURE_ANNOTATE);
        assert!(recorded[1..].iter().zip(&usual).all(|(now, before)| *now == before.0));
    }

    #[test]
    fn on_a_low_screen_the_list_scrolls_and_every_command_comes_into_view() {
        let mut menu = TrayMenu::new(HWND::default()).unwrap();
        for scale in [1.0, 1.5, 2.0] {
            for dip in [480.0, 520.0, 552.0] {
                let room = (dip * scale) as i32;
                menu.render_for_test(snap(), true, scale, room).unwrap();
                let m = &mut *menu.inner;
                assert!(m.layout.height <= room, "{} of {room}", m.layout.height);
                assert!(m.hidden_rows() > 0 && m.scroll_bar().is_some());
                let (view, _) = m.layout.drawer.unwrap();
                m.selected = None;
                // Once around downwards, once upwards.
                for delta in [1, -1] {
                    for _ in 0..m.layout.items.len() {
                        m.move_selection(delta);
                        let at = m.selected.unwrap();
                        let i = &m.layout.items[at];
                        if i.in_drawer() {
                            let top = view.top + i.rect.top - m.scrolled;
                            let bottom = top + i.rect.bottom - i.rect.top;
                            assert!(top >= view.top && bottom <= view.bottom, "{} at {scale}", i.label);
                            // The pointer finds the same command there.
                            assert_eq!(m.hit_test(POINT { x: m.layout.width / 2, y: (top + bottom) / 2 }), Some(at));
                        }
                    }
                }
                m.scroll_to(i32::MAX);
                assert_eq!(m.scrolled, m.hidden_rows());
                m.scroll_to(-5);
                assert_eq!(m.scrolled, 0);
            }
        }
    }

    #[test]
    fn the_drawer_opens_in_place_and_keeps_the_selection() {
        let mut menu = TrayMenu::new(HWND::default()).unwrap();
        menu.render_for_test(snap(), false, 1.0, 2000).unwrap();
        let m = &mut *menu.inner;
        let closed = m.layout.height;
        let at = |m: &MenuInner, cmd: usize| m.layout.items.iter().position(|i| i.cmd == cmd).unwrap();
        m.selected = Some(at(m, CMD_DRAWER));
        m.activate(at(m, CMD_DRAWER));
        assert!(m.layout.height > closed + 200);
        assert_eq!(m.selected, Some(at(m, CMD_DRAWER)));
        m.move_selection(1);
        assert_eq!(m.selected, Some(at(m, CMD_CAPTURE_ACTIVE_WIN)));
        m.activate(at(m, CMD_TOGGLE_AUTOSAVE));
        assert!(m.snap.auto_save_enabled && m.drawer);
        m.activate(at(m, CMD_DRAWER));
        assert_eq!(m.layout.height, closed);
    }

    #[test]
    fn an_open_flyout_follows_the_recording() {
        let mut menu = TrayMenu::new(HWND::default()).unwrap();
        menu.render_for_test(snap(), true, 1.0, 2000).unwrap();
        let selected = |m: &TrayMenu| m.inner.selected.map(|i| m.inner.layout.items[i].cmd);
        // Closed: nothing happens.
        menu.update(TrayMenuSnapshot { recording: recording(false), ..snap() });
        assert!(menu.inner.snap.recording.is_none());
        menu.inner.visible = true;
        menu.update(TrayMenuSnapshot { recording: recording(false), ..snap() });
        assert!(!menu.inner.drawer && menu.inner.layout.time.is_some());
        assert_eq!(selected(&menu), Some(CMD_STOP_RECORDING));
        let one = menu.inner.draw().unwrap().pixels().to_vec();
        // The time goes on; what is selected stays selected.
        menu.inner.move_selection(-1);
        let mut now = recording(true);
        now.as_mut().unwrap().time = "1:06".into();
        menu.update(TrayMenuSnapshot { recording: now, ..snap() });
        assert_eq!(selected(&menu), Some(CMD_PAUSE_RECORDING));
        assert!(menu.inner.draw().unwrap().pixels() != one);
        menu.update(snap());
        assert_eq!(selected(&menu), Some(CMD_CAPTURE_QUICK));
        menu.hide();
        assert!(menu.inner.snap.latest.is_none());
    }
}
