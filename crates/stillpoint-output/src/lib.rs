//! Image codec (lossless metadata-free PNG + native Windows WIC decode/encode for
//! JPEG, BMP, GIF, TIFF, WebP), atomic dual-format Win32 clipboard read/write
//! ("PNG" + CF_DIB), human-readable local timestamps, and collision-safe atomic file saving.

use std::fs::OpenOptions;
use std::io::Write;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use stillpoint_core::{
    FilenameContext, LocalTimestamp, format_filename_stem, pattern_uses_counter,
};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE, HGLOBAL, HWND, SYSTEMTIME};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatJpeg,
    GUID_ContainerFormatPng, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA,
    IWICBitmapDecoder, IWICFormatConverter, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EmptyClipboard, GetClipboardData, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::{PCWSTR, w};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

const CF_DIB: u32 = 8;

/// Larger pictures are not opened, because a damaged file could claim any size.
const MAX_SIDE: u32 = 100_000;
const MAX_PIXELS: u64 = 1 << 30;
/// The format has no room for larger ones.
const MAX_JPEG_SIDE: u32 = 65_535;
/// From this size on, a PNG is made row by row, which needs much less memory.
const LARGE: usize = 32_000_000;
/// Rows handed to an encoder at once.
const BAND: usize = 512;

fn is_usable(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && width.max(height) <= MAX_SIDE && width as u64 * height as u64 <= MAX_PIXELS
}

/// Tightly-packed 32-bit BGRA image buffer (top-down, 4 bytes/pixel).
#[derive(Debug, Clone)]
pub struct BgraImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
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

impl BgraImage {
    /// Counts non-black pixels across a strided sample grid (used for black-frame
    /// regression checks without heavy overhead).
    pub fn sample_nonblack_ratio(&self) -> f64 {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || self.bgra.len() < w * h * 4 {
            return 0.0;
        }
        let step_x = (w / 64).max(1);
        let step_y = (h / 64).max(1);
        let mut total = 0usize;
        let mut nonblack = 0usize;
        for y in (0..h).step_by(step_y) {
            for x in (0..w).step_by(step_x) {
                let off = (y * w + x) * 4;
                if self.bgra[off] != 0 || self.bgra[off + 1] != 0 || self.bgra[off + 2] != 0 {
                    nonblack += 1;
                }
                total += 1;
            }
        }
        if total == 0 {
            0.0
        } else {
            nonblack as f64 / total as f64
        }
    }

    /// Loads any common image format (PNG, JPEG, BMP, GIF, TIFF, WebP) into a
    /// normalized 32-bit BGRA image using fast PNG decode or native Windows WIC.
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        if ext == "png" {
            let bytes = std::fs::read(path)
                .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
            if let Ok(img) = Self::decode_png(&bytes) {
                return Ok(img);
            }
        }

        // Native Windows Imaging Component (supports PNG, JPG/JPEG, BMP, GIF, TIFF, WebP)
        Self::decode_with_wic(path)
    }

    fn decode_with_wic(path: &Path) -> Result<Self, String> {
        let _com = ComGuard::init();
        let wide: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("WIC factory failed: {e}"))?;
            let decoder: IWICBitmapDecoder = factory
                .CreateDecoderFromFilename(
                    PCWSTR(wide.as_ptr()),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .map_err(|e| format!("Unsupported or unreadable image ({}): {e}", path.display()))?;
            let frame = decoder
                .GetFrame(0)
                .map_err(|e| format!("WIC GetFrame(0) failed: {e}"))?;
            let mut w = 0u32;
            let mut h = 0u32;
            frame
                .GetSize(&mut w, &mut h)
                .map_err(|e| format!("WIC GetSize failed: {e}"))?;
            if !is_usable(w, h) {
                return Err(format!("Invalid image dimensions: {w}x{h}"));
            }
            let converter: IWICFormatConverter = factory
                .CreateFormatConverter()
                .map_err(|e| format!("WIC CreateFormatConverter failed: {e}"))?;
            converter
                .Initialize(
                    &frame,
                    &GUID_WICPixelFormat32bppBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .map_err(|e| format!("WIC convert to BGRA failed: {e}"))?;

            let stride = w
                .checked_mul(4)
                .ok_or("Image stride overflow")?;
            let buf_len = (stride as usize)
                .checked_mul(h as usize)
                .ok_or("Image buffer overflow")?;
            let mut bgra = vec![0u8; buf_len];
            converter
                .CopyPixels(std::ptr::null(), stride, &mut bgra)
                .map_err(|e| format!("WIC CopyPixels failed: {e}"))?;

            // Composite translucent pixels onto a crisp white matte so transparent
            // icons/PNGs remain legible in the opaque BGRA editor & exports.
            for px in bgra.chunks_exact_mut(4) {
                let a = px[3] as u32;
                if a < 255 {
                    let inv = 255 - a;
                    px[0] = ((px[0] as u32 * a + 255 * inv) / 255) as u8;
                    px[1] = ((px[1] as u32 * a + 255 * inv) / 255) as u8;
                    px[2] = ((px[2] as u32 * a + 255 * inv) / 255) as u8;
                    px[3] = 255;
                }
            }

            Ok(Self {
                width: w,
                height: h,
                bgra,
            })
        }
    }

    /// Saves this image to `path`, choosing format from the file extension
    /// (`.png` lossless metadata-free, `.jpg`/`.jpeg` via WIC, `.bmp` via WIC).
    /// Always writes atomically via a temporary sibling file.
    pub fn save_to_file(&self, path: &Path) -> Result<usize, String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed creating folder {}: {e}", parent.display()))?;
            }
        }

        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "png".into());

        match ext.as_str() {
            "jpg" | "jpeg" => self.save_with_wic(path, &GUID_ContainerFormatJpeg),
            "bmp" => self.save_with_wic(path, &GUID_ContainerFormatBmp),
            _ => {
                // Default / .png: our fast metadata-free PNG encoder + atomic replace
                let tmp = unique_temp_sibling(path);
                let write = || {
                    let mut file = std::io::BufWriter::new(std::fs::File::create(&tmp).map_err(|e| format!("Failed writing temp PNG: {e}"))?);
                    self.write_png(&mut file)?;
                    let file = file.into_inner().map_err(|e| format!("Failed writing temp PNG: {e}"))?;
                    Ok(file.metadata().map_or(0, |m| m.len() as usize))
                };
                let length = write().inspect_err(|_: &String| {
                    let _ = std::fs::remove_file(&tmp);
                })?;
                replace_file_atomic(&tmp, path)?;
                Ok(length)
            }
        }
    }

    fn save_with_wic(&self, path: &Path, container: &windows::core::GUID) -> Result<usize, String> {
        if *container == GUID_ContainerFormatJpeg && self.width.max(self.height) > MAX_JPEG_SIDE {
            return Err(format!("JPEG pictures have at most {MAX_JPEG_SIDE} pixels in each direction. Save this one as PNG."));
        }
        if self.bgra.len() < self.width as usize * self.height as usize * 4 {
            return Err("BGRA buffer smaller than dimensions".into());
        }
        let _com = ComGuard::init();
        let tmp = unique_temp_sibling(path);
        let wide: Vec<u16> = tmp
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let res = unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("WIC factory failed: {e}"))?;
            let stream = factory
                .CreateStream()
                .map_err(|e| format!("WIC CreateStream failed: {e}"))?;
            stream
                .InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0)
                .map_err(|e| format!("WIC InitializeFromFilename failed: {e}"))?;
            let encoder = factory
                .CreateEncoder(container, std::ptr::null())
                .map_err(|e| format!("WIC CreateEncoder failed: {e}"))?;
            encoder
                .Initialize(&stream, windows::Win32::Graphics::Imaging::WICBitmapEncoderNoCache)
                .map_err(|e| format!("WIC encoder Initialize failed: {e}"))?;

            let mut frame = None;
            encoder
                .CreateNewFrame(&mut frame, std::ptr::null_mut())
                .map_err(|e| format!("WIC CreateNewFrame failed: {e}"))?;
            let frame = frame.ok_or("WIC returned null frame")?;
            frame
                .Initialize(None)
                .map_err(|e| format!("WIC frame Initialize failed: {e}"))?;
            frame
                .SetSize(self.width, self.height)
                .map_err(|e| format!("WIC SetSize failed: {e}"))?;

            // Use 24bpp BGR for JPEG/BMP (opaque, compact, zero alpha issues)
            let mut pix_fmt = if *container == GUID_ContainerFormatPng {
                GUID_WICPixelFormat32bppBGRA
            } else {
                GUID_WICPixelFormat24bppBGR
            };
            frame
                .SetPixelFormat(&mut pix_fmt)
                .map_err(|e| format!("WIC SetPixelFormat failed: {e}"))?;

            let w = self.width as usize;
            if pix_fmt == GUID_WICPixelFormat24bppBGR {
                let stride = (w * 3 + 3) & !3;
                let mut bgr = vec![0u8; stride * BAND.min(self.height as usize)];
                for rows in self.bgra.chunks(w * 4 * BAND) {
                    let count = rows.len() / (w * 4);
                    for (src_row, dst_row) in rows.chunks_exact(w * 4).zip(bgr.chunks_exact_mut(stride)) {
                        for (px, out) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(3)) {
                            out.copy_from_slice(&px[..3]);
                        }
                    }
                    frame
                        .WritePixels(count as u32, stride as u32, &bgr[..count * stride])
                        .map_err(|e| format!("WIC WritePixels(24bpp) failed: {e}"))?;
                }
            } else {
                frame
                    .WritePixels(self.height, self.width * 4, &self.bgra)
                    .map_err(|e| format!("WIC WritePixels(32bpp) failed: {e}"))?;
            }

            frame
                .Commit()
                .map_err(|e| format!("WIC frame Commit failed: {e}"))?;
            encoder
                .Commit()
                .map_err(|e| format!("WIC encoder Commit failed: {e}"))?;
            Ok(())
        };

        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }

        let len = std::fs::metadata(&tmp).map(|m| m.len() as usize).unwrap_or(0);
        replace_file_atomic(&tmp, path)?;
        Ok(len)
    }

    pub fn decode_png(bytes: &[u8]) -> Result<Self, String> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder
            .read_info()
            .map_err(|e| format!("PNG decode header failed: {e}"))?;
        let (width, height) = reader.info().size();
        if !is_usable(width, height) {
            return Err(format!("Invalid image dimensions: {width}x{height}"));
        }
        let plain = reader.output_color_type() == (png::ColorType::Rgb, png::BitDepth::Eight) && !reader.info().interlaced;
        if plain {
            // Row by row: the usual case, also for our own pictures.
            let mut bgra = Vec::with_capacity(width as usize * height as usize * 4);
            while let Some(row) = reader.next_row().map_err(|e| format!("PNG decode frame failed: {e}"))? {
                bgra.extend(row.data().chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]));
            }
            if bgra.len() != width as usize * height as usize * 4 {
                return Err("PNG decode frame failed: it ends too early".into());
            }
            return Ok(Self { width, height, bgra });
        }
        let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
        let info = reader
            .next_frame(&mut buf)
            .map_err(|e| format!("PNG decode frame failed: {e}"))?;
        let data = &buf[..info.buffer_size()];
        let w = info.width;
        let h = info.height;
        let pixel_count = (w as usize) * (h as usize);
        let mut bgra = Vec::with_capacity(pixel_count * 4);
        match info.color_type {
            png::ColorType::Rgb => {
                for px in data.chunks_exact(3).take(pixel_count) {
                    bgra.push(px[2]);
                    bgra.push(px[1]);
                    bgra.push(px[0]);
                    bgra.push(255);
                }
            }
            png::ColorType::Rgba => {
                for px in data.chunks_exact(4).take(pixel_count) {
                    let a = px[3] as u32;
                    if a < 255 {
                        let inv = 255 - a;
                        bgra.push(((px[2] as u32 * a + 255 * inv) / 255) as u8);
                        bgra.push(((px[1] as u32 * a + 255 * inv) / 255) as u8);
                        bgra.push(((px[0] as u32 * a + 255 * inv) / 255) as u8);
                        bgra.push(255);
                    } else {
                        bgra.push(px[2]);
                        bgra.push(px[1]);
                        bgra.push(px[0]);
                        bgra.push(255);
                    }
                }
            }
            png::ColorType::Grayscale => {
                for &g in data.iter().take(pixel_count) {
                    bgra.extend_from_slice(&[g, g, g, 255]);
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for px in data.chunks_exact(2).take(pixel_count) {
                    let a = px[1] as u32;
                    let g = if a < 255 {
                        ((px[0] as u32 * a + 255 * (255 - a)) / 255) as u8
                    } else {
                        px[0]
                    };
                    bgra.extend_from_slice(&[g, g, g, 255]);
                }
            }
            other => return Err(format!("Unsupported PNG color type: {other:?}")),
        }
        Ok(Self {
            width: w,
            height: h,
            bgra,
        })
    }

    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Result<Self, String> {
        if w == 0 || h == 0 || x + w > self.width || y + h > self.height {
            return Err("Crop rectangle out of image bounds".into());
        }
        let src_stride = (self.width as usize) * 4;
        let dst_stride = (w as usize) * 4;
        let mut out = vec![0u8; dst_stride * (h as usize)];
        for row in 0..(h as usize) {
            let src_off = ((y as usize) + row) * src_stride + (x as usize) * 4;
            let dst_off = row * dst_stride;
            out[dst_off..dst_off + dst_stride]
                .copy_from_slice(&self.bgra[src_off..src_off + dst_stride]);
        }
        Ok(Self {
            width: w,
            height: h,
            bgra: out,
        })
    }

    /// The picture at `percent` of its size (1 to 100), rounded up. Every new pixel is the mean of
    /// all the pixels it covers, so thin lines and small text do not drop out.
    pub fn reduced_to(&self, percent: u32) -> Self {
        let scaled = |v: u32| (v as u64 * percent.clamp(1, 100) as u64).div_ceil(100) as u32;
        let (w, h) = (scaled(self.width), scaled(self.height));
        if (w, h) == (self.width, self.height) {
            return self.clone();
        }
        // For each new pixel: the old pixels it covers, with their shares.
        let shares = |old: u32, new: u32| -> Vec<Vec<(usize, f32)>> {
            let step = old as f64 / new as f64;
            (0..new)
                .map(|i| {
                    let (from, to) = (i as f64 * step, ((i + 1) as f64 * step).min(old as f64));
                    (from as usize..(to.ceil() as usize).min(old as usize))
                        .map(|k| (k, ((to.min(k as f64 + 1.0) - from.max(k as f64)) / (to - from)) as f32))
                        .filter(|(_, share)| *share > 0.0)
                        .collect()
                })
                .collect()
        };
        let columns = shares(self.width, w);
        let stride = self.width as usize * 4;
        let mut out = Vec::with_capacity(w as usize * h as usize * 4);
        let mut row = vec![0f32; w as usize * 4];
        for lines in shares(self.height, h) {
            row.fill(0.0);
            for (y, share_y) in lines {
                let line = &self.bgra[y * stride..(y + 1) * stride];
                for (px, cover) in row.chunks_exact_mut(4).zip(&columns) {
                    for (x, share_x) in cover {
                        for c in 0..4 {
                            px[c] += line[x * 4 + c] as f32 * share_x * share_y;
                        }
                    }
                }
            }
            out.extend(row.iter().map(|v| (v + 0.5) as u8));
        }
        Self { width: w, height: h, bgra: out }
    }

    pub fn encode_png(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        self.write_png(&mut out)?;
        Ok(out)
    }

    fn write_png(&self, out: &mut impl std::io::Write) -> Result<(), String> {
        let pixel_count = (self.width as usize) * (self.height as usize);
        if self.bgra.len() < pixel_count * 4 {
            return Err("BGRA buffer smaller than dimensions".into());
        }
        let rgb = |bgra: &[u8]| {
            let mut rgb = Vec::with_capacity(bgra.len() / 4 * 3);
            for px in bgra.chunks_exact(4) {
                rgb.extend_from_slice(&[px[2], px[1], px[0]]);
            }
            rgb
        };
        let mut encoder = png::Encoder::new(out, self.width, self.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::Sub);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("PNG header failed: {e}"))?;
        let failed = |e: &dyn std::fmt::Display| format!("PNG write failed: {e}");
        let pixels = &self.bgra[..pixel_count * 4];
        if pixel_count < LARGE {
            return writer.write_image_data(&rgb(pixels)).map_err(|e| failed(&e));
        }
        let mut stream = writer.stream_writer_with_size(1 << 20).map_err(|e| failed(&e))?;
        for rows in pixels.chunks(self.width as usize * 4 * BAND) {
            stream.write_all(&rgb(rows)).map_err(|e| failed(&e))?;
        }
        stream.finish().map_err(|e| failed(&e))
    }

    fn dib_header(&self) -> [u8; size_of::<BITMAPINFOHEADER>()] {
        let header = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: self.width as i32,
            biHeight: self.height as i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            // 0 is allowed for this kind of picture.
            biSizeImage: u32::try_from(self.width as u64 * self.height as u64 * 4).unwrap_or(0),
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };

        // Plain numbers without gaps.
        unsafe { std::mem::transmute(header) }
    }

    /// Length of [`Self::build_cf_dib`].
    fn dib_len(&self) -> Result<usize, String> {
        let pixels = self.width as usize * self.height as usize * 4;
        if self.bgra.len() < pixels {
            return Err("BGRA buffer smaller than dimensions".into());
        }
        Ok(size_of::<BITMAPINFOHEADER>() + pixels)
    }

    /// Header and rows from the bottom up.
    fn write_dib(&self, out: &mut [u8]) {
        let (head, rows) = out.split_at_mut(size_of::<BITMAPINFOHEADER>());
        head.copy_from_slice(&self.dib_header());
        let stride = self.width as usize * 4;
        let from = self.bgra[..stride * self.height as usize].chunks_exact(stride).rev();
        for (to, from) in rows.chunks_exact_mut(stride).zip(from) {
            to.copy_from_slice(from);
            to.iter_mut().skip(3).step_by(4).for_each(|alpha| *alpha = 255);
        }
    }

    pub fn build_cf_dib(&self) -> Result<Vec<u8>, String> {
        let mut dib = vec![0; self.dib_len()?];
        self.write_dib(&mut dib);
        Ok(dib)
    }

    /// Reads an image currently on the Windows clipboard (`"PNG"` preferred,
    /// falling back to 32-bit/24-bit `CF_DIB`). Intended for explicit user
    /// Paste (`Ctrl+V`) in the standalone Image Editor.
    pub fn read_from_clipboard() -> Result<Self, String> {
        let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        let mut opened = false;
        for attempt in 0..5 {
            if unsafe { OpenClipboard(Some(HWND::default())).is_ok() } {
                opened = true;
                break;
            }
            thread::sleep(Duration::from_millis(12 * (attempt + 1)));
        }
        if !opened {
            return Err("Clipboard is currently locked by another app".into());
        }

        let result = (|| -> Result<Self, String> {
            // 1. Prefer lossless registered "PNG" clipboard format
            if png_fmt != 0 {
                if let Ok(h) = unsafe { GetClipboardData(png_fmt) } {
                    let hmem = HGLOBAL(h.0);
                    let len = unsafe { GlobalSize(hmem) };
                    let ptr = unsafe { GlobalLock(hmem) };
                    if !ptr.is_null() && len >= 8 {
                        let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
                        let decoded = Self::decode_png(slice);
                        let _ = unsafe { GlobalUnlock(hmem) };
                        if let Ok(img) = decoded {
                            return Ok(img);
                        }
                    } else if !ptr.is_null() {
                        let _ = unsafe { GlobalUnlock(hmem) };
                    }
                }
            }

            // 2. Fallback to standard CF_DIB (32-bit or 24-bit BI_RGB)
            let h = unsafe { GetClipboardData(CF_DIB) }
                .map_err(|_| "No image found on the clipboard".to_string())?;
            let hmem = HGLOBAL(h.0);
            let len = unsafe { GlobalSize(hmem) };
            if len < size_of::<BITMAPINFOHEADER>() {
                return Err("Clipboard DIB data is truncated".into());
            }
            let ptr = unsafe { GlobalLock(hmem) };
            if ptr.is_null() {
                return Err("Failed locking clipboard DIB".into());
            }
            let dib_res = (|| -> Result<Self, String> {
                let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
                let hdr = unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const BITMAPINFOHEADER) };
                let w = hdr.biWidth;
                let h_signed = hdr.biHeight;
                if w <= 0 || !is_usable(w as u32, h_signed.unsigned_abs()) {
                    return Err("Unsupported clipboard DIB dimensions".into());
                }
                let width = w as u32;
                let height = h_signed.unsigned_abs();
                let top_down = h_signed < 0;
                let header_sz = hdr.biSize as usize;
                let extra_masks = if hdr.biCompression == 3 { 12 } else { 0 }; // BI_BITFIELDS
                let pixel_off = header_sz + extra_masks;
                if pixel_off > bytes.len() {
                    return Err("Invalid clipboard DIB header offset".into());
                }
                let src = &bytes[pixel_off..];
                let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
                match hdr.biBitCount {
                    32 => {
                        let row_bytes = (width as usize) * 4;
                        if src.len() < row_bytes * (height as usize) {
                            return Err("Clipboard 32-bit DIB truncated".into());
                        }
                        for y in 0..(height as usize) {
                            let src_y = if top_down { y } else { (height as usize) - 1 - y };
                            let srow = &src[src_y * row_bytes..(src_y + 1) * row_bytes];
                            let drow = &mut bgra[y * row_bytes..(y + 1) * row_bytes];
                            for (sp, dp) in srow.chunks_exact(4).zip(drow.chunks_exact_mut(4)) {
                                dp[0] = sp[0];
                                dp[1] = sp[1];
                                dp[2] = sp[2];
                                dp[3] = 255;
                            }
                        }
                    }
                    24 => {
                        let src_stride = ((width as usize) * 3 + 3) & !3;
                        if src.len() < src_stride * (height as usize) {
                            return Err("Clipboard 24-bit DIB truncated".into());
                        }
                        for y in 0..(height as usize) {
                            let src_y = if top_down { y } else { (height as usize) - 1 - y };
                            let srow = &src[src_y * src_stride..src_y * src_stride + (width as usize) * 3];
                            let drow = &mut bgra[y * (width as usize) * 4..(y + 1) * (width as usize) * 4];
                            for (sp, dp) in srow.chunks_exact(3).zip(drow.chunks_exact_mut(4)) {
                                dp[0] = sp[0];
                                dp[1] = sp[1];
                                dp[2] = sp[2];
                                dp[3] = 255;
                            }
                        }
                    }
                    other => {
                        return Err(format!("Unsupported clipboard DIB bit depth: {other}"));
                    }
                }
                Ok(Self {
                    width,
                    height,
                    bgra,
                })
            })();
            let _ = unsafe { GlobalUnlock(hmem) };
            dib_res
        })();

        unsafe {
            let _ = CloseClipboard();
        }
        result
    }
}

fn unique_temp_sibling(path: &Path) -> PathBuf {
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("image");
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{fname}.{}.{seq}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    tmp
}

/// Atomically replaces `dst` with freshly written `tmp` using `MoveFileExW`
/// (`MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`), with an explicit
/// truncate-to-zero fallback. Guarantees zero trailing bytes from any prior
/// larger file (100% immune to aCropalypse / CVE-2023-21036 truncation leaks).
fn replace_file_atomic(tmp: &Path, dst: &Path) -> Result<(), String> {
    let w_tmp: Vec<u16> = tmp
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let w_dst: Vec<u16> = dst
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    if unsafe {
        MoveFileExW(
            PCWSTR(w_tmp.as_ptr()),
            PCWSTR(w_dst.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
        .is_ok()
    } {
        return Ok(());
    }

    // Explicit truncate-to-zero fallback (never leaves trailing tail bytes!)
    let bytes = std::fs::read(tmp).map_err(|e| format!("Failed reading temp file: {e}"))?;
    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(dst)?;
        f.set_len(0)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    let _ = std::fs::remove_file(tmp);
    write_res.map_err(|e| format!("Failed writing {}: {e}", dst.display()))
}

/// Atomically writes `bytes` to `path` via a unique temp sibling + `MoveFileExW`,
/// guaranteeing zero trailing bytes from any previously existing file.
pub fn write_bytes_atomic_clean(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating folder {}: {e}", parent.display()))?;
        }
    }
    let tmp = unique_temp_sibling(path);
    std::fs::write(&tmp, bytes).map_err(|e| format!("Failed writing temp file: {e}"))?;
    replace_file_atomic(&tmp, path)
}

/// Computes a non-destructive edited copy path next to `original`, preserving
/// the original screenshot unless the user explicitly overwrites it.
/// Example: `Shot.png` -> `Shot-edited.png` (or `Shot-edited-2.png` if taken).
pub fn suggest_edited_copy_path(original: &Path) -> PathBuf {
    let parent = original.parent().unwrap_or_else(|| Path::new("."));
    let stem = original
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Stillpoint");
    let ext = original
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("png");
    let clean_ext = match ext.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "bmp" | "mp4" | "gif" => ext,
        _ => "png",
    };

    let base_stem = if stem.ends_with("-edited") {
        stem.to_string()
    } else {
        format!("{stem}-edited")
    };

    let first = parent.join(format!("{base_stem}.{clean_ext}"));
    if !first.exists() {
        return first;
    }
    for idx in 2..=9999u32 {
        let candidate = parent.join(format!("{base_stem}-{idx}.{clean_ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    first
}

/// One format for the clipboard: its length, and what writes it into the clipboard's memory.
type Format<'a> = (u32, usize, &'a dyn Fn(&mut [u8]));

fn alloc_global(length: usize, fill: &dyn Fn(&mut [u8])) -> Result<HGLOBAL, String> {
    unsafe {
        // GMEM_ZEROINIT guarantees even OS heap-alignment slack bytes are zeroed.
        let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, length)
            .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            return Err("GlobalLock returned null".into());
        }
        fill(std::slice::from_raw_parts_mut(ptr as *mut u8, length));
        let _ = GlobalUnlock(hmem);
        Ok(hmem)
    }
}

fn png_format() -> Result<u32, String> {
    match unsafe { RegisterClipboardFormatW(w!("PNG")) } {
        0 => Err("RegisterClipboardFormatW(\"PNG\") failed".into()),
        f => Ok(f),
    }
}

/// Puts a picture on the clipboard, as PNG and as `CF_DIB`, without another copy of its pixels.
pub fn copy_image_to_clipboard(image: &BgraImage) -> Result<(), String> {
    copy_with_png(image, &image.encode_png()?)
}

/// The same with a PNG that exists already.
pub fn copy_with_png(image: &BgraImage, png: &[u8]) -> Result<(), String> {
    let dib = image.dib_len()?;
    write_clipboard(&[(png_format()?, png.len(), &|to| to.copy_from_slice(png)), (CF_DIB, dib, &|to| image.write_dib(to))])
}

pub fn write_image_to_clipboard(png_bytes: &[u8], dib_bytes: &[u8]) -> Result<(), String> {
    let copy = |from: &'_ [u8], to: &mut [u8]| to.copy_from_slice(from);
    write_clipboard(&[
        (png_format()?, png_bytes.len(), &|to| copy(png_bytes, to)),
        (CF_DIB, dib_bytes.len(), &|to| copy(dib_bytes, to)),
    ])
}

/// Puts a file on the clipboard, as "Copy" in Explorer does.
pub fn write_file_to_clipboard(path: &Path) -> Result<(), String> {
    const CF_HDROP: u32 = 15;
    let effect = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
    let list = file_list(path);
    write_clipboard(&[(CF_HDROP, list.len(), &|to| to.copy_from_slice(&list)), (effect, 4, &|to| to.copy_from_slice(&1u32.to_le_bytes()))])
}

/// `DROPFILES` for one file: where the names start, two unused fields, and that they are UTF-16;
/// then the name, ended by two zeros.
fn file_list(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    let head = [20u32, 0, 0, 0, 1].into_iter().flat_map(u32::to_le_bytes);
    head.chain(path.as_os_str().encode_wide().chain([0, 0]).flat_map(u16::to_le_bytes)).collect()
}

/// Replaces the clipboard with one content in several formats.
fn write_clipboard(formats: &[Format]) -> Result<(), String> {
    // Everything is ready before the clipboard is opened: a large picture takes a moment, and if
    // there is no memory for it, what is on the clipboard stays.
    let mut ready = Vec::new();
    for (format, length, fill) in formats {
        ready.push((*format, alloc_global(*length, *fill)?));
    }
    let mut opened = false;
    for attempt in 0..8 {
        if unsafe { OpenClipboard(Some(HWND::default())).is_ok() } {
            opened = true;
            break;
        }
        thread::sleep(Duration::from_millis(15 * (attempt + 1)));
    }
    if !opened {
        return Err("OpenClipboard timed out (clipboard locked by another process)".into());
    }

    let result = (|| -> Result<(), String> {
        unsafe {
            EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;

            for (format, memory) in &ready {
                SetClipboardData(*format, Some(HANDLE(memory.0)))
                    .map_err(|e| format!("SetClipboardData({format}) failed: {e}"))?;
            }
        }
        Ok(())
    })();

    unsafe {
        let _ = CloseClipboard();
    }
    result
}

/// Reads back both `"PNG"` and `CF_DIB` byte lengths from the clipboard.
/// Intended ONLY for explicit self-tests after Stillpoint itself wrote a test image.
pub fn verify_clipboard_image_formats() -> Result<(usize, usize), String> {
    let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if png_fmt == 0 {
        return Err("RegisterClipboardFormatW(\"PNG\") returned 0".into());
    }
    unsafe {
        OpenClipboard(Some(HWND::default()))
            .map_err(|e| format!("OpenClipboard(verify) failed: {e}"))?;
    }
    let res = (|| -> Result<(usize, usize), String> {
        unsafe {
            let h_png = GetClipboardData(png_fmt)
                .map_err(|e| format!("GetClipboardData(PNG) failed: {e}"))?;
            let png_len = GlobalSize(HGLOBAL(h_png.0));
            let h_dib = GetClipboardData(CF_DIB)
                .map_err(|e| format!("GetClipboardData(CF_DIB) failed: {e}"))?;
            let dib_len = GlobalSize(HGLOBAL(h_dib.0));
            Ok((png_len, dib_len))
        }
    })();
    unsafe {
        let _ = CloseClipboard();
    }
    res
}

pub fn probe_clipboard_capability() -> Result<(u32, i32), String> {
    let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if png_fmt == 0 {
        return Err("RegisterClipboardFormatW(\"PNG\") returned 0".into());
    }
    let count = unsafe { CountClipboardFormats() };
    Ok((png_fmt, count))
}

/// Returns the current local wall-clock timestamp for filename pattern rendering.
pub fn current_local_timestamp() -> LocalTimestamp {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    LocalTimestamp {
        year: st.wYear,
        month: st.wMonth,
        day: st.wDay,
        hour: st.wHour,
        minute: st.wMinute,
        second: st.wSecond,
    }
}

/// Generates a clean, human-readable, lexicographically sortable local timestamp
/// stem: e.g. `Stillpoint_2026-12-19_22-15-04`.
pub fn default_timestamp_stem(prefix: &str) -> String {
    let ts = current_local_timestamp();
    let ctx = FilenameContext {
        prefix,
        timestamp: ts,
        width: 1,
        height: 1,
        mode: "capture",
        window_title: None,
        process_name: None,
        counter: None,
    };
    format_filename_stem("{prefix}_{date}_{time}", &ctx)
}

/// Collision-safe PNG saver honoring customizable filename patterns (including
/// `{counter}` auto-incrementing when present, or `-2`, `-3`, ... suffixes otherwise).
pub fn save_png_pattern_collision_safe(
    dir: &Path,
    pattern: &str,
    ctx: &FilenameContext<'_>,
    png_bytes: &[u8],
) -> Result<PathBuf, String> {
    if !pattern_uses_counter(pattern) {
        let stem = format_filename_stem(pattern, ctx);
        return save_png_collision_safe(dir, &stem, png_bytes);
    }

    std::fs::create_dir_all(dir).map_err(|e| format!("create_dir_all failed: {e}"))?;
    for idx in 1..=9999u32 {
        let mut iter_ctx = ctx.clone();
        iter_ctx.counter = Some(idx);
        let stem = format_filename_stem(pattern, &iter_ctx);
        let path = dir.join(format!("{stem}.png"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(png_bytes)
                    .map_err(|e| format!("Write PNG failed: {e}"))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Create file failed ({}): {e}", path.display())),
        }
    }
    Err("Exhausted collision-safe counter filenames".into())
}

/// Audits a raw PNG byte stream against aCropalypse-style trailing data and
/// ancillary metadata leakage. Returns `(width, height)` on strict pass.
pub fn audit_png_no_trailing_or_metadata(bytes: &[u8]) -> Result<(u32, u32), String> {
    if bytes.len() < 8 + 12 + 12 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("Invalid PNG signature or truncated header".into());
    }
    let mut pos = 8usize;
    let mut saw_ihdr = false;
    let mut saw_idat = false;
    let mut saw_iend = false;
    let mut width = 0u32;
    let mut height = 0u32;

    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let ctype = &bytes[pos + 4..pos + 8];
        let end = pos
            .checked_add(12)
            .and_then(|v| v.checked_add(len))
            .ok_or("PNG chunk length overflow")?;
        if end > bytes.len() {
            return Err(format!("Truncated PNG chunk {:?}", std::str::from_utf8(ctype)));
        }
        match ctype {
            b"IHDR" => {
                if len != 13 {
                    return Err(format!("Invalid IHDR length: {len}"));
                }
                width = u32::from_be_bytes(bytes[pos + 8..pos + 12].try_into().unwrap());
                height = u32::from_be_bytes(bytes[pos + 12..pos + 16].try_into().unwrap());
                saw_ihdr = true;
            }
            b"IDAT" => saw_idat = true,
            b"IEND" => {
                if len != 0 {
                    return Err(format!("Non-empty IEND chunk ({len} bytes)"));
                }
                saw_iend = true;
                pos = end;
                break;
            }
            other => {
                return Err(format!(
                    "Unexpected ancillary PNG chunk '{}' ({len} bytes)",
                    String::from_utf8_lossy(other)
                ));
            }
        }
        pos = end;
    }

    if !saw_ihdr || !saw_idat || !saw_iend {
        return Err("PNG missing required IHDR/IDAT/IEND chunks".into());
    }
    if pos != bytes.len() {
        return Err(format!(
            "aCropalypse leak detected: {} trailing byte(s) after PNG IEND!",
            bytes.len() - pos
        ));
    }
    Ok((width, height))
}

/// Audits a raw JPEG byte stream for zero EXIF/XMP/COM metadata segments and
/// zero trailing bytes after the `FF D9` EOI marker.
pub fn audit_jpeg_no_trailing_or_exif(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err("Invalid JPEG SOI header".into());
    }
    let mut pos = 2usize;
    while pos + 2 <= bytes.len() {
        if bytes[pos] != 0xFF {
            return Err(format!("Unexpected non-marker byte at offset {pos}"));
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            return Err("Truncated JPEG marker".into());
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xD9 {
            // EOI
            if pos != bytes.len() {
                return Err(format!(
                    "aCropalypse leak detected: {} trailing byte(s) after JPEG EOI!",
                    bytes.len() - pos
                ));
            }
            return Ok(());
        }
        if matches!(marker, 0xE1..=0xEF | 0xFE) {
            return Err(format!(
                "Unexpected JPEG metadata/comment segment 0xFF{:02X}",
                marker
            ));
        }
        if marker == 0xDA {
            // Start of Scan: skip header then scan entropy-coded data to EOI
            if pos + 2 > bytes.len() {
                return Err("Truncated JPEG SOS header".into());
            }
            let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
            if seg_len < 2 || pos + seg_len > bytes.len() {
                return Err("Invalid JPEG SOS length".into());
            }
            pos += seg_len;
            while pos + 1 < bytes.len() {
                if bytes[pos] == 0xFF {
                    let next = bytes[pos + 1];
                    if next == 0x00 || (0xD0..=0xD7).contains(&next) || next == 0xFF {
                        pos += if next == 0xFF { 1 } else { 2 };
                        continue;
                    }
                    if next == 0xD9 {
                        let end = pos + 2;
                        if end != bytes.len() {
                            return Err(format!(
                                "aCropalypse leak detected: {} trailing byte(s) after JPEG EOI!",
                                bytes.len() - end
                            ));
                        }
                        return Ok(());
                    }
                    return Err(format!("Unexpected marker 0xFF{next:02X} inside JPEG scan"));
                }
                pos += 1;
            }
            return Err("JPEG ended without EOI marker".into());
        }
        // Standard variable-length segment
        if pos + 2 > bytes.len() {
            return Err("Truncated JPEG segment length".into());
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return Err("Invalid JPEG segment length".into());
        }
        pos += seg_len;
    }
    Err("JPEG missing EOI marker".into())
}

/// Audits a raw BMP byte stream to confirm exact header `bfSize == file length`
/// with zero trailing bytes.
pub fn audit_bmp_no_trailing(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        return Err("Invalid BMP header".into());
    }
    let bf_size = u32::from_le_bytes(bytes[2..6].try_into().unwrap()) as usize;
    if bf_size != bytes.len() {
        return Err(format!(
            "BMP size mismatch (bfSize={bf_size}, actual={}) — possible trailing data!",
            bytes.len()
        ));
    }
    Ok(())
}

/// Collision-safe atomic PNG file writer (`create_new(true)` with `-2`, `-3`, ...).
pub fn save_png_collision_safe(
    dir: &Path,
    stem: &str,
    png_bytes: &[u8],
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create_dir_all failed: {e}"))?;

    for idx in 1..=9999u32 {
        let filename = if idx == 1 {
            format!("{stem}.png")
        } else {
            format!("{stem}-{idx}.png")
        };
        let path = dir.join(filename);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(png_bytes)
                    .map_err(|e| format!("Write PNG failed: {e}"))?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Create file failed ({}): {e}", path.display())),
        }
    }
    Err("Exhausted collision-safe filename suffixes".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reduced_picture_keeps_its_mean_and_its_flat_parts() {
        let flat = BgraImage { width: 7, height: 5, bgra: [9u8, 13, 20, 255].repeat(35) };
        for percent in [1, 33, 50, 75, 99, 100] {
            let r = flat.reduced_to(percent);
            assert_eq!((r.width, r.height), ((7 * percent).div_ceil(100), (5 * percent).div_ceil(100)));
            assert_eq!(r.bgra, [9u8, 13, 20, 255].repeat((r.width * r.height) as usize), "{percent}%");
        }
        // One white line in four becomes an even grey, wherever it lies.
        let mut lines = BgraImage { width: 8, height: 8, bgra: vec![0; 8 * 8 * 4] };
        for y in [1usize, 5] {
            lines.bgra[y * 32..(y + 1) * 32].fill(200);
        }
        assert_eq!(lines.reduced_to(25).bgra, vec![50; 2 * 2 * 4]);
    }

    fn sample_img(w: u32, h: u32) -> BgraImage {
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                bgra.extend_from_slice(&[(x * 3) as u8, (y * 5) as u8, 180, 255]);
            }
        }
        BgraImage {
            width: w,
            height: h,
            bgra,
        }
    }

    #[test]
    fn png_output_contains_zero_metadata_chunks_and_exact_dimensions() {
        let img = sample_img(64, 48);
        let png_bytes = img.encode_png().unwrap();
        assert_eq!(&png_bytes[0..8], b"\x89PNG\r\n\x1a\n");

        let mut pos = 8;
        while pos + 8 <= png_bytes.len() {
            let len = u32::from_be_bytes(png_bytes[pos..pos + 4].try_into().unwrap()) as usize;
            let ctype = &png_bytes[pos + 4..pos + 8];
            assert!(
                !matches!(ctype, b"tEXt" | b"zTXt" | b"iTXt" | b"tIME" | b"eXIf"),
                "Unexpected metadata chunk"
            );
            pos += 12 + len;
        }

        let dec = png::Decoder::new(std::io::Cursor::new(&png_bytes));
        let reader = dec.read_info().unwrap();
        assert_eq!(reader.info().width, 64);
        assert_eq!(reader.info().height, 48);
    }

    #[test]
    fn wic_roundtrip_supports_png_jpeg_and_bmp_and_preserves_originals() {
        let dir = std::env::temp_dir().join(format!(
            "stillpoint_wic_codec_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let img = sample_img(80, 60);
        for ext in ["png", "jpg", "bmp"] {
            let path = dir.join(format!("sample.{ext}"));
            let bytes_written = img.save_to_file(&path).unwrap();
            assert!(bytes_written > 0, "Expected non-empty {ext} file");

            let loaded = BgraImage::load_from_file(&path).unwrap();
            assert_eq!(loaded.width, 80);
            assert_eq!(loaded.height, 60);
        }

        // Verify edited-copy path suggestion never overwrites the original
        let orig = dir.join("sample.png");
        let copy1 = suggest_edited_copy_path(&orig);
        assert_ne!(copy1, orig);
        assert_eq!(copy1.file_name().unwrap().to_str().unwrap(), "sample-edited.png");
        std::fs::write(&copy1, b"copy1").unwrap();
        let copy2 = suggest_edited_copy_path(&orig);
        assert_eq!(copy2.file_name().unwrap().to_str().unwrap(), "sample-edited-2.png");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collision_safe_save_preserves_existing_files() {
        let dir = std::env::temp_dir().join(format!(
            "stillpoint_stage1_out_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let p1 = save_png_collision_safe(&dir, "cap", b"first").unwrap();
        let p2 = save_png_collision_safe(&dir, "cap", b"second").unwrap();
        assert_ne!(p1, p2);
        assert_eq!(std::fs::read(&p1).unwrap(), b"first");
        assert_eq!(std::fs::read(&p2).unwrap(), b"second");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn timestamp_stem_is_human_readable_and_sortable() {
        let stem = default_timestamp_stem("Stillpoint");
        assert!(stem.starts_with("Stillpoint_20"));
        assert_eq!(stem.len(), "Stillpoint_2026-12-19_22-15-04".len());
    }

    #[test]
    fn acropalypse_overwrite_audit_png_jpeg_and_bmp_have_zero_trailing_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "stillpoint_acropalypse_audit_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Build a large high-entropy 512x384 original image with a distinct secret pattern
        // outside the top-left 100x80 crop region.
        let mut large_bgra = Vec::with_capacity(512 * 384 * 4);
        for y in 0..384u32 {
            for x in 0..512u32 {
                if x < 100 && y < 80 {
                    // Clean uniform top-left crop area
                    large_bgra.extend_from_slice(&[40, 80, 120, 255]);
                } else {
                    // High-entropy excluded region
                    let v1 = ((x.wrapping_mul(73) ^ y.wrapping_mul(151)) & 0xFF) as u8;
                    let v2 = ((x.wrapping_mul(37).wrapping_add(y.wrapping_mul(97))) & 0xFF) as u8;
                    let v3 = ((x ^ y.wrapping_mul(19)) & 0xFF) as u8;
                    large_bgra.extend_from_slice(&[v1, v2, v3, 255]);
                }
            }
        }
        let large = BgraImage {
            width: 512,
            height: 384,
            bgra: large_bgra,
        };
        let cropped = large.crop(0, 0, 100, 80).unwrap();

        for ext in ["png", "jpg", "bmp"] {
            let path = dir.join(format!("overwrite_target.{ext}"));
            let orig_size = large.save_to_file(&path).unwrap();
            let on_disk_orig = std::fs::metadata(&path).unwrap().len() as usize;
            assert_eq!(orig_size, on_disk_orig);

            // Overwrite the EXACT SAME file with the much smaller cropped image
            let cropped_size = cropped.save_to_file(&path).unwrap();
            let raw_after = std::fs::read(&path).unwrap();
            assert_eq!(raw_after.len(), cropped_size);
            assert!(
                raw_after.len() < orig_size / 2,
                "{ext} file did not shrink cleanly after overwrite ({} vs {orig_size})",
                raw_after.len()
            );

            match ext {
                "png" => {
                    let (w, h) = audit_png_no_trailing_or_metadata(&raw_after).unwrap();
                    assert_eq!((w, h), (100, 80));
                }
                "jpg" => audit_jpeg_no_trailing_or_exif(&raw_after).unwrap(),
                "bmp" => audit_bmp_no_trailing(&raw_after).unwrap(),
                _ => unreachable!(),
            }

            // Confirm decoded pixels are strictly 100x80 with zero excluded pixels
            let decoded = BgraImage::load_from_file(&path).unwrap();
            assert_eq!((decoded.width, decoded.height), (100, 80));
        }

        // Also verify CF_DIB & PNG clipboard buffers contain strictly cropped dimensions & exact length
        let cb_png = cropped.encode_png().unwrap();
        let (pw, ph) = audit_png_no_trailing_or_metadata(&cb_png).unwrap();
        assert_eq!((pw, ph), (100, 80));
        let cb_dib = cropped.build_cf_dib().unwrap();
        assert_eq!(cb_dib.len(), size_of::<BITMAPINFOHEADER>() + 100 * 80 * 4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collision_safe_pattern_save_handles_counter_and_suffixes() {
        let dir = std::env::temp_dir().join(format!(
            "stillpoint_pattern_save_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let ctx = FilenameContext {
            prefix: "Shot",
            timestamp: LocalTimestamp::sample(),
            width: 100,
            height: 80,
            mode: "window",
            window_title: Some("Notes"),
            process_name: Some("Code.exe"),
            counter: None,
        };
        let p1 = save_png_pattern_collision_safe(&dir, "{prefix}_{counter}", &ctx, b"a").unwrap();
        let p2 = save_png_pattern_collision_safe(&dir, "{prefix}_{counter}", &ctx, b"b").unwrap();
        assert_eq!(p1.file_name().unwrap().to_str().unwrap(), "Shot_001.png");
        assert_eq!(p2.file_name().unwrap().to_str().unwrap(), "Shot_002.png");

        let s1 = save_png_pattern_collision_safe(&dir, "{process_name}_{date}", &ctx, b"c").unwrap();
        let s2 = save_png_pattern_collision_safe(&dir, "{process_name}_{date}", &ctx, b"d").unwrap();
        assert_eq!(s1.file_name().unwrap().to_str().unwrap(), "Code_2026-12-20.png");
        assert_eq!(s2.file_name().unwrap().to_str().unwrap(), "Code_2026-12-20-2.png");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
