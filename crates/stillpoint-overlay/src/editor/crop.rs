use super::*;

/// Smallest crop side in image pixels.
pub(super) const MIN_CROP_PX: f32 = 4.0;

/// Region drawn from `origin` to `current`, snapped to whole pixels inside the image.
/// `None` while the drag is still too small to be a deliberate new region.
pub(super) fn drawn_crop_region(
    origin: PointF,
    current: PointF,
    (img_w, img_h): (f32, f32),
    zoom: f32,
) -> Option<RectF> {
    let r = RectF::normalized(
        origin.x.round().clamp(0.0, img_w),
        origin.y.round().clamp(0.0, img_h),
        current.x.round().clamp(0.0, img_w),
        current.y.round().clamp(0.0, img_h),
    );
    // Also require a few screen pixels so a jittery click never replaces the region.
    let min = MIN_CROP_PX.max(4.0 / zoom.max(0.05));
    (r.width() >= min && r.height() >= min).then_some(r)
}

/// Resizes `orig` by the cursor delta, keeping the opposite edges anchored, whole-pixel
/// coordinates, the image bounds, and the minimum size.
pub(super) fn resized_crop_region(
    orig: RectF,
    handle: HandleKind,
    (dx, dy): (f32, f32),
    (img_w, img_h): (f32, f32),
) -> RectF {
    let min_w = MIN_CROP_PX.min(orig.width());
    let min_h = MIN_CROP_PX.min(orig.height());
    let x = match handle {
        HandleKind::TopLeft | HandleKind::Left | HandleKind::BottomLeft => {
            (orig.left + dx).round().min(orig.right - min_w).max(0.0)
        }
        _ => (orig.right + dx).round().max(orig.left + min_w).min(img_w),
    };
    let y = match handle {
        HandleKind::TopLeft | HandleKind::Top | HandleKind::TopRight => {
            (orig.top + dy).round().min(orig.bottom - min_h).max(0.0)
        }
        _ => (orig.bottom + dy).round().max(orig.top + min_h).min(img_h),
    };
    resize_rect_from_origin(orig, handle, PointF::new(x, y), false)
}

/// Repositions `orig` by the cursor delta without changing its size or leaving the image.
pub(super) fn moved_crop_region(orig: RectF, (dx, dy): (f32, f32), (img_w, img_h): (f32, f32)) -> RectF {
    let dx = dx.round().min(img_w - orig.right).max(-orig.left);
    let dy = dy.round().min(img_h - orig.bottom).max(-orig.top);
    orig.translate(dx, dy)
}

/// Shape a crop region is held to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CropShape {
    Free,
    Wide,
    Classic,
    Square,
}

impl CropShape {
    /// Width divided by height.
    pub(super) fn ratio(self) -> Option<f32> {
        match self {
            Self::Free => None,
            Self::Wide => Some(16.0 / 9.0),
            Self::Classic => Some(4.0 / 3.0),
            Self::Square => Some(1.0),
        }
    }

    /// Largest region of this shape in the middle of `r`, in whole pixels.
    pub(super) fn fitted(self, r: RectF) -> RectF {
        let Some(ratio) = self.ratio() else {
            return r;
        };
        let w = r.width().min(r.height() * ratio).round().max(1.0);
        let h = (w / ratio).round().clamp(1.0, r.height());
        let x = (r.left + (r.width() - w) * 0.5).floor();
        let y = (r.top + (r.height() - h) * 0.5).floor();
        RectF::normalized(x, y, x + w, y + h)
    }

    /// Holds a region that is being resized by `handle` to this shape: the opposite edge or
    /// corner stays, and the region never leaves the picture.
    pub(super) fn held(self, r: RectF, handle: HandleKind, (img_w, img_h): (f32, f32)) -> RectF {
        use HandleKind::*;
        let Some(ratio) = self.ratio() else {
            return r;
        };
        let left = matches!(handle, TopLeft | Left | BottomLeft);
        let top = matches!(handle, TopLeft | Top | TopRight);
        let (cx, cy) = ((r.left + r.right) * 0.5, (r.top + r.bottom) * 0.5);
        // Room from the part that stays to the edge of the picture.
        let (room_w, room_h, w) = match handle {
            Left | Right => (if left { r.right } else { img_w - r.left }, img_h, r.width()),
            Top | Bottom => (img_w, if top { r.bottom } else { img_h - r.top }, r.height() * ratio),
            _ => (
                if left { r.right } else { img_w - r.left },
                if top { r.bottom } else { img_h - r.top },
                r.width().max(r.height() * ratio),
            ),
        };
        let min = MIN_CROP_PX.max(MIN_CROP_PX * ratio);
        let w = w.max(min).min(room_w).min(room_h * ratio).round().max(1.0);
        let h = (w / ratio).round().clamp(1.0, room_h.max(1.0));
        let x = match handle {
            Top | Bottom => (cx - w * 0.5).round().clamp(0.0, (img_w - w).max(0.0)),
            _ if left => r.right - w,
            _ => r.left,
        };
        let y = match handle {
            Left | Right => (cy - h * 0.5).round().clamp(0.0, (img_h - h).max(0.0)),
            _ if top => r.bottom - h,
            _ => r.top,
        };
        RectF::normalized(x, y, x + w, y + h)
    }

    /// Region drawn from `origin` to `current`, held to this shape.
    pub(super) fn drawn(
        self,
        origin: PointF,
        current: PointF,
        image: (f32, f32),
        zoom: f32,
    ) -> Option<RectF> {
        let r = drawn_crop_region(origin, current, image, zoom)?;
        let handle = match (current.x < origin.x, current.y < origin.y) {
            (true, true) => HandleKind::TopLeft,
            (false, true) => HandleKind::TopRight,
            (true, false) => HandleKind::BottomLeft,
            (false, false) => HandleKind::BottomRight,
        };
        Some(self.held(r, handle, image))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever is dragged where, the region keeps its shape and stays in the picture.
    #[test]
    fn a_held_shape_stays_a_shape_inside_the_picture() {
        use HandleKind::*;
        let image = (400.0, 260.0);
        let start = RectF::normalized(100.0, 60.0, 260.0, 150.0);
        for shape in [CropShape::Wide, CropShape::Classic, CropShape::Square] {
            let ratio = shape.ratio().unwrap();
            let base = shape.fitted(start);
            for handle in [TopLeft, Top, TopRight, Right, BottomRight, Bottom, BottomLeft, Left] {
                for (dx, dy) in [(0.0, 0.0), (37.0, -12.0), (-900.0, -900.0), (900.0, 900.0), (-55.0, 80.0)] {
                    let r = shape.held(resized_crop_region(base, handle, (dx, dy), image), handle, image);
                    let at = format!("{shape:?} {handle:?} {dx},{dy}: {r:?}");
                    assert!(r.left >= 0.0 && r.top >= 0.0 && r.right <= 400.0 && r.bottom <= 260.0, "{at}");
                    assert!((r.width() - r.height() * ratio).abs() <= ratio.max(1.0), "{at}");
                    assert!(r.left.fract() == 0.0 && r.width().fract() == 0.0, "{at}");
                }
            }
        }
        assert_eq!(CropShape::Free.held(start, Left, image), start);
    }
}
