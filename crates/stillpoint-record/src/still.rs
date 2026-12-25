//! Finds the parts of a recording in which nothing happens, for "Remove still parts".
//!
//! Pictures are compared in squares of 4 × 4 pixels, made on the graphics card. Something
//! happens when squares change visibly, except for a blinking text cursor. The comparison is
//! with the picture of the last movement and not with the one before, so slow changes count too.

use std::path::PathBuf;

use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use crate::export::Stopped;
use crate::gpu::{Area, ReadBack};
use crate::hear::Hearer;
use crate::source::{Picture, Source};
use crate::timeline::{RATE, frame_at};
use crate::{During, Gpu, MediaFoundation, Res};

const SECOND: i64 = 10_000_000;
/// Shorter pauses belong to what is shown.
const SHORTEST: i64 = 2 * SECOND;
/// What stays of a still part: at each of its ends, before the first and after the last movement.
const EDGE: i64 = 3 * SECOND / 10;
const BEFORE_FIRST: i64 = 2 * SECOND / 10;
const AFTER_LAST: i64 = 6 * SECOND / 10;
/// Pixels in a square, as a power of two.
const SQUARE: u32 = 2;
/// A square has changed if its mean colour differs by more than this. Encoding stays below it.
const VISIBLE: u8 = 10;
/// Quieter than this is silence: -50 dB of full scale.
const SILENT: f64 = 32_768.0 * 0.003_16;

/// What to look through.
#[derive(Debug, Clone)]
pub struct Look {
    pub from: PathBuf,
    /// Kept parts in order, in 100 ns of the recording.
    pub spans: Vec<(i64, i64)>,
    /// Left, top, width, height of the part of the picture that is kept.
    pub frame: Area,
    /// Parts that stay in any case, for example because a mark appears there.
    pub busy: Vec<(i64, i64)>,
}

/// The parts to cut out. `go_on` as for [`crate::export`].
pub fn find_still(look: &Look, mut go_on: impl FnMut(f64) -> bool) -> Result<Vec<(i64, i64)>, Stopped> {
    let _mf = MediaFoundation::start()?;
    let gpu = Gpu::for_monitor(Default::default())?;
    let mut source = Source::open(&look.from, &gpu.device)?;
    let mut sound = if source.has_sound { Some(Hearer::open(&look.from)?) } else { None };
    let total: i64 = look.spans.iter().map(|s| s.1 - s.0).sum::<i64>().max(1);
    let mut squares = None;
    let mut busy = look.busy.clone();
    let mut done = 0;
    for &(from, to) in &look.spans {
        let mut p = source.at(from)?;
        let squares = match &mut squares {
            Some(s) => s,
            None => squares.insert(Squares::new(&gpu, source.size, look.frame, &p)?),
        };
        squares.look(&gpu, &p, true)?;
        while p.time + p.duration < to {
            if !go_on((done + (p.time - from).max(0)) as f64 / total as f64) {
                return Err(Stopped::Cancelled);
            }
            p = match source.next()? {
                Some(n) if n.time < to => n,
                _ => break,
            };
            if squares.look(&gpu, &p, false)? {
                busy.push((p.time, p.time));
            }
        }
        if let Some(sound) = &mut sound {
            loud(sound, from, to, &mut busy)?;
        }
        done += to - from;
    }
    if !go_on(1.0) {
        return Err(Stopped::Cancelled);
    }
    Ok(cuts(&look.spans, busy))
}

/// Adds the parts with sound, in steps of 50 ms.
fn loud(sound: &mut Hearer, from: i64, to: i64, busy: &mut Vec<(i64, i64)>) -> Res<()> {
    const STEP: i64 = RATE / 20;
    let time = |frame: i64| frame * SECOND / RATE;
    let (mut at, end) = (frame_at(from), frame_at(to));
    while at < end {
        let part = sound.take(at, RATE.min(end - at) as usize)?;
        for (i, piece) in part.chunks(STEP as usize).enumerate() {
            let power = (0..2).map(|k| piece.iter().map(|f| (f[k] as f64).powi(2)).sum::<f64>()).fold(0.0, f64::max);
            if (power / piece.len() as f64).sqrt() > SILENT {
                let start = time(at + i as i64 * STEP);
                match busy.last_mut() {
                    Some(l) if l.0 < l.1 && l.1 >= start - 1 && l.0 <= start => l.1 = start + time(STEP),
                    _ => busy.push((start, start + time(STEP))),
                }
            }
        }
        at += part.len() as i64;
    }
    Ok(())
}

/// The parts between two events, shortened by what stays. Empty if there is no event at all: a
/// recording of nothing is not made into an empty one.
fn cuts(spans: &[(i64, i64)], mut busy: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    busy.sort_unstable();
    let (Some(first), Some(last)) = (spans.first(), spans.last()) else { return Vec::new() };
    let mut out = Vec::new();
    let mut any = false;
    for &(from, to) in spans {
        // Where a cut is already, the picture jumps, and that is an event as well.
        let mut events = vec![(from, from)];
        for &(a, b) in busy.iter().filter(|b| b.1 >= from && b.0 < to) {
            any = true;
            let (a, b) = (a.max(from), b.min(to));
            match events.last_mut() {
                Some(l) if a <= l.1 => l.1 = l.1.max(b),
                _ => events.push((a, b)),
            }
        }
        events.push((to, to));
        for e in events.windows(2) {
            let (a, b) = (e[0].1, e[1].0);
            if b - a < SHORTEST {
                continue;
            }
            let start = if a == first.0 { a } else if b == last.1 { a + AFTER_LAST } else { a + EDGE };
            let end = if b == last.1 { b } else if a == first.0 { b - BEFORE_FIRST } else { b - EDGE };
            out.push((start, end));
        }
    }
    if any { out } else { Vec::new() }
}

/// Makes and compares the small pictures.
struct Squares {
    /// With all smaller sizes, which the graphics card computes.
    sizes: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    whole: (u32, u32),
    /// The kept part in squares: left, top, right, bottom.
    area: Area,
    /// Largest size of a text cursor, in squares.
    cursor: (u32, u32),
    reader: ReadBack,
    before: Vec<u8>,
}

impl Squares {
    fn new(gpu: &Gpu, size: (u32, u32), frame: Area, like: &Picture) -> Res<Self> {
        let mut from = D3D11_TEXTURE2D_DESC::default();
        unsafe { like.texture.GetDesc(&mut from) };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: SQUARE + 1,
            ArraySize: 1,
            Format: from.Format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
        };
        let (mut sizes, mut view) = (None, None);
        unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut sizes)) }.during("memory for comparing")?;
        let sizes = sizes.ok_or("no memory for comparing")?;
        unsafe { gpu.device.CreateShaderResourceView(&sizes, None, Some(&mut view)) }.during("memory for comparing")?;
        let (w, h) = ((size.0 >> SQUARE).max(1), (size.1 >> SQUARE).max(1));
        let (l, t) = ((frame.0 >> SQUARE).min(w - 1), (frame.1 >> SQUARE).min(h - 1));
        let area = (l, t, ((frame.0 + frame.2) >> SQUARE).clamp(l + 1, w), ((frame.1 + frame.3) >> SQUARE).clamp(t + 1, h));
        let cursor = ((w / 480 + 1).max(2), (h / 18 + 1).max(4));
        Ok(Self { sizes, view: view.ok_or("no memory for comparing")?, whole: size, area, cursor, reader: ReadBack::default(), before: Vec::new() })
    }

    /// Whether something has moved since the last time it did. `anew` only remembers the picture.
    fn look(&mut self, gpu: &Gpu, p: &Picture, anew: bool) -> Res<bool> {
        let part = D3D11_BOX { left: 0, top: 0, front: 0, right: self.whole.0, bottom: self.whole.1, back: 1 };
        unsafe {
            gpu.context.CopySubresourceRegion(&self.sizes, 0, 0, 0, 0, &p.texture, p.slice, Some(&part));
            gpu.context.GenerateMips(&self.view);
        }
        let (before, cursor) = (&mut self.before, self.cursor);
        let width = (self.area.2 - self.area.0) as usize;
        self.reader.with(gpu, &self.sizes, SQUARE, self.area, |px| {
            let moved = anew || has_moved(before, px, width, cursor);
            if moved {
                before.clear();
                before.extend_from_slice(px);
            }
            moved
        })
    }
}

fn has_moved(before: &[u8], now: &[u8], width: usize, cursor: (u32, u32)) -> bool {
    let mut around = None::<(usize, usize, usize, usize)>;
    for (y, (a, b)) in before.chunks_exact(width * 4).zip(now.chunks_exact(width * 4)).enumerate() {
        if a == b {
            continue;
        }
        for (x, (a, b)) in a.chunks_exact(4).zip(b.chunks_exact(4)).enumerate() {
            if (0..3).any(|k| a[k].abs_diff(b[k]) > VISIBLE) {
                let r = around.map_or((x, y, x, y), |r| (r.0.min(x), r.1, r.2.max(x), y));
                if (r.2 - r.0) as u32 >= cursor.0 || (r.3 - r.1) as u32 >= cursor.1 {
                    return true;
                }
                around = Some(r);
            }
        }
    }
    // One or two squares, wider than high, are not a cursor.
    around.is_some_and(|r| r.3 - r.1 < r.2 - r.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = SECOND;
    const T: i64 = SECOND / 10;

    #[test]
    fn a_little_of_each_still_part_stays() {
        let at = |t: i64| (t * T, t * T);
        // Movement at 5 s, 6 s, and 12 s of 20 s.
        assert_eq!(cuts(&[(0, 20 * S)], vec![at(120), at(50), at(60)]), [(0, 48 * T), (63 * T, 117 * T), (126 * T, 200 * T)]);
        // Sound from 6.5 to 11 s leaves nothing long enough.
        assert_eq!(cuts(&[(0, 20 * S)], vec![at(50), at(60), (65 * T, 110 * T), at(120)]), [(0, 48 * T), (126 * T, 200 * T)]);
        // A cut at 7 to 9 s: both of its edges are events.
        assert_eq!(cuts(&[(0, 7 * S), (9 * S, 20 * S)], vec![at(5), at(120), at(195)]), [(8 * T, 67 * T), (93 * T, 117 * T), (123 * T, 192 * T)]);
        assert!(cuts(&[(0, 20 * S)], vec![]).is_empty(), "nothing at all happens");
        assert!(cuts(&[(0, S)], vec![at(3)]).is_empty());
        assert!(cuts(&[], vec![at(3)]).is_empty());
    }

    #[test]
    fn a_cursor_is_not_a_movement() {
        let (w, h) = (480usize, 270usize);
        let before = [250u8, 250, 250, 255].repeat(w * h);
        let with = |x: usize, y: usize, cw: usize, ch: usize, v: u8| {
            let mut px = before.clone();
            for i in 0..cw * ch {
                px[((y + i / cw) * w + x + i % cw) * 4] = v;
            }
            has_moved(&before, &px, w, (2, 16))
        };
        assert!(!with(100, 100, 1, 6, 200), "a cursor");
        assert!(!with(100, 100, 2, 12, 200), "a cursor between two squares");
        assert!(!with(10, 10, 300, 200, 245), "noise");
        assert!(with(100, 100, 4, 4, 200), "a letter");
        assert!(with(100, 100, 2, 1, 200), "a dash");
        assert!(with(100, 20, 1, 40, 200), "a line");
    }
}
