//! Reads the first picture of a finished recording for the tray flyout.

use std::path::Path;

use stillpoint_core::protocol::Preview;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::Interface;

use crate::finish::{VIDEO, open, read};
use crate::{During, MediaFoundation, Res};

/// Decoded by the processor: one picture is not worth the graphics driver.
pub fn first_picture(path: &Path) -> Res<Preview> {
    let _mf = MediaFoundation::start()?;
    let reader = open(path)?;
    unsafe {
        let wanted = MFCreateMediaType().during("preparing the preview")?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).during("preparing the preview")?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).during("preparing the preview")?;
        reader.SetCurrentMediaType(VIDEO, None, &wanted).during("decoding the preview")?;
        // A decoder may need several frames before it returns the first one.
        let sample = (0..60)
            .find_map(|_| match read(&reader) {
                Ok((_, _, Some(s))) => Some(Ok(s)),
                Ok((false, ..)) => None,
                Ok((true, ..)) => Some(Err("the recording has no picture".to_string())),
                Err(e) => Some(Err(e.to_string())),
            })
            .unwrap_or_else(|| Err("the decoder returns nothing".into()))?;
        let format = reader.GetCurrentMediaType(VIDEO).during("reading the size")?;
        let size = format.GetUINT64(&MF_MT_FRAME_SIZE).during("reading the size")?;
        let (w, h) = ((size >> 32) as u32, size as u32);
        // Decoders work in blocks, so the picture can be larger than what is shown.
        let mut shown = MFVideoArea::default();
        let area = std::slice::from_raw_parts_mut(&mut shown as *mut _ as *mut u8, size_of::<MFVideoArea>());
        let (sw, sh) = match format.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, area, None) {
            Ok(()) if shown.Area.cx > 0 && shown.Area.cy > 0 => ((shown.Area.cx as u32).min(w), (shown.Area.cy as u32).min(h)),
            _ => (w, h),
        };
        let buffer = sample.ConvertToContiguousBuffer().during("reading the preview")?;
        let plane: IMF2DBuffer = buffer.cast().during("reading the preview")?;
        // Without gaps between the rows: brightness, then half as many rows with two colours.
        let mut nv12 = vec![0u8; plane.GetContiguousLength().during("reading the preview")? as usize];
        plane.ContiguousCopyTo(&mut nv12).during("reading the preview")?;
        if nv12.len() < (w * h) as usize * 3 / 2 {
            return Err("the preview is incomplete".into());
        }
        let colours = (w * h) as usize;
        Preview::build(sw, sh, |x, y| {
            let at = colours + (y / 2 * w + (x & !1)) as usize;
            to_bgr(nv12[(y * w + x) as usize], nv12[at], nv12[at + 1])
        })
        .ok_or_else(|| "the recording has no picture".into())
    }
}

/// BT.709, limited range, as the recorder writes it.
fn to_bgr(y: u8, u: u8, v: u8) -> [u8; 3] {
    let (y, u, v) = ((y as f32 - 16.0) * 1.1644, u as f32 - 128.0, v as f32 - 128.0);
    [y + 2.1124 * u, y - 0.2132 * u - 0.5329 * v, y + 1.7927 * v].map(|c| c.round().clamp(0.0, 255.0) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_come_out_as_recorded() {
        assert_eq!(to_bgr(16, 128, 128), [0, 0, 0]);
        assert_eq!(to_bgr(235, 128, 128), [255, 255, 255]);
        let [b, g, r] = to_bgr(63, 102, 240);
        assert!(r > 250 && g < 6 && b < 6, "{r} {g} {b}");
    }
}
