//! Pictures that are larger than one texture of the graphics card can be: only the visible part is
//! there, in tiles. Zoomed out, a tile shows a reduced part of the picture, so the memory needed
//! depends on the size of the window and not on that of the picture.

use super::*;

use std::cell::{Cell, RefCell};

/// Direct3D 11 has no larger textures.
pub(super) const MOST: u32 = 16_384;
/// Pixels of one tile in each direction, and of its neighbours around it for smooth scaling.
const SIDE: u32 = 1024;
const MARGIN: u32 = 16;
/// Tiles kept beside the visible ones, 4 MB each.
const SPARE: usize = 16;

/// Which tile: every `2^level` pixels become one.
type Name = (u32, u32, u32);

#[derive(Default)]
pub(super) struct Tiles {
    there: RefCell<Vec<(Name, ID2D1Bitmap1, u64)>>,
    drawn: Cell<u64>,
}

/// The part of the picture that a tile shows, with its margin: left, top, right, bottom.
fn part((level, col, row): Name, (w, h): (u32, u32)) -> [u32; 4] {
    let (span, margin) = ((SIDE as u64) << level, (MARGIN as u64) << level);
    let from = |i: u32| (i as u64 * span).saturating_sub(margin) as u32;
    let to = |i: u32, all: u32| ((i as u64 + 1) * span + margin).min(all as u64) as u32;
    [from(col), from(row), to(col, w), to(row, h)]
}

/// The mean of every `2^level` pixels in each direction; at the edges, of those that there are.
fn reduced(image: &BgraImage, [x0, y0, x1, y1]: [u32; 4], level: u32) -> (u32, u32, Vec<u8>) {
    let step = 1usize << level;
    let (w, h) = (((x1 - x0) as usize).div_ceil(step), ((y1 - y0) as usize).div_ceil(step));
    let mut out = vec![255u8; w * h * 4];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    std::thread::scope(|s| {
        for (part, rows) in out.chunks_mut(h.div_ceil(threads) * w * 4).enumerate() {
            let first = part * h.div_ceil(threads);
            s.spawn(move || {
                let mut sums = vec![[0u32; 4]; w];
                for (i, to) in rows.chunks_exact_mut(w * 4).enumerate() {
                    let top = y0 as usize + (first + i) * step;
                    sums.fill([0; 4]);
                    for y in top..(top + step).min(y1 as usize) {
                        let at = |x: u32| (y * image.width as usize + x as usize) * 4;
                        for (sum, of) in sums.iter_mut().zip(image.bgra[at(x0)..at(x1)].chunks(step * 4)) {
                            for p in of.chunks_exact(4) {
                                (0..3).for_each(|c| sum[c] += p[c] as u32);
                            }
                            sum[3] += (of.len() / 4) as u32;
                        }
                    }
                    for (p, sum) in to.chunks_exact_mut(4).zip(&sums) {
                        (0..3).for_each(|c| p[c] = ((sum[c] + sum[3] / 2) / sum[3]) as u8);
                    }
                }
            });
        }
    });
    (w as u32, h as u32, out)
}

impl Tiles {
    fn make(gpu: &EditorGpu, image: &BgraImage, name: Name) -> Option<ID2D1Bitmap1> {
        let [x0, y0, x1, y1] = part(name, (image.width, image.height));
        if name.0 == 0 {
            let from = (y0 as usize * image.width as usize + x0 as usize) * 4;
            return gpu.bitmap_from((x1 - x0, y1 - y0), &image.bgra[from..], image.width * 4);
        }
        let (w, h, px) = reduced(image, [x0, y0, x1, y1], name.0);
        gpu.bitmap_from((w, h), &px, w * 4)
    }

    /// Draws what is visible of the picture, whose upper left corner is at `origin`.
    ///
    /// # Safety
    /// The context of `gpu` must be between `BeginDraw` and `EndDraw`.
    pub unsafe fn draw(&self, gpu: &EditorGpu, image: &BgraImage, origin: (f32, f32), zoom: f32, visible: D2D_RECT_F, how: D2D1_INTERPOLATION_MODE) {
        // One pixel of a tile becomes between half and one pixel of the screen.
        let level = (1.0 / zoom).log2().floor().clamp(0.0, 10.0) as u32;
        let span = ((SIDE as u64) << level) as f64;
        let count = |all: u32| (all as f64 / span).ceil() as u32;
        let range = |from: f32, to: f32, origin: f32, all: u32| {
            let tile = |at: f32| ((at - origin) as f64 / zoom as f64 / span).floor().max(0.0) as u32;
            tile(from)..(tile(to) + 1).min(count(all))
        };
        let on_screen = |at: f64, origin: f32| (origin as f64 + at * zoom as f64) as f32;
        let now = self.drawn.get() + 1;
        self.drawn.set(now);
        let mut there = self.there.borrow_mut();
        let mut visible_tiles = 0;
        for row in range(visible.top, visible.bottom, origin.1, image.height) {
            for col in range(visible.left, visible.right, origin.0, image.width) {
                let name = (level, col, row);
                let bitmap = match there.iter_mut().find(|t| t.0 == name) {
                    Some(t) => {
                        t.2 = now;
                        t.1.clone()
                    }
                    None => {
                        let Some(b) = Self::make(gpu, image, name) else { continue };
                        there.push((name, b.clone(), now));
                        b
                    }
                };
                visible_tiles += 1;
                let [x0, y0, x1, y1] = part(name, (image.width, image.height));
                let to = D2D_RECT_F {
                    left: on_screen(x0 as f64, origin.0),
                    top: on_screen(y0 as f64, origin.1),
                    right: on_screen(x1 as f64, origin.0),
                    bottom: on_screen(y1 as f64, origin.1),
                };
                // The last pixel of a reduced tile can stand for fewer than `2^level`: the picture
                // ends within it.
                let from = D2D_RECT_F { left: 0.0, top: 0.0, right: (x1 - x0) as f32 / (1u32 << level) as f32, bottom: (y1 - y0) as f32 / (1u32 << level) as f32 };
                // Neighbours meet on whole pixels of the screen. Nothing cuts the outer edges.
                let seam = |i: u32, count: u32, origin: f32| match i {
                    0 => -1e6,
                    i if i == count => 1e6,
                    i => on_screen(i as f64 * span, origin).round(),
                };
                let own = D2D_RECT_F {
                    left: seam(col, count(image.width), origin.0),
                    top: seam(row, count(image.height), origin.1),
                    right: seam(col + 1, count(image.width), origin.0),
                    bottom: seam(row + 1, count(image.height), origin.1),
                };
                unsafe {
                    gpu.ctx.PushAxisAlignedClip(&own, D2D1_ANTIALIAS_MODE_ALIASED);
                    gpu.ctx.DrawBitmap(&bitmap, Some(&to), 1.0, how, Some(&from), None);
                    gpu.ctx.PopAxisAlignedClip();
                }
            }
        }
        there.sort_by_key(|t| std::cmp::Reverse(t.2));
        there.truncate(visible_tiles + SPARE);
    }

    #[cfg(test)]
    pub fn megabytes(&self) -> f64 {
        self.there.borrow().iter().map(|t| unsafe { t.1.GetPixelSize() }).map(|s| s.width as f64 * s.height as f64 * 4.0 / 1e6).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_cover_the_picture_and_reducing_keeps_the_mean() {
        let size = (5000, 40_000);
        assert_eq!(part((0, 0, 0), size), [0, 0, 1040, 1040]);
        assert_eq!(part((0, 4, 39), size), [4080, 39_920, 5000, 40_000]);
        assert_eq!(part((6, 0, 0), size), [0, 0, 5000, 40_000]);
        let image = BgraImage { width: 37, height: 50, bgra: (0..37 * 50).flat_map(|i: u32| [(i % 37) as u8, (i / 37) as u8, 7, 255]).collect() };
        let (w, h, px) = reduced(&image, [2, 0, 37, 50], 3);
        assert_eq!((w, h), (5, 7));
        // Columns 2 to 9: 5.5 on average; the last three are 34 to 36. The last row is of 48 and 49.
        assert_eq!((px[0], px[1], px[2], px[3]), (6, 4, 7, 255));
        assert_eq!((px[4 * 4], px[(6 * 5) * 4 + 1]), (35, 49));
    }
}
