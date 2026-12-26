//! Puts pictures of a scrolled area together, one after the other.
//!
//! Every picture is cut into cells of 8 x 1 pixels. A cell that differs from the one above it can
//! tell how far something moved. The distance on which the most of them agree is the scrolled
//! distance; cells that stay in place belong to fixed headers, bars, and buttons. A distance is
//! accepted only if it explains nearly everything and no other one does nearly as well. In every
//! other case the caller is told, and the picture made so far stays as it is.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;

#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    /// Blue, green, red, 255; top row first
    pub px: Vec<u8>,
}

impl Image {
    pub fn crop(&self, x: usize, y: usize, w: usize, h: usize) -> Self {
        let mut px = Vec::with_capacity(w * h * 4);
        for r in y..y + h {
            px.extend_from_slice(&self.px[(r * self.w + x) * 4..(r * self.w + x + w) * 4]);
        }
        Self { w, h, px }
    }

    pub fn row(&self, y: usize) -> &[u8] {
        &self.px[y * self.w * 4..(y + 1) * self.w * 4]
    }
}

const CELL: usize = 8;
/// So many cells, in so many rows, have to agree on a distance.
const MIN_CELLS: usize = 40;
const MIN_ROWS: usize = 5;
/// The most that the content may move between two pictures, in tenths of their height. With less in
/// common, similar lines of text fit by chance: the test with random jumps found 203 wrong distances
/// of 4680 beyond this limit, and none below it.
const MAX_STEP: usize = 7;
/// Edges of one fixed element are closer together than this.
const GAP: usize = 64;
/// So many cells that agree on another distance are no chance: a line of 100 pixels.
const TORN: usize = 12;
/// This part of what neither moved nor stayed may be left unexplained, such as an animation.
const MAX_UNEXPLAINED: f64 = 0.3;

/// A picture with a number for each of its cells.
#[derive(Clone)]
pub struct Frame {
    pub image: Image,
    across: usize,
    cells: Vec<u64>,
}

fn number(cell: &[u8]) -> u64 {
    let mut n = 0xcbf2_9ce4_8422_2325u64;
    for p in cell.chunks_exact(4) {
        n = (n ^ u32::from_le_bytes([p[0], p[1], p[2], 0]) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        n ^= n >> 29;
    }
    n
}

impl Frame {
    pub fn new(image: Image) -> Self {
        let across = image.w.div_ceil(CELL);
        let mut cells = Vec::with_capacity(across * image.h);
        for y in 0..image.h {
            for c in image.row(y).chunks(CELL * 4) {
                cells.push(number(c));
            }
        }
        Self { image, across, cells }
    }

    fn at(&self, y: usize, x: usize) -> u64 {
        self.cells[y * self.across + x]
    }

    /// Differs from the cell above, and so shows movement.
    fn tells(&self, y: usize, x: usize) -> bool {
        y > 0 && self.at(y, x) != self.at(y - 1, x)
    }

    /// Too little on it to recognise any movement.
    pub fn is_blank(&self) -> bool {
        (1..self.image.h).flat_map(|y| (0..self.across).map(move |x| (y, x))).filter(|(y, x)| self.tells(*y, *x)).count() < MIN_CELLS
    }

    pub fn same_as(&self, other: &Frame) -> bool {
        self.cells == other.cells
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Motion {
    /// The second picture shows what is this many rows further down.
    Moved(i32),
    /// Nothing scrolled. The number is the part of the picture that changed all the same.
    Still(f64),
    /// Several distances fit equally well, as with repeated content.
    Ambiguous(i32, i32),
    /// Nothing in common, or too little to be sure.
    Lost,
}

#[derive(Debug, Clone, Copy, Default)]
struct Fit {
    d: i32,
    agree: usize,
    rows: usize,
    /// Cells that do not fit
    against: usize,
    /// Cells in blocks that fit no distance at all, such as an animation
    new: usize,
}

impl Fit {
    fn unexplained(&self) -> f64 {
        self.against as f64 / (self.agree + self.against).max(1) as f64
    }

    /// Of 25302 right distances in the test with random jumps, none had a contradiction. The wrong
    /// ones had at least 13 %, and agreed in at most 3 % of the rows. So contradictions, such as
    /// content that loads late, need broad agreement beside them.
    fn good(&self, height: usize) -> bool {
        let broad = self.rows * 12 >= height && self.unexplained() <= MAX_UNEXPLAINED;
        self.agree >= MIN_CELLS && self.rows >= MIN_ROWS && (broad || self.unexplained() <= 0.02) && self.agree * 10 >= self.new
    }
}

/// An edge that is in the same place in both.
fn stays(a: &Frame, b: &Frame, y: usize, x: usize) -> bool {
    b.tells(y, x) && a.at(y, x) == b.at(y, x) && a.at(y - 1, x) == b.at(y - 1, x)
}

/// What did not move with the content: between edges that stayed, or between them and the border
/// of the picture. Plain ground that is equal by chance has no such edges. The second part names
/// the columns of bars along the side.
fn fixed(a: &Frame, b: &Frame) -> (Vec<bool>, Vec<bool>) {
    let (h, w) = (a.image.h, a.across);
    let same = |y: usize, x: usize| a.at(y, x) == b.at(y, x);
    let mut out = vec![false; h * w];
    let mut bars = vec![false; w];
    // Rows where something begins or ends across most of the width in both pictures, such as the
    // lower edge of a header. A few columns are no proof: lines of text have equal distances.
    let new = |i: &Frame, y: usize, x: usize| i.at(y, x) != i.at(y - 1, x);
    let border: Vec<bool> = (0..=h).map(|y| y == 0 || y == h || (0..w).filter(|x| new(a, y, *x) && new(b, y, *x)).count() * 5 > w * 3).collect();
    for x in 0..w {
        let mut y = 0;
        while y < h {
            if a.at(y, x) != b.at(y, x) {
                y += 1;
                continue;
            }
            let start = y;
            while y < h && a.at(y, x) == b.at(y, x) {
                y += 1;
            }
            // The first and last row of a bar have no edge that stayed; a few rows of ground beside
            // it do no harm.
            let mut above: Option<usize> = border[start].then_some(start);
            let closed = border[y];
            for edge in (start + 1..y).filter(|y| b.tells(*y, x)).chain([y]) {
                if above.is_none() && edge - start <= 16 && edge < y {
                    above = Some(start);
                }
                if edge == y && !closed && above.is_some_and(|from| edge - from > 16) {
                    break;
                }
                // Plain ground between a fixed header and a fixed footer is no fixed element.
                if let Some(from) = above.filter(|from| edge - from <= GAP) {
                    (from..edge).for_each(|y| out[y * w + x] = true);
                }
                above = Some(edge);
            }
        }
        // More than half of the height: a bar along the side, with everything in it.
        if (0..h).filter(|y| out[y * w + x]).count() * 2 > h {
            (0..h).for_each(|y| out[y * w + x] |= same(y, x));
            bars[x] = true;
        }
    }
    // Something fixed is at least three cells wide. Less is equal by chance.
    for row in out.chunks_exact_mut(w) {
        let mut x = 0;
        while x < w {
            let from = x;
            while x < w && row[x] {
                x += 1;
            }
            if x - from < 3 {
                row[from..x].fill(false);
            }
            x += 1;
        }
    }
    (out, bars)
}

/// Content that repeats itself, such as a table, may look as if it had stayed where it was. Where
/// nearly all of a column is explained by the movement, it is content: only what contradicts the
/// movement counts as fixed there.
fn release_content(a: &Frame, b: &Frame, d: i32, still: &mut [bool], bars: &mut [bool]) {
    let (h, w) = (a.image.h, a.across);
    // Its row in the other picture, if that shows it.
    let from = |y: usize| usize::try_from(y as i64 + d as i64).ok().filter(|from| *from < h);
    let moved = |y: usize, x: usize| from(y).is_some_and(|from| b.at(y, x) == a.at(from, x));
    for x in 0..w {
        let edges: Vec<(usize, bool)> = (1..h).filter(|y| from(*y).is_some_and(|f| f > 0) && b.tells(*y, x)).map(|y| (y, moved(y, x) && moved(y - 1, x))).collect();
        // A header at the top contradicts, but says nothing about what is below it.
        let below = edges.windows(2).position(|e| e[0].0 > h / 3 || e[0].1 && e[1].1).unwrap_or(0);
        let edges: Vec<bool> = edges[below..].iter().map(|e| e.1).collect();
        if edges.len() >= 3 && edges.iter().filter(|m| **m).count() * 5 >= edges.len() * 4 {
            bars[x] = false;
            for y in (0..h).filter(|y| from(*y).is_none() || moved(*y, x)) {
                still[y * w + x] = false;
            }
        }
    }
}

/// The edges of `b` in these rows that are also in `a`, `d` rows further down.
fn mark(a: &Frame, b: &Frame, d: i32, rows: Range<usize>, known: &mut [bool]) {
    let (h, w) = (a.image.h as i32, a.across);
    for y in (rows.start as i32).max(1).max(1 - d)..(rows.end as i32).min(h).min(h - d) {
        let (ya, yb) = ((y + d) as usize, y as usize);
        for x in 0..w {
            known[(yb - rows.start) * w + x] |= b.at(yb, x) == a.at(ya, x) && b.at(yb - 1, x) == a.at(ya - 1, x);
        }
    }
}

/// Divides the work among a few threads. The results are in order, and always the same.
fn in_parts<T: Send>(n: usize, work: impl Fn(Range<usize>) -> T + Sync) -> Vec<T> {
    const THREADS: usize = 4;
    if n < THREADS * 2 {
        return vec![work(0..n)];
    }
    std::thread::scope(|s| {
        let work = &work;
        let parts: Vec<_> = (0..THREADS).map(|i| s.spawn(move || work(n * i / THREADS..n * (i + 1) / THREADS))).collect();
        parts.into_iter().map(|p| p.join().expect("no panic")).collect()
    })
}

struct Votes {
    /// For every distance, from `-h`
    votes: Vec<f32>,
    telling: usize,
    stayed: usize,
    /// The first and last row where something did not stay
    differs: (usize, usize),
}

/// Where in `a` is what `b` shows? Two cells on top of each other, so that edges count.
fn vote(a: &Frame, b: &Frame, columns: Range<usize>) -> Votes {
    const MOST: usize = 32;
    let h = a.image.h;
    let mut out = Votes { votes: vec![0f32; 2 * h], telling: 0, stayed: 0, differs: (h, 0) };
    // A small table for each column: the first row with a pair of cells, and for every row the
    // next one with the same pair. Row 0 has nothing above it and means none.
    let size = (h * 2).next_power_of_two();
    let mut first = vec![0u32; size];
    let mut next = vec![0u32; h];
    let pair = |i: &Frame, y: usize, x: usize| (i.at(y - 1, x), i.at(y, x));
    let slot = |p: (u64, u64)| ((p.0.rotate_left(23) ^ p.1).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40) as usize & (size - 1);
    let mut found = Vec::with_capacity(MOST + 1);
    for x in columns {
        first.fill(0);
        for y in (1..h).rev().filter(|y| a.tells(*y, x) && !stays(a, b, *y, x)) {
            let p = pair(a, y, x);
            let mut s = slot(p);
            while first[s] != 0 && pair(a, first[s] as usize, x) != p {
                s = (s + 1) & (size - 1);
            }
            (next[y], first[s]) = (first[s], y as u32);
        }
        for y in (1..h).filter(|y| b.tells(*y, x)) {
            out.telling += 1;
            if stays(a, b, y, x) {
                out.stayed += 1;
                continue;
            }
            out.differs = (out.differs.0.min(y), y.max(out.differs.1));
            let p = pair(b, y, x);
            let mut s = slot(p);
            while first[s] != 0 && pair(a, first[s] as usize, x) != p {
                s = (s + 1) & (size - 1);
            }
            found.clear();
            let mut from = first[s];
            while from != 0 && found.len() <= MOST {
                found.push(from as usize);
                from = next[from as usize];
            }
            // What is everywhere says nothing.
            if found.len() <= MOST {
                found.iter().for_each(|from| out.votes[from + h - y] += 1.0 / found.len() as f32);
            }
        }
    }
    out
}

/// How well `b` is `a`, scrolled down by `d`. What is or was behind something fixed says nothing
/// about it, whether it fits or not.
fn fit(a: &Frame, b: &Frame, d: i32, fixed: Option<&[bool]>, known: &[bool]) -> Fit {
    let (h, w) = (a.image.h as i32, a.across);
    let mut f = Fit { d, ..Default::default() };
    // Blocks of 64 x 32 pixels: how much agrees, and how much fits no distance.
    let (tw, th) = (w.div_ceil(8), (h as usize).div_ceil(32));
    let mut tiles = vec![(0usize, 0usize); tw * th];
    for y in 1.max(1 - d)..h.min(h - d) {
        let (ya, yb) = ((y + d) as usize, y as usize);
        let before = f.agree;
        for x in 0..w {
            if !a.tells(ya, x) && !b.tells(yb, x) {
                continue;
            }
            // Each comparison looks at two rows.
            if fixed.is_some_and(|f| [yb, yb - 1, ya, ya - 1].iter().any(|y| f[y * w + x])) {
                continue;
            }
            if b.at(yb, x) == a.at(ya, x) && b.at(yb - 1, x) == a.at(ya - 1, x) {
                f.agree += 1;
                tiles[yb / 32 * tw + x / 8].0 += 1;
            } else if known[yb * w + x] {
                f.against += 1;
            } else {
                tiles[yb / 32 * tw + x / 8].1 += 1;
            }
        }
        f.rows += (f.agree > before) as usize;
    }
    // A block that is new all over is an animation or a film. A few new cells among others that
    // agree are other content of the same shape, such as the next page of a table.
    for (agree, new) in tiles {
        *if new >= 128 && agree * 10 <= new { &mut f.new } else { &mut f.against } += new;
    }
    f
}

/// The heights of a header and a footer that let the content shine through. They are new in every
/// picture, so they contradict even the right distance, and the more, the further the content moved.
/// In what both pictures show, a header covers the first rows and a footer the last ones. They count
/// only with proof: the contradictions end at one row, hardly anything beyond it follows the
/// content, and all the way to the edge of the picture there are edges that stayed.
fn glass(a: &Frame, b: &Frame, d: i32, fixed: &[bool]) -> Option<(usize, usize)> {
    let (h, w) = (a.image.h, a.across);
    let far = d.unsigned_abs() as usize;
    let n = h.checked_sub(far).filter(|n| *n > 1)?;
    // For every row that both show: cells that moved by `d`, and cells that did not.
    let (in_a, in_b) = if d > 0 { (far, 0) } else { (0, far) };
    let mut rows = vec![(0usize, 0usize); n];
    for (y, row) in rows.iter_mut().enumerate().skip(1) {
        let (ya, yb) = (y + in_a, y + in_b);
        for x in (0..w).filter(|x| a.tells(ya, *x) || b.tells(yb, *x)) {
            if [yb, yb - 1, ya, ya - 1].iter().any(|y| fixed[y * w + x]) {
                continue;
            }
            let moved = b.at(yb, x) == a.at(ya, x) && b.at(yb - 1, x) == a.at(ya - 1, x);
            *if moved { &mut row.0 } else { &mut row.1 } += 1;
        }
    }
    // The fewest rows without which nearly all of the others agree.
    let without = |rows: &mut dyn Iterator<Item = (usize, usize)>| {
        let rows: Vec<_> = rows.collect();
        let sum = rows.iter().fold((0, 0), |s, r| (s.0 + r.0, s.1 + r.1));
        let (mut agree, mut against, mut end) = (sum.0, sum.1, 0);
        while against * 50 > agree + against {
            (agree, against) = (agree - rows[end].0, against - rows[end].1);
            end += 1;
        }
        // Up to its edge, across a few plain rows: what is left over would count against the
        // distance.
        while let Some(more) = rows[end..].iter().take(16).position(|r| r.1 > 0).filter(|_| end > 0) {
            end += more + 1;
        }
        // Hardly anything in it moved with the content. After a small step it covers the same
        // content in both pictures, and that moves, too, where it shines through.
        let own: usize = rows[..end].iter().map(|r| r.1).sum();
        let moved: usize = rows[end.saturating_sub(far)..end].iter().map(|r| r.0).sum();
        (end * 3 <= h && moved * 10 <= own).then_some(end)
    };
    let proven = |band: Range<usize>| {
        let stayed: Vec<(usize, usize)> = band.clone().skip((band.start == 0) as usize).map(|y| (y, (0..w).filter(|x| stays(a, b, y, *x)).count())).filter(|s| s.1 > 0).collect();
        let near = stayed.first().zip(stayed.last()).is_some_and(|(first, last)| first.0 <= band.start + GAP && last.0 + GAP >= band.end);
        band.is_empty() || near && stayed.len() >= MIN_ROWS && stayed.iter().map(|s| s.1).sum::<usize>() >= MIN_CELLS
    };
    let top = || Some((without(&mut rows.iter().copied())?, 0));
    let bottom = || Some((0, without(&mut rows.iter().rev().copied())?));
    let both = || Some((without(&mut rows[..n / 2].iter().copied())?, without(&mut rows[n / 2..].iter().rev().copied())?));
    let good = |g: &(usize, usize)| *g != (0, 0) && proven(0..g.0) && proven(h - g.1..h);
    top().filter(good).or_else(|| bottom().filter(good)).or_else(|| both().filter(good))
}

/// How far the content moved from `a` to `b`. `expected` is what the scroll position says, with
/// its tolerance; it only decides between distances that the pictures themselves allow.
pub fn motion(a: &Frame, b: &Frame, expected: Option<(i32, i32)>) -> Motion {
    let (h, w) = (a.image.h, a.across);
    if (b.image.h, b.across) != (h, w) {
        return Motion::Lost;
    }
    let (fixed, bars) = fixed(a, b);
    // Side by side: a dense page has a hundred thousand cells, and somebody may be scrolling.
    let parts: Vec<Votes> = in_parts(w, |columns| vote(a, b, columns));
    let mut votes = vec![0f32; 2 * h];
    let (mut telling, mut stayed) = (0usize, 0usize);
    let mut differs = (h, 0);
    for p in &parts {
        votes.iter_mut().zip(&p.votes).for_each(|(v, p)| *v += p);
        telling += p.telling;
        stayed += p.stayed;
        differs = (differs.0.min(p.differs.0), differs.1.max(p.differs.1));
    }
    let changed = 1.0 - stayed as f64 / telling.max(1) as f64;
    if a.same_as(b) {
        return Motion::Still(0.0);
    }
    let mut order: Vec<usize> = (0..2 * h).filter(|i| *i != h && votes[*i] > 0.0).collect();
    order.sort_by(|i, j| votes[*j].total_cmp(&votes[*i]));
    order.truncate(40);
    let mut tried: Vec<i32> = order.iter().map(|i| *i as i32 - h as i32).collect();
    if let Some((e, t)) = expected.filter(|e| e.0 != 0) {
        tried.extend((e - t..=e + t).filter(|d| *d != 0 && d.unsigned_abs() < h as u32));
        tried.sort_unstable();
        tried.dedup();
    }
    tried.retain(|d| d.unsigned_abs() as usize * 10 <= h * MAX_STEP);
    let known = in_parts(h, |rows| {
        let mut known = vec![false; rows.len() * w];
        tried.iter().for_each(|d| mark(a, b, *d, rows.clone(), &mut known));
        known
    })
    .concat();
    let all = in_parts(tried.len(), |some| tried[some].iter().map(|d| fit(a, b, *d, Some(&fixed), &known)).collect::<Vec<_>>());
    let mut fits: Vec<Fit> = all.concat().into_iter().filter(|f| f.good(h)).collect();
    if fits.is_empty() {
        // Beside a header or footer that shines through, nearly everything has to agree, and there
        // has to be more of it than usual. With the usual limits, 30,000 random jumps gave 8 wrong
        // distances. They had at most 18 % of the height in common, 186 cells in 9 of 600 rows, and
        // no edge across the picture where the header ends. The scroll position, where it is known,
        // is a witness of its own.
        let beside = |d: i32| {
            let (top, bottom) = glass(a, b, d, &fixed)?;
            let mut fixed = fixed.clone();
            fixed[..top * w].fill(true);
            fixed[(h - bottom) * w..].fill(true);
            let f = fit(a, b, d, Some(&fixed), &known);
            let edge = |i: &Frame, y: usize, x: usize| i.at(y, x) != i.at(y - 1, x);
            let line = |y: usize| (0..w).filter(|x| edge(a, y, *x) && edge(b, y, *x)).count() * 5 > w * 3;
            // The last rows of a header are often plain, and contradict nothing.
            let ends = (top == 0 || (top.saturating_sub(3).max(1)..(top + 16).min(h)).any(line))
                && (bottom == 0 || ((h - bottom).saturating_sub(16).max(1)..(h - bottom + 3).min(h)).any(line));
            let common = h.saturating_sub(d.unsigned_abs() as usize + top + bottom);
            let enough = common * 4 >= h && f.agree >= 5 * MIN_CELLS && (f.rows * 12 >= h || ends);
            let told = expected.is_some_and(|(e, t)| (d - e).abs() <= t);
            (f.good(h) && f.unexplained() <= 0.02 && (told || enough)).then_some(f)
        };
        fits = in_parts(tried.len(), |some| tried[some].iter().filter_map(|d| beside(*d)).collect::<Vec<_>>()).concat();
    }
    let as_content = |d: i32| {
        let (mut fixed, mut bars) = (fixed.clone(), bars.clone());
        release_content(a, b, d, &mut fixed, &mut bars);
        fit(a, b, d, Some(&fixed), &known)
    };
    let alike = fits.is_empty();
    if alike {
        // Rows that are nearly equal look as if they had stayed. A distance that explains all of
        // the picture, with what looks fixed, is right nevertheless.
        fits = tried
            .iter()
            .map(|d| as_content(*d))
            .filter(|f| f.good(h) && f.unexplained() < 0.02)
            .collect();
        fits.sort_by_key(|f| f.against + f.new);
        // Nearly right is not enough here, but it means that this may have moved.
        if let Some(f) = fits.first().filter(|f| f.against + f.new > 0) {
            return Motion::Ambiguous(f.d, 0);
        }
        fits.retain(|f| f.against + f.new == 0);
    }
    // The one that leaves the least unexplained, but not one that only a small strip speaks for.
    let most = fits.iter().map(|f| f.agree).max().unwrap_or(0);
    fits.retain(|f| f.agree * 10 >= most);
    fits.sort_by(|f, g| (f.agree * 4 < most, f.unexplained()).partial_cmp(&(g.agree * 4 < most, g.unexplained())).expect("numbers"));
    let Some(best) = fits.first().copied() else {
        // No distance fits. If something changed only in one part, nothing scrolled.
        return if changed < 0.5 && stayed > 0 && differs.1.saturating_sub(differs.0) * 2 < h { Motion::Still(changed) } else { Motion::Lost };
    };
    // A small part that moves by itself, such as a ticker, is no scrolling.
    // Unless what stayed fits as well: then the content repeats itself, and only the numbers in
    // it show that it moved.
    if !alike && best.agree * 4 < stayed && changed < 0.25 && {
            let f = as_content(best.d);
            (f.against + f.new) as f64 / (f.agree + 1) as f64 > changed / 2.0
        } {
        return Motion::Still(changed);
    }
    let rivals = |of: Fit| {
        let limit = of.unexplained() * 2.0 + 0.01;
        // If one explains everything, a few clear differences are enough against another.
        // Otherwise a few differences are no proof, unless little speaks for that distance anyway.
        let exact = of.against == 0 && of.agree >= 5 * MIN_CELLS;
        move |f: &&Fit| {
            f.d != of.d
                && if exact { f.against < 3 } else { f.unexplained() <= limit || f.against < 4 && f.agree * 2 >= of.agree }
        }
    };
    if let Some((e, t)) = expected {
        let near: Vec<Fit> = fits.iter().filter(|f| (f.d - e).abs() <= t).copied().collect();
        if let Some(best) = near.first().copied() {
            return match near.iter().find(rivals(best)) {
                Some(r) => Motion::Ambiguous(best.d, r.d),
                None => Motion::Moved(best.d),
            };
        }
    }
    match fits.iter().find(rivals(best)) {
        Some(r) => Motion::Ambiguous(best.d, r.d),
        None => Motion::Moved(best.d),
    }
}

/// Whether a part of `b` moved by another distance than `d`. A picture taken while a program draws
/// can show one part of the window already scrolled further than the rest.
pub fn torn(a: &Frame, b: &Frame, d: i32) -> bool {
    let (h, w) = (a.image.h, a.across);
    if (b.image.h, b.across) != (h, w) {
        return true;
    }
    let still = fixed(a, b).0;
    let free = |y: usize, x: usize| !still[y * w + x] && !still[(y - 1) * w + x];
    let pair = |i: &Frame, y: usize, x: usize| (i.at(y - 1, x), i.at(y, x));
    // Blocks of 64 x 32 pixels: what fits, and what does not. What was behind something fixed in
    // the first picture says nothing.
    let across = w.div_ceil(8);
    let mut fits = vec![0usize; across * h.div_ceil(32)];
    let mut odd = Vec::new();
    // Near the upper and the lower edge, a header that covers the content, or lets it shine through,
    // looks the same.
    let middle = h / 6..h * 5 / 6;
    for y in middle.clone() {
        let Some(from) = usize::try_from(y as i32 + d).ok().filter(|from| middle.contains(from)) else { continue };
        for x in (0..w).filter(|x| b.tells(y, *x) && !stays(a, b, y, *x) && free(y, *x) && free(from, *x)) {
            if pair(a, from, x) == pair(b, y, x) {
                fits[y / 32 * across + x / 8] += 1;
            } else if ![from.saturating_sub(1), from + 1].iter().any(|r| (1..h).contains(r) && pair(a, *r, x) == pair(b, y, x)) {
                // At some scales, single lines are drawn one row higher or lower than the text
                // beside them.
                odd.push((y, x));
            }
        }
    }
    let mut count = vec![0usize; fits.len()];
    odd.iter().for_each(|(y, x)| count[y / 32 * across + x / 8] += 1);
    odd.retain(|(y, x)| {
        let i = y / 32 * across + x / 8;
        count[i] > fits[i] * 2
    });
    let mut votes = vec![0usize; 2 * h];
    for (y, x) in odd {
        for from in (1..h).filter(|from| pair(a, *from, x) == pair(b, y, x) && free(*from, x)) {
            votes[from + h - y] += 1;
            if votes[from + h - y] >= TORN {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Seen,
    /// Seen at two heights of the area, and in the middle of it: moved with the content.
    Sure,
    /// Seen in motion only: a program may not have drawn everything yet. Any other picture is better.
    Passing,
    /// Covered by something fixed when it was seen.
    Covered,
    /// At the lower edge, where some controls leave out a line that only fits in part.
    Edge,
    /// Part of a bar along the side
    Bar,
}

struct Row {
    px: Vec<u8>,
    cells: Vec<State>,
}

/// Takes finished rows, from top to bottom.
pub trait Sink {
    fn row(&mut self, bgra: &[u8]) -> Result<(), String>;
}

impl Sink for Vec<u8> {
    fn row(&mut self, bgra: &[u8]) -> Result<(), String> {
        self.extend_from_slice(bgra);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Added {
    /// New rows at the end
    Rows(usize),
    /// Scrolled within what is already there.
    Known,
    Still(f64),
    Ambiguous(i32, i32),
    Lost,
}

pub struct Stitcher<S: Sink> {
    sink: S,
    last: Option<Frame>,
    /// Row of the whole picture at the top of the last frame.
    top: i64,
    /// Rows that can still change; `done` before them went to the sink.
    rows: VecDeque<Row>,
    done: i64,
    first_height: i64,
    keep: usize,
    pub segments: usize,
    /// Every accepted distance
    pub joined: Vec<i32>,
    /// The picture that could not be added, for another try with more knowledge.
    pub refused: Option<Frame>,
    /// Cells below the first picture that a fixed element covered every time.
    pub covered: usize,
    /// Rows, from and to, whose content changed while scrolling: loaded late, or moving
    pub changed: Vec<(i64, i64)>,
    /// Columns of a bar along the side in the last two pictures
    bars: Vec<bool>,
    /// Cells of the area that provably stayed where they were while the content moved: headers,
    /// footers, buttons.
    stays: Vec<bool>,
    /// The same for a header and a footer that shine through: their heights, or 0.
    glass: (usize, usize),
    /// The picture that is being added was taken in motion.
    passing: bool,
    /// Somebody scrolls by hand, so the pictures are close together.
    by_hand: bool,
    /// The most rows held in memory at any time.
    pub most_rows: usize,
}

/// Rows at the lower edge that the next picture may replace.
const EDGE: usize = 48;

impl<S: Sink> Stitcher<S> {
    pub fn new(sink: S) -> Self {
        Self { sink, last: None, top: 0, rows: VecDeque::new(), done: 0, first_height: 0, keep: 0, segments: 0, joined: Vec::new(), refused: None, covered: 0, changed: Vec::new(), bars: Vec::new(), stays: Vec::new(), glass: (0, 0), passing: false, by_hand: false, most_rows: 0 }
    }

    pub fn height(&self) -> usize {
        (self.done + self.rows.len() as i64) as usize
    }

    /// Where the last accepted picture lies in the whole one.
    pub fn top(&self) -> i64 {
        self.top
    }

    pub fn last(&self) -> Option<&Frame> {
        self.last.as_ref()
    }

    pub fn add(&mut self, f: Frame, expected: Option<(i32, i32)>) -> Result<Added, String> {
        let Some(last) = &self.last else {
            self.first_height = f.image.h as i64;
            // Scrolling back a little stays possible.
            self.keep = f.image.h * 2;
            self.merge(&f, None);
            self.segments = 1;
            self.last = Some(f);
            return Ok(Added::Rows(self.height()));
        };
        let d = match motion(last, &f, expected) {
            Motion::Moved(d) => d,
            other => {
                self.refused = Some(f);
                return Ok(match other {
                    Motion::Still(c) => Added::Still(c),
                    Motion::Ambiguous(a, b) => Added::Ambiguous(a, b),
                    _ => Added::Lost,
                });
            }
        };
        if self.top + (d as i64) < self.done {
            return Ok(Added::Lost);
        }
        self.apply(f, d)
    }

    /// While somebody scrolls by hand: adds a picture whose distance from the last one is known.
    /// One that was taken in motion gives way to every one at rest.
    pub fn add_at(&mut self, f: Frame, d: i32, in_motion: bool) -> Result<Added, String> {
        if self.top + (d as i64) < self.done {
            return Ok(Added::Lost);
        }
        (self.passing, self.by_hand) = (in_motion, true);
        let added = self.apply(f, d);
        (self.passing, self.by_hand) = (false, false);
        added
    }

    /// Takes the last picture again, for example because pictures in the page have arrived since.
    /// The caller knows that nothing was scrolled. What was there must still be there: something new
    /// may appear, but nine of ten edges have to be where they were, and no movement may fit.
    pub fn refresh(&mut self, f: Frame) -> bool {
        let Some(last) = &self.last else { return false };
        if (last.image.w, last.image.h) != (f.image.w, f.image.h) {
            return false;
        }
        let (mut old, mut stayed) = (0, 0);
        // Plain ground from a row on, up or down
        let plain = |y: usize, x: usize, down: bool| {
            let mut rows = if down { y..(y + 8).min(f.image.h) } else { y.saturating_sub(7)..y + 1 };
            rows.len() == 8 && rows.all(|r| last.at(r, x) == last.at(y, x))
        };
        for y in 1..f.image.h {
            for x in (0..f.across).filter(|x| last.tells(y, *x)) {
                // The edge of an empty place that has been filled: beside it nothing changed.
                let same = |y: usize| last.at(y, x) == f.at(y, x);
                if same(y - 1) && !same(y) && plain(y, x, true) || same(y) && !same(y - 1) && plain(y - 1, x, false) {
                    continue;
                }
                old += 1;
                stayed += stays(last, &f, y, x) as usize;
            }
        }
        // In a table that moved by one row, nearly all edges are where they were, too.
        let moved = || matches!(motion(last, &f, None), Motion::Moved(_) | Motion::Ambiguous(..));
        if old < MIN_CELLS || stayed * 10 < old * 9 || moved() {
            return false;
        }
        for y in 0..f.image.h {
            let Some(row) = usize::try_from(self.top + y as i64 - self.done).ok().and_then(|i| self.rows.get_mut(i)) else { continue };
            for x in 0..f.across {
                let cell = x * CELL * 4..((x + 1) * CELL * 4).min(f.image.w * 4);
                // Only what came from that picture, and not what a header covers in it.
                if row.px[cell.clone()] == last.image.row(y)[cell.clone()] {
                    row.px[cell.clone()].copy_from_slice(&f.image.row(y)[cell]);
                }
            }
        }
        self.last = Some(f);
        true
    }

    /// Whether the last picture would look the same after scrolling by `d`, as far as it shows it.
    pub fn repeats(&self, d: i32) -> bool {
        let Some(l) = &self.last else { return false };
        let h = l.image.h as i32;
        d > 0 && d < h && (0..h - d).all(|y| l.image.row(y as usize) == l.image.row((y + d) as usize))
    }

    /// For empty stretches, where the pictures say nothing: goes by the scroll position alone.
    /// Everything both pictures show has to agree with it.
    pub fn add_by_position(&mut self, f: Frame, d: i32) -> Result<bool, String> {
        let Some(last) = &self.last else { return Ok(false) };
        let h = f.image.h as i32;
        // In two equal pictures everything looks fixed. A window that is not drawn any more must not
        // pass for an empty stretch, so only what stayed during an earlier movement is excused.
        let excused = |y: i32, x: usize| {
            (y as usize) < self.glass.0 || y as usize + self.glass.1 >= f.image.h || self.stays.get(y as usize * f.across + x) == Some(&true) && f.at(y as usize, x) == last.at(y as usize, x)
        };
        let mut agree = 0;
        let fits = d > 0 && d < h && (0..h - d).all(|y| {
            (0..f.across).all(|x| {
                let excuse = excused(y, x) || excused(y + d, x);
                agree += !excuse as usize;
                excuse || f.at(y as usize, x) == last.at((y + d) as usize, x)
            })
        });
        // An eighth of the picture has to be there twice.
        let fits = fits && agree * 8 >= h as usize * f.across;
        if fits {
            // The pictures prove nothing here.
            let known = (std::mem::take(&mut self.stays), self.glass);
            self.apply(f, d)?;
            (self.stays, self.glass) = known;
        }
        Ok(fits)
    }

    /// Adds a picture whose distance is known.
    fn apply(&mut self, f: Frame, d: i32) -> Result<Added, String> {
        let before = self.height();
        let last = self.last.take().expect("a first picture");
        // What is known now about the last picture: this part of it had stayed in place.
        let h = f.image.h as i32;
        let (mut still, mut bars) = fixed(&last, &f);
        release_content(&last, &f, d, &mut still, &mut bars);
        if let Some(high) = glass(&last, &f, d, &still) {
            self.glass = high;
        } else if d != 0 && self.glass != (0, 0) {
            // Is the content there again?
            let covered = |y: i32| y < self.glass.0 as i32 || y >= h - self.glass.1 as i32;
            let there = (1.max(1 - d)..h.min(h - d)).filter(|y| covered(*y) || covered(y + d)).flat_map(|y| (0..f.across).map(move |x| (y as usize, x)));
            if there.filter(|(y, x)| f.tells(*y, *x) && f.at(*y, *x) == last.at((*y as i32 + d) as usize, *x)).count() >= MIN_CELLS {
                self.glass = (0, 0);
            }
        }
        if d != 0 {
            // All of it covers the content, not only what is seen to stay on it.
            still[..self.glass.0 * f.across].fill(true);
            let from = still.len() - self.glass.1 * f.across;
            still[from..].fill(true);
        }
        self.stays.resize(still.len(), false);
        let inside = |y: i32| (0..h).contains(&y).then_some(y as usize);
        for (i, stays) in self.stays.iter_mut().enumerate() {
            let (y, x) = (i / f.across, i % f.across);
            // With the content, something else would be there now, or this would be elsewhere.
            let proof = inside(y as i32 + d).is_some_and(|from| last.at(from, x) != f.at(y, x))
                || inside(y as i32 - d).is_some_and(|to| f.at(to, x) != last.at(y, x));
            *stays = still[i] && (*stays || d != 0 && proof);
        }
        for y in 0..h {
            let Some(row) = usize::try_from(self.top + y as i64 - self.done).ok().and_then(|i| self.rows.get_mut(i)) else { continue };
            for x in 0..f.across {
                let c = last.at(y as usize, x);
                let moved = (0..h).contains(&(y - d)) && f.at((y - d) as usize, x) == c;
                // Only if the row has it from there, and not from a better picture.
                let from_last = row.px[x * CELL * 4..].iter().zip(&last.image.row(y as usize)[x * CELL * 4..]).take(CELL * 4).all(|(a, b)| a == b);
                // A header in the first picture is where it belongs.
                let header = self.top + (y as i64) < self.first_height / 2 && !bars[x];
                if still[y as usize * f.across + x] && !header && !moved && from_last && matches!(row.cells[x], State::Seen | State::Passing | State::Edge) {
                    row.cells[x] = if bars[x] { State::Bar } else { State::Covered };
                }
            }
        }
        if d < 0 {
            // Turning back at the lowest place: it may be the end, with a footer or a button. Going
            // on from there later replaces them.
            self.place_end(&last);
        }
        self.top += d as i64;
        self.joined.push(d);
        self.merge(&f, Some((&last, d, &still, &bars)));
        self.last = Some(f);
        self.bars = bars;
        self.flush(self.keep)?;
        let grown = self.height() - before;
        self.segments += (grown > 0) as usize;
        Ok(if grown > 0 { Added::Rows(grown) } else { Added::Known })
    }

    /// Puts a picture in its place. Going down, every row is seen first at the lower edge and then
    /// further up. So whatever hides something at the lower edge is replaced by the newer picture,
    /// and under a header the older one is right.
    fn merge(&mut self, f: &Frame, last: Option<(&Frame, i32, &[bool], &[bool])>) {
        let (h, w) = (f.image.h, f.across);
        // Stayed where it was, although the content moved.
        let state = |y: usize, x: usize| {
            let seen = if self.passing { State::Passing } else { State::Seen };
            let Some((l, d, still, bars)) = last else { return seen };
            let from = y as i32 + d;
            if !still[y * w + x] || (0..h as i32).contains(&from) && l.at(from as usize, x) == f.at(y, x) {
                seen
            } else if bars[x] {
                State::Bar
            } else {
                State::Covered
            }
        };
        let (offset, len) = (self.top - self.done, self.rows.len());
        let at = |y: usize| usize::try_from(offset + y as i64).ok().filter(|at| *at < len);
        let cell = |x: usize| x * CELL * 4..((x + 1) * CELL * 4).min(f.image.w * 4);
        // Scrolled within what is there already: that shows nothing better.
        let grows = self.top + h as i64 > self.height() as i64;
        // In motion, a block of 64 x 32 pixels without anything on it may not be drawn yet.
        let across = w.div_ceil(8);
        let mut empty = vec![self.passing; across * h.div_ceil(32)];
        for y in (0..h).filter(|_| self.passing) {
            (0..w).filter(|x| f.tells(y, *x)).for_each(|x| empty[y / 32 * across + x / 8] = false);
        }
        let plain = |cell: &[u8]| cell.chunks_exact(4).all(|p| p == &cell[..4]);
        // Higher than one step by hand, so that every row is in it once. Buttons are often low.
        let inner = |y: usize| (h / 6..h * 2 / 3).contains(&y);
        let mut take = vec![false; h * w];
        let mut conflict = vec![false; h];
        for y in 0..h {
            let Some(row) = at(y).map(|i| &mut self.rows[i]) else { continue };
            // No header or footer reaches it.
            let middle = (h / 3..h * 2 / 3).contains(&y);
            for x in 0..w {
                // By hand every row comes through the inner part, where no header, footer, or button
                // is. What was seen there is right, and nothing from outside replaces it.
                let fixed = last.is_none_or(|l| l.2[y * w + x]);
                if self.by_hand && inner(y) && !fixed {
                    let empty = empty[y / 32 * across + x / 8];
                    if row.px[cell(x)] != f.image.row(y)[cell(x)] {
                        let old = !grows || last.is_some_and(|l| l.1 < 0) || empty && !plain(&row.px[cell(x)]);
                        if old && row.cells[x] == State::Sure {
                            continue;
                        }
                        row.px[cell(x)].copy_from_slice(&f.image.row(y)[cell(x)]);
                        row.cells[x] = if empty { State::Passing } else { State::Sure };
                    } else {
                        // Plain ground is certain when it was there twice.
                        let first = empty && matches!(row.cells[x], State::Edge | State::Covered | State::Bar);
                        row.cells[x] = if first { State::Passing } else { State::Sure };
                    }
                    continue;
                }
                // Only above it, something can still have loaded late.
                if self.by_hand && row.cells[x] == State::Sure && (self.passing || y >= h / 6) {
                    continue;
                }
                if (row.cells[x] == State::Edge || row.cells[x] == State::Passing && !self.passing) && row.px[cell(x)] == f.image.row(y)[cell(x)] {
                    // Seen twice: right.
                    row.cells[x] = state(y, x);
                    continue;
                }
                let seen = matches!(row.cells[x], State::Seen | State::Sure);
                // Plain ground of a header may seem to have moved: it says nothing about the content.
                // What was covered is replaced by anything newer, and stays marked if that looks
                // fixed as well: so it does no harm if something looks fixed by chance.
                // Going up shows nothing new, but a header moves over what is already right.
                let stays = last.is_some_and(|l| l.1 < 0 || !grows || l.2[y * w + x]) && seen
                    || seen && self.passing && (!inner(y) || empty[y / 32 * across + x / 8] && !plain(&row.px[cell(x)]))
                    || row.cells[x] == State::Passing && !inner(y);
                if row.px[cell(x)] == f.image.row(y)[cell(x)] {
                    if middle && last.is_some_and(|l| l.1 != 0 && !l.2[y * w + x]) && matches!(row.cells[x], State::Seen | State::Covered) {
                        row.cells[x] = State::Sure;
                    }
                    continue;
                }
                if stays {
                    continue;
                }
                take[y * w + x] = true;
                conflict[y] |= seen;
            }
        }
        // The shadow of something fixed belongs to it: what was seen there before is better. But
        // what is known to be covered is replaced by anything.
        if let Some((_, d, still, bars)) = last {
            for y in 0..h {
                for x in 0..w {
                    let Some(c) = at(y).map(|i| self.rows[i].cells[x]) else { continue };
                    // With a wide step, the lower edge lies far from a fixed footer or button.
                    // In the middle and at rest, there is nothing better than this picture.
                    let rests = c == State::Passing && !self.passing;
                    if !take[y * w + x] || rests || c == State::Covered || c == State::Edge && d * 4 > h as i32 {
                        continue;
                    }
                    let near = |yy: usize| (x.saturating_sub(2)..(x + 3).min(w)).any(|xx| still[yy * w + xx]);
                    if (y.saturating_sub(16)..(y + 17).min(h)).step_by(4).any(near) {
                        take[y * w + x] = false;
                    }
                }
            }
            // What sticks to the upper edge: a header, also one that has only just begun
            // to stick, or one that lets the content shine through.
            let (mut gap, mut end) = (0, 0);
            for y in 0..h {
                let header = (0..w).filter(|x| still[y * w + x] && !bars[*x]).count() * 4 > w;
                gap = if conflict[y] || header { 0 } else { gap + 1 };
                if gap > 32 || y > h / 3 {
                    break;
                }
                if gap == 0 {
                    end = y + 1;
                }
            }
            for y in 0..end {
                take[y * w..(y + 1) * w].fill(false);
                conflict[y] = false;
            }
            // Everything else really changed.
            for y in (0..h).filter(|y| conflict[*y] && (0..w).filter(|x| take[y * w + x]).count() * 8 > w) {
                let r = self.top + y as i64;
                match self.changed.last_mut() {
                    Some(c) if r <= c.1 + 64 && r + 64 >= c.0 => (c.0, c.1) = (c.0.min(r), c.1.max(r)),
                    _ => self.changed.push((r, r)),
                }
            }
        }
        for y in 0..h {
            let Ok(at) = usize::try_from(self.top + y as i64 - self.done) else { continue };
            if at == self.rows.len() {
                let edge = |s: State| if matches!(s, State::Seen | State::Passing) && y + EDGE >= h { State::Edge } else { s };
                let cells = (0..w).map(|x| edge(state(y, x))).collect();
                self.rows.push_back(Row { px: f.image.row(y).to_vec(), cells });
                self.most_rows = self.most_rows.max(self.rows.len());
            } else if let Some(row) = self.rows.get_mut(at) {
                for x in (0..w).filter(|x| take[y * w + x]) {
                    row.px[cell(x)].copy_from_slice(&f.image.row(y)[cell(x)]);
                    // What replaces something covered can be the same button at another place.
                    let unsure = row.cells[x] == State::Covered && !inner(y) && state(y, x) == State::Seen;
                    row.cells[x] = if unsure { State::Passing } else { state(y, x) };
                }
            }
        }
    }

    /// Hands over all but the last `keep` rows.
    fn flush(&mut self, keep: usize) -> Result<(), String> {
        while self.rows.len() > keep {
            let mut row = self.rows.pop_front().expect("a row");
            // A fixed bar beside the content is shown once, in the first picture. Below it, its
            // place gets its own background instead of the same piece again and again.
            if self.done >= self.first_height {
                let mut x = 0;
                while x < row.cells.len() {
                    let from = x;
                    while x < row.cells.len() && row.cells[x] == State::Bar {
                        x += 1;
                    }
                    if x > from {
                        let end = (x * CELL * 4).min(row.px.len());
                        let bar = &mut row.px[from * CELL * 4..end];
                        let ground = most_common(bar);
                        bar.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&ground));
                        self.covered += x - from;
                    }
                    x += 1;
                }
            }
            self.sink.row(&row.px)?;
            self.done += 1;
        }
        Ok(())
    }

    /// The end is as the last picture has it, with a fixed footer or button once. Only if that
    /// picture is the lowest one: somebody may have scrolled back.
    fn place_end(&mut self, f: &Frame) {
        if self.top as usize + f.image.h != self.height() {
            return;
        }
        for y in f.image.h / 2..f.image.h {
            let Some(row) = usize::try_from(self.top + y as i64 - self.done).ok().and_then(|i| self.rows.get_mut(i)) else { continue };
            for x in (0..f.across).filter(|x| !self.bars.get(*x).is_some_and(|b| *b)) {
                let cell = x * CELL * 4..((x + 1) * CELL * 4).min(row.px.len());
                if row.px[cell.clone()] != f.image.row(y)[cell.clone()] {
                    row.px[cell.clone()].copy_from_slice(&f.image.row(y)[cell]);
                    row.cells[x] = State::Covered;
                }
            }
        }
    }

    pub fn finish(mut self) -> Result<(S, usize), String> {
        if let Some(f) = self.last.take() {
            self.place_end(&f);
        }
        self.flush(0)?;
        Ok((self.sink, self.done as usize))
    }
}

fn most_common(bar: &[u8]) -> [u8; 4] {
    let mut count: HashMap<[u8; 4], usize> = HashMap::new();
    for p in bar.chunks_exact(4) {
        *count.entry([p[0], p[1], p[2], p[3]]).or_default() += 1;
    }
    count.into_iter().max_by_key(|(p, n)| (*n, *p)).map_or([255; 4], |c| c.0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn random(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    /// A page of blocks and lines of invented words, on a plain ground.
    /// Neither with a header that is known, nor for a long step.
    #[test]
    fn a_picture_that_did_not_change_fits_no_position() {
        for seed in 1..40 {
            let p = page(400, 1500, seed);
            let view = |y: usize| {
                let mut i = p.crop(0, y, 400, 400);
                bar(&mut i, 0, 0, 400, 30);
                Frame::new(i)
            };
            for d in (3..399).step_by(7) {
                let mut s = Stitcher::new(Vec::new());
                s.add(view(0), None).unwrap();
                assert!(matches!(s.add(view(150), None).unwrap(), Added::Rows(150)));
                let rows = s.height();
                assert!(s.repeats(d) || !s.add_by_position(view(150), d).unwrap(), "{seed} {d}");
                assert_eq!(s.height(), rows);
            }
        }
    }

    pub fn page(w: usize, h: usize, mut seed: u64) -> Image {
        let mut px = vec![250u8; w * h * 4];
        let mut y = 6;
        while y + 40 < h {
            let r = random(&mut seed);
            let tall = 10 + (r % 22) as usize;
            let mut x = 8;
            while x + 40 < w - (r >> 8) as usize % (w / 2) {
                let q = random(&mut seed);
                let wide = 3 + (q % 9) as usize;
                for yy in y..y + tall {
                    for xx in x..x + wide {
                        px[(yy * w + xx) * 4..][..3].copy_from_slice(&[(q >> 8) as u8 & 0x7f, (q >> 16) as u8 & 0x7f, (yy - y) as u8 * 3]);
                    }
                }
                x += wide + 2 + (q >> 24) as usize % 9;
            }
            y += tall + 6 + (r >> 20) as usize % 9;
        }
        px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        Image { w, h, px }
    }

    pub fn paint(i: &mut Image, x: usize, y: usize, w: usize, h: usize, f: impl Fn(usize, usize) -> [u8; 3]) {
        for yy in y..(y + h).min(i.h) {
            for xx in x..(x + w).min(i.w) {
                let c = f(xx - x, yy - y);
                i.px[(yy * i.w + xx) * 4..][..3].copy_from_slice(&c);
            }
        }
    }

    pub fn bar(i: &mut Image, x: usize, y: usize, w: usize, h: usize) {
        paint(i, x, y, w, h, |xx, yy| if (xx / 5 + yy / 7) % 3 == 0 { [200, 180, 40] } else { [90, 60, 20] });
    }

    const H: usize = 400;

    fn run(steps: &[i64], view: impl Fn(i64, usize) -> Image) -> (Vec<Added>, Image, Stats) {
        let mut s = Stitcher::new(Vec::new());
        let mut out = Vec::new();
        let mut w = 0;
        for (i, y) in steps.iter().enumerate() {
            let v = view(*y, i);
            w = v.w;
            out.push(s.add(Frame::new(v), None).unwrap());
        }
        let stats = Stats { segments: s.segments, most: s.most_rows, covered: s.covered };
        let (px, h) = s.finish().unwrap();
        (out, Image { w, h, px }, stats)
    }
    struct Stats { segments: usize, most: usize, covered: usize }

    /// The first row that differs, if any.
    pub fn differs(a: &Image, b: &Image) -> Option<usize> {
        (0..a.h.max(b.h)).find(|y| *y >= a.h || *y >= b.h || a.row(*y) != b.row(*y))
    }

    fn steps(to: usize, by: i64) -> Vec<i64> {
        let end = to as i64 - H as i64;
        (0..).map(|i| i * by).take_while(|y| *y < end).chain([end]).collect()
    }

    #[test]
    fn a_page_comes_out_as_it_is_with_bounded_memory() {
        let p = page(611, 9000, 7);
        for by in [1i64, 37, 160, 220, 280] {
            let list = if by == 1 { (0..300).collect() } else { steps(p.h, by) };
            let (_, got, s) = run(&list, |y, _| p.crop(0, y as usize, p.w, H));
            let want = p.crop(0, 0, p.w, if by == 1 { 299 + H } else { p.h });
            assert_eq!(differs(&got, &want), None, "steps of {by}");
            assert!(s.most <= 3 * H && s.segments == list.len(), "{} rows, {} segments", s.most, s.segments);
        }
    }

    #[test]
    fn fixed_bars_and_buttons_appear_once() {
        let p = page(640, 6000, 3);
        let view = |y: i64, _: usize| {
            let mut v = p.crop(0, y as usize, p.w, H);
            bar(&mut v, 0, 0, 640, 48);
            bar(&mut v, 0, H - 40, 640, 40);
            bar(&mut v, 560, H - 110, 48, 48);
            v
        };
        let (r, got, _) = run(&steps(p.h, 180), view);
        assert!(r.iter().all(|a| matches!(a, Added::Rows(_))), "{r:?}");
        let mut want = p.clone();
        bar(&mut want, 0, 0, 640, 48);
        bar(&mut want, 0, p.h - 40, 640, 40);
        bar(&mut want, 560, p.h - 110, 48, 48);
        assert_eq!(differs(&got, &want), None);
    }

    #[test]
    fn a_header_that_sticks_later_does_not_cover_the_content() {
        let p = page(640, 5000, 11);
        let mut want = p.clone();
        bar(&mut want, 0, 700, 640, 50);
        let (_, got, _) = run(&steps(p.h, 170), |y, _| {
            let mut v = want.crop(0, y as usize, p.w, H);
            if y > 700 {
                bar(&mut v, 0, 0, 640, 50);
            }
            v
        });
        assert_eq!(differs(&got, &want), None);
    }

    #[test]
    fn a_fixed_side_bar_is_shown_once_and_reported() {
        let p = page(640, 4000, 5);
        let side = |v: &mut Image| paint(v, 0, 0, 160, H, |x, y| if y % 30 < 12 && x > 20 && x < 120 && (x / 6 + y / 30) % 2 == 0 { [0; 3] } else { [230, 230, 230] });
        let (_, got, s) = run(&steps(p.h, 173), |y, _| {
            let mut v = p.crop(0, y as usize, p.w, H);
            side(&mut v);
            v
        });
        assert!(s.covered > 0);
        assert_eq!(got.h, p.h);
        let content = |i: &Image| i.crop(160, 0, 480, i.h);
        assert_eq!(differs(&content(&got), &content(&p)), None);
        let middle = got.crop(0, H, 160, p.h - 2 * H - H);
        assert!(middle.px.chunks_exact(4).all(|q| q == [230, 230, 230, 255]));
        let end = got.crop(0, p.h - H, 160, H);
        assert!(end.px.chunks_exact(4).all(|q| q == [230, 230, 230, 255]));
    }

    #[test]
    fn nothing_is_joined_without_enough_in_common() {
        let p = page(640, 9000, 9);
        // Jumped too far.
        let (r, got, _) = run(&[0, 100, 700, 200, 300], |y, _| p.crop(0, y as usize, p.w, H));
        assert_eq!(r, [Added::Rows(H), Added::Rows(100), Added::Lost, Added::Rows(100), Added::Rows(100)]);
        assert_eq!(differs(&got, &p.crop(0, 0, p.w, 300 + H)), None, "goes on after coming back");
        // Repeated content: every multiple of 25 fits.
        let mut rep = page(640, 25, 1);
        rep.px = rep.px.repeat(200);
        bar(&mut rep, 40, 3, 300, 18);
        let one = rep.crop(0, 0, 640, 25).px.repeat(200);
        let rep = Image { w: 640, h: 5000, px: one };
        let (a, b) = (Frame::new(rep.crop(0, 0, 640, H)), Frame::new(rep.crop(0, 110, 640, H)));
        assert!(matches!(motion(&a, &b, None), Motion::Ambiguous(..)), "{:?}", motion(&a, &b, None));
        assert_eq!(motion(&a, &b, Some((110, 6))), Motion::Moved(110), "the scroll position decides");
        // An empty page tells nothing.
        let blank = Image { w: 640, h: H, px: vec![255; 640 * H * 4] };
        let (a, b) = (Frame::new(p.crop(0, 0, 640, H)), Frame::new(blank));
        assert_eq!(motion(&a, &b, Some((100, 5))), Motion::Lost);
    }

    /// Rows of 30, equal but for a small number.
    pub fn table() -> Image {
        let mut p = Image { w: 640, h: 6000, px: vec![255; 640 * 6000 * 4] };
        for i in 0..200 {
            paint(&mut p, 0, i * 30, 640, 1, |_, _| [200; 3]);
            paint(&mut p, 30, i * 30 + 8, 200, 12, |x, y| if (x / 3 + y / 4) % 2 == 0 { [20; 3] } else { [255; 3] });
            // Only these few pixels differ from row to row.
            paint(&mut p, 400, i * 30 + 8, 24, 12, move |x, y| if (i >> ((x / 4) % 8)) & 1 == 1 && y > 2 { [0; 3] } else { [255; 3] });
        }
        p
    }

    #[test]
    fn a_table_with_equal_rows_and_other_numbers_is_told_apart() {
        let p = table();
        let (r, got, _) = run(&steps(p.h, 175), |y, _| p.crop(0, y as usize, p.w, H));
        assert!(r.iter().all(|a| matches!(a, Added::Rows(_))), "{r:?}");
        assert_eq!(differs(&got, &p), None);
    }

    /// Text of few words, always in the same grid, like a list on a web page.
    pub fn list(w: usize, h: usize, mut seed: u64) -> Image {
        let mut p = Image { w, h, px: vec![255; w * h * 4] };
        for i in 0..h / 80 {
            paint(&mut p, 0, i * 80 + 79, w, 1, |_, _| [221; 3]);
            for (line, words) in [(0, 2 + random(&mut seed) % 2), (1, 2 + random(&mut seed) % 6)] {
                let mut x = 24;
                for _ in 0..words {
                    let word = random(&mut seed) % 12;
                    let wide = 26 + (word as usize * 7) % 22;
                    paint(&mut p, x, i * 80 + 14 + line * 20, wide, 12, |xx, yy| {
                        let mut s = word * 997 + (xx / 7) as u64 * 31 + 5;
                        if random(&mut s) >> (yy / 2 + xx % 7 / 3 * 6) & 1 == 1 { [40; 3] } else { [255; 3] }
                    });
                    x += wide + 5;
                }
            }
        }
        p
    }

    /// An invented gallery on dark ground: two columns of cards with dense pictures in them,
    /// headings, empty stretches, and frames that all look alike.
    pub fn gallery(w: usize, h: usize, mut seed: u64) -> Image {
        let mut p = Image { w, h, px: vec![255; w * h * 4] };
        paint(&mut p, 0, 0, w, h, |_, _| [35, 27, 24]);
        let words = |p: &mut Image, x: usize, y: usize, wide: usize, seed: &mut u64| {
            let mut at = x;
            while at + 40 < x + wide {
                let (mut s, long) = (random(seed), 12 + (random(seed) % 24) as usize);
                paint(p, at, y, long, 6, |xx, yy| if s >> ((xx / 2 + yy / 2 * 13) % 60) & 1 == 1 { [190, 180, 170] } else { [48, 39, 35] });
                s = random(seed);
                at += long + 4 + (s % 5) as usize;
            }
        };
        let wide = (w - 48) / 2;
        let mut y = 16;
        while y < h {
            if random(&mut seed) % 3 == 0 {
                words(&mut p, 16, y, w / 2, &mut seed);
                y += 30;
            }
            for x in [16, 32 + wide] {
                let low = 200 + (random(&mut seed) % 3) as usize * 20;
                paint(&mut p, x, y, wide, low + 60, |_, _| [48, 39, 35]);
                words(&mut p, x + 8, y + 10, wide / 2, &mut seed);
                paint(&mut p, x, y + 26, wide, low, |_, _| [30, 24, 22]);
                // Lines of a table, some of them with a coloured field
                for line in 0..low / 14 - 1 {
                    if random(&mut seed) % 5 > 0 {
                        words(&mut p, x + 6, y + 32 + line * 14, wide - 90, &mut seed);
                    }
                    let c = random(&mut seed);
                    paint(&mut p, x + wide - 60, y + 30 + line * 14, 44, 10, |_, _| [(c >> 8) as u8 & 0x7f, (c >> 16) as u8 & 0x7f, 60]);
                }
                words(&mut p, x + 8, y + low + 36, wide / 2, &mut seed);
            }
            y += 330;
        }
        p
    }

    /// A header that lets 5 % of what is under it shine through, blurred: every picture has another
    /// one, and only the words on it stay the same.
    pub fn glass(i: &mut Image, high: usize) {
        glass_ground(i, high);
        bar(i, 12, high / 5, 180, 12);
        for k in 0..6 {
            paint(i, 12 + k * 70, high * 3 / 5, 60, high / 4, |x, y| if (x / 3 + y / 3) % 4 == 0 { [205, 192, 184] } else { [48, 39, 35] });
        }
        let w = i.w;
        paint(i, 0, high - 1, w, 1, |_, _| [58, 54, 52]);
    }

    /// The same without anything on it: nothing proves that it is a header.
    pub fn glass_ground(i: &mut Image, high: usize) {
        const R: usize = 8;
        let (w, from) = (i.w, i.clone());
        // Sums of everything above and to the left, for quick means
        let rows = high + R + 1;
        let mut sums = vec![[0u32; 3]; (w + 1) * (rows + 1)];
        for y in 0..rows {
            for x in 0..w {
                for c in 0..3 {
                    sums[(y + 1) * (w + 1) + x + 1][c] = from.px[(y * w + x) * 4 + c] as u32 + sums[y * (w + 1) + x + 1][c] + sums[(y + 1) * (w + 1) + x][c] - sums[y * (w + 1) + x][c];
                }
            }
        }
        for y in 0..high {
            for x in 0..w {
                let (x0, x1, y0, y1) = (x.saturating_sub(R), (x + R + 1).min(w), y.saturating_sub(R), y + R + 1);
                for (c, ground) in [27u32, 23, 21].into_iter().enumerate() {
                    let at = |y: usize, x: usize| sums[y * (w + 1) + x][c];
                    let mean = (at(y1, x1) + at(y0, x0) - at(y0, x1) - at(y1, x0)) / ((x1 - x0) * (y1 - y0)) as u32;
                    i.px[(y * w + x) * 4 + c] = ((ground * 95 + mean * 5 + 50) / 100) as u8;
                }
            }
        }
    }

    /// The first capture on a real page ended after three pictures: the header was a contradiction
    /// in a seventh of the area, however well everything below it agreed.
    #[test]
    fn a_tall_header_that_shines_through_does_not_stop_it() {
        const HIGH: usize = 600;
        for seed in 1..5 {
            let p = gallery(900, 6000, seed);
            for high in [60, 86, 130] {
                let view = |y: i64, _: usize| {
                    let mut v = p.crop(0, y as usize, p.w, HIGH);
                    glass(&mut v, high);
                    v
                };
                let list: Vec<i64> = (0..).map(|i| i * 285).take_while(|y| *y < 5400).chain([5400]).collect();
                let (r, got, _) = run(&list, view);
                assert!(r.iter().all(|a| matches!(a, Added::Rows(_))), "seed {seed}, header of {high}: {r:?}");
                let mut want = p.clone();
                glass(&mut want, high);
                assert_eq!(differs(&got, &want), None, "seed {seed}, header of {high}");
            }
        }
    }

    /// The same at the lower edge, such as a notice about cookies. Whatever is joined, no trace of it
    /// may stay in the content.
    #[test]
    fn a_footer_that_shines_through_leaves_nothing_behind() {
        const HIGH: usize = 600;
        let mut worst = Vec::new();
        for seed in 1..4 {
            let p = gallery(900, 6000, seed);
            for (high, by) in [(40, 285), (40, 150), (86, 285), (86, 150), (130, 285), (130, 100)] {
                let foot = |i: &mut Image| {
                    let at = i.h - high;
                    // Drawn with what lies under it, as a strip of its own.
                    let mut strip = i.crop(0, at - 9, i.w, high + 9);
                    strip.px.extend_from_slice(&i.crop(0, i.h - 9, i.w, 9).px);
                    strip.h += 9;
                    let mut strip = strip.crop(0, 9, i.w, high + 9);
                    glass(&mut strip, high);
                    i.px[at * i.w * 4..].copy_from_slice(&strip.px[..high * i.w * 4]);
                };
                let list: Vec<i64> = (0..).map(|i| i * by).take_while(|y| *y < 5400).chain([5400]).collect();
                let (r, got, _) = run(&list, |y, _| {
                    let mut v = p.crop(0, y as usize, p.w, HIGH);
                    foot(&mut v);
                    v
                });
                let good = r.iter().filter(|a| matches!(a, Added::Rows(_))).count();
                let end = got.h - high;
                let bad = (0..end).filter(|y| got.row(*y) != p.row(*y)).count();
                worst.push((bad, r.len() - good, seed, high, by));
            }
        }
        let wrong: Vec<_> = worst.iter().filter(|w| w.0 > 0 || w.1 > 0).collect();
        assert!(wrong.is_empty(), "rows with traces, pictures refused, seed, height, step: {wrong:?}");
    }

    /// Taking the last picture again is for what appears in it, and never for what moved.
    #[test]
    fn only_the_same_place_is_taken_again() {
        for seed in 1..6 {
            for p in [page(480, 1500, seed), list(480, 1500, seed), gallery(480, 1500, seed), table().crop(0, 0, 480, 1500)] {
                for d in [1usize, 2, 14, 20, 30, 60, 80, 100, 160, 240, 300] {
                    for high in [0, 60] {
                        let view = |y: usize| {
                            let mut v = p.crop(0, y, 480, 600);
                            if high > 0 {
                                glass(&mut v, high);
                            }
                            Frame::new(v)
                        };
                        let mut s = Stitcher::new(Vec::new());
                        s.add(view(100), None).unwrap();
                        assert!(view(100).same_as(&view(100 + d)) || !s.refresh(view(100 + d)), "seed {seed}, moved by {d}, header of {high}");
                    }
                }
                // Something appears on plain ground.
                let mut s = Stitcher::new(Vec::new());
                let mut empty = p.crop(0, 100, 480, 600);
                paint(&mut empty, 40, 200, 400, 300, |_, _| [22, 18, 16]);
                s.add(Frame::new(empty), None).unwrap();
                assert!(s.refresh(Frame::new(p.crop(0, 100, 480, 600))), "seed {seed}");
                assert_eq!(differs(&Image { w: 480, h: 600, px: s.finish().unwrap().0 }, &p.crop(0, 100, 480, 600)), None);
            }
        }
    }

    /// Thousands of jumps, also so wide that nothing is in common. It may say that it does not
    /// know, but a wrong distance would be a wrong picture that nobody notices.
    #[test]
    fn a_wrong_distance_is_never_given() {
        jumps(98, |n, seed| if n % 4 == 0 { page(480, 2400, seed) } else { list(480, 2400, seed) }, |n, v| if n % 3 > 0 {
            bar(v, 0, 0, 480, 60);
            bar(v, 0, 560, 480, 40);
        });
    }

    /// The same under headers that shine through, which are left out of the comparison.
    #[test]
    fn a_wrong_distance_is_never_given_under_a_header_that_shines_through() {
        // Headers of up to a third of the height leave little in common.
        jumps(85, |n, seed| match n % 4 { 0 => page(480, 2400, seed), 1 => list(480, 2400, seed), _ => gallery(480, 2400, seed) }, |n, v| glass(v, [40, 86, 130, 190][n / 4 % 4]));
    }

    /// `least`: so many percent of the shorter ones have to be recognised.
    fn jumps(least: usize, content: impl Fn(usize, u64) -> Image + Sync, cover: impl Fn(usize, &mut Image) + Sync) {
        const HIGH: usize = 600;
        let trials: usize = std::env::var("TRIALS").ok().and_then(|n| n.parse().ok()).unwrap_or(400);
        let results: Vec<(i32, Motion)> = std::thread::scope(|s| {
            let (content, cover) = (&content, &cover);
            let work: Vec<_> = (0..8u64).map(|t| s.spawn(move || {
                let mut seed = std::env::var("SEED").ok().and_then(|n| n.parse().ok()).unwrap_or(1000) + t;
                (0..trials / 8).map(|n| {
                    let p = content(n, seed);
                    let view = |y: usize| {
                        let mut v = p.crop(0, y, p.w, HIGH);
                        cover(n, &mut v);
                        Frame::new(v)
                    };
                    let from = random(&mut seed) as usize % 700;
                    // Half of them in steps of a line, as browsers scroll.
                    let mut d = 1 + random(&mut seed) as usize % 1000;
                    if n % 2 == 0 {
                        d = d.next_multiple_of(20);
                    }
                    (d as i32, motion(&view(from), &view(from + d), None))
                }).collect::<Vec<_>>()
            })).collect();
            work.into_iter().flat_map(|w| w.join().unwrap()).collect()
        });
        let wrong: Vec<_> = results.iter().filter(|(d, m)| matches!(m, Motion::Moved(g) if g != d) || matches!(m, Motion::Still(_))).collect();
        let part = |from: i32, to: i32| {
            let of: Vec<_> = results.iter().filter(|(d, _)| (from..to).contains(d)).collect();
            (of.iter().filter(|(d, m)| *m == Motion::Moved(*d)).count(), of.len())
        };
        println!("RATE found up to half {:?}, up to 0.7 {:?}, beyond {:?}, wrong {}: {:?}", part(0, 300), part(300, 420), part(420, 2000), wrong.len(), &wrong[..wrong.len().min(12)]);
        assert!(wrong.is_empty(), "{} of {} are wrong", wrong.len(), results.len());
        let (found, all) = part(0, 330);
        assert!(found * 100 >= all * least, "{found} of {all}");
    }

    #[test]
    fn repeated_rows_are_not_taken_for_fixed_elements() {
        // The same words in every row, another number at the end, under a header. The steps are
        // multiples of the height of a row.
        let mut seed = 5;
        let numbers: Vec<u64> = (0..150).map(|_| random(&mut seed)).collect();
        let mut p = Image { w: 640, h: 6000, px: vec![250; 640 * 6000 * 4] };
        for (i, n) in numbers.iter().enumerate() {
            paint(&mut p, 0, i * 40 + 39, 640, 1, |_, _| [200; 3]);
            paint(&mut p, 24, i * 40 + 12, 160, 14, |x, y| if (x * 7 + y * 3) % 11 < 4 { [30; 3] } else { [250; 3] });
            paint(&mut p, 200, i * 40 + 12, 40, 14, |x, y| if n >> (x / 5 + y / 5 * 8) & 1 == 1 { [30; 3] } else { [250; 3] });
        }
        for header in [0, 60] {
            for by in [80, 200, 240] {
                let mut want = p.clone();
                bar(&mut want, 0, 0, 640, header);
                let (r, got, _) = run(&steps(p.h, by), |y, _| {
                    let mut v = p.crop(0, y as usize, p.w, H);
                    bar(&mut v, 0, 0, 640, header);
                    v
                });
                let joined = r.iter().take_while(|a| matches!(a, Added::Rows(_))).count();
                if by < 240 {
                    assert_eq!((joined, differs(&got, &want)), (r.len(), None), "header of {header}, steps of {by}");
                } else {
                    // Two rows in common are too few to be sure. Then it has to say so, and what
                    // was joined until then has to be right.
                    assert!(r[joined..].iter().all(|a| matches!(a, Added::Ambiguous(..) | Added::Lost)), "{r:?}");
                    assert_eq!(got.h, (H + (joined - 1) * by as usize).min(p.h));
                    assert!((0..got.h - H / 2).all(|y| got.row(y) == want.row(y)), "header of {header}, steps of {by}");
                }
            }
        }
    }

    #[test]
    fn movement_inside_the_page_does_not_disturb() {
        let p = page(640, 5000, 21);
        // An animation of its own in one part of the page, new in every picture.
        let film = |v: &mut Image, y: i64, n: usize| {
            let top = 1500 - y;
            if top > -150 && top < H as i64 {
                for r in 0..150i64 {
                    if (0..H as i64).contains(&(top + r)) {
                        paint(v, 300, (top + r) as usize, 200, 1, |x, _| [(x * 7 + n * 31) as u8, (r as usize * 5 + n * 17) as u8, 99]);
                    }
                }
            }
        };
        let (r, got, _) = run(&steps(p.h, 180), |y, n| {
            let mut v = p.crop(0, y as usize, p.w, H);
            film(&mut v, y, n);
            v
        });
        assert!(r.iter().all(|a| matches!(a, Added::Rows(_))), "{r:?}");
        assert_eq!(got.h, p.h);
        for y in (0..p.h).filter(|y| !(1500..1650).contains(y)) {
            assert_eq!(got.row(y), p.row(y), "row {y}");
        }
        // The same without scrolling is no scrolling.
        let mut a = p.crop(0, 1300, p.w, H);
        let mut b = a.clone();
        film(&mut a, 1300, 1);
        film(&mut b, 1300, 2);
        assert!(matches!(motion(&Frame::new(a), &Frame::new(b), None), Motion::Still(c) if c > 0.0));
    }

    #[test]
    fn content_that_is_pushed_down_while_scrolling_is_never_joined_silently() {
        let p = page(640, 5000, 33);
        // 90 rows are put in at 700 between two pictures.
        let mut q = p.crop(0, 0, 640, 700);
        q.px.extend_from_slice(&page(640, 90, 77).px);
        q.px.extend_from_slice(&p.crop(0, 700, 640, 4000).px);
        q.h = 4790;
        let a = Frame::new(p.crop(0, 500, 640, H));
        let b = Frame::new(q.crop(0, 600, 640, H));
        let m = motion(&a, &b, None);
        assert!(!matches!(m, Motion::Moved(d) if d != 100 && d != 10), "{m:?}");
    }

    #[test]
    fn scrolling_back_and_forth_by_hand() {
        let p = page(640, 3000, 41);
        let (r, got, _) = run(&[0, 90, 40, 200, 120, 330, 500], |y, _| p.crop(0, y as usize, p.w, H));
        assert_eq!(&r[1..4], [Added::Rows(90), Added::Known, Added::Rows(110)]);
        assert_eq!(differs(&got, &p.crop(0, 0, p.w, 500 + H)), None);
    }
}
