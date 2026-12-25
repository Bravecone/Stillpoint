//! Looks at a finished file: nothing that was hidden with a colour may be seen in any picture.
//!
//! Drawing the colour is one thing, proving it another. The file is decoded again, the way a
//! player does it, and compared with what must be there. This also finds faults that nobody
//! thought of, in this program, the graphics driver, or the encoder.

use std::path::Path;
use std::rc::Rc;

use crate::export::Stopped;
use crate::gpu::{Area, ReadBack};
use crate::source::Source;
use crate::Gpu;

/// An area hidden with one colour, in pixels of the recording.
pub struct Cover {
    /// Left, top, right, bottom.
    pub place: Area,
    /// Blue, green, red.
    pub colour: [u8; 3],
    /// For each pixel of the area, by rows: whether exactly this colour must be there. Not where
    /// another mark lies on top.
    pub plain: Vec<bool>,
}

/// A stretch of a row in the result that must have one colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Run {
    pub y: u32,
    pub from: u32,
    pub to: u32,
    pub colour: [u8; 3],
    /// How far each of its three parts may be off.
    pub off: u8,
}

/// What must be seen in a picture of the result.
#[derive(Debug, Default)]
pub(crate) struct Expected {
    pub runs: Vec<Run>,
}

/// An encoder mixes neighbouring pixels. So this many beside something else are not judged, then
/// less strictly, and strictly from the second number on. With nothing but noise around, the
/// worst case, 40 and 30 steps were measured. Readable text differs by more.
const ZONES: [(u32, u8); 2] = [(4, 56), (8, 32)];
/// Pixels in a square of 16 that may be off all the same.
const STRAY: u32 = 5;
const SQUARE: u32 = 16;

impl Expected {
    /// `frame` of the recording becomes `to` in the result; both are left, top, width, height.
    /// Only pixels are expected that get nothing from outside of the plain colour, not even from
    /// `margin` pixels away.
    pub fn new(covers: &[Cover], frame: Area, to: Area, margin: u32, off: u8) -> Self {
        let mut runs = Vec::new();
        for c in covers {
            let (l, t, r, b) = c.place;
            let (w, h) = ((r - l) as usize, (b - t) as usize);
            // Number of plain pixels above and to the left.
            let mut sums = vec![0u32; (w + 1) * (h + 1)];
            for y in 0..h {
                let mut row = 0;
                for x in 0..w {
                    row += c.plain[y * w + x] as u32;
                    sums[(y + 1) * (w + 1) + x + 1] = sums[y * (w + 1) + x + 1] + row;
                }
            }
            // The pixels of the recording behind one of the result, counted from the cover, or
            // `None` if some are outside.
            let behind = |at: u32, start: u32, size: u32, out: u32, first: u32, last: u32| {
                let k = size as f64 / out as f64;
                let a = start as f64 + (at as f64 - margin as f64) * k;
                let z = start as f64 + (at as f64 + 1.0 + margin as f64) * k;
                let (a, z) = ((a + 1e-6).floor(), (z - 1e-6).ceil());
                (a >= first as f64 && z <= last as f64).then(|| ((a - first as f64) as usize, (z - first as f64) as usize))
            };
            let columns: Vec<_> = (0..to.2).map(|x| behind(x, frame.0, frame.2, to.2, l, r)).collect();
            for y in 0..to.3 {
                let Some((y0, y1)) = behind(y, frame.1, frame.3, to.3, t, b) else { continue };
                let (above, below) = (&sums[y0 * (w + 1)..], &sums[y1 * (w + 1)..]);
                let plain = |&(x0, x1): &(usize, usize)| (below[x1] + above[x0] - below[x0] - above[x1]) as usize == (x1 - x0) * (y1 - y0);
                let mut from = None;
                for x in 0..=to.2 {
                    let here = columns.get(x as usize).is_some_and(|c| c.as_ref().is_some_and(plain));
                    match from {
                        None if here => from = Some(x),
                        Some(f) if !here => {
                            runs.push(Run { y: to.1 + y, from: to.0 + f, to: to.0 + x, colour: c.colour, off });
                            from = None;
                        }
                        _ => {}
                    }
                }
            }
        }
        Self { runs }
    }

    /// For a file that an encoder has written.
    pub fn encoded(covers: &[Cover], frame: Area, to: Area) -> Self {
        let zones = ZONES.map(|(margin, off)| Self::new(covers, frame, to, margin, off));
        Self { runs: zones.into_iter().flat_map(|z| z.runs).collect() }
    }

    /// The part of the result that has to be read.
    fn around(&self) -> Option<Area> {
        let first = self.runs.first()?;
        let start = (first.from, first.y, first.to, first.y + 1);
        Some(self.runs.iter().fold(start, |a, r| (a.0.min(r.from), a.1.min(r.y), a.2.max(r.to), a.3.max(r.y + 1))))
    }

    /// Whether `px`, the pixels of `area` as BGRA rows, show only what is expected.
    fn is_met(&self, px: &[u8], area: Area) -> bool {
        let w = area.2 - area.0;
        let across = w.div_ceil(SQUARE);
        let mut off = vec![0u32; (across * (area.3 - area.1).div_ceil(SQUARE)) as usize];
        for r in &self.runs {
            let y = r.y - area.1;
            let row = &px[((y * w + r.from - area.0) * 4) as usize..((y * w + r.to - area.0) * 4) as usize];
            for (x, p) in row.chunks_exact(4).enumerate() {
                if (0..3).any(|k| p[k].abs_diff(r.colour[k]) > r.off) {
                    let square = &mut off[(y / SQUARE * across + (r.from - area.0 + x as u32) / SQUARE) as usize];
                    *square += 1;
                    if *square > STRAY {
                        return false;
                    }
                }
            }
        }
        true
    }
}

pub(crate) fn shows_through() -> Stopped {
    Stopped::Failed("The check found a picture in which something hidden can be seen. No file was kept.".into())
}

/// Decodes `path` and compares each picture with what is expected from its start on. `pieces`
/// are in order.
pub(crate) fn video(path: &Path, gpu: &Gpu, pieces: &[(i64, Option<Rc<Expected>>)], mut go_on: impl FnMut(f64) -> bool) -> Result<(), Stopped> {
    let mut source = Source::open(path, &gpu.device)?;
    let mut reader = ReadBack::default();
    let (mut at, mut seen) = (0, false);
    while let Some(p) = source.next()? {
        if !go_on(p.time as f64 / source.length.max(1) as f64) {
            return Err(Stopped::Cancelled);
        }
        // The clock of the file is coarser than ours: the piece with the nearest start.
        while pieces.get(at + 1).is_some_and(|n| (n.0 - p.time).abs() <= (pieces[at].0 - p.time).abs()) {
            at += 1;
        }
        let Some(expected) = pieces.get(at).and_then(|p| p.1.as_ref()) else { continue };
        let Some(area) = expected.around() else { continue };
        seen = true;
        let ok = reader.with(gpu, &p.texture, p.slice, area, |px| expected.is_met(px, area))?;
        if !ok {
            return Err(shows_through());
        }
    }
    let needed = pieces.iter().any(|p| p.1.as_ref().is_some_and(|e| !e.runs.is_empty()));
    if needed && !seen { Err("The saved file could not be checked. No file was kept.".into()) } else { Ok(()) }
}

/// The same for an animated picture, which must match exactly. For each frame, everything that
/// has to be true while it is shown.
pub(crate) fn gif(path: &Path, frames: &[Vec<Rc<Expected>>], mut go_on: impl FnMut(f64) -> bool) -> Result<(), Stopped> {
    let run = |e: gif::DecodingError| format!("checking the file: {e}");
    let file = std::fs::File::open(path).map_err(|e| format!("checking the file: {e}"))?;
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::Indexed);
    let mut d = options.read_info(std::io::BufReader::new(file)).map_err(run)?;
    let width = d.width() as usize;
    let mut picture = vec![[0u8; 3]; width * d.height() as usize];
    let mut n = 0;
    while let Some(f) = d.read_next_frame().map_err(run)? {
        if !go_on(n as f64 / frames.len().max(1) as f64) {
            return Err(Stopped::Cancelled);
        }
        let palette = f.palette.as_deref().ok_or("checking the file: no colours")?;
        for (y, row) in f.buffer.chunks_exact(f.width as usize).enumerate() {
            let start = (f.top as usize + y) * width + f.left as usize;
            for (to, &i) in picture[start..start + f.width as usize].iter_mut().zip(row) {
                if Some(i) != f.transparent {
                    let c = &palette[i as usize * 3..i as usize * 3 + 3];
                    *to = [c[2], c[1], c[0]];
                }
            }
        }
        let wrong = |r: &Run| picture[r.y as usize * width + r.from as usize..r.y as usize * width + r.to as usize].iter().any(|p| *p != r.colour);
        if frames.get(n).ok_or("checking the file: too many pictures")?.iter().any(|e| e.runs.iter().any(wrong)) {
            return Err(shows_through());
        }
        n += 1;
    }
    if n == frames.len() { Ok(()) } else { Err("checking the file: pictures are missing".into()) }
}

/// All of the area, without anything on top.
#[cfg(test)]
pub(crate) fn cover(place: Area, colour: [u8; 3]) -> Cover {
    Cover { place, colour, plain: vec![true; ((place.2 - place.0) * (place.3 - place.1)) as usize] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pixels_without_a_neighbour_are_expected() {
        // Half size: 40 to 60 becomes 20 to 30, and one pixel at each side is left out.
        let c = cover((40, 20, 60, 30), [1, 2, 3]);
        let e = Expected::new(&[c], (0, 0, 100, 50), (0, 0, 50, 25), 1, 0);
        assert_eq!(e.runs, [11, 12, 13].map(|y| Run { y, from: 21, to: 29, colour: [1, 2, 3], off: 0 }));
        assert_eq!(e.around(), Some((21, 11, 29, 14)));
        // A dot of another mark on it, in a cropped picture of full size.
        let mut c = cover((10, 10, 20, 14), [9; 3]);
        c.plain[25] = false;
        let e = Expected::new(&[c], (10, 10, 100, 100), (4, 0, 100, 100), 0, 0);
        let rows: Vec<_> = e.runs.iter().map(|r| (r.y, r.from, r.to)).collect();
        assert_eq!(rows, [(0, 4, 14), (1, 4, 14), (2, 4, 9), (2, 10, 14), (3, 4, 14)]);
    }

    #[test]
    fn a_single_line_of_text_is_checked_too() {
        let e = Expected::encoded(&[cover((10, 10, 200, 26), [0; 3])], (0, 0, 300, 100), (0, 0, 300, 100));
        assert_eq!((e.runs.len(), e.runs[0].y, e.runs[7].y), (8, 14, 21));
    }

    #[test]
    fn a_small_word_is_found_but_not_single_pixels() {
        let e = Expected::new(&[cover((0, 0, 400, 200), [20; 3])], (0, 0, 400, 200), (0, 0, 400, 200), 0, 32);
        let mut px = [20, 20, 20, 255].repeat(400 * 200);
        let area = e.around().unwrap();
        assert!(e.is_met(&px, area));
        for i in 0..40 {
            px[i * 1999 * 4] = 90;
        }
        assert!(e.is_met(&px, area), "scattered pixels");
        for i in 0..8 {
            px[(100 * 400 + 200 + i) * 4 + 1] = 90;
        }
        assert!(!e.is_met(&px, area), "a short stroke");
    }
}
