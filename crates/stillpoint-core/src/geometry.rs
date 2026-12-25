//! Physical-pixel geometry, unified click-window/drag-region state machine,
//! and monitor-bounded cursor-aware contextual toolbar placement solver.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn from_xywh(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    pub fn normalized(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self {
            left: x0.min(x1),
            top: y0.min(y1),
            right: x0.max(x1),
            bottom: y0.max(y1),
        }
    }

    pub const fn width(&self) -> i32 {
        let d = self.right - self.left;
        if d > 0 { d } else { 0 }
    }

    pub const fn height(&self) -> i32 {
        let d = self.bottom - self.top;
        if d > 0 { d } else { 0 }
    }

    pub const fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub const fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub fn intersect(&self, other: Rect) -> Option<Rect> {
        let r = Rect {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        if r.is_empty() { None } else { Some(r) }
    }

    pub fn clamp_to(&self, bounds: Rect) -> Rect {
        Rect {
            left: self.left.clamp(bounds.left, bounds.right),
            top: self.top.clamp(bounds.top, bounds.bottom),
            right: self.right.clamp(bounds.left, bounds.right),
            bottom: self.bottom.clamp(bounds.top, bounds.bottom),
        }
    }
}

/// Width of the frame around what is recorded, the same while selecting and while recording.
pub fn frame_thickness(scale: f32) -> i32 {
    (2.0 * scale).round().max(2.0) as i32
}

/// Outer and inner edge of a frame around `area`. Each side lies outside the area, except where
/// only its inside is within `limits`, the screen.
pub fn frame_around(area: Rect, limits: Rect, t: i32) -> (Rect, Rect) {
    let low = |edge: i32, limit: i32| if edge >= limit && edge - t < limit { limit } else { edge - t };
    let high = |edge: i32, limit: i32| if edge <= limit && edge + t > limit { limit } else { edge + t };
    let outer = Rect::new(
        low(area.left, limits.left),
        low(area.top, limits.top),
        high(area.right, limits.right),
        high(area.bottom, limits.bottom),
    );
    (outer, Rect::new(outer.left + t, outer.top + t, outer.right - t, outer.bottom - t))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub bounds: Rect,
    pub work_area: Rect,
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub is_primary: bool,
}

impl MonitorInfo {
    pub fn scale(&self) -> f32 {
        (self.dpi_x as f32 / 96.0).max(1.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionState {
    Hover {
        hovered_window: Option<Rect>,
        window_index: usize,
    },
    Pressed {
        origin: Point,
        hovered_window: Option<Rect>,
    },
    Dragging {
        origin: Point,
        current: Point,
    },
    Committed {
        rect: Rect,
        release_point: Point,
        was_window_pick: bool,
    },
}

pub struct SelectionEngine {
    pub virtual_bounds: Rect,
    pub drag_threshold_px: i32,
    pub state: SelectionState,
}

impl SelectionEngine {
    pub fn new(virtual_bounds: Rect, drag_threshold_px: i32) -> Self {
        Self {
            virtual_bounds,
            drag_threshold_px: drag_threshold_px.max(2),
            state: SelectionState::Hover {
                hovered_window: None,
                window_index: 0,
            },
        }
    }

    pub fn set_hover(&mut self, hovered_window: Option<Rect>, window_index: usize) {
        if matches!(self.state, SelectionState::Hover { .. }) {
            self.state = SelectionState::Hover {
                hovered_window,
                window_index,
            };
        }
    }

    pub fn mouse_down(&mut self, pt: Point) {
        let hovered = match self.state {
            SelectionState::Hover { hovered_window, .. } => hovered_window,
            _ => None,
        };
        self.state = SelectionState::Pressed {
            origin: pt,
            hovered_window: hovered,
        };
    }

    pub fn mouse_move(&mut self, pt: Point, hit_window: Option<Rect>, hit_index: usize) {
        match self.state {
            SelectionState::Hover { .. } => {
                self.state = SelectionState::Hover {
                    hovered_window: hit_window,
                    window_index: hit_index,
                };
            }
            SelectionState::Pressed { origin, .. } => {
                let dx = (pt.x - origin.x).abs();
                let dy = (pt.y - origin.y).abs();
                if dx >= self.drag_threshold_px || dy >= self.drag_threshold_px {
                    self.state = SelectionState::Dragging {
                        origin,
                        current: pt,
                    };
                }
            }
            SelectionState::Dragging { origin, .. } => {
                self.state = SelectionState::Dragging {
                    origin,
                    current: pt,
                };
            }
            SelectionState::Committed { .. } => {}
        }
    }

    pub fn mouse_up(&mut self, pt: Point) -> Option<(Rect, Point, bool)> {
        match self.state.clone() {
            SelectionState::Pressed {
                hovered_window: Some(win),
                ..
            } => {
                let clamped = win.clamp_to(self.virtual_bounds);
                if clamped.width() >= 2 && clamped.height() >= 2 {
                    self.state = SelectionState::Committed {
                        rect: clamped,
                        release_point: pt,
                        was_window_pick: true,
                    };
                    return Some((clamped, pt, true));
                }
                self.state = SelectionState::Hover {
                    hovered_window: None,
                    window_index: 0,
                };
                None
            }
            SelectionState::Pressed {
                hovered_window: None,
                ..
            } => {
                self.state = SelectionState::Hover {
                    hovered_window: None,
                    window_index: 0,
                };
                None
            }
            SelectionState::Dragging { origin, .. } => {
                let rect = Rect::normalized(origin.x, origin.y, pt.x, pt.y)
                    .clamp_to(self.virtual_bounds);
                if rect.width() >= 2 && rect.height() >= 2 {
                    self.state = SelectionState::Committed {
                        rect,
                        release_point: pt,
                        was_window_pick: false,
                    };
                    Some((rect, pt, false))
                } else {
                    self.state = SelectionState::Hover {
                        hovered_window: None,
                        window_index: 0,
                    };
                    None
                }
            }
            _ => None,
        }
    }

    pub fn active_rect(&self) -> Option<Rect> {
        match self.state {
            SelectionState::Hover { hovered_window, .. } => hovered_window,
            SelectionState::Pressed { hovered_window, .. } => hovered_window,
            SelectionState::Dragging { origin, current } => {
                Some(Rect::normalized(origin.x, origin.y, current.x, current.y))
            }
            SelectionState::Committed { rect, .. } => Some(rect),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarPlacementEdge {
    Below,
    Above,
    Right,
    Left,
    InsideBottom,
    InsideTop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolbarPlacement {
    pub rect: Rect,
    pub edge: ToolbarPlacementEdge,
}

pub fn place_toolbar(
    selection: Rect,
    release_point: Point,
    toolbar_w: i32,
    toolbar_h: i32,
    monitor_bounds: Rect,
    gap: i32,
    margin: i32,
) -> ToolbarPlacement {
    let min_x = monitor_bounds.left + margin;
    let max_x = (monitor_bounds.right - margin - toolbar_w).max(min_x);
    let min_y = monitor_bounds.top + margin;
    let max_y = (monitor_bounds.bottom - margin - toolbar_h).max(min_y);

    let sel_mid_x = selection.left + selection.width() / 2;
    let sel_mid_y = selection.top + selection.height() / 2;

    let prefer_right = release_point.x >= sel_mid_x;
    let prefer_bottom = release_point.y >= sel_mid_y;

    let ideal_x = if prefer_right {
        selection.right - toolbar_w
    } else {
        selection.left
    };
    let clamped_x = ideal_x.clamp(min_x, max_x);
    let clamped_side_y = (release_point.y - toolbar_h / 2).clamp(min_y, max_y);

    let below_y = selection.bottom + gap;
    let fits_below = below_y + toolbar_h <= monitor_bounds.bottom - margin;

    let above_y = selection.top - gap - toolbar_h;
    let fits_above = above_y >= monitor_bounds.top + margin;

    let right_x = selection.right + gap;
    let fits_right = right_x + toolbar_w <= monitor_bounds.right - margin;

    let left_x = selection.left - gap - toolbar_w;
    let fits_left = left_x >= monitor_bounds.left + margin;

    let horiz_order = if prefer_bottom {
        [
            (fits_below, below_y, ToolbarPlacementEdge::Below),
            (fits_above, above_y, ToolbarPlacementEdge::Above),
        ]
    } else {
        [
            (fits_above, above_y, ToolbarPlacementEdge::Above),
            (fits_below, below_y, ToolbarPlacementEdge::Below),
        ]
    };

    for (fits, y, edge) in horiz_order {
        if fits {
            return ToolbarPlacement {
                rect: Rect::from_xywh(clamped_x, y, toolbar_w, toolbar_h),
                edge,
            };
        }
    }

    let vert_order = if prefer_right {
        [
            (fits_right, right_x, ToolbarPlacementEdge::Right),
            (fits_left, left_x, ToolbarPlacementEdge::Left),
        ]
    } else {
        [
            (fits_left, left_x, ToolbarPlacementEdge::Left),
            (fits_right, right_x, ToolbarPlacementEdge::Right),
        ]
    };

    for (fits, x, edge) in vert_order {
        if fits {
            return ToolbarPlacement {
                rect: Rect::from_xywh(x, clamped_side_y, toolbar_w, toolbar_h),
                edge,
            };
        }
    }

    let inside_min_x = (selection.left + margin).max(min_x);
    let inside_max_x = (selection.right - margin - toolbar_w).min(max_x).max(inside_min_x);
    let inside_x = (release_point.x - toolbar_w / 2).clamp(inside_min_x, inside_max_x);

    if prefer_bottom {
        let y = (selection.bottom - margin - toolbar_h).clamp(min_y, max_y);
        ToolbarPlacement {
            rect: Rect::from_xywh(inside_x, y, toolbar_w, toolbar_h),
            edge: ToolbarPlacementEdge::InsideBottom,
        }
    } else {
        let y = (selection.top + margin).clamp(min_y, max_y);
        ToolbarPlacement {
            rect: Rect::from_xywh(inside_x, y, toolbar_w, toolbar_h),
            edge: ToolbarPlacementEdge::InsideTop,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_selection_distinguishes_click_from_all_four_drag_directions() {
        let vb = Rect::new(-1920, 0, 5120, 2160);
        let win = Rect::new(100, 100, 1432, 674);

        let mut eng = SelectionEngine::new(vb, 5);
        eng.set_hover(Some(win), 0);
        eng.mouse_down(Point::new(500, 400));
        eng.mouse_move(Point::new(503, 402), Some(win), 0);
        let (r, _, picked) = eng.mouse_up(Point::new(503, 402)).unwrap();
        assert_eq!(r, win);
        assert!(picked);

        // Cross-monitor drag into negative coordinates (right-to-left, bottom-to-top)
        let mut eng2 = SelectionEngine::new(vb, 5);
        eng2.set_hover(Some(win), 0);
        eng2.mouse_down(Point::new(300, 500));
        eng2.mouse_move(Point::new(-400, 120), Some(win), 0);
        let (r2, _, picked2) = eng2.mouse_up(Point::new(-400, 120)).unwrap();
        assert_eq!(r2, Rect::new(-400, 120, 300, 500));
        assert!(!picked2);
    }

    #[test]
    fn toolbar_solver_covers_all_edges_and_negative_monitor_bounds() {
        let mon = Rect::new(-2560, 0, 0, 1440);
        let sel = Rect::new(-1800, 400, -1000, 900);
        let br = place_toolbar(sel, Point::new(-1000, 900), 320, 42, mon, 10, 8);
        assert_eq!(br.edge, ToolbarPlacementEdge::Below);
        assert_eq!(br.rect.right, sel.right);

        let full = place_toolbar(mon, Point::new(-200, 1420), 320, 42, mon, 10, 8);
        assert_eq!(full.edge, ToolbarPlacementEdge::InsideBottom);
        assert!(full.rect.left >= mon.left + 8 && full.rect.right <= mon.right - 8);
    }
}
