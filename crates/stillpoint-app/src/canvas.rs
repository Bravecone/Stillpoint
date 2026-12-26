//! A picture in memory with smooth shapes and Windows text, for windows of the tray program.
//! It has the look of the image editor without loading a graphics driver.

use std::mem::size_of;

use stillpoint_core::protocol::Preview;
use stillpoint_overlay::d2d_draw::IconKind;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::core::{PCWSTR, w};

/// `0xRRGGBB`
pub type Rgb = u32;

/// The colours of the image editor (`editor/render.rs`).
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub panel: Rgb,
    pub well: Rgb,
    pub raise: Rgb,
    pub line: Rgb,
    pub ink: Rgb,
    pub dim: Rgb,
    pub faint: Rgb,
    pub accent: Rgb,
    pub red: Rgb,
    pub amber: Rgb,
}

pub const STOP: Rgb = 0xd93c3c;
pub const STOP_HOVER: Rgb = 0xee5050;

impl Palette {
    pub fn new(dark: bool) -> Self {
        if dark {
            Self {
                panel: 0x252528, well: 0x1f1f21, raise: 0x36363a, line: 0x3a3a3f, ink: 0xf3f3f4, dim: 0xa9a9b0,
                faint: 0x6b6b72, accent: 0x58bdff, red: 0xff6b6b, amber: 0xfbbf24,
            }
        } else {
            Self {
                panel: 0xfdfdfd, well: 0xf4f4f5, raise: 0xe7e7ea, line: 0xd2d2d7, ink: 0x1b1b1d, dim: 0x5d5d65,
                faint: 0xa0a0a8, accent: 0x0878c9, red: 0xd93c3c, amber: 0xb45309,
            }
        }
    }
}

impl Palette {
    /// The ground of a chosen row: the panel with a little of the accent.
    pub fn chosen(&self) -> Rgb {
        let mix = |shift: u32| {
            let (a, b) = ((self.panel >> shift & 0xff) as f32, (self.accent >> shift & 0xff) as f32);
            ((a + (b - a) * 0.17).round() as u32) << shift
        };
        mix(16) | mix(8) | mix(0)
    }
}

pub fn colorref(c: Rgb) -> COLORREF {
    COLORREF((c & 0xff) << 16 | c & 0xff00 | c >> 16)
}

#[derive(Debug, Clone, Copy)]
pub struct Type {
    pub face: PCWSTR,
    pub dip: f32,
    pub weight: i32,
}

pub const fn ui(dip: f32, weight: i32) -> Type {
    Type { face: w!("Segoe UI Variable Text"), dip, weight }
}

pub const fn mono(dip: f32) -> Type {
    Type { face: w!("Cascadia Mono"), dip, weight: 400 }
}

pub struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    pub width: i32,
    pub height: i32,
    scale: f32,
}

impl Canvas {
    pub fn new(width: i32, height: i32, scale: f32, background: Rgb) -> Result<Self, String> {
        let (width, height) = (width.max(1), height.max(1));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).map_err(|e| {
                let _ = DeleteDC(dc);
                format!("drawing surface: {e}")
            })?;
            let old = SelectObject(dc, bitmap.into());
            SetBkMode(dc, TRANSPARENT);
            let mut canvas = Self { dc, bitmap, old, bits: bits.cast(), width, height, scale };
            canvas.pixels().chunks_exact_mut(4).for_each(|p| p[..3].copy_from_slice(&background.to_le_bytes()[..3]));
            Ok(canvas)
        }
    }

    /// Blue, green, red, and an unused byte; top row first.
    #[cfg(test)]
    pub fn dc(&self) -> HDC {
        self.dc
    }

    pub fn pixels(&mut self) -> &mut [u8] {
        unsafe {
            // Windows may still hold back text that was written.
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.width * self.height * 4) as usize)
        }
    }

    /// Puts a part of another picture here: `part.top` of it at the place `(x, y)`.
    pub fn put(&mut self, other: &mut Canvas, part: RECT, (x, y): (i32, i32)) {
        let (from_width, width) = (other.width as usize, self.width as usize);
        let height = (part.bottom.min(other.height) - part.top).min(self.height - y).max(0) as usize;
        let across = (part.right.min(other.width) - part.left).min(self.width - x).max(0) as usize * 4;
        let (from, to) = (other.pixels(), self.pixels());
        for row in 0..height {
            let a = ((part.top as usize + row) * from_width + part.left as usize) * 4;
            let b = ((y as usize + row) * width + x as usize) * 4;
            to[b..b + across].copy_from_slice(&from[a..a + across]);
        }
    }

    /// Lets the picture run out into `color` between two rows; `down` is the end that stays.
    pub fn fade(&mut self, r: RECT, color: Rgb, down: bool) {
        let (w, h, rows) = (self.width, self.height, (r.bottom - r.top).max(1));
        let pixels = self.pixels();
        for (y, x) in (r.top..r.bottom).flat_map(|y| (r.left..r.right).map(move |x| (y, x))) {
            let at = (y - r.top) as f32 / rows as f32;
            Self::mix(pixels, w, h, (x, y), color, 0.92 * if down { 1.0 - at } else { at });
        }
    }

    pub fn show(&self, target: HDC) {
        let _ = unsafe { BitBlt(target, 0, 0, self.width, self.height, Some(self.dc), 0, 0, SRCCOPY) };
    }

    fn mix(pixels: &mut [u8], width: i32, height: i32, (x, y): (i32, i32), color: Rgb, cover: f32) {
        if x < 0 || y < 0 || x >= width || y >= height {
            return;
        }
        let at = ((y * width + x) * 4) as usize;
        for (p, c) in pixels[at..at + 3].iter_mut().zip(color.to_le_bytes()) {
            *p = (*p as f32 + (c as f32 - *p as f32) * cover).round() as u8;
        }
    }

    /// A filled box with round corners; `line` draws only its edge, that many pixels wide.
    fn shape(&mut self, r: RECT, radius: f32, color: Rgb, line: Option<f32>) {
        let (w, h) = (self.width, self.height);
        let half = ((r.right - r.left) as f32 / 2.0, (r.bottom - r.top) as f32 / 2.0);
        let mid = (r.left as f32 + half.0, r.top as f32 + half.1);
        let radius = (radius * self.scale).min(half.0).min(half.1);
        let pixels = self.pixels();
        for (y, x) in (r.top..r.bottom).flat_map(|y| (r.left..r.right).map(move |x| (y, x))) {
            let qx = (x as f32 + 0.5 - mid.0).abs() - half.0 + radius;
            let qy = (y as f32 + 0.5 - mid.1).abs() - half.1 + radius;
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
            let mut cover = (0.5 - d).clamp(0.0, 1.0);
            if let Some(line) = line {
                cover = cover.min((d + line + 0.5).clamp(0.0, 1.0));
            }
            if cover > 0.0 {
                Self::mix(pixels, w, h, (x, y), color, cover);
            }
        }
    }

    pub fn fill(&mut self, r: RECT, radius: f32, color: Rgb) {
        self.shape(r, radius, color, None);
    }

    pub fn outline(&mut self, r: RECT, radius: f32, color: Rgb) {
        let line = self.scale.round().max(1.0);
        self.shape(r, radius, color, Some(line));
    }

    /// An icon in the middle of `r`, `dip` wide.
    pub fn icon(&mut self, icon: IconKind, r: RECT, dip: f32, ink: Rgb, accent: Rgb) {
        let size = (dip * self.scale).round() as i32;
        let (left, top) = ((r.left + r.right - size) / 2, (r.top + r.bottom - size) / 2);
        let (w, h) = (self.width, self.height);
        let pixels = self.pixels();
        stillpoint_overlay::draw_icon_software(icon, size, |x, y, cover, accented| {
            Self::mix(pixels, w, h, (left + x, top + y), if accented { accent } else { ink }, cover);
        });
    }

    pub fn text(&mut self, text: &str, kind: Type, color: Rgb, mut r: RECT, align: DRAW_TEXT_FORMAT) {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        if wide.is_empty() {
            return;
        }
        unsafe {
            let font = self.font(kind);
            let old = SelectObject(self.dc, font.into());
            SetTextColor(self.dc, colorref(color));
            DrawTextW(self.dc, &mut wide, &mut r, align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
            SelectObject(self.dc, old);
            let _ = DeleteObject(font.into());
        }
    }

    /// Width of a text in pixels.
    pub fn text_width(&self, text: &str, kind: Type) -> i32 {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut r = RECT::default();
        if !wide.is_empty() {
            unsafe {
                let font = self.font(kind);
                let old = SelectObject(self.dc, font.into());
                DrawTextW(self.dc, &mut wide, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(self.dc, old);
                let _ = DeleteObject(font.into());
            }
        }
        r.right
    }

    fn font(&self, kind: Type) -> HFONT {
        let height = -(kind.dip * self.scale).round() as i32;
        unsafe {
            CreateFontW(
                height, 0, 0, 0, kind.weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY, 0, kind.face,
            )
        }
    }

    /// A small picture, whole and in the middle of `r`, with round corners.
    pub fn preview(&mut self, p: &Preview, r: RECT, radius: f32) {
        if !p.is_valid() {
            return;
        }
        let (bw, bh) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
        // One of its pixels is half a unit wide: a tiny capture stays tiny.
        let k = (bw / p.width as f32).min(bh / p.height as f32).min((self.scale / 2.0).max(1.0));
        let (w, h) = (((p.width as f32 * k).round() as i32).max(1), ((p.height as f32 * k).round() as i32).max(1));
        let (left, top) = (r.left + (r.right - r.left - w) / 2, r.top + (r.bottom - r.top - h) / 2);
        let at = |x: f32, y: f32, c: usize| {
            let (x, y) = ((x - 0.5).clamp(0.0, p.width as f32 - 1.0), (y - 0.5).clamp(0.0, p.height as f32 - 1.0));
            let (x0, y0) = (x as u32, y as u32);
            let (x1, y1) = ((x0 + 1).min(p.width - 1), (y0 + 1).min(p.height - 1));
            let v = |x: u32, y: u32| p.bgr[((y * p.width + x) * 3) as usize + c] as f32;
            let (fx, fy) = (x.fract(), y.fract());
            (v(x0, y0) * (1.0 - fx) + v(x1, y0) * fx) * (1.0 - fy) + (v(x0, y1) * (1.0 - fx) + v(x1, y1) * fx) * fy
        };
        let (width, height) = (self.width, self.height);
        let radius = (radius * self.scale).min(w as f32 / 2.0).min(h as f32 / 2.0);
        let pixels = self.pixels();
        for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
            // Four samples per pixel are enough between half and double size.
            let sample = |c: usize| {
                let sum: f32 = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)]
                    .iter()
                    .map(|(dx, dy)| at((x as f32 + dx) / k, (y as f32 + dy) / k, c))
                    .sum();
                (sum / 4.0).round() as u32
            };
            let (hw, hh) = (w as f32 / 2.0, h as f32 / 2.0);
            let (qx, qy) = ((x as f32 + 0.5 - hw).abs() - hw + radius, (y as f32 + 0.5 - hh).abs() - hh + radius);
            let cover = (0.5 + radius - qx.max(0.0).hypot(qy.max(0.0))).clamp(0.0, 1.0);
            Self::mix(pixels, width, height, (left + x, top + y), sample(2) << 16 | sample(1) << 8 | sample(0), cover);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}
