//! Scrolls another program and takes pictures of it, for a scrolling capture. Nothing is sent to
//! the real mouse or keyboard, and nothing to any other window.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use stillpoint_core::Rect;
use stillpoint_record::WindowPart;
use stillpoint_scroll::run::{Page, Position, Wish};
use stillpoint_scroll::stitch::Image;
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::scroller::Shared;

const NOTCH: i32 = 120;
/// Otherwise a question about the position waits up to 2 s while the program is busy.
const PATIENCE_MS: u32 = 400;

/// Programs that run as administrator take no messages from others.
pub fn takes_messages(window: HWND) -> bool {
    let sent = unsafe { PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0)) };
    !sent.is_err_and(|e| e.code() == ERROR_ACCESS_DENIED.to_hresult())
}

/// The window that gets the wheel: the innermost one at a point.
fn wheel_target(root: HWND, at: POINT) -> HWND {
    let mut h = root;
    loop {
        let mut p = at;
        let _ = unsafe { ScreenToClient(h, &mut p) };
        let c = unsafe { RealChildWindowFromPoint(h, p) };
        // A browser's inner window hands the wheel on to the outer one, which would count it twice.
        if c.is_invalid() || c == h || class_of(c).starts_with("Chrome_") || class_of(c).starts_with("Intermediate D3D") {
            return h;
        }
        h = c;
    }
}

fn class_of(h: HWND) -> String {
    let mut name = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut name) };
    String::from_utf16_lossy(&name[..n.max(0) as usize])
}

/// The scrollable element that Windows UI Automation knows at a place. Only positions are read,
/// never any text.
struct Scrollable {
    pattern: IUIAutomationScrollPattern,
    area: Rect,
}

impl Scrollable {
    fn find(root: HWND, at: POINT) -> windows::core::Result<Option<Self>> {
        unsafe {
            let ui: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            let _ = ui.SetTransactionTimeout(PATIENCE_MS);
            let top = ui.ElementFromHandle(root)?;
            let scrolls = ui.CreatePropertyCondition(UIA_ScrollVerticallyScrollablePropertyId, &true.into())?;
            let all = top.FindAll(TreeScope_Subtree, &scrolls)?;
            let mut best: Option<(i64, Self)> = None;
            for i in 0..all.Length()? {
                let Ok(e) = all.GetElement(i) else { continue };
                let Ok(r) = e.CurrentBoundingRectangle() else { continue };
                let area = Rect::new(r.left, r.top, r.right, r.bottom);
                if !area.contains(at.x, at.y) {
                    continue;
                }
                let Ok(pattern) = e.GetCurrentPatternAs(UIA_ScrollPatternId) else { continue };
                let size = area.width() as i64 * area.height() as i64;
                if best.as_ref().is_none_or(|b| size <= b.0) {
                    best = Some((size, Self { pattern, area }));
                }
            }
            Ok(best.map(|b| b.1))
        }
    }

    /// A browser needs a moment to know all its areas: the same answer twice.
    fn settled(root: HWND, at: POINT) -> Option<Self> {
        let begin = Instant::now();
        let mut before: Option<Self> = None;
        while begin.elapsed() < Duration::from_secs(3) {
            let now = Self::find(root, at).ok().flatten();
            if before.as_ref().zip(now.as_ref()).is_some_and(|(a, b)| a.area == b.area) {
                return now;
            }
            // Twice nothing is an answer too.
            if before.is_none() && now.is_none() && begin.elapsed() > Duration::from_millis(500) {
                return None;
            }
            before = now;
            std::thread::sleep(Duration::from_millis(250));
        }
        before
    }

    fn position(&self) -> Option<Position> {
        let (percent, view) = unsafe { (self.pattern.CurrentVerticalScrollPercent().ok()?, self.pattern.CurrentVerticalViewSize().ok()?) };
        let seen = self.area.height() as f64;
        (percent >= 0.0 && view > 0.0 && view < 100.0).then(|| Position { percent, range: seen / (view / 100.0) - seen })
    }
}

/// Reads the position all the time in a thread of its own, so that no picture has to wait for it.
pub struct Watch {
    /// The row, and since when it is there
    row: Arc<Mutex<Option<(f64, Instant)>>>,
    stop: Arc<AtomicBool>,
}

impl Watch {
    /// The row, once it has stayed the same for a while.
    pub fn at_rest(&self, time: Duration) -> Option<f64> {
        let row = *self.row.lock().unwrap();
        row.filter(|r| r.1.elapsed() >= time).map(|r| r.0)
    }

    /// Whether the program tells its position at all.
    pub fn tells(&self) -> bool {
        self.row.lock().unwrap().is_some()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub struct LivePage {
    window: HWND,
    part: WindowPart,
    scrollable: Option<Scrollable>,
    /// Where it was before anything was scrolled
    start: Option<Position>,
    /// Notches of the wheel that lead back to the first picture
    pub below: i32,
    scrolled: bool,
    begin: Instant,
    shared: Arc<Shared>,
}

impl LivePage {
    pub fn open(window: isize, part: WindowPart, shared: Arc<Shared>) -> Self {
        Self { window: HWND(window as _), part, scrollable: None, start: None, below: 0, scrolled: false, begin: Instant::now(), shared }
    }

    fn middle(&self) -> Result<POINT, String> {
        let r = self.part.area().ok_or("The window cannot be seen any more.")?;
        Ok(POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 })
    }

    /// Asked only for automatic scrolling: some programs work harder once somebody has asked.
    pub fn find_position(&mut self) -> Result<(), String> {
        if self.scrollable.is_none() {
            self.scrollable = Scrollable::settled(self.window, self.middle()?);
            self.start = self.scrollable.as_ref().and_then(Scrollable::position);
        }
        Ok(())
    }

    pub fn watch(&self) -> Result<Watch, String> {
        let (window, at) = (self.window.0 as isize, self.middle()?);
        let watch = Watch { row: Arc::default(), stop: Arc::default() };
        let (row, stop) = (watch.row.clone(), watch.stop.clone());
        std::thread::spawn(move || {
            let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
            let Some(s) = Scrollable::settled(HWND(window as _), at) else { return };
            while !stop.load(Ordering::Relaxed) {
                let now = s.position().map(|p| p.row());
                let mut row = row.lock().unwrap();
                if now != row.map(|r| r.0) {
                    *row = now.map(|now| (now, Instant::now()));
                }
                drop(row);
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        Ok(watch)
    }

    /// Back to where it was before. Without a position by the wheel, to where the picture begins.
    pub fn restore(&mut self) {
        match self.start {
            _ if !self.scrolled => {}
            Some(p) => drop(self.go(p.percent)),
            None => drop(self.turn(-self.below)),
        }
    }
}

impl Page for LivePage {
    fn picture(&mut self) -> Result<Image, String> {
        // A minimised window keeps its last picture, which would look like the end.
        self.part.area().ok_or("The window cannot be seen any more.")?;
        let p = self.part.picture()?;
        Ok(Image { w: p.width as usize, h: p.height as usize, px: p.bgra })
    }

    fn turn(&mut self, notches: i32) -> Result<(), String> {
        let at = self.middle()?;
        let target = wheel_target(self.window, at);
        self.scrolled = true;
        let lp = LPARAM(((at.y as u16 as u32) << 16 | at.x as u16 as u32) as i32 as isize);
        for _ in 0..notches.abs() {
            // A positive turn of the wheel goes up.
            let wp = WPARAM(((-NOTCH * notches.signum()) as i16 as u16 as usize) << 16);
            unsafe { PostMessageW(Some(target), WM_MOUSEWHEEL, wp, lp) }.map_err(|_| "This program cannot be scrolled from here.")?;
        }
        Ok(())
    }

    fn position(&mut self) -> Option<Position> {
        self.scrollable.as_ref()?.position()
    }

    fn go(&mut self, percent: f64) -> Result<(), String> {
        self.scrolled = true;
        let Some(s) = &self.scrollable else { return Ok(()) };
        // A browser can answer later than the time limit although it does scroll. The pictures
        // and the position show where it is, so an error here says nothing.
        let _ = unsafe { s.pattern.SetScrollPercent(UIA_ScrollPatternNoScroll, percent.clamp(0.0, 100.0)) };
        Ok(())
    }

    fn clock(&self) -> u64 {
        self.begin.elapsed().as_millis() as u64
    }

    fn nap(&mut self, ms: u64) {
        self.shared.wait(Duration::from_millis(ms));
    }

    fn wish(&mut self) -> Wish {
        self.shared.wish()
    }

    fn progress(&mut self, rows: usize, segments: usize) {
        self.shared.progress(rows, segments);
    }
}
