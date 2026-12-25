//! Writes recordings of drawn pictures for tests, through the same encoder and the same
//! finishing as real ones. Nothing of the screen gets into them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use stillpoint_core::recording::{RecordingOptions, plan};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

use crate::encoder::{Encoder, Layout};
use crate::timeline::RATE;
use crate::{During, Gpu, MediaFoundation, Res, finish};

/// Colours of the lower half, blue first.
pub const COLOURS: [[u8; 3]; 4] = [[40, 40, 200], [40, 180, 40], [200, 80, 30], [128, 128, 128]];

/// Above, the number of the picture as eight black or white fields; below, four colours.
pub fn numbered((w, h): (u32, u32), n: usize) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut px = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let c = if y < h / 2 { [if n >> (x * 8 / w) & 1 == 1 { 255 } else { 0 }; 3] } else { COLOURS[x * 4 / w] };
            px.extend_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    px
}

/// The number in such a picture.
pub fn number(px: &[u8], (w, h): (u32, u32)) -> usize {
    let (w, h) = (w as usize, h as usize);
    (0..8).map(|bit| ((px[(h / 4 * w + bit * w / 8 + w / 16) * 4 + 1] > 128) as usize) << bit).sum()
}

/// Start and length of each picture. Every fortieth one stays 0.4 s, as in a recording of a
/// quiet screen; the others are shown for 1/30 s.
pub fn uneven(count: usize) -> Vec<(i64, i64)> {
    let mut at = 0;
    let one = |n: usize| {
        let long = if n % 40 == 39 { 4_000_000 } else { 333_333 };
        at += long;
        (at - long, long)
    };
    (0..count).map(one).collect()
}

/// For the one test that plays this aloud.
pub static QUIET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A quiet tone of 440 Hz with a short, loud click about every 0.3 s, at uneven distances.
fn sound_at(i: i64) -> i16 {
    let loud = if QUIET.load(std::sync::atomic::Ordering::Relaxed) { 600 } else { 24_000 };
    let (round, at) = (i / 14_400, i % 14_400);
    let click = at - 2_000 - round * 977 % 9_000;
    if (0..24).contains(&click) { if click < 12 { loud } else { -loud } } else { ((i as f64 * 440.0 * std::f64::consts::TAU / RATE as f64).sin() * 1000.0) as i16 }
}

/// Where the clicks are, by their loudest moment.
pub fn clicks(sound: &[crate::timeline::Frame]) -> Vec<i64> {
    let mut found: Vec<(i64, i16)> = Vec::new();
    for (i, f) in sound.iter().enumerate().filter(|(_, f)| f[0] > 8_000) {
        match found.last_mut() {
            Some(l) if i as i64 - l.0 < 500 => {
                if f[0] > l.1 {
                    *l = (i as i64, f[0]);
                }
            }
            _ => found.push((i as i64, f[0])),
        }
    }
    found.iter().map(|c| c.0).collect()
}

/// Writes numbered pictures at `times`, and with `sound` a tone with clicks. `None` if this
/// computer has no hardware encoder for it.
pub fn write(dir: &Path, stem: &str, size: (u32, u32), times: &[(i64, i64)], sound: bool) -> Res<Option<PathBuf>> {
    let _mf = MediaFoundation::start()?;
    let monitor = Default::default();
    let support = crate::encoder_support(monitor)?;
    if !support.h264 {
        return Ok(None);
    }
    let gpu = Gpu::for_monitor(monitor)?;
    let mut plan = plan(size, &RecordingOptions::default(), support)?;
    plan.fps = 30;
    let fragment = finish::fragment_path(dir, stem);
    let mut e = Encoder::new(&gpu, &plan, sound, &fragment)?;
    e.arrange(Layout { texture: size, from: (0, 0, size.0, size.1), to: (0, 0, plan.output.0, plan.output.1) })?;
    let mut heard = 0;
    for (n, (at, long)) in times.iter().enumerate() {
        let sample = loop {
            match e.free_sample() {
                Some(s) => break s,
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        };
        let px = numbered(size, n);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as _, SysMemPitch: size.0 * 4, SysMemSlicePitch: 0 };
        let mut texture = None;
        unsafe { gpu.device.CreateTexture2D(&desc, Some(&data), Some(&mut texture)) }.during("drawing a test picture")?;
        e.convert(&texture.ok_or("no test picture")?, &sample)?;
        e.write(&sample, *at, *long)?;
        if sound {
            let until = (at + long) * RATE / 10_000_000;
            e.write_sound(&(heard..until).map(|i| [sound_at(i); 2]).collect::<Vec<_>>(), heard)?;
            heard = until;
        }
    }
    unsafe { e.writer.Finalize() }.during("closing the test recording")?;
    drop(e);
    Ok(Some(finish::finish(&fragment, stem, 0)?.path))
}

#[cfg(test)]
mod tests {
    /// For `scripts\editor-window-test.py`: writes `recording.mp4`, 200 pictures with sound, into
    /// the folder named by `STILLPOINT_SAMPLE_FOLDER`.
    #[test]
    #[ignore = "writes a file for another test"]
    fn sample_for_scripts() {
        let dir = std::env::var_os("STILLPOINT_SAMPLE_FOLDER").expect("STILLPOINT_SAMPLE_FOLDER");
        let path = super::write(std::path::Path::new(&dir), "recording", (1920, 1080), &super::uneven(200), true).unwrap();
        println!("{:?}", path.expect("an encoder"));
    }
}
