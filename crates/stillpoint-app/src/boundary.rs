//! The frame around what is being recorded: blue until the first picture, red while recording,
//! amber while paused.
//!
//! It must never be in the file, for two independent reasons:
//! - Windows leaves it out of captures (`WDA_EXCLUDEFROMCAPTURE`), which is checked again and again.
//! - It lies outside the recorded area. Only where the area touches the edge of the screen there
//!   is no room outside; without the exclusion, those sides are not shown.
//!
//! A recorded window is captured by itself, so nothing around or above it can be in the file.
//!
//! The frame is four narrow windows rather than one large one with a hole, because Windows
//! keeps a picture of every window in memory, 44 MB for a 5120 × 2160 screen.

use std::cell::Cell;

use stillpoint_core::geometry::{frame_around, frame_thickness};
use stillpoint_core::recording::RecordingTarget;
use stillpoint_core::{MonitorInfo, Rect};
use stillpoint_windows::{enumerate_monitors, get_virtual_screen_bounds, visible_bounds_for_hwnd};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

pub const RED: COLORREF = COLORREF(0x004C4CEF);
pub const AMBER: COLORREF = COLORREF(0x0024BFFB);
/// The accent colours of the selection, dark and light.
const BLUE: [COLORREF; 2] = [COLORREF(0x00F8BD38), COLORREF(0x00C78402)];

const WM_FOLLOW: u32 = WM_APP + 1;
const TIMER_CHECK: usize = 1;
/// Distance to the recorded area while the exclusion fails: scaling mixes in neighbouring pixels.
const APART: i32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Preparing,
    Recording,
    Paused,
    /// The recording has ended.
    Off,
}

pub struct Boundary {
    sides: [HWND; 4],
    target: RecordingTarget,
    blue: COLORREF,
    phase: Cell<Phase>,
    placed: Cell<Option<[Option<Rect>; 4]>>,
    hooks: Vec<HWINEVENTHOOK>,
}

thread_local! {
    /// The recorded window and the window that is told when it moves.
    static FOLLOWED: Cell<(isize, isize)> = const { Cell::new((0, 0)) };
}

/// Asks Windows to leave the window out of captures, and whether it does.
pub fn exclude_from_capture(hwnd: HWND) -> bool {
    let _ = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) };
    is_excluded(hwnd)
}

fn is_excluded(hwnd: HWND) -> bool {
    let mut now = 0u32;
    unsafe { GetWindowDisplayAffinity(hwnd, &mut now) }.is_ok() && now == WDA_EXCLUDEFROMCAPTURE.0
}

fn overlap(a: Rect, b: Rect) -> i64 {
    a.intersect(b).map_or(0, |r| r.width() as i64 * r.height() as i64)
}

pub fn monitor_of(area: Rect) -> Option<MonitorInfo> {
    enumerate_monitors().into_iter().max_by_key(|m| overlap(m.bounds, area))
}

/// The four sides, top, bottom, left, right. `None` for a side that must not be shown.
fn sides(target: &RecordingTarget, area: Rect, monitor: &MonitorInfo, excluded: bool) -> [Option<Rect>; 4] {
    let t = frame_thickness(monitor.scale());
    let window = matches!(target, RecordingTarget::Window { .. });
    // Below a maximised window is the taskbar, which would cover the frame.
    let limits = if window && area.clamp_to(monitor.work_area) == area { monitor.work_area } else { monitor.bounds };
    let apart = if window || excluded { 0 } else { APART };
    let kept = Rect::new(area.left - apart, area.top - apart, area.right + apart, area.bottom + apart);
    let (o, i) = frame_around(kept, limits, t);
    [
        Rect::new(o.left, o.top, o.right, i.top),
        Rect::new(o.left, i.bottom, o.right, o.bottom),
        Rect::new(o.left, i.top, i.left, i.bottom),
        Rect::new(i.right, i.top, o.right, i.bottom),
    ]
    .map(|r| {
        let safe = window || excluded || overlap(r, area) == 0;
        // What lies beyond the edge of the screen could only appear on the next one.
        (!r.is_empty() && safe && (window || overlap(r, monitor.bounds) > 0)).then_some(r)
    })
}

fn is_topmost(hwnd: HWND) -> bool {
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

/// Where the window can be seen, or `None` while it is minimised, hidden, or on another desktop.
fn window_area(hwnd: HWND) -> Option<Rect> {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut cloaked = 0u32;
        let asked = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        if asked.is_ok() && cloaked != 0 {
            return None;
        }
    }
    visible_bounds_for_hwnd(hwnd, get_virtual_screen_bounds()).map(|b| b.0)
}

impl Boundary {
    /// Shows the frame in blue, exactly where the selection showed it.
    pub fn new(target: RecordingTarget, dark: bool) -> Result<Box<Self>, String> {
        let hinst = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
        unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(side_proc),
                hInstance: hinst.into(),
                lpszClassName: w!("StillpointRecordingFrameClass"),
                ..Default::default()
            });
        }
        let window = matches!(target, RecordingTarget::Window { .. });
        // The frame of a window lies directly above that window, not above everything.
        let level = if window { WINDOW_EX_STYLE::default() } else { WS_EX_TOPMOST };
        let mut frame = Box::new(Self {
            sides: [HWND::default(); 4],
            target,
            blue: BLUE[!dark as usize],
            phase: Cell::new(Phase::Preparing),
            placed: Cell::new(None),
            hooks: Vec::new(),
        });
        for i in 0..4 {
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_LAYERED | level,
                    w!("StillpointRecordingFrameClass"), w!("Preparing to record"), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst.into()), None,
                )
            }
            .map_err(|e| format!("recording frame: {e}"))?;
            frame.sides[i] = hwnd;
            exclude_from_capture(hwnd);
            unsafe {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*frame as *const Self as isize);
            }
        }
        if let RecordingTarget::Window { hwnd, .. } = target {
            FOLLOWED.set((hwnd, frame.sides[0].0 as isize));
            let mut pid = 0;
            let thread = unsafe { GetWindowThreadProcessId(HWND(hwnd as _), Some(&mut pid)) };
            // Only this window's own thread: moved, resized, minimised, hidden, brought to the front.
            for (from, to) in [(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND), (EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE)] {
                let hook = unsafe { SetWinEventHook(from, to, None, Some(on_window_event), pid, thread, WINEVENT_OUTOFCONTEXT) };
                if !hook.is_invalid() && thread != 0 {
                    frame.hooks.push(hook);
                }
            }
        }
        // Not every change is reported, for example by programs running as administrator.
        unsafe { SetTimer(Some(frame.sides[0]), TIMER_CHECK, 250, None) };
        frame.refresh();
        Ok(frame)
    }

    pub fn set(&self, phase: Phase) {
        if self.phase.replace(phase) == phase {
            return;
        }
        self.refresh();
        let name = match phase {
            Phase::Preparing => w!("Preparing to record"),
            Phase::Recording => w!("Recording"),
            Phase::Paused => w!("Recording paused"),
            Phase::Off => w!(""),
        };
        for h in self.sides {
            unsafe {
                // Tests read the state here: Windows hides the colours from them too.
                let _ = SetWindowTextW(h, name);
                let _ = InvalidateRect(Some(h), None, false);
                let _ = UpdateWindow(h);
            }
        }
    }

    fn colour(&self) -> COLORREF {
        match self.phase.get() {
            Phase::Preparing => self.blue,
            Phase::Paused => AMBER,
            Phase::Recording | Phase::Off => RED,
        }
    }

    fn paint(&self, side: HWND, dc: HDC) {
        unsafe {
            let mut all = Default::default();
            let _ = GetClientRect(side, &mut all);
            let brush = CreateSolidBrush(self.colour());
            FillRect(dc, &all, brush);
            let _ = DeleteObject(brush.into());
        }
    }

    /// Puts the frame where the recorded area is now.
    fn refresh(&self) {
        let window = match self.target {
            RecordingTarget::Window { hwnd, .. } => Some(HWND(hwnd as _)),
            RecordingTarget::Region { .. } => None,
        };
        let area = match (self.phase.get(), window) {
            (Phase::Off, _) => None,
            (_, Some(hwnd)) => window_area(hwnd),
            (_, None) => Some(self.target.bounds()),
        };
        let excluded = self.sides.iter().all(|h| is_excluded(*h) || exclude_from_capture(*h));
        let places = area
            .and_then(|a| monitor_of(a).map(|m| sides(&self.target, a, &m, excluded)))
            .unwrap_or_default();
        let level = window.filter(|_| area.is_some()).and_then(|w| self.level_above(w));
        if self.placed.replace(Some(places)) == Some(places) && level.is_none() {
            return;
        }
        // All four at once, or the frame would come apart while the window moves.
        unsafe {
            let Ok(mut batch) = BeginDeferWindowPos(4) else { return };
            let mut after = level;
            for (h, place) in self.sides.iter().zip(places) {
                let mut flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER;
                if after.is_none() {
                    flags |= SWP_NOZORDER;
                }
                flags |= if place.is_some() { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE };
                let r = place.unwrap_or(Rect::new(0, 0, 0, 0));
                match DeferWindowPos(batch, *h, after, r.left, r.top, r.width(), r.height(), flags) {
                    Ok(b) => batch = b,
                    Err(_) => return self.placed.set(None),
                }
                after = after.map(|_| *h);
            }
            if EndDeferWindowPos(batch).is_err() {
                self.placed.set(None);
            }
        }
    }

    /// What the frame has to be put behind to lie directly above `target`; `None` if it already does.
    fn level_above(&self, target: HWND) -> Option<HWND> {
        let topmost = is_topmost(target);
        if topmost != is_topmost(self.sides[0]) {
            let level = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
            for h in self.sides {
                let _ = unsafe { SetWindowPos(h, Some(level), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER) };
            }
        }
        let mut above = unsafe { GetWindow(target, GW_HWNDPREV) }.ok();
        let mut own = 0;
        while let Some(h) = above.filter(|h| self.sides.contains(h)) {
            own += 1;
            above = unsafe { GetWindow(h, GW_HWNDPREV) }.ok();
        }
        if own == 4 {
            return None;
        }
        // Behind an always-on-top window a normal one would become always-on-top too.
        Some(match above {
            Some(h) if is_topmost(h) == topmost => h,
            _ if topmost => HWND_TOPMOST,
            _ => HWND_TOP,
        })
    }
}

impl Drop for Boundary {
    fn drop(&mut self) {
        FOLLOWED.set((0, 0));
        unsafe {
            for h in &self.hooks {
                let _ = UnhookWinEvent(*h);
            }
            for h in self.sides.iter().filter(|h| !h.is_invalid()) {
                SetWindowLongPtrW(*h, GWLP_USERDATA, 0);
                let _ = DestroyWindow(*h);
            }
        }
    }
}

unsafe extern "system" fn on_window_event(_: HWINEVENTHOOK, _: u32, hwnd: HWND, object: i32, _: i32, _: u32, _: u32) {
    let (target, side) = FOLLOWED.get();
    if object == OBJID_WINDOW.0 && target != 0 && hwnd.0 as isize == target {
        let _ = unsafe { PostMessageW(Some(HWND(side as _)), WM_FOLLOW, WPARAM(0), LPARAM(0)) };
    }
}

unsafe extern "system" fn side_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let frame = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Boundary).as_ref() };
    match (msg, frame) {
        (WM_NCHITTEST, _) => return LRESULT(HTTRANSPARENT as isize),
        (WM_FOLLOW, Some(f)) => f.refresh(),
        (WM_TIMER, Some(f)) if wp.0 == TIMER_CHECK => f.refresh(),
        (WM_ERASEBKGND, _) => return LRESULT(1),
        (WM_PAINT, Some(f)) => unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            f.paint(hwnd, dc);
            let _ = EndPaint(hwnd, &ps);
        },
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(0, 0, 5120, 2160);

    fn monitor() -> MonitorInfo {
        MonitorInfo { bounds: SCREEN, work_area: Rect::new(0, 0, 5120, 2064), dpi_x: 192, dpi_y: 192, is_primary: true }
    }

    #[test]
    fn the_frame_never_covers_a_recorded_area_that_windows_would_not_exclude() {
        for area in [
            SCREEN, Rect::new(0, 0, 900, 700), Rect::new(100, 100, 900, 700), Rect::new(1, 1, 5119, 2159),
            Rect::new(3, 100, 900, 2160), Rect::new(4220, 1460, 5120, 2160), Rect::new(10, 10, 12, 12),
        ] {
            let region = RecordingTarget::Region { bounds: area };
            let shown: Vec<_> = sides(&region, area, &monitor(), false).into_iter().flatten().collect();
            assert!(shown.iter().all(|s| overlap(*s, area) == 0), "{area:?}: {shown:?}");
            // With the exclusion all four sides are there, on the screen, and just outside where possible.
            let all = sides(&region, area, &monitor(), true).map(Option::unwrap);
            assert!(all.iter().all(|s| s.clamp_to(SCREEN) == *s), "{area:?}: {all:?}");
            let inside = all.iter().filter(|s| overlap(**s, area) > 0).count();
            let at_edge = area.left < 4 || area.top < 4 || area.right > 5116 || area.bottom > 2156;
            assert_eq!(inside > 0, at_edge, "{area:?}: {all:?}");
        }
        let full = RecordingTarget::Region { bounds: SCREEN };
        assert_eq!(sides(&full, SCREEN, &monitor(), false), [None; 4]);
    }

    #[test]
    fn a_maximised_window_keeps_its_whole_frame_above_the_taskbar() {
        let area = monitor().work_area;
        let target = RecordingTarget::Window { hwnd: 1, bounds: area };
        // Only the window itself is captured, so this does not depend on the exclusion.
        for excluded in [true, false] {
            let all = sides(&target, area, &monitor(), excluded).map(Option::unwrap);
            assert!(all.iter().all(|s| s.clamp_to(area) == *s), "{all:?}");
        }
        // Partly beyond the screen: that side stays with the window.
        let area = Rect::new(-300, 200, 600, 900);
        assert_eq!(sides(&target, area, &monitor(), true)[2], Some(Rect::new(-304, 200, -300, 900)));
    }

    /// On a desktop of its own, so that nothing appears on the user's.
    #[test]
    fn the_frame_follows_its_window_and_stays_directly_above_it() {
        use windows::Win32::System::StationsAndDesktops::*;
        std::thread::spawn(|| unsafe {
            let name: Vec<u16> = format!("StillpointFrame{}\0", std::process::id()).encode_utf16().collect();
            let access = 0x1000_0000; // GENERIC_ALL
            let desktop = CreateDesktopW(windows::core::PCWSTR(name.as_ptr()), None, None, DESKTOP_CONTROL_FLAGS(0), access, None).unwrap();
            SetThreadDesktop(desktop).unwrap();
            // The areas below are in physical pixels, as in the program.
            stillpoint_windows::enable_per_monitor_v2_dpi();
            let make = |x, y, w, h| {
                CreateWindowExW(WS_EX_NOACTIVATE, w!("STATIC"), w!(""), WS_POPUP | WS_VISIBLE, x, y, w, h, None, None, None, None).unwrap()
            };
            let pump = || {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            };
            let bounds = |h: HWND| {
                let mut r = Default::default();
                GetWindowRect(h, &mut r).unwrap();
                Rect::new(r.left, r.top, r.right, r.bottom)
            };
            // Generous for a busy computer. The timer alone would need up to 250 ms.
            let until = |what: &str, f: &dyn Fn() -> bool| {
                let from = std::time::Instant::now();
                while !f() {
                    assert!(from.elapsed().as_secs() < 5, "{what}");
                    pump();
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                from.elapsed()
            };

            let window = make(200, 150, 500, 400);
            let monitor = monitor_of(bounds(window)).unwrap();
            let target = RecordingTarget::Window { hwnd: window.0 as isize, bounds: bounds(window) };
            let f = Boundary::new(target, true).unwrap();
            let around = || {
                let want = sides(&target, bounds(window), &monitor, true).map(Option::unwrap);
                f.sides.iter().zip(want).all(|(h, r)| IsWindowVisible(*h).as_bool() && bounds(*h) == r)
            };
            let above = || {
                let mut h = window;
                let four = [0; 4].map(|_| {
                    h = GetWindow(h, GW_HWNDPREV).unwrap_or_default();
                    h
                });
                f.sides.iter().all(|s| four.contains(s))
            };
            let shown = || f.sides.iter().any(|h| IsWindowVisible(*h).as_bool());
            let to = |x, y, w, h| SetWindowPos(window, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
            let level = |h: HWND, after: HWND| SetWindowPos(h, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).unwrap();
            // What each state paints, without a window.
            let painted = |phase| {
                f.set(phase);
                let screen = GetDC(None);
                let (dc, bmp) = (CreateCompatibleDC(Some(screen)), CreateCompatibleBitmap(screen, 600, 8));
                let old = SelectObject(dc, bmp.into());
                f.paint(f.sides[0], dc);
                let colour = GetPixel(dc, 1, 1);
                SelectObject(dc, old);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                ReleaseDC(None, screen);
                colour
            };
            assert_eq!([Phase::Paused, Phase::Recording, Phase::Preparing].map(painted), [AMBER, RED, BLUE[0]]);
            assert!(around() && above() && f.sides.iter().all(|h| is_excluded(*h)));

            let mut times = Vec::new();
            // Always inside a screen of 1024 × 768: beyond the edge, only the visible part is framed.
            for i in 1..=20 {
                to(200 + i * 5, 150 + i * 5, 500 + i * 7, 400);
                times.push(until("follows", &around));
            }
            times.sort();
            assert!(times[10].as_millis() < 100, "told by Windows, not only by the timer: {times:?}");

            let other = make(250, 200, 200, 200);
            level(other, HWND_TOP);
            until("behind a window in front of the recorded one", &above);
            assert_ne!(GetWindow(window, GW_HWNDPREV).unwrap(), other);
            level(window, HWND_TOP);
            until("brought to the front", &above);
            level(window, HWND_TOPMOST);
            until("always on top", &|| above() && f.sides.iter().all(|h| is_topmost(*h)));
            level(window, HWND_NOTOPMOST);
            until("ordinary again", &|| above() && f.sides.iter().all(|h| !is_topmost(*h)));

            let _ = ShowWindow(window, SW_SHOWMINNOACTIVE);
            until("minimised", &|| !shown());
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            until("restored", &around);
            let work = monitor.work_area;
            to(work.left, work.top, work.width(), work.height());
            until("filling the screen", &around);
            f.set(Phase::Off);
            assert!(!shown());
            f.set(Phase::Recording);
            assert!(around());
            let _ = DestroyWindow(window);
            until("closed", &|| !shown());
            let sides = f.sides;
            drop(f);
            assert!(sides.iter().all(|h| !IsWindow(Some(*h)).as_bool()));
            let _ = DestroyWindow(other);
        })
        .join()
        .unwrap();
    }
}
