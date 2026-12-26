//! The control bar of a scrolling capture: first how to scroll, then size, pause, and finish.
//! It never takes the focus. The pictures show only the scrolled window, so the bar cannot be in
//! them wherever it lies; Windows leaves it out of other captures too.

use std::mem::size_of;

use stillpoint_core::Rect;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

use crate::boundary::{exclude_from_capture, monitor_of};
use crate::canvas::{Canvas, Palette, mono, ui};
use crate::recorder_ui::place_bar;

const WM_MOUSELEAVE: u32 = 0x02A3;
const WIDTH: f32 = 480.0;
const HEIGHT: f32 = 48.0;
/// With a line of text below the buttons
const HEIGHT_WITH_MESSAGE: f32 = 76.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Nothing has started: how should it scroll?
    Setup,
    Running,
    Paused,
    /// It cannot go on by itself. What there is so far is right.
    Trouble,
    Finishing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub stage: Stage,
    /// The user scrolls.
    pub hand: bool,
    /// The program takes no messages, so only the user can scroll it.
    pub hand_only: bool,
    pub from_top: bool,
    pub width: u32,
    pub rows: usize,
    pub segments: usize,
    pub message: Option<String>,
    /// The message needs attention.
    pub warning: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Automatic,
    Manual,
    FromTop,
    Start,
    Close,
    /// On by hand, or automatically again
    Switch,
    /// Pause, go on, or try again
    Pause,
    Finish,
    Cancel,
}

impl View {
    pub fn new(width: u32, hand_only: bool) -> Self {
        let message = hand_only.then(|| "This program runs as administrator. Scroll it yourself.".into());
        Self { stage: Stage::Setup, hand: hand_only, hand_only, from_top: false, width, rows: 0, segments: 0, message, warning: false }
    }

    /// What can be pressed, from left to right, in DIP.
    fn buttons(&self) -> Vec<(Button, f32, f32)> {
        use Button::*;
        match self.stage {
            Stage::Setup => {
                let mut all = vec![(Manual, 108.0, 188.0), (Start, 352.0, 434.0), (Close, 440.0, 472.0)];
                if !self.hand_only {
                    all.push((Automatic, 10.0, 106.0));
                }
                if !self.hand {
                    all.push((FromTop, 204.0, 340.0));
                }
                all
            }
            Stage::Finishing => Vec::new(),
            _ => {
                let mut all = vec![(Pause, 228.0, 312.0), (Finish, 318.0, 402.0), (Cancel, 406.0, 472.0)];
                // Only at rest, or the place could change in between.
                if self.stage != Stage::Running && !self.hand_only {
                    all.push((Switch, 138.0, 222.0));
                }
                all
            }
        }
    }

    fn height(&self) -> f32 {
        if self.message.is_some() { HEIGHT_WITH_MESSAGE } else { HEIGHT }
    }

    /// For screen readers, and for tests.
    fn title(&self) -> &'static str {
        match self.stage {
            Stage::Setup => "Scrolling capture: ready",
            Stage::Running if self.warning => "Scrolling capture: lost",
            Stage::Running => "Scrolling capture: running",
            Stage::Paused => "Scrolling capture: paused",
            Stage::Trouble => "Scrolling capture: stopped",
            Stage::Finishing => "Scrolling capture: finishing",
        }
    }

    fn draw(&self, c: &mut Canvas, p: &Palette, scale: f32, hover: Option<Button>) {
        let s = |d: f32| (d * scale).round() as i32;
        let place = |l: f32, r: f32| RECT { left: s(l), top: s(8.0), right: s(r), bottom: s(40.0) };
        let on_accent = if p.accent == Palette::new(true).accent { 0x10202c } else { 0xffffff };
        let accent_hover = if p.accent == Palette::new(true).accent { 0x7accff } else { 0x2a90d8 };
        let center = DT_CENTER;
        if self.stage == Stage::Setup {
            c.fill(place(8.0, 190.0), 8.0, p.well);
            for (b, name, l, r) in [(Button::Automatic, "Automatic", 10.0, 106.0), (Button::Manual, "Manual", 108.0, 188.0)] {
                let on = (b == Button::Manual) == self.hand;
                let r = RECT { top: s(10.0), bottom: s(38.0), ..place(l, r) };
                if on {
                    c.fill(r, 6.0, p.raise);
                }
                let off = b == Button::Automatic && self.hand_only;
                let ink = if off { p.faint } else if on || hover == Some(b) { p.ink } else { p.dim };
                c.text(name, ui(13.0, if on { 600 } else { 400 }), ink, r, center);
            }
        } else {
            let colour = if self.warning || matches!(self.stage, Stage::Paused | Stage::Trouble) { p.amber } else { p.accent };
            c.fill(RECT { left: s(16.0), top: s(20.0), right: s(24.0), bottom: s(28.0) }, 4.0, colour);
            let size = if self.rows > 0 { format!("{} × {}", self.width, self.rows) } else { "Starting…".into() };
            c.text(&size, mono(12.5), p.ink, RECT { left: s(32.0), top: s(7.0), right: s(136.0), bottom: s(25.0) }, DT_LEFT);
            let below = if self.stage == Stage::Finishing {
                "Saving…".into()
            } else {
                format!("{} segment{}", self.segments, if self.segments == 1 { "" } else { "s" })
            };
            c.text(&below, ui(11.5, 400), p.dim, RECT { left: s(32.0), top: s(24.0), right: s(136.0), bottom: s(41.0) }, DT_LEFT);
        }
        for (b, l, r) in self.buttons() {
            let (r, over) = (place(l, r), hover == Some(b));
            match b {
                Button::Automatic | Button::Manual => {}
                Button::FromTop => {
                    c.text("Start from top", ui(13.0, 400), p.ink, RECT { right: s(300.0), ..r }, DT_LEFT);
                    let track = RECT { left: s(302.0), top: s(15.0), right: s(336.0), bottom: s(33.0) };
                    c.fill(track, 9.0, if self.from_top { if over { accent_hover } else { p.accent } } else if over { p.faint } else { p.raise });
                    let x = s(if self.from_top { 321.0 } else { 305.0 });
                    let knob = RECT { left: x, top: s(18.0), right: x + s(12.0), bottom: s(30.0) };
                    c.fill(knob, 6.0, if self.from_top { on_accent } else { p.ink });
                }
                Button::Start | Button::Finish => {
                    c.fill(r, 7.0, if over { accent_hover } else { p.accent });
                    c.text(if b == Button::Start { "Start" } else { "Finish" }, ui(13.0, 600), on_accent, r, center);
                }
                Button::Close => {
                    if over {
                        c.fill(r, 7.0, p.raise);
                    }
                    c.text("\u{E8BB}", crate::canvas::Type { face: w!("Segoe Fluent Icons"), dip: 11.0, weight: 400 }, if over { p.ink } else { p.dim }, r, center);
                }
                Button::Switch | Button::Pause => {
                    c.fill(r, 7.0, if over { p.line } else { p.raise });
                    let name = match (b, self.stage) {
                        (Button::Switch, _) if self.hand => "Automatic",
                        (Button::Switch, _) => "Manual",
                        (_, Stage::Running) => "Pause",
                        (_, Stage::Paused) => "Resume",
                        _ => "Try again",
                    };
                    c.text(name, ui(13.0, 400), p.ink, r, center);
                }
                Button::Cancel => {
                    if over {
                        c.fill(r, 7.0, p.raise);
                    }
                    c.text("Cancel", ui(13.0, 400), if over { p.ink } else { p.dim }, r, center);
                }
            }
        }
        if let Some(m) = &self.message {
            let r = RECT { left: s(16.0), top: s(44.0), right: s(WIDTH - 12.0), bottom: s(68.0) };
            c.text(m, ui(12.0, 400), if self.warning { p.amber } else { p.dim }, r, DT_LEFT);
        }
    }
}

pub struct ScrollBar {
    pub hwnd: HWND,
    scale: f32,
    palette: Palette,
    view: View,
    hover: Option<Button>,
    tracking: bool,
    /// Lies above the marked area, so it grows upwards.
    above: bool,
    on_press: Box<dyn FnMut(Button)>,
    on_message: Box<dyn FnMut(u32, WPARAM)>,
}

/// Whether any Stillpoint process is making a scrolling capture.
pub fn scrolling_in_progress() -> bool {
    unsafe { FindWindowW(w!("StillpointScrollingBarClass"), None) }.is_ok_and(|h| !h.is_invalid())
}

impl ScrollBar {
    pub fn new(area: Rect, dark: bool, view: View, on_press: Box<dyn FnMut(Button)>, on_message: Box<dyn FnMut(u32, WPARAM)>) -> Result<Box<Self>, String> {
        let monitor = monitor_of(area).ok_or("no screen")?;
        let scale = monitor.scale();
        let s = |dip: f32| (dip * scale).round() as i32;
        let size = (s(WIDTH), s(view.height()));
        let (x, y, _) = place_bar(area, monitor.bounds, monitor.work_area, size, s(10.0));
        let hinst = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
        let class = w!("StillpointScrollingBarClass");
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
                class, &HSTRING::from(view.title()), WS_POPUP, x, y, size.0, size.1, None, None, Some(hinst.into()), None,
            )
        }
        .map_err(|e| format!("controls: {e}"))?;
        exclude_from_capture(hwnd);
        unsafe {
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND as *const _ as *const _, size_of::<u32>() as u32);
        }
        let bar = Box::new(Self {
            hwnd, scale, palette: Palette::new(dark), view, hover: None, tracking: false, above: y < area.top, on_press, on_message,
        });
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*bar as *const Self as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(bar)
    }

    pub fn update(&mut self, view: View) {
        if view == self.view {
            return;
        }
        let (old, new) = (self.view.height(), view.height());
        if view.title() != self.view.title() {
            let _ = unsafe { SetWindowTextW(self.hwnd, &HSTRING::from(view.title())) };
        }
        if view.stage != self.view.stage {
            // Something else is under the pointer now.
            self.hover = None;
        }
        self.view = view;
        if old != new {
            let mut r = RECT::default();
            let s = |dip: f32| (dip * self.scale).round() as i32;
            let _ = unsafe { GetWindowRect(self.hwnd, &mut r) };
            let work = monitor_of(Rect::new(r.left, r.top, r.right, r.bottom)).map(|m| m.work_area);
            let low = work.is_some_and(|w| r.top + s(new) > w.bottom);
            // Back from where it went, so that it does not wander.
            let y = if self.above || low { r.bottom - s(new) } else { r.top };
            self.above |= low;
            let _ = unsafe { SetWindowPos(self.hwnd, None, r.left, y, r.right - r.left, s(new), SWP_NOZORDER | SWP_NOACTIVATE) };
        }
        self.redraw();
    }

    fn redraw(&self) {
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn hit(&self, p: POINT) -> Option<Button> {
        let s = |d: f32| (d * self.scale).round() as i32;
        let inside = |(_, l, r): &(Button, f32, f32)| p.x >= s(*l) && p.x < s(*r) && p.y >= s(8.0) && p.y < s(40.0);
        self.view.buttons().into_iter().find(inside).map(|b| b.0)
    }

    fn paint(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let screen = BeginPaint(self.hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            if let Ok(mut c) = Canvas::new(rc.right, rc.bottom, self.scale, self.palette.panel) {
                self.view.draw(&mut c, &self.palette, self.scale, self.hover);
                c.show(screen);
            }
            let _ = EndPaint(self.hwnd, &ps);
        }
    }
}

impl Drop for ScrollBar {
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
    let bar = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ScrollBar).as_mut() };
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
            if let Some(b) = bar.hit(point(lp)) {
                (bar.on_press)(b);
            }
        }
        WM_CLOSE => (bar.on_press)(Button::Cancel),
        _ => {
            (bar.on_message)(msg, wp);
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every state, drawn without a window. With `STILLPOINT_TEST_PICTURES` set to a folder, the
    /// pictures are saved there.
    #[test]
    fn every_state_of_the_bar_is_whole_and_looks_different() {
        let ready = View::new(1457, false);
        let running = View { stage: Stage::Running, rows: 58_399, segments: 119, ..ready.clone() };
        let lost = |m: &str| View { message: Some(m.into()), warning: true, ..running.clone() };
        let mut states = vec![
            ("ready", ready.clone()),
            ("from-top", View { from_top: true, ..ready.clone() }),
            ("by-hand", View { hand: true, ..ready.clone() }),
            ("administrator", View::new(1457, true)),
            ("starting", View { stage: Stage::Running, ..ready.clone() }),
            ("running", running.clone()),
            ("paused", View { stage: Stage::Paused, ..running.clone() }),
            ("hand-running", View { hand: true, message: Some(crate::scroller::HAND_HINT.into()), ..running.clone() }),
            ("hand-paused", View { hand: true, stage: Stage::Paused, ..running.clone() }),
            ("finishing", View { stage: Stage::Finishing, ..running.clone() }),
        ];
        for m in crate::scroller::messages() {
            states.push(("trouble", View { stage: Stage::Trouble, ..lost(m) }));
        }
        let mut seen: Vec<Vec<u8>> = Vec::new();
        for (i, (name, v)) in states.iter().enumerate() {
            for (dark, scale) in [(true, 2.0), (false, 1.0), (true, 1.5)] {
                let mut c = Canvas::new((WIDTH * scale) as i32, (v.height() * scale) as i32, scale, Palette::new(dark).panel).unwrap();
                v.draw(&mut c, &Palette::new(dark), scale, None);
                if let Some(m) = &v.message {
                    let wide = c.text_width(m, ui(12.0, 400));
                    assert!(wide as f32 <= (WIDTH - 28.0) * scale, "too long at {scale}: {m}");
                }
                assert!(c.text_width("12000 × 60000", mono(12.5)) as f32 <= 104.0 * scale);
                let mut b = v.buttons();
                b.sort_by(|a, b| a.1.total_cmp(&b.1));
                assert!(b.windows(2).all(|w| w[0].2 <= w[1].1) && b.last().is_none_or(|b| b.2 <= WIDTH), "{name}: {b:?}");
                let mut bgra = c.pixels().to_vec();
                bgra.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                if let Ok(dir) = std::env::var("STILLPOINT_TEST_PICTURES") {
                    let image = stillpoint_output::BgraImage { width: c.width as u32, height: c.height as u32, bgra: bgra.clone() };
                    std::fs::write(std::path::Path::new(&dir).join(format!("scroll-{i:02}-{name}-{dark}-{scale}.png")), image.encode_png().unwrap()).unwrap();
                }
                assert!(!seen.contains(&bgra), "{name} looks like another state");
                seen.push(bgra);
            }
        }
    }
}
