//! Moving through long pictures: they open at full width, the wheel scrolls them, and a bar at the
//! right shows where one is. Other pictures always fit, and the wheel zooms.

use super::*;

/// Longer than the picture of any single screen.
const LONG: f32 = 4000.0;

/// The scroll bar: its track, and the part that shows what is visible.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Bar {
    pub x: f32,
    pub track: (f32, f32),
    pub thumb: (f32, f32),
}

impl EditorState {
    pub(super) fn is_long(&self) -> bool {
        let (w, h) = self.image_size_f();
        self.image.is_some() && h > LONG && h > w
    }

    /// Down to the whole picture, however long it is.
    pub(super) fn min_zoom(&self) -> f32 {
        let (c, (w, h)) = (self.canvas_rect(), self.image_dims());
        let fit = ((c.right - c.left) / w.max(1) as f32).min((c.bottom - c.top) / h.max(1) as f32);
        MIN_ZOOM.min(fit).max(0.002)
    }

    /// How a picture is shown first.
    pub(super) fn open_view(&mut self) {
        if self.is_long() { self.fit_width(0.0) } else { self.fit_to_window() }
    }

    /// After the window changed its size.
    pub(super) fn refit(&mut self, row: f32) {
        match (self.auto_fit, self.by_width) {
            (true, true) => self.fit_width(row),
            (true, false) => self.fit_to_window(),
            _ if self.is_long() => self.scroll_by(0.0),
            _ => {}
        }
    }

    /// The row of the picture at the upper edge of the free canvas.
    pub(super) fn first_row(&self) -> f32 {
        (self.canvas_rect().top - self.exact_origin().1) / self.zoom
    }

    /// The whole width, never enlarged, with this row at the top.
    fn fit_width(&mut self, row: f32) {
        let (c, (w, h)) = (self.canvas_rect(), self.image_size_f());
        self.zoom = ((c.right - c.left).max(64.0) / w.max(1.0)).clamp(self.min_zoom(), 1.0);
        (self.auto_fit, self.by_width) = (true, true);
        self.pan_x = 0.0;
        self.pan_y = (h * self.zoom - (c.bottom - c.top)) * 0.5 - row * self.zoom;
        self.scroll_by(0.0);
    }

    /// Moves a long picture, down if positive, and never beyond its ends.
    pub(super) fn scroll_by(&mut self, pixels: f32) {
        let (c, h) = (self.canvas_rect(), self.image_size_f().1 * self.zoom);
        let most = ((h - (c.bottom - c.top)) * 0.5).max(0.0);
        self.pan_y = (self.pan_y - pixels).clamp(-most, most);
    }

    /// Page Up, Page Down, Home, End, and the arrows. False if the key means something else.
    pub(super) fn scroll_key(&mut self, vk: VIRTUAL_KEY) -> bool {
        if !self.is_long() {
            return false;
        }
        let c = self.canvas_rect();
        // A little of the last page stays in view.
        let page = (c.bottom - c.top) * 0.9;
        let line = 60.0 * self.scale;
        let free = self.doc.selected_id().is_none() && self.pending_crop.is_none();
        let by = match vk {
            VK_PRIOR => -page,
            VK_NEXT => page,
            VK_HOME => -1e7,
            VK_END => 1e7,
            VK_UP if free => -line,
            VK_DOWN if free => line,
            _ => return false,
        };
        self.scroll_by(by);
        true
    }

    /// Only for a long picture that is larger than the window.
    pub(super) fn scroll_bar(&self) -> Option<Bar> {
        let c = self.canvas_rect();
        let (seen, h) = (c.bottom - c.top, self.image_size_f().1 * self.zoom);
        if !self.is_long() || h <= seen + 1.0 {
            return None;
        }
        let u = |dip: f32| dip * self.scale;
        let track = (c.top, c.bottom);
        let length = (seen / h * seen).max(u(32.0)).min(seen);
        let part = 0.5 - self.pan_y / (h - seen);
        let top = track.0 + part.clamp(0.0, 1.0) * (seen - length);
        Some(Bar { x: self.layout.stage.right as f32 - u(16.0), track, thumb: (top, top + length) })
    }

    pub(super) fn scroll_bar_at(&self, p: Point) -> Option<Bar> {
        let near = 9.0 * self.scale;
        self.scroll_bar().filter(|b| (p.x as f32 - b.x).abs() <= near && (b.track.0..b.track.1).contains(&(p.y as f32)) && !self.point_in_chrome(p))
    }

    /// Beside the thumb, it jumps there first.
    pub(super) fn grab_scroll_bar(&mut self, bar: Bar, y: i32) {
        if !(bar.thumb.0..bar.thumb.1).contains(&(y as f32)) {
            self.drag_scroll_bar(y as f32 - (bar.thumb.0 + bar.thumb.1) * 0.5);
        }
        self.drag = CanvasDrag::ScrollBar { last_y: y };
    }

    pub(super) fn drag_scroll_bar(&mut self, dy: f32) {
        let Some(b) = self.scroll_bar() else { return };
        let way = (b.track.1 - b.track.0) - (b.thumb.1 - b.thumb.0);
        let hidden = self.image_size_f().1 * self.zoom - (b.track.1 - b.track.0);
        self.scroll_by(dy * hidden / way.max(1.0));
    }
}

/// The pixels that a crop took away. Together with what was left they are the picture before, so
/// any number of crops needs no more memory than that.
pub(super) struct Rest {
    size: (u32, u32),
    /// Left, top, right, bottom of what was left
    kept: [u32; 4],
    bgra: Vec<u8>,
}

impl Rest {
    pub fn new(whole: &BgraImage, kept: [u32; 4]) -> Self {
        let [left, top, right, bottom] = kept.map(|v| v as usize);
        let row = whole.width as usize * 4;
        let mut bgra = Vec::with_capacity(whole.bgra.len() - (right - left) * (bottom - top) * 4);
        bgra.extend_from_slice(&whole.bgra[..top * row]);
        for line in whole.bgra[top * row..bottom * row].chunks_exact(row) {
            bgra.extend_from_slice(&line[..left * 4]);
            bgra.extend_from_slice(&line[right * 4..]);
        }
        bgra.extend_from_slice(&whole.bgra[bottom * row..whole.height as usize * row]);
        Self { size: (whole.width, whole.height), kept, bgra }
    }

    pub fn with(&self, part: &BgraImage) -> BgraImage {
        let [left, top, right, bottom] = self.kept.map(|v| v as usize);
        let row = self.size.0 as usize * 4;
        let mut bgra = Vec::with_capacity(self.size.1 as usize * row);
        let (above, beside) = self.bgra.split_at(top * row);
        let (beside, below) = beside.split_at((bottom - top) * (row - (right - left) * 4));
        bgra.extend_from_slice(above);
        let mut sides = beside;
        for line in part.bgra.chunks_exact((right - left) * 4) {
            let (l, r) = sides[..row - line.len()].split_at(left * 4);
            sides = &sides[row - line.len()..];
            bgra.extend_from_slice(l);
            bgra.extend_from_slice(line);
            bgra.extend_from_slice(r);
        }
        bgra.extend_from_slice(below);
        BgraImage { width: self.size.0, height: self.size.1, bgra }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crop_can_be_taken_back_without_a_copy_of_the_picture() {
        let whole = BgraImage { width: 13, height: 9, bgra: (0..13 * 9 * 4).map(|i| (i * 7) as u8).collect() };
        for kept in [[0, 0, 13, 9], [3, 2, 7, 5], [0, 4, 13, 9], [12, 0, 13, 1], [0, 0, 5, 9]] {
            let [l, t, r, b] = kept;
            let part = whole.crop(l, t, r - l, b - t).unwrap();
            let rest = Rest::new(&whole, kept);
            assert_eq!(rest.bgra.len() + part.bgra.len(), whole.bgra.len());
            assert!(rest.with(&part).bgra == whole.bgra, "{kept:?}");
        }
    }
}
