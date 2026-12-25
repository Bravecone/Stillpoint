//! The small control bar shown while recording. Windows leaves it out of captures
//! (`WDA_EXCLUDEFROMCAPTURE`), and it never takes the focus. The frame is in `boundary.rs`.

use std::mem::size_of;

use stillpoint_core::recording::{RecordingTarget, clock};
use stillpoint_core::Rect;
use stillpoint_record::SoundSource;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::boundary::{AMBER, RED, exclude_from_capture, monitor_of};

const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_TICK: usize = 1;
const PANEL: COLORREF = COLORREF(0x001F1612);
const HOVER: COLORREF = COLORREF(0x00483629);
const TEXT: COLORREF = COLORREF(0x00FCF6F1);
const DIM: COLORREF = COLORREF(0x00BEA898);
const LEVEL: COLORREF = COLORREF(0x0080DE4A);
const STOP_FILL: COLORREF = COLORREF(0x003C3CD9);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    PauseOrResume,
    Stop,
    Discard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarState {
    Recording,
    Paused,
    Finishing,
}

pub struct ControlBar {
    pub hwnd: HWND,
    scale: f32,
    state: BarState,
    seconds: f64,
    warning: bool,
    /// What is heard, each with its level from 0 to 1.
    sound: Vec<(SoundSource, f32)>,
    hover: Option<Action>,
    /// The first click on Discard only asks; this many ticks remain to confirm.
    confirm: u32,
    tracking: bool,
    on_action: Box<dyn FnMut(Action)>,
    on_message: Box<dyn FnMut(u32, WPARAM, LPARAM)>,
}

const WIDTH: f32 = 252.0;
/// More for every source of sound.
const SOURCE: f32 = 30.0;
const HEIGHT: f32 = 44.0;

/// Below the area, above it, or (when neither fits) inside at the bottom of the screen.
/// The second value tells whether the bar covers part of the area.
pub fn place_bar(area: Rect, screen: Rect, work: Rect, (w, h): (i32, i32), gap: i32) -> (i32, i32, bool) {
    let x = (area.right - w).clamp(work.left + gap, (work.right - w - gap).max(work.left + gap));
    if area.bottom + gap + h <= work.bottom {
        return (x, area.bottom + gap, false);
    }
    if area.top - gap - h >= screen.top {
        return (x, area.top - gap - h, false);
    }
    for left in [area.left - gap - w, area.right + gap] {
        if left >= work.left && left + w <= work.right {
            return (left, (area.bottom - h).clamp(work.top + gap, (work.bottom - h - gap).max(work.top + gap)), false);
        }
    }
    (work.left + (work.width() - w) / 2, work.bottom - h - gap, true)
}

/// Height of the level display. Equal steps are equally large changes for the ear; below -54 dB
/// it stays empty.
fn meter(level: f32) -> f32 {
    ((20.0 * level.max(1e-6).log10() + 54.0) / 54.0).clamp(0.0, 1.0)
}

/// Whether any Stillpoint process is recording or finishing a recording.
pub fn recording_in_progress() -> bool {
    unsafe { FindWindowW(w!("StillpointRecordingBarClass"), None) }.is_ok_and(|h| !h.is_invalid())
}

impl ControlBar {
    pub fn new(
        target: &RecordingTarget,
        sound: &[SoundSource],
        on_action: Box<dyn FnMut(Action)>,
        on_message: Box<dyn FnMut(u32, WPARAM, LPARAM)>,
    ) -> Result<Box<Self>, String> {
        let area = target.bounds();
        let monitor = monitor_of(area).ok_or("no screen")?;
        let scale = monitor.scale();
        let s = |dip: f32| (dip * scale).round() as i32;
        let size = (s(WIDTH + SOURCE * sound.len() as f32), s(HEIGHT));
        let (x, y, covers) = place_bar(area, monitor.bounds, monitor.work_area, size, s(10.0));

        let hinst = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
        let class = w!("StillpointRecordingBarClass");
        let hwnd = unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(bar_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            });
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class, w!("Stillpoint recording"), WS_POPUP, x, y, size.0, size.1, None, None, Some(hinst.into()), None,
            )
        }
        .map_err(|e| format!("recording controls: {e}"))?;
        let hidden = exclude_from_capture(hwnd);
        unsafe {
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND as *const _ as *const _, size_of::<u32>() as u32);
        }

        let mut bar = Box::new(Self {
            hwnd, scale, state: BarState::Recording, seconds: 0.0, warning: false,
            sound: sound.iter().map(|s| (*s, 0.0)).collect(), hover: None,
            confirm: 0, tracking: false, on_action, on_message,
        });
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *bar as *mut Self as isize);
            // Without the exclusion the bar would be in the file: better no bar than that.
            if hidden || !covers {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            SetTimer(Some(hwnd), TIMER_TICK, 250, None);
        }
        Ok(bar)
    }

    pub fn is_shown(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    pub fn update(&mut self, state: BarState, seconds: f64, warning: bool, level: impl Fn(SoundSource) -> f32) {
        self.sound.iter_mut().for_each(|(source, now)| *now = level(*source));
        self.state = state;
        self.seconds = seconds;
        self.warning = warning;
        self.redraw();
    }

    fn redraw(&self) {
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn button(&self, a: Action) -> RECT {
        let s = |d: f32| ((d + SOURCE * self.sound.len() as f32) * self.scale).round() as i32;
        let v = |d: f32| (d * self.scale).round() as i32;
        let (l, r) = match a {
            Action::PauseOrResume => (92.0, 126.0),
            Action::Stop => (130.0, 208.0),
            Action::Discard => (212.0, 246.0),
        };
        RECT { left: s(l), top: v(5.0), right: s(r), bottom: v(HEIGHT - 5.0) }
    }

    fn hit(&self, p: POINT) -> Option<Action> {
        if self.state == BarState::Finishing {
            return None;
        }
        [Action::PauseOrResume, Action::Stop, Action::Discard].into_iter().find(|a| {
            let r = self.button(*a);
            p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
        })
    }

    fn click(&mut self, a: Action) {
        if a == Action::Discard && self.confirm == 0 {
            self.confirm = 12;
            return self.redraw();
        }
        self.confirm = 0;
        (self.on_action)(a);
    }

    fn paint(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let screen = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let dc = CreateCompatibleDC(Some(screen));
            let bmp = CreateCompatibleBitmap(screen, rc.right, rc.bottom);
            let old = SelectObject(dc, bmp.into());
            self.draw(dc, rc);
            let _ = BitBlt(screen, 0, 0, rc.right, rc.bottom, Some(dc), 0, 0, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn draw(&self, dc: HDC, rc: RECT) {
        let s = |d: f32| (d * self.scale).round() as i32;
        let fill = |r: RECT, c: COLORREF, round: i32| unsafe {
            let brush = CreateSolidBrush(c);
            let (ob, op) = (SelectObject(dc, brush.into()), SelectObject(dc, GetStockObject(NULL_PEN)));
            let _ = RoundRect(dc, r.left, r.top, r.right + 1, r.bottom + 1, round, round);
            SelectObject(dc, ob);
            SelectObject(dc, op);
            let _ = DeleteObject(brush.into());
        };
        let write = |text: &str, face: PCWSTR, size: f32, weight: i32, c: COLORREF, r: RECT, f: DRAW_TEXT_FORMAT| unsafe {
            let font = CreateFontW(
                -s(size), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY, 0, face,
            );
            let old = SelectObject(dc, font.into());
            SetTextColor(dc, c);
            SetBkMode(dc, TRANSPARENT);
            let mut r = r;
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            if !wide.is_empty() {
                DrawTextW(dc, &mut wide, &mut r, f | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
            }
            SelectObject(dc, old);
            let _ = DeleteObject(font.into());
        };
        let (ui, icons) = (w!("Segoe UI Variable Text"), w!("Segoe Fluent Icons"));
        fill(RECT { left: -1, top: -1, right: rc.right + 1, bottom: rc.bottom + 1 }, PANEL, 0);

        let paused = self.state != BarState::Recording;
        // A steady dot when paused, a blinking one while recording.
        if paused || (self.seconds * 2.0) as u64 % 4 != 3 {
            let d = s(11.0);
            let (x, y) = (s(14.0), (rc.bottom - d) / 2);
            fill(RECT { left: x, top: y, right: x + d, bottom: y + d }, if paused || self.warning { AMBER } else { RED }, d);
        }
        for (i, (source, level)) in self.sound.iter().enumerate() {
            let left = 90.0 + SOURCE * i as f32;
            let icon = if *source == SoundSource::System { "\u{E767}" } else { "\u{E720}" };
            write(icon, icons, 14.0, 400, TEXT, RECT { left: s(left), top: 0, right: s(left + 18.0), bottom: rc.bottom }, DT_LEFT);
            let (top, bottom, x) = (s(13.0), s(HEIGHT - 13.0), s(left + 19.0));
            fill(RECT { left: x, top, right: x + s(3.0), bottom }, HOVER, 0);
            let high = if paused { 0 } else { ((bottom - top) as f32 * meter(*level)).round() as i32 };
            if high > 0 {
                fill(RECT { left: x, top: bottom - high, right: x + s(3.0), bottom }, if *level > 0.97 { AMBER } else { LEVEL }, 0);
            }
        }
        let time = RECT { left: s(33.0), top: 0, right: s(92.0), bottom: rc.bottom };
        write(&clock(self.seconds), ui, 15.0, 600, TEXT, time, DT_LEFT);
        if self.state == BarState::Finishing {
            let r = RECT { left: s(94.0 + SOURCE * self.sound.len() as f32), top: 0, right: rc.right - s(12.0), bottom: rc.bottom };
            return write("Saving…", ui, 14.0, 400, DIM, r, DT_LEFT);
        }
        if self.confirm > 0 {
            let r = RECT { left: self.button(Action::PauseOrResume).left, top: 0, right: self.button(Action::Stop).right, bottom: rc.bottom };
            write("Delete recording?", ui, 13.0, 400, TEXT, r, DT_LEFT);
        }
        for a in [Action::PauseOrResume, Action::Stop, Action::Discard] {
            if self.confirm > 0 && a != Action::Discard {
                continue;
            }
            let r = self.button(a);
            let hover = self.hover == Some(a);
            match a {
                Action::Stop => fill(r, if hover { RED } else { STOP_FILL }, s(12.0)),
                Action::Discard if self.confirm > 0 => fill(r, STOP_FILL, s(12.0)),
                _ if hover => fill(r, HOVER, s(12.0)),
                _ => {}
            }
            match a {
                Action::PauseOrResume => write(if self.state == BarState::Paused { "\u{E768}" } else { "\u{E769}" }, icons, 15.0, 400, TEXT, r, DT_CENTER),
                Action::Discard => write("\u{E74D}", icons, 15.0, 400, TEXT, r, DT_CENTER),
                Action::Stop => {
                    let q = s(10.0);
                    let (x, y) = (r.left + s(13.0), (rc.bottom - q) / 2);
                    fill(RECT { left: x, top: y, right: x + q, bottom: y + q }, TEXT, s(2.0));
                    write("Stop", ui, 14.0, 600, TEXT, RECT { left: r.left + s(31.0), ..r }, DT_LEFT);
                }
            }
        }
    }
}

impl Drop for ControlBar {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn point(l: LPARAM) -> POINT {
    POINT { x: (l.0 as i16) as i32, y: ((l.0 >> 16) as i16) as i32 }
}

unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let bar = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ControlBar).as_mut() };
    let Some(bar) = bar else { return unsafe { DefWindowProcW(hwnd, msg, wp, lp) } };
    match msg {
        WM_PAINT => bar.paint(),
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        // Everything that is not a button moves the bar.
        WM_NCHITTEST => {
            let mut p = point(lp);
            let _ = unsafe { ScreenToClient(hwnd, &mut p) };
            return LRESULT(if bar.hit(p).is_some() { HTCLIENT } else { HTCAPTION } as isize);
        }
        WM_MOUSEMOVE => {
            if !bar.tracking {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                bar.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
            }
            let hover = bar.hit(point(lp));
            if hover != bar.hover {
                bar.hover = hover;
                bar.redraw();
            }
        }
        WM_MOUSELEAVE => {
            (bar.tracking, bar.hover) = (false, None);
            bar.redraw();
        }
        WM_LBUTTONUP => {
            if let Some(a) = bar.hit(point(lp)) {
                bar.click(a);
            }
        }
        WM_TIMER if wp.0 == TIMER_TICK => {
            bar.confirm = bar.confirm.saturating_sub(1);
            (bar.on_message)(msg, wp, lp);
        }
        WM_CLOSE => (bar.on_action)(Action::Stop),
        _ => {
            (bar.on_message)(msg, wp, lp);
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drawn without showing a window. With `STILLPOINT_TEST_PICTURES` set, pictures are saved there.
    #[test]
    fn every_source_is_shown_with_its_level() {
        use SoundSource::{Microphone, System};
        assert_eq!((meter(0.0), meter(1.0)), (0.0, 1.0));
        assert!(meter(0.01) > 0.2 && meter(0.1) > 0.6, "speech must be visible");
        let mut seen: Vec<Vec<u8>> = Vec::new();
        for (name, sound, state) in [
            ("silent", vec![], BarState::Recording),
            ("system", vec![(System, 0.3)], BarState::Recording),
            ("both", vec![(System, 0.99), (Microphone, 0.05)], BarState::Recording),
            ("quiet", vec![(System, 0.0), (Microphone, 0.0)], BarState::Recording),
            ("paused", vec![(System, 0.5), (Microphone, 0.5)], BarState::Paused),
            ("finishing", vec![(System, 0.5), (Microphone, 0.5)], BarState::Finishing),
        ] {
            let scale = 2.0;
            let bar = ControlBar {
                hwnd: HWND::default(), scale, state, seconds: 65.0, warning: false, sound, hover: None, confirm: 0,
                tracking: false, on_action: Box::new(|_| {}), on_message: Box::new(|_, _, _| {}),
            };
            let (w, h) = (((WIDTH + SOURCE * bar.sound.len() as f32) * scale) as i32, (HEIGHT * scale) as i32);
            let discard = bar.button(Action::Discard);
            assert!(discard.right < w && bar.button(Action::PauseOrResume).left as f32 >= (90.0 + SOURCE * bar.sound.len() as f32) * scale);
            let mut c = crate::canvas::Canvas::new(w, h, scale, 0).unwrap();
            bar.draw(c.dc(), RECT { left: 0, top: 0, right: w, bottom: h });
            let mut bgra = c.pixels().to_vec();
            bgra.chunks_exact_mut(4).for_each(|p| p[3] = 255);
            if let Ok(dir) = std::env::var("STILLPOINT_TEST_PICTURES") {
                let image = stillpoint_output::BgraImage { width: w as u32, height: h as u32, bgra: bgra.clone() };
                std::fs::write(std::path::Path::new(&dir).join(format!("bar-{name}.png")), image.encode_png().unwrap()).unwrap();
            }
            assert!(!seen.contains(&bgra), "{name}");
            seen.push(bgra);
        }
    }

    #[test]
    fn the_bar_avoids_the_recorded_area_when_there_is_room() {
        let (screen, work) = (Rect::new(0, 0, 5120, 2160), Rect::new(0, 0, 5120, 2064));
        let size = (504, 88);
        assert_eq!(place_bar(Rect::new(1000, 500, 3000, 1500), screen, work, size, 20), (2496, 1520, false));
        assert_eq!(place_bar(Rect::new(1000, 500, 3000, 2160), screen, work, size, 20), (2496, 392, false));
        // Full height, but room beside it.
        let (x, y, covers) = place_bar(Rect::new(1000, 0, 3000, 2160), screen, work, size, 20);
        assert_eq!((x, covers), (476, false));
        assert!(y + size.1 <= work.bottom);
        assert!(place_bar(screen, screen, work, size, 20).2);
        // A narrow area at the left edge keeps the bar on the screen.
        assert_eq!(place_bar(Rect::new(0, 100, 200, 300), screen, work, size, 20).0, 20);
    }

    /// Every state of the bar, drawn without a window. With `STILLPOINT_TEST_PICTURES` set to a
    /// folder, the pictures are saved there.
    #[test]
    fn every_state_of_the_bar_looks_different() {
        let mut bar = ControlBar {
            hwnd: HWND::default(), scale: 2.0, state: BarState::Recording, seconds: 65.0, warning: false, sound: Vec::new(),
            hover: None, confirm: 0, tracking: false, on_action: Box::new(|_| {}), on_message: Box::new(|_, _, _| {}),
        };
        let (w, h) = ((WIDTH * 2.0) as i32, (HEIGHT * 2.0) as i32);
        let mut seen: Vec<Vec<u8>> = Vec::new();
        for (name, state, confirm) in [
            ("recording", BarState::Recording, 0),
            ("paused", BarState::Paused, 0),
            ("discard", BarState::Recording, 5),
            ("finishing", BarState::Finishing, 0),
        ] {
            (bar.state, bar.confirm) = (state, confirm);
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            unsafe {
                let screen = GetDC(None);
                let (dc, bmp) = (CreateCompatibleDC(Some(screen)), CreateCompatibleBitmap(screen, w, h));
                let old = SelectObject(dc, bmp.into());
                bar.draw(dc, RECT { left: 0, top: 0, right: w, bottom: h });
                SelectObject(dc, old);
                let mut info = BITMAPINFO::default();
                info.bmiHeader = BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default()
                };
                GetDIBits(dc, bmp, 0, h as u32, Some(bgra.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                ReleaseDC(None, screen);
            }
            bgra.chunks_exact_mut(4).for_each(|p| p[3] = 255);
            assert!(!seen.contains(&bgra), "{name}");
            if let Ok(dir) = std::env::var("STILLPOINT_TEST_PICTURES") {
                let image = stillpoint_output::BgraImage { width: w as u32, height: h as u32, bgra: bgra.clone() };
                std::fs::write(std::path::Path::new(&dir).join(format!("bar-{name}.png")), image.encode_png().unwrap()).unwrap();
            }
            seen.push(bgra);
        }
    }
}
