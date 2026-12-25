//! Programmatic 32x32 ARGB Stillpoint "Optical Aperture" tray icon (zero external assets).

use std::mem::size_of;
use std::ptr::{copy_nonoverlapping, null_mut};

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};

/// Shown while recording: a red disc, or an amber one with two bars while paused.
pub fn create_recording_icon(paused: bool) -> Result<HICON, String> {
    let monitors = stillpoint_windows::enumerate_monitors();
    let scale = monitors.iter().find(|m| m.is_primary).or(monitors.first()).map_or(1.0, |m| m.scale());
    let size = (16.0 * scale).round().clamp(16.0, 64.0) as i32;
    let (mid, r) = (size as f32 / 2.0, size as f32 * 0.44);
    let mut bgra = vec![0u8; (size * size * 4) as usize];
    for (i, px) in bgra.chunks_exact_mut(4).enumerate() {
        let (x, y) = ((i as i32 % size) as f32 + 0.5 - mid, (i as i32 / size) as f32 + 0.5 - mid);
        let cover = (r - x.hypot(y) + 0.5).clamp(0.0, 1.0);
        let bar = paused && y.abs() < r * 0.5 && (x.abs() - r * 0.28).abs() < r * 0.15;
        let ring = !paused && (x.hypot(y) - r * 0.62).abs() < size as f32 * 0.045;
        let [red, green, blue]: [f32; 3] = if bar || ring { [255.0; 3] } else if paused { [217.0, 119.0, 6.0] } else { [220.0, 38.0, 38.0] };
        px.copy_from_slice(&[(blue * cover) as u8, (green * cover) as u8, (red * cover) as u8, (255.0 * cover) as u8]);
    }
    icon_from_pixels(size, size, &bgra)
}

pub fn create_tray_icon() -> Result<HICON, String> {
    // Prefer the embedded multi-resolution PE icon (ID 1) at primary monitor DPI
    // so Explorer, Taskbar, Editor, Settings, and System Tray share one crisp icon.
    let monitors = stillpoint_windows::enumerate_monitors();
    let scale = monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())
        .map(|m| m.scale())
        .unwrap_or(1.0);
    let tray_sz = (16.0 * scale).round().clamp(16.0, 64.0) as i32;
    if let Some(h) = stillpoint_windows::load_embedded_app_icon(tray_sz, tray_sz) {
        return Ok(h);
    }

    const W: i32 = 32;
    const H: i32 = 32;
    let mut bgra = vec![0u8; (W * H * 4) as usize];

    let set_px = |buf: &mut [u8], x: i32, y: i32, r: u8, g: u8, b: u8, a: u8| {
        if x < 0 || y < 0 || x >= W || y >= H {
            return;
        }
        let off = ((y * W + x) * 4) as usize;
        // Premultiplied BGRA for crisp Windows taskbar alpha blending
        let af = a as f32 / 255.0;
        buf[off] = (b as f32 * af) as u8;
        buf[off + 1] = (g as f32 * af) as u8;
        buf[off + 2] = (r as f32 * af) as u8;
        buf[off + 3] = a;
    };

    // Deep slate rounded square body (#101826) with subtle luminous rim
    for y in 2..30 {
        for x in 2..30 {
            let corner = (x <= 4 || x >= 27) && (y <= 4 || y >= 27);
            if corner {
                continue;
            }
            let edge = x == 2 || x == 29 || y == 2 || y == 29;
            if edge {
                set_px(&mut bgra, x, y, 56, 189, 248, 220); // #38BDF8 subtle rim
            } else {
                set_px(&mut bgra, x, y, 16, 24, 38, 245); // #101826
            }
        }
    }

    // Crisp luminous Stillpoint aperture corner brackets (#38BDF8)
    let draw_rect = |buf: &mut [u8], x0: i32, y0: i32, x1: i32, y1: i32, r: u8, g: u8, b: u8| {
        for y in y0..=y1 {
            for x in x0..=x1 {
                set_px(buf, x, y, r, g, b, 255);
            }
        }
    };
    // Top-left bracket
    draw_rect(&mut bgra, 7, 7, 13, 8, 56, 189, 248);
    draw_rect(&mut bgra, 7, 7, 8, 13, 56, 189, 248);
    // Top-right bracket
    draw_rect(&mut bgra, 18, 7, 24, 8, 56, 189, 248);
    draw_rect(&mut bgra, 23, 7, 24, 13, 56, 189, 248);
    // Bottom-left bracket
    draw_rect(&mut bgra, 7, 23, 13, 24, 56, 189, 248);
    draw_rect(&mut bgra, 7, 18, 8, 24, 56, 189, 248);
    // Bottom-right bracket
    draw_rect(&mut bgra, 18, 23, 24, 24, 56, 189, 248);
    draw_rect(&mut bgra, 23, 18, 24, 24, 56, 189, 248);

    // Bright center optical core (#E0F2FE)
    draw_rect(&mut bgra, 14, 14, 17, 17, 224, 242, 254);
    icon_from_pixels(W, H, &bgra)
}

/// Premultiplied BGRA, top row first.
fn icon_from_pixels(w: i32, h: i32, bgra: &[u8]) -> Result<HICON, String> {
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = null_mut();
        let color_bmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| format!("CreateDIBSection(icon) failed: {e}"))?;
        if !bits.is_null() {
            copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
        }

        let mask_bmp = CreateBitmap(w, h, 1, 1, None);
        let ii = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&ii).map_err(|e| format!("CreateIconIndirect failed: {e}"));
        let _ = DeleteObject(color_bmp.into());
        let _ = DeleteObject(mask_bmp.into());
        icon
    }
}
