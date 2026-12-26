//! Pictures of a part of one window, for scrolling capture. Only this window is in them,
//! whatever lies in front of it or beside it.

use std::time::{Duration, Instant};

use stillpoint_core::Rect;
use stillpoint_core::recording::RecordingTarget;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow};

use crate::capture::{Capture, Source};
use crate::gpu::{Gpu, monitor_for};
use crate::{During, Res};

/// Blue, green, red, 255; top row first.
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

enum How {
    /// Windows Graphics Capture
    Shown { gpu: Box<Gpu>, capture: Capture, copy: ID3D11Texture2D },
    /// Asks the window to draw itself: for tests on an invisible desktop, where nothing is shown
    /// that could be captured.
    Drawn,
}

pub struct WindowPart {
    window: HWND,
    how: How,
    /// Size of the whole window. The part is only right as long as it stays the same.
    size: (u32, u32),
    /// The part, counted from the upper left corner of the window.
    part: (u32, u32, u32, u32),
}

/// Where the window can be seen, without its shadow.
fn bounds(window: HWND, drawn: bool) -> Option<Rect> {
    let mut r = RECT::default();
    let size = size_of::<RECT>() as u32;
    unsafe {
        if drawn || DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut r).cast(), size).is_err() {
            GetWindowRect(window, &mut r).ok()?;
        }
    }
    Some(Rect::new(r.left, r.top, r.right, r.bottom)).filter(|r| !r.is_empty())
}

impl WindowPart {
    /// `area` is on the screen. What of it lies outside the window is left out.
    pub fn open(window: isize, area: Rect) -> Res<Self> {
        let hwnd = HWND(window as _);
        let drawn = std::env::var_os(stillpoint_core::SYNTHETIC_DESKTOP_TEST_ENV).is_some();
        let all = bounds(hwnd, drawn).ok_or("The window was closed.")?;
        let r = area.clamp_to(all);
        if r.width() < 16 || r.height() < 64 {
            return Err("The marked area is too small.".into());
        }
        let part = ((r.left - all.left) as u32, (r.top - all.top) as u32, r.width() as u32, r.height() as u32);
        let mut size = (all.width() as u32, all.height() as u32);
        let how = if drawn {
            How::Drawn
        } else {
            let (monitor, _) = monitor_for(r).ok_or("The marked area is on no screen.")?;
            let gpu = Gpu::for_monitor(monitor)?;
            let source = Source::open(&RecordingTarget::Window { hwnd: window, bounds: area })
                .map_err(|_| "This window cannot be captured by itself.")?;
            size = source.size;
            if part.0 + part.2 > size.0 || part.1 + part.3 > size.1 {
                return Err("This window cannot be captured by itself.".into());
            }
            let capture = Capture::start(&gpu, &source, 60, false, |_| false)?;
            let how = D3D11_TEXTURE2D_DESC {
                Width: part.2,
                Height: part.3,
                MipLevels: 1,
                ArraySize: 1,
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            let mut copy = None;
            unsafe { gpu.device.CreateTexture2D(&how, None, Some(&mut copy)) }.during("memory for a picture")?;
            How::Shown { gpu: Box::new(gpu), capture, copy: copy.ok_or("no memory for a picture")? }
        };
        Ok(Self { window: hwnd, how, size, part })
    }

    /// The part on the screen now, for a window that may have been moved. `None` while it cannot
    /// be seen.
    pub fn area(&self) -> Option<Rect> {
        if unsafe { !IsWindow(Some(self.window)).as_bool() || IsIconic(self.window).as_bool() } {
            return None;
        }
        let all = bounds(self.window, matches!(self.how, How::Drawn))?;
        Some(Rect::from_xywh(all.left + self.part.0 as i32, all.top + self.part.1 as i32, self.part.2 as i32, self.part.3 as i32))
    }

    pub fn picture(&self) -> Res<Pixels> {
        if !unsafe { IsWindow(Some(self.window)) }.as_bool() {
            return Err("The window was closed.".into());
        }
        let bgra = match &self.how {
            How::Drawn => self.drawn()?,
            How::Shown { gpu, capture, copy } => {
                let begin = Instant::now();
                loop {
                    if let Some(px) = capture.with_latest(|tex, size, _| self.read(gpu, copy, tex, size))? {
                        break px;
                    }
                    if begin.elapsed() > Duration::from_secs(3) {
                        return Err("Windows gives no picture of this window.".into());
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        };
        Ok(Pixels { width: self.part.2, height: self.part.3, bgra })
    }

    fn check(&self, size: (u32, u32)) -> Res<()> {
        if size == self.size { Ok(()) } else { Err("The size of the window changed.".into()) }
    }

    fn read(&self, gpu: &Gpu, copy: &ID3D11Texture2D, tex: &ID3D11Texture2D, size: (u32, u32)) -> Res<Vec<u8>> {
        self.check(size)?;
        let (x, y, w, h) = self.part;
        let row = w as usize * 4;
        let mut px = Vec::with_capacity(row * h as usize);
        unsafe {
            let part = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
            gpu.context.CopySubresourceRegion(copy, 0, 0, 0, 0, tex, 0, Some(&part));
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.context.Map(copy, 0, D3D11_MAP_READ, 0, Some(&mut m)).during("reading a picture")?;
            for y in 0..h as usize {
                px.extend_from_slice(std::slice::from_raw_parts(m.pData.cast::<u8>().add(y * m.RowPitch as usize), row));
            }
            gpu.context.Unmap(copy, 0);
        }
        px.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        Ok(px)
    }

    fn drawn(&self) -> Res<Vec<u8>> {
        let all = bounds(self.window, true).ok_or("The window was closed.")?;
        self.check((all.width() as u32, all.height() as u32))?;
        let (w, h) = (all.width(), all.height());
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let (left, top, width, height) = (self.part.0 as usize, self.part.1 as usize, self.part.2 as usize, self.part.3 as usize);
        let mut px = Vec::with_capacity(width * height * 4);
        let drawn = unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).during("memory for a picture");
            let drawn = bitmap.map(|bitmap| {
                let old = SelectObject(dc, bitmap.into());
                // 2: also what is drawn by the graphics card
                let drawn = PrintWindow(self.window, dc, PRINT_WINDOW_FLAGS(2)).as_bool();
                let _ = GdiFlush();
                let all = std::slice::from_raw_parts(bits.cast::<u8>(), w as usize * h as usize * 4);
                for row in all.chunks_exact(w as usize * 4).skip(top).take(height) {
                    px.extend(row[left * 4..(left + width) * 4].chunks_exact(4).flat_map(|p| [p[0], p[1], p[2], 255]));
                }
                SelectObject(dc, old);
                let _ = DeleteObject(bitmap.into());
                drawn
            });
            let _ = DeleteDC(dc);
            drawn?
        };
        if drawn { Ok(px) } else { Err("The window does not draw itself.".into()) }
    }
}
