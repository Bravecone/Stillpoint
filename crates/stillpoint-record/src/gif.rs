//! Writes an animated GIF: 12.5 pictures per second, only what has changed, with colours chosen
//! for each picture.
//!
//! A GIF has at most 256 colours in a picture, one of which means "as before" here. Colours
//! that hide something are always among them, so a hidden area is exactly that colour.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::rc::Rc;

use gif::{Encoder, Frame, Repeat};

use crate::Res;
use crate::check::Expected;

/// Length of a picture in 100 ns. GIF counts in 1/100 s, and many programs slow down below 2.
const TICK: i64 = 800_000;
const HUNDREDTHS: u32 = 8;
/// Longest side of the result.
const LARGEST: u32 = 1280;
/// A colour this close to the one drawn last stays: video changes still areas by a few steps.
const CLOSE: u8 = 8;
/// Without the one that means "as before".
const COLOURS: usize = 255;

/// Size of the GIF for this part of a recording.
pub fn size((w, h): (u32, u32), percent: u32) -> (u32, u32) {
    let k = (LARGEST as f64 / w.max(h).max(1) as f64).min(1.0) * percent as f64 / 100.0;
    let scale = |v: u32| ((v as f64 * k).round() as u32).clamp(1, v.max(1));
    (scale(w), scale(h))
}

/// How many pictures have begun before this moment of the result.
pub(crate) fn ticks(time: i64) -> i64 {
    (time + TICK - 1).div_euclid(TICK)
}

type Colour = [u8; 3];

/// The mean of the pixels behind each pixel of the smaller picture. From BGRA rows.
pub(crate) fn shrink(px: &[u8], (w, h): (u32, u32), (tw, th): (u32, u32)) -> Vec<Colour> {
    if (w, h) == (tw, th) {
        return px.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect();
    }
    let behind = |at: u32, from: u32, to: u32| ((at as u64 * from as u64 / to as u64) as usize, ((at as u64 + 1) * from as u64).div_ceil(to as u64) as usize);
    let columns: Vec<_> = (0..tw).map(|x| behind(x, w, tw)).collect();
    let mut out = Vec::with_capacity((tw * th) as usize);
    for y in 0..th {
        let (y0, y1) = behind(y, h, th);
        for &(x0, x1) in &columns {
            let mut sum = [0u32; 3];
            for row in y0..y1 {
                for p in px[(row * w as usize + x0) * 4..(row * w as usize + x1) * 4].chunks_exact(4) {
                    for k in 0..3 {
                        sum[k] += p[k] as u32;
                    }
                }
            }
            let n = ((x1 - x0) * (y1 - y0)) as u32;
            out.push(sum.map(|s| ((s + n / 2) / n) as u8));
        }
    }
    out
}

pub(crate) struct Gif {
    to: Encoder<BufWriter<File>>,
    size: (u32, u32),
    /// The colour each pixel had when it was drawn last, before it got one of the 255.
    drawn: Vec<Colour>,
    /// The last picture and how long it is shown, in 1/100 s, until something changes.
    pending: Option<(Frame<'static>, u32)>,
    /// For each written picture, what must be true while it is shown.
    expected: Vec<Vec<Rc<Expected>>>,
}

fn failed(e: gif::EncodingError) -> String {
    format!("writing the file: {e}")
}

impl Gif {
    pub fn create(path: &Path, size: (u32, u32)) -> Res<Self> {
        let file = File::create_new(path).map_err(|e| format!("creating the file: {e}"))?;
        let mut to = Encoder::new(BufWriter::new(file), size.0 as u16, size.1 as u16, &[]).map_err(failed)?;
        to.set_repeat(Repeat::Infinite).map_err(failed)?;
        Ok(Self { to, size, drawn: Vec::new(), pending: None, expected: Vec::new() })
    }

    /// Shows `px` for this many ticks.
    pub fn add(&mut self, px: Vec<Colour>, ticks: u32, expected: Option<Rc<Expected>>) -> Res<()> {
        let time = ticks * HUNDREDTHS;
        let w = self.size.0 as usize;
        let first = self.drawn.is_empty();
        let mut changed: Vec<bool> = if first {
            vec![true; px.len()]
        } else {
            let far = |(a, b): (&Colour, &Colour)| (0..3).any(|k| a[k].abs_diff(b[k]) > CLOSE);
            px.iter().zip(&self.drawn).map(far).collect()
        };
        // In a hidden area not even a trace of the picture before may stay.
        let runs = || expected.iter().flat_map(|e| &e.runs).map(|r| (r.y as usize * w + r.from as usize..r.y as usize * w + r.to as usize, r.colour));
        for i in runs().flat_map(|r| r.0) {
            changed[i] = first || self.drawn[i] != px[i];
        }
        let mut around = None::<(usize, usize, usize, usize)>;
        for (y, row) in changed.chunks_exact(w).enumerate() {
            let Some(l) = row.iter().position(|c| *c) else { continue };
            let r = row.iter().rposition(|c| *c).unwrap_or(l) + 1;
            around = Some(around.map_or((l, y, r, y + 1), |a| (a.0.min(l), a.1, a.2.max(r), y + 1)));
        }
        let Some((l, t, r, b)) = around else {
            if let Some((_, shown)) = &mut self.pending {
                *shown += time;
            }
            self.expect(expected);
            return Ok(());
        };
        self.write_pending()?;
        let mut fixed: Vec<Colour> = runs().map(|r| r.1).collect();
        fixed.sort_unstable();
        fixed.dedup();
        if first {
            self.drawn = vec![[0; 3]; px.len()];
        }
        let mut new = Vec::new();
        for i in (0..px.len()).filter(|i| changed[*i]) {
            self.drawn[i] = px[i];
            new.push(px[i]);
        }
        // More hidden colours than this cannot be drawn exactly, and the check would say so.
        fixed.truncate(COLOURS / 2);
        let (colours, index) = choose(&new, &fixed);
        let mut buffer = Vec::with_capacity((r - l) * (b - t));
        let mut next = index.into_iter();
        for y in t..b {
            for x in l..r {
                buffer.push(if changed[y * w + x] { next.next().unwrap_or(0) + 1 } else { 0 });
            }
        }
        let mut palette = vec![0; 3];
        palette.extend(colours.iter().flat_map(|c| [c[2], c[1], c[0]]));
        let frame = Frame {
            left: l as u16,
            top: t as u16,
            width: (r - l) as u16,
            height: (b - t) as u16,
            transparent: Some(0),
            palette: Some(palette),
            buffer: buffer.into(),
            ..Default::default()
        };
        self.pending = Some((frame, time));
        self.expected.push(Vec::new());
        self.expect(expected);
        Ok(())
    }

    /// Adds to what has to be true for the pending picture.
    fn expect(&mut self, e: Option<Rc<Expected>>) {
        if let (Some(e), Some(list)) = (e, self.expected.last_mut()) {
            if !list.iter().any(|o| Rc::ptr_eq(o, &e)) {
                list.push(e);
            }
        }
    }

    fn write_pending(&mut self) -> Res<()> {
        let Some((mut frame, mut left)) = self.pending.take() else { return Ok(()) };
        loop {
            frame.delay = left.min(u16::MAX as u32) as u16;
            self.to.write_frame(&frame).map_err(failed)?;
            left -= frame.delay as u32;
            if left == 0 {
                return Ok(());
            }
            // Longer than a picture can be shown: one that changes nothing.
            (frame.width, frame.height, frame.buffer) = (1, 1, vec![0].into());
            let same = self.expected.last().cloned().unwrap_or_default();
            self.expected.push(same);
        }
    }

    /// Returns what the check needs.
    pub fn finish(mut self) -> Res<Vec<Vec<Rc<Expected>>>> {
        self.write_pending()?;
        let mut to = self.to.into_inner().map_err(failed)?;
        to.flush().and_then(|()| to.get_ref().sync_all()).map_err(|e| format!("writing the file: {e}"))?;
        Ok(self.expected)
    }
}

/// Up to 255 colours for `px`, among them all in `fixed`, and the one for each pixel.
fn choose(px: &[Colour], fixed: &[Colour]) -> (Vec<Colour>, Vec<u8>) {
    // Few colours, as in most windows without pictures: exactly these.
    let mut exact: HashMap<Colour, u8> = fixed.iter().enumerate().map(|(i, c)| (*c, i as u8)).collect();
    let mut colours = fixed.to_vec();
    let mut index = Vec::with_capacity(px.len());
    let mut last = None::<(Colour, u8)>;
    for p in px {
        let i = match last {
            Some((c, i)) if c == *p => i,
            _ => match exact.get(p) {
                Some(i) => *i,
                None if colours.len() < COLOURS => {
                    colours.push(*p);
                    exact.insert(*p, colours.len() as u8 - 1);
                    colours.len() as u8 - 1
                }
                None => return reduce(px, fixed),
            },
        };
        last = Some((*p, i));
        index.push(i);
    }
    (colours, index)
}

/// Pixels of about the same colour.
struct Bin {
    count: f64,
    mean: [f64; 3],
}

/// The mean, the axis with the widest spread, and that spread.
fn spread(bins: &[Bin]) -> ([f64; 3], usize, f64) {
    let n: f64 = bins.iter().map(|b| b.count).sum();
    let mean = [0, 1, 2].map(|k| bins.iter().map(|b| b.count * b.mean[k]).sum::<f64>() / n);
    let off = [0, 1, 2].map(|k| bins.iter().map(|b| b.count * (b.mean[k] - mean[k]).powi(2)).sum::<f64>());
    let axis = if off[1] >= off[0] && off[1] >= off[2] { 1 } else if off[2] >= off[0] { 2 } else { 0 };
    (mean, axis, off[axis])
}

/// Divides the colours again and again where they are most different.
fn reduce(px: &[Colour], fixed: &[Colour]) -> (Vec<Colour>, Vec<u8>) {
    let key = |c: &Colour| (c[0] as usize >> 2) << 12 | (c[1] as usize >> 2) << 6 | c[2] as usize >> 2;
    let mut place = vec![u32::MAX; 1 << 18];
    let mut sums: Vec<([u64; 3], u64, usize)> = Vec::new();
    for p in px {
        let k = key(p);
        if place[k] == u32::MAX {
            place[k] = sums.len() as u32;
            sums.push(([0; 3], 0, k));
        }
        let s = &mut sums[place[k] as usize];
        for i in 0..3 {
            s.0[i] += p[i] as u64;
        }
        s.1 += 1;
    }
    let mut bins: Vec<(Bin, usize)> = sums.iter().map(|s| (Bin { count: s.1 as f64, mean: s.0.map(|v| v as f64 / s.1 as f64) }, s.2)).collect();
    let mut only: Vec<Bin> = Vec::new();
    // Parts of `bins`, each with its mean colour, widest axis, and spread.
    let mut look = |bins: &[(Bin, usize)], from: usize, to: usize| {
        only.clear();
        only.extend(bins[from..to].iter().map(|b| Bin { count: b.0.count, mean: b.0.mean }));
        let (mean, axis, off) = spread(&only);
        (from, to, mean, axis, if to - from > 1 { off } else { 0.0 })
    };
    let mut parts = vec![look(&bins, 0, bins.len())];
    while parts.len() < COLOURS - fixed.len() {
        let Some(i) = (0..parts.len()).max_by(|a, b| parts[*a].4.total_cmp(&parts[*b].4)).filter(|i| parts[*i].4 > 0.0) else { break };
        let (from, to, mean, axis, _) = parts[i];
        let part = &mut bins[from..to];
        part.sort_unstable_by(|a, b| a.0.mean[axis].total_cmp(&b.0.mean[axis]));
        let at = from + part.iter().position(|b| b.0.mean[axis] > mean[axis]).unwrap_or(1).clamp(1, to - from - 1);
        parts[i] = look(&bins, from, at);
        parts.push(look(&bins, at, to));
    }
    let mut colours = fixed.to_vec();
    for p in &parts {
        for b in &bins[p.0..p.1] {
            place[b.1] = colours.len() as u32;
        }
        colours.push(p.2.map(|v| v.round() as u8));
    }
    let index = |p: &Colour| match fixed.iter().position(|f| f == p) {
        Some(i) => i as u8,
        None => place[key(p)] as u8,
    };
    let index = px.iter().map(index).collect();
    (colours, index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::{self, cover};

    #[test]
    fn sizes_and_ticks() {
        assert_eq!(size((2560, 1440), 100), (1280, 720));
        assert_eq!(size((2560, 1440), 50), (640, 360));
        assert_eq!(size((640, 360), 100), (640, 360));
        assert_eq!(size((1080, 1920), 100), (720, 1280));
        assert_eq!(size((3000, 2), 50), (640, 1));
        // A picture between two ticks is not shown; all together there is none too many.
        assert_eq!([0, 1, TICK, TICK + 1, 2 * TICK].map(ticks), [0, 1, 1, 2, 2]);
    }

    fn frames(path: &Path) -> Vec<(u32, (u16, u16, u16, u16))> {
        let mut d = gif::DecodeOptions::new().read_info(std::io::BufReader::new(File::open(path).unwrap())).unwrap();
        let mut all = Vec::new();
        while let Some(f) = d.read_next_frame().unwrap() {
            all.push((f.delay as u32, (f.left, f.top, f.width, f.height)));
        }
        all
    }

    #[test]
    fn only_changes_are_written_and_hidden_areas_are_exact() {
        let path = std::env::temp_dir().join(format!("stillpoint-gif-{}.gif", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (w, h) = (320u32, 200u32);
        // A gradient with far more than 256 colours.
        let base: Vec<Colour> = (0..w * h).map(|i| [(i % w * 255 / w) as u8, (i / w * 255 / h) as u8, ((i * 7) % 256) as u8]).collect();
        let mut gif = Gif::create(&path, (w, h)).unwrap();
        gif.add(base.clone(), 3, None).unwrap();
        // The noise of a video is not a change.
        gif.add(base.iter().map(|c| c.map(|v| v.saturating_add(5))).collect(), 2, None).unwrap();
        let mut moved = base.clone();
        for y in 50..60 {
            for x in 100..130 {
                moved[(y * w + x) as usize] = [255 - moved[(y * w + x) as usize][0], 0, 255];
            }
        }
        gif.add(moved.clone(), 9_000, None).unwrap();
        // Hidden with a colour that is nearly there already.
        let colour = [20, 13, 9];
        let hide = cover((200, 20, 260, 80), colour);
        let e = Rc::new(Expected::new(&[hide], (0, 0, w, h), (0, 0, w, h), 0, 0));
        let mut hidden = moved;
        for r in &e.runs {
            hidden[(r.y * w + r.from) as usize..(r.y * w + r.to) as usize].fill(colour);
        }
        let mut nearly = hidden.clone();
        nearly[(30 * w + 210) as usize] = [22, 13, 9];
        gif.add(nearly, 1, None).unwrap();
        gif.add(hidden, 1, Some(e.clone())).unwrap();
        let expected = gif.finish().unwrap();
        let all = frames(&path);
        assert_eq!(all[0], (40, (0, 0, 320, 200)));
        // 9000 ticks are longer than one picture can be shown.
        assert_eq!(all[1], (65_535, (100, 50, 30, 10)));
        assert_eq!(all[2].0 + all[1].0, 72_000);
        assert_eq!(all[4], (8, (210, 30, 1, 1)), "the one pixel that was nearly right");
        assert_eq!((all.len(), expected.len()), (5, 5));
        check::gif(&path, &expected, |_| true).unwrap();
        // The same demanded of the pictures before must fail.
        let wrong: Vec<_> = (0..5).map(|_| vec![e.clone()]).collect();
        assert!(check::gif(&path, &wrong, |_| true).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn few_colours_stay_exact_and_many_stay_close() {
        let few: Vec<Colour> = (0..5000).map(|i| [(i % 200) as u8, 7, 9]).collect();
        let (colours, index) = choose(&few, &[[1, 2, 3]]);
        assert!(few.iter().zip(&index).all(|(p, i)| colours[*i as usize] == *p));
        let many: Vec<Colour> = (0..60_000).map(|i| [(i % 251) as u8, (i / 251) as u8, 90]).chain([[1, 2, 3]; 5]).collect();
        let (colours, index) = choose(&many, &[[1, 2, 3]]);
        assert!(colours.len() <= COLOURS && index[60_004] == 0 && colours[0] == [1, 2, 3]);
        let off: u64 = many.iter().zip(&index).map(|(p, i)| (0..3).map(|k| p[k].abs_diff(colours[*i as usize][k]) as u64).max().unwrap()).sum();
        assert!(off / 60_000 <= 8, "{} on average", off / 60_000);
    }
}
