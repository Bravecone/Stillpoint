//! Non-destructive vector annotation engine, Undo/Redo stack, interactive
//! hit-testing / handle editing, and guaranteed irreversible opaque redaction.
//!
//! Coordinates are stored in image-local pixels (`[0..width, 0..height]`) so an
//! `AnnotationDocument` works seamlessly in both the live Aperture overlay and
//! the standalone Stillpoint Image Editor window.

pub mod kept;
pub mod raster;

use serde::{Deserialize, Serialize};

pub use kept::{Kept, Span};
pub use raster::{
    enforce_opaque_redactions, flatten_annotations, purge_base_under_opaque_redactions,
};

/// Available tools in the Aperture toolbar and standalone Image Editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolKind {
    Select,
    Arrow,
    Rect,
    Ellipse,
    Line,
    Pen,
    Text,
    Step,
    Highlight,
    Redact,
    Crop,
}

impl ToolKind {
    pub fn shortcut_char(self) -> &'static str {
        match self {
            Self::Select => "V",
            Self::Arrow => "A",
            Self::Rect => "R",
            Self::Ellipse => "E",
            Self::Line => "L",
            Self::Pen => "P",
            Self::Text => "T",
            Self::Step => "N",
            Self::Highlight => "H",
            Self::Redact => "X",
            Self::Crop => "C",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Select => "Select / Move",
            Self::Arrow => "Arrow",
            Self::Rect => "Rectangle",
            Self::Ellipse => "Ellipse",
            Self::Line => "Line",
            Self::Pen => "Freehand Pen",
            Self::Text => "Text",
            Self::Step => "Numbered Step",
            Self::Highlight => "Highlight",
            Self::Redact => "Opaque Redact",
            Self::Crop => "Crop",
        }
    }

    pub fn tooltip(self, show_hints: bool) -> String {
        let base = match self {
            Self::Redact => "Opaque Redact — Irreversible flattened fill",
            _ => self.display_name(),
        };
        if show_hints {
            format!("{base} ({})", self.shortcut_char())
        } else {
            base.to_string()
        }
    }

    pub fn has_contextual_properties(self) -> bool {
        !matches!(self, Self::Select | Self::Crop)
    }
}

/// RGBA color (0..=255 per channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorRgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl ColorRgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        let s = hex.trim().trim_start_matches('#');
        if s.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&s[0..2], 16).ok()?;
        let g = u8::from_str_radix(&s[2..4], 16).ok()?;
        let b = u8::from_str_radix(&s[4..6], 16).ok()?;
        Some(Self::rgb(r, g, b))
    }

    pub fn as_f32_tuple(self) -> (f32, f32, f32, f32) {
        (
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
            self.a as f32 / 255.0,
        )
    }
}

/// Curated high-contrast 5-ink palette matching Stillpoint's Optical Precision identity.
pub const INK_PALETTE: [ColorRgba; 5] = [
    ColorRgba::rgb(0xEF, 0x44, 0x44), // Signal Coral-Red (default)
    ColorRgba::rgb(0x38, 0xBD, 0xF8), // Stillpoint Cyan-Ice (#38BDF8)
    ColorRgba::rgb(0xF5, 0x9E, 0x0B), // Amber Highlight (#F59E0B)
    ColorRgba::rgb(0x22, 0xC5, 0x5E), // Emerald Confirm (#22C55E)
    ColorRgba::rgb(0xF8, 0xFA, 0xFC), // Crisp White (#F8FAFC)
];

/// Opaque redaction swatch options (strictly opaque solid fills).
pub const REDACT_SWATCHES: [ColorRgba; 2] = [
    ColorRgba::rgb(0x09, 0x0D, 0x14), // Deep Obsidian (default)
    ColorRgba::rgb(0xF8, 0xFA, 0xFC), // Pure White (for light forms)
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StrokePreset {
    Small,
    Medium,
    Large,
}

impl StrokePreset {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "S" | "SMALL" => Self::Small,
            "L" | "LARGE" => Self::Large,
            _ => Self::Medium,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Small => "S",
            Self::Medium => "M",
            Self::Large => "L",
        }
    }

    pub fn stroke_px(self, scale: f32) -> f32 {
        let base = match self {
            Self::Small => 2.5,
            Self::Medium => 4.0,
            Self::Large => 6.5,
        };
        (base * scale).max(2.0)
    }

    pub fn highlight_px(self, scale: f32) -> f32 {
        let base = match self {
            Self::Small => 14.0,
            Self::Medium => 22.0,
            Self::Large => 34.0,
        };
        base * scale
    }

    pub fn font_px(self, scale: f32) -> f32 {
        let base = match self {
            Self::Small => 15.0,
            Self::Medium => 20.0,
            Self::Large => 28.0,
        };
        base * scale
    }

    pub fn step_radius_px(self, scale: f32) -> f32 {
        let base = match self {
            Self::Small => 13.0,
            Self::Medium => 17.0,
            Self::Large => 22.0,
        };
        base * scale
    }

    pub fn step_up(self) -> Self {
        match self {
            Self::Small => Self::Medium,
            Self::Medium | Self::Large => Self::Large,
        }
    }

    pub fn step_down(self) -> Self {
        match self {
            Self::Large => Self::Medium,
            Self::Medium | Self::Small => Self::Small,
        }
    }
}

/// Precise contextual size control descriptor for the active tool or selected item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContextualSizeSpec {
    pub label: &'static str,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub value: f32,
    pub unit: &'static str,
}

impl ContextualSizeSpec {
    /// Returns normalized slider fraction in `0.0..=1.0`.
    pub fn fraction(self) -> f32 {
        let span = (self.max - self.min).max(1e-3);
        ((self.value - self.min) / span).clamp(0.0, 1.0)
    }

    /// Maps a normalized slider fraction in `0.0..=1.0` to a snapped size value.
    pub fn value_from_fraction(self, t: f32) -> f32 {
        let raw = self.min + t.clamp(0.0, 1.0) * (self.max - self.min);
        let snapped = (raw / self.step).round() * self.step;
        snapped.clamp(self.min, self.max)
    }

    pub fn format_readout(self) -> String {
        format!("{} {}", self.value.round() as i32, self.unit)
    }
}

/// Precise per-tool sizing state (replaces coarse S/M/L presets across the
/// Editor, Aperture overlay, and Settings while remaining backward-compatible).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ToolSizing {
    pub stroke_px: f32,
    pub highlight_px: f32,
    pub font_px: f32,
    pub step_diameter_px: f32,
    pub blur_radius_px: f32,
}

impl Default for ToolSizing {
    fn default() -> Self {
        Self {
            stroke_px: 4.0,
            highlight_px: 22.0,
            font_px: 20.0,
            step_diameter_px: 34.0,
            blur_radius_px: 10.0,
        }
    }
}

impl ToolSizing {
    pub fn from_config(
        legacy_preset: Option<&str>,
        stroke_px: Option<f32>,
        font_px: Option<f32>,
        highlight_px: Option<f32>,
    ) -> Self {
        let legacy = legacy_preset
            .map(StrokePreset::from_str_lossy)
            .unwrap_or(StrokePreset::Medium);
        Self {
            stroke_px: stroke_px
                .unwrap_or_else(|| legacy.stroke_px(1.0).round())
                .clamp(1.0, 24.0),
            highlight_px: highlight_px
                .unwrap_or_else(|| legacy.highlight_px(1.0))
                .clamp(8.0, 48.0),
            font_px: font_px
                .unwrap_or_else(|| legacy.font_px(1.0))
                .clamp(12.0, 64.0),
            step_diameter_px: (legacy.step_radius_px(1.0) * 2.0).clamp(22.0, 64.0),
            blur_radius_px: 10.0,
        }
    }

    pub fn spec_for_tool(&self, tool: ToolKind, redact_mode: RedactMode) -> Option<ContextualSizeSpec> {
        match tool {
            ToolKind::Arrow
            | ToolKind::Line
            | ToolKind::Rect
            | ToolKind::Ellipse
            | ToolKind::Pen => Some(ContextualSizeSpec {
                label: "Stroke",
                min: 1.0,
                max: 24.0,
                step: 1.0,
                value: self.stroke_px.clamp(1.0, 24.0),
                unit: "px",
            }),
            ToolKind::Highlight => Some(ContextualSizeSpec {
                label: "Marker",
                min: 8.0,
                max: 48.0,
                step: 2.0,
                value: self.highlight_px.clamp(8.0, 48.0),
                unit: "px",
            }),
            ToolKind::Text => Some(ContextualSizeSpec {
                label: "Text",
                min: 12.0,
                max: 64.0,
                step: 2.0,
                value: self.font_px.clamp(12.0, 64.0),
                unit: "px",
            }),
            ToolKind::Step => Some(ContextualSizeSpec {
                label: "Badge",
                min: 22.0,
                max: 64.0,
                step: 2.0,
                value: self.step_diameter_px.clamp(22.0, 64.0),
                unit: "px",
            }),
            ToolKind::Redact if redact_mode == RedactMode::VisualBlur => Some(ContextualSizeSpec {
                label: "Blur",
                min: 4.0,
                max: 20.0,
                step: 1.0,
                value: self.blur_radius_px.clamp(4.0, 20.0),
                unit: "px",
            }),
            _ => None,
        }
    }

    pub fn set_for_tool(&mut self, tool: ToolKind, redact_mode: RedactMode, val: f32) -> f32 {
        match tool {
            ToolKind::Arrow
            | ToolKind::Line
            | ToolKind::Rect
            | ToolKind::Ellipse
            | ToolKind::Pen => {
                self.stroke_px = val.round().clamp(1.0, 24.0);
                self.stroke_px
            }
            ToolKind::Highlight => {
                self.highlight_px = ((val / 2.0).round() * 2.0).clamp(8.0, 48.0);
                self.highlight_px
            }
            ToolKind::Text => {
                self.font_px = ((val / 2.0).round() * 2.0).clamp(12.0, 64.0);
                self.font_px
            }
            ToolKind::Step => {
                self.step_diameter_px = ((val / 2.0).round() * 2.0).clamp(22.0, 64.0);
                self.step_diameter_px
            }
            ToolKind::Redact if redact_mode == RedactMode::VisualBlur => {
                self.blur_radius_px = val.round().clamp(4.0, 20.0);
                self.blur_radius_px
            }
            _ => val,
        }
    }

    pub fn step_for_tool(
        &mut self,
        tool: ToolKind,
        redact_mode: RedactMode,
        delta_steps: i32,
    ) -> Option<f32> {
        let spec = self.spec_for_tool(tool, redact_mode)?;
        let next = (spec.value + spec.step * delta_steps as f32).clamp(spec.min, spec.max);
        Some(self.set_for_tool(tool, redact_mode, next))
    }

    pub fn step_radius_px(&self) -> f32 {
        (self.step_diameter_px * 0.5).clamp(11.0, 32.0)
    }
}

/// Object Z-order operations for overlapping annotations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZOrderAction {
    BringForward,
    SendBackward,
    BringToFront,
    SendToBack,
}

/// Redaction mode: `Opaque` (default) is cryptographically irreversible pixel
/// replacement; `VisualBlur` is explicitly labeled non-secure visual softening.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RedactMode {
    Opaque,
    VisualBlur,
}

impl RedactMode {
    pub fn from_str_lossy(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("blur") {
            Self::VisualBlur
        } else {
            Self::Opaque
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Opaque => "opaque",
            Self::VisualBlur => "blur",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PointF {
    pub x: f32,
    pub y: f32,
}

impl PointF {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn dist(self, other: Self) -> f32 {
        ((self.x - other.x).powi(2) + (self.y - other.y).powi(2)).sqrt()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RectF {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl RectF {
    pub fn normalized(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self {
            left: x0.min(x1),
            top: y0.min(y1),
            right: x0.max(x1),
            bottom: y0.max(y1),
        }
    }

    pub fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }

    pub fn contains(self, p: PointF) -> bool {
        p.x >= self.left && p.x <= self.right && p.y >= self.top && p.y <= self.bottom
    }

    pub fn inflated(self, pad: f32) -> Self {
        Self {
            left: self.left - pad,
            top: self.top - pad,
            right: self.right + pad,
            bottom: self.bottom + pad,
        }
    }

    pub fn translate(self, dx: f32, dy: f32) -> Self {
        Self {
            left: self.left + dx,
            top: self.top + dy,
            right: self.right + dx,
            bottom: self.bottom + dy,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AnnotationShape {
    Arrow {
        start: PointF,
        end: PointF,
    },
    Line {
        start: PointF,
        end: PointF,
    },
    Rect {
        rect: RectF,
        filled: bool,
    },
    Ellipse {
        rect: RectF,
    },
    Pen {
        points: Vec<PointF>,
    },
    Highlight {
        points: Vec<PointF>,
    },
    Text {
        origin: PointF,
        text: String,
        font_px: f32,
        with_pill: bool,
    },
    Step {
        center: PointF,
        number: u32,
        radius_px: f32,
    },
    Redact {
        rect: RectF,
        mode: RedactMode,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotationItem {
    pub id: u64,
    pub color: ColorRgba,
    pub stroke_width: f32,
    pub shape: AnnotationShape,
    /// When a recording shows it; `None` means throughout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<Span>,
}

/// A moment of a recording, and how long the picture lasts that is shown then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moment {
    pub at: i64,
    pub picture: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleKind {
    Start,
    End,
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

impl AnnotationItem {
    pub fn hides(&self) -> bool {
        matches!(self.shape, AnnotationShape::Redact { .. })
    }

    /// Whether this mark is there. One that hides covers every picture it touches in full, or its
    /// first or last picture would show for a moment what is hidden.
    pub fn is_there(&self, m: Moment) -> bool {
        match self.shown {
            None => true,
            Some(s) if self.hides() => s.contains(m.at) || s.touches(m.picture),
            Some(s) => s.contains(m.at),
        }
    }

    /// Approximate bounding box in image-local pixels.
    pub fn bounds(&self) -> RectF {
        match &self.shape {
            AnnotationShape::Arrow { start, end } | AnnotationShape::Line { start, end } => {
                RectF::normalized(start.x, start.y, end.x, end.y)
                    .inflated(self.stroke_width.max(8.0))
            }
            AnnotationShape::Rect { rect, .. }
            | AnnotationShape::Ellipse { rect }
            | AnnotationShape::Redact { rect, .. } => *rect,
            AnnotationShape::Pen { points } | AnnotationShape::Highlight { points } => {
                if points.is_empty() {
                    return RectF::normalized(0.0, 0.0, 0.0, 0.0);
                }
                let mut min_x = f32::MAX;
                let mut min_y = f32::MAX;
                let mut max_x = f32::MIN;
                let mut max_y = f32::MIN;
                for p in points {
                    min_x = min_x.min(p.x);
                    min_y = min_y.min(p.y);
                    max_x = max_x.max(p.x);
                    max_y = max_y.max(p.y);
                }
                RectF::normalized(min_x, min_y, max_x, max_y).inflated(self.stroke_width * 0.6)
            }
            AnnotationShape::Text {
                origin,
                text,
                font_px,
                ..
            } => {
                let lines: Vec<&str> = if text.is_empty() {
                    vec!["Text"]
                } else {
                    text.split('\n').collect()
                };
                let max_chars = lines
                    .iter()
                    .map(|l| l.chars().count())
                    .max()
                    .unwrap_or(4)
                    .max(2);
                let w = (max_chars as f32 * font_px * 0.60 + font_px * 0.8).max(font_px * 2.2);
                let h = (lines.len() as f32 * font_px * 1.32 + font_px * 0.45).max(font_px * 1.4);
                RectF {
                    left: origin.x,
                    top: origin.y,
                    right: origin.x + w,
                    bottom: origin.y + h,
                }
            }
            AnnotationShape::Step {
                center, radius_px, ..
            } => RectF {
                left: center.x - radius_px,
                top: center.y - radius_px,
                right: center.x + radius_px,
                bottom: center.y + radius_px,
            },
        }
    }

    pub fn tool_kind(&self) -> ToolKind {
        match self.shape {
            AnnotationShape::Arrow { .. } => ToolKind::Arrow,
            AnnotationShape::Line { .. } => ToolKind::Line,
            AnnotationShape::Rect { .. } => ToolKind::Rect,
            AnnotationShape::Ellipse { .. } => ToolKind::Ellipse,
            AnnotationShape::Pen { .. } => ToolKind::Pen,
            AnnotationShape::Highlight { .. } => ToolKind::Highlight,
            AnnotationShape::Text { .. } => ToolKind::Text,
            AnnotationShape::Step { .. } => ToolKind::Step,
            AnnotationShape::Redact { .. } => ToolKind::Redact,
        }
    }

    /// Contextual size specification for this specific annotation item.
    pub fn size_spec(&self) -> Option<ContextualSizeSpec> {
        match &self.shape {
            AnnotationShape::Arrow { .. }
            | AnnotationShape::Line { .. }
            | AnnotationShape::Rect { .. }
            | AnnotationShape::Ellipse { .. }
            | AnnotationShape::Pen { .. } => Some(ContextualSizeSpec {
                label: "Stroke",
                min: 1.0,
                max: 24.0,
                step: 1.0,
                value: self.stroke_width.clamp(1.0, 24.0),
                unit: "px",
            }),
            AnnotationShape::Highlight { .. } => Some(ContextualSizeSpec {
                label: "Marker",
                min: 8.0,
                max: 48.0,
                step: 2.0,
                value: self.stroke_width.clamp(8.0, 48.0),
                unit: "px",
            }),
            AnnotationShape::Text { font_px, .. } => Some(ContextualSizeSpec {
                label: "Text",
                min: 12.0,
                max: 64.0,
                step: 2.0,
                value: font_px.clamp(12.0, 64.0),
                unit: "px",
            }),
            AnnotationShape::Step { radius_px, .. } => Some(ContextualSizeSpec {
                label: "Badge",
                min: 22.0,
                max: 64.0,
                step: 2.0,
                value: (*radius_px * 2.0).clamp(22.0, 64.0),
                unit: "px",
            }),
            AnnotationShape::Redact {
                mode: RedactMode::VisualBlur,
                ..
            } => Some(ContextualSizeSpec {
                label: "Blur",
                min: 4.0,
                max: 20.0,
                step: 1.0,
                value: if self.stroke_width >= 4.0 {
                    self.stroke_width.clamp(4.0, 20.0)
                } else {
                    10.0
                },
                unit: "px",
            }),
            AnnotationShape::Redact {
                mode: RedactMode::Opaque,
                ..
            } => None,
        }
    }

    /// Updates this item's contextual numeric size cleanly.
    pub fn set_size_value(&mut self, val: f32) {
        match &mut self.shape {
            AnnotationShape::Arrow { .. }
            | AnnotationShape::Line { .. }
            | AnnotationShape::Rect { .. }
            | AnnotationShape::Ellipse { .. }
            | AnnotationShape::Pen { .. } => {
                self.stroke_width = val.clamp(1.0, 24.0);
            }
            AnnotationShape::Highlight { .. } => {
                self.stroke_width = val.clamp(8.0, 48.0);
            }
            AnnotationShape::Text { font_px, .. } => {
                *font_px = val.clamp(12.0, 96.0);
            }
            AnnotationShape::Step { radius_px, .. } => {
                *radius_px = (val * 0.5).clamp(10.0, 48.0);
            }
            AnnotationShape::Redact {
                mode: RedactMode::VisualBlur,
                ..
            } => {
                self.stroke_width = val.clamp(4.0, 20.0);
            }
            AnnotationShape::Redact {
                mode: RedactMode::Opaque,
                ..
            } => {}
        }
    }

    /// Editable handles shown when this item is selected.
    pub fn handles(&self) -> Vec<(HandleKind, PointF)> {
        match &self.shape {
            AnnotationShape::Arrow { start, end } | AnnotationShape::Line { start, end } => {
                vec![(HandleKind::Start, *start), (HandleKind::End, *end)]
            }
            AnnotationShape::Rect { rect, .. }
            | AnnotationShape::Ellipse { rect }
            | AnnotationShape::Redact { rect, .. } => {
                rect_handle_points(*rect).to_vec()
            }
            AnnotationShape::Pen { .. }
            | AnnotationShape::Highlight { .. }
            | AnnotationShape::Text { .. }
            | AnnotationShape::Step { .. } => {
                let b = self.bounds();
                vec![
                    (HandleKind::TopLeft, PointF::new(b.left, b.top)),
                    (HandleKind::TopRight, PointF::new(b.right, b.top)),
                    (HandleKind::BottomRight, PointF::new(b.right, b.bottom)),
                    (HandleKind::BottomLeft, PointF::new(b.left, b.bottom)),
                ]
            }
        }
    }

    pub fn hit_test_handle(&self, pt: PointF, tolerance: f32) -> Option<HandleKind> {
        for (kind, hp) in self.handles() {
            if hp.dist(pt) <= tolerance {
                return Some(kind);
            }
        }
        None
    }

    pub fn hit_test(&self, pt: PointF, tolerance: f32) -> bool {
        let tol = tolerance.max(self.stroke_width * 0.6 + 4.0);
        match &self.shape {
            AnnotationShape::Arrow { start, end } | AnnotationShape::Line { start, end } => {
                point_to_segment_dist(pt, *start, *end) <= tol
            }
            AnnotationShape::Rect { rect, filled } => {
                if *filled {
                    rect.inflated(tol * 0.4).contains(pt)
                } else {
                    let outer = rect.inflated(tol);
                    let inner = RectF {
                        left: rect.left + tol,
                        top: rect.top + tol,
                        right: rect.right - tol,
                        bottom: rect.bottom - tol,
                    };
                    outer.contains(pt) && !(inner.width() > 0.0 && inner.height() > 0.0 && inner.contains(pt))
                }
            }
            AnnotationShape::Ellipse { rect } => {
                let cx = (rect.left + rect.right) * 0.5;
                let cy = (rect.top + rect.bottom) * 0.5;
                let rx = (rect.width() * 0.5).max(1.0);
                let ry = (rect.height() * 0.5).max(1.0);
                let nx = (pt.x - cx) / rx;
                let ny = (pt.y - cy) / ry;
                let d = (nx * nx + ny * ny).sqrt();
                let band = (tol / rx.min(ry)).clamp(0.08, 0.45);
                (d - 1.0).abs() <= band
            }
            AnnotationShape::Pen { points } | AnnotationShape::Highlight { points } => {
                if points.len() == 1 {
                    return points[0].dist(pt) <= tol;
                }
                points
                    .windows(2)
                    .any(|w| point_to_segment_dist(pt, w[0], w[1]) <= tol)
            }
            AnnotationShape::Text { .. } => self.bounds().inflated(6.0).contains(pt),
            AnnotationShape::Step {
                center, radius_px, ..
            } => center.dist(pt) <= radius_px + 6.0,
            AnnotationShape::Redact { rect, .. } => rect.inflated(4.0).contains(pt),
        }
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        match &mut self.shape {
            AnnotationShape::Arrow { start, end } | AnnotationShape::Line { start, end } => {
                start.x += dx;
                start.y += dy;
                end.x += dx;
                end.y += dy;
            }
            AnnotationShape::Rect { rect, .. }
            | AnnotationShape::Ellipse { rect }
            | AnnotationShape::Redact { rect, .. } => {
                *rect = rect.translate(dx, dy);
            }
            AnnotationShape::Pen { points } | AnnotationShape::Highlight { points } => {
                for p in points {
                    p.x += dx;
                    p.y += dy;
                }
            }
            AnnotationShape::Text { origin, .. } => {
                origin.x += dx;
                origin.y += dy;
            }
            AnnotationShape::Step { center, .. } => {
                center.x += dx;
                center.y += dy;
            }
        }
    }

    pub fn drag_handle(&mut self, handle: HandleKind, to: PointF) {
        let snapshot = self.clone();
        self.drag_handle_from_origin(&snapshot, handle, to, false);
    }

    /// Anchor-stable resize relative to `orig` (captured on mouse-down), preventing
    /// handle-flip jumps when dragging past the opposite edge, supporting Shift
    /// aspect-ratio/45-deg constraints, and scaling Pen, Highlight, Text, and Step
    /// annotations cleanly.
    pub fn drag_handle_from_origin(
        &mut self,
        orig: &AnnotationItem,
        handle: HandleKind,
        to: PointF,
        constrain: bool,
    ) {
        match (&orig.shape, &mut self.shape) {
            (
                AnnotationShape::Arrow {
                    start: os,
                    end: oe,
                },
                AnnotationShape::Arrow { start, end },
            )
            | (
                AnnotationShape::Line {
                    start: os,
                    end: oe,
                },
                AnnotationShape::Line { start, end },
            ) => match handle {
                HandleKind::Start => {
                    *end = *oe;
                    *start = if constrain { snap_45_deg(*oe, to) } else { to };
                }
                HandleKind::End => {
                    *start = *os;
                    *end = if constrain { snap_45_deg(*os, to) } else { to };
                }
                _ => {}
            },
            (
                AnnotationShape::Rect { rect: or, .. },
                AnnotationShape::Rect { rect, .. },
            )
            | (AnnotationShape::Ellipse { rect: or }, AnnotationShape::Ellipse { rect })
            | (
                AnnotationShape::Redact { rect: or, .. },
                AnnotationShape::Redact { rect, .. },
            ) => {
                *rect = resize_rect_from_origin(*or, handle, to, constrain);
            }
            (
                AnnotationShape::Pen { points: orig_pts },
                AnnotationShape::Pen { points },
            )
            | (
                AnnotationShape::Highlight { points: orig_pts },
                AnnotationShape::Highlight { points },
            ) => {
                if orig_pts.is_empty() {
                    return;
                }
                let ob = orig.bounds();
                let nb = resize_rect_from_origin(ob, handle, to, constrain);
                let ow = ob.width().max(2.0);
                let oh = ob.height().max(2.0);
                let nw = nb.width().max(4.0);
                let nh = nb.height().max(4.0);
                *points = orig_pts
                    .iter()
                    .map(|p| {
                        let u = (p.x - ob.left) / ow;
                        let v = (p.y - ob.top) / oh;
                        PointF::new(nb.left + u * nw, nb.top + v * nh)
                    })
                    .collect();
            }
            (
                AnnotationShape::Step {
                    center: oc,
                    radius_px: _,
                    ..
                },
                AnnotationShape::Step {
                    center, radius_px, ..
                },
            ) => {
                *center = *oc;
                let dist = (to.x - oc.x).abs().max((to.y - oc.y).abs());
                *radius_px = dist.clamp(10.0, 48.0);
            }
            (
                AnnotationShape::Text {
                    origin: oo,
                    font_px: ofont,
                    ..
                },
                AnnotationShape::Text {
                    origin, font_px, ..
                },
            ) => {
                let ob = orig.bounds();
                let nb = resize_rect_from_origin(ob, handle, to, false);
                let scale_y = (nb.height() / ob.height().max(8.0)).clamp(0.3, 4.5);
                let new_font = (*ofont * scale_y).clamp(12.0, 96.0);
                *font_px = new_font;
                *origin = match handle {
                    HandleKind::TopLeft => PointF::new(nb.left, nb.top),
                    HandleKind::TopRight => PointF::new(oo.x, nb.top),
                    HandleKind::BottomLeft => PointF::new(nb.left, oo.y),
                    HandleKind::BottomRight => *oo,
                    _ => *oo,
                };
            }
            _ => {}
        }
    }
}

/// The 8 perimeter handles of a rectangle with their image-local positions.
pub fn rect_handle_points(rect: RectF) -> [(HandleKind, PointF); 8] {
    let mx = (rect.left + rect.right) * 0.5;
    let my = (rect.top + rect.bottom) * 0.5;
    [
        (HandleKind::TopLeft, PointF::new(rect.left, rect.top)),
        (HandleKind::Top, PointF::new(mx, rect.top)),
        (HandleKind::TopRight, PointF::new(rect.right, rect.top)),
        (HandleKind::Right, PointF::new(rect.right, my)),
        (HandleKind::BottomRight, PointF::new(rect.right, rect.bottom)),
        (HandleKind::Bottom, PointF::new(mx, rect.bottom)),
        (HandleKind::BottomLeft, PointF::new(rect.left, rect.bottom)),
        (HandleKind::Left, PointF::new(rect.left, my)),
    ]
}

/// Hit-tests a rectangle's corners and full edges (not just the midpoint handles).
/// The grab zone reaches `tol` outside the rect but at most a quarter of its size
/// inside, so even a tiny rect keeps a draggable interior and distinct edges.
pub fn hit_test_rect_perimeter(rect: RectF, pt: PointF, tol: f32) -> Option<HandleKind> {
    // -1 = near the low side, 1 = near the high side, 0 = neither.
    let side = |v: f32, lo: f32, hi: f32, tol: f32| -> i32 {
        let inner = tol.min((hi - lo) * 0.25);
        if v >= lo - tol && v <= lo + inner {
            -1
        } else if v >= hi - inner && v <= hi + tol {
            1
        } else {
            0
        }
    };
    // Corners get a slightly more generous zone than edges.
    let corner_tol = tol * 4.0 / 3.0;
    match (
        side(pt.x, rect.left, rect.right, corner_tol),
        side(pt.y, rect.top, rect.bottom, corner_tol),
    ) {
        (-1, -1) => return Some(HandleKind::TopLeft),
        (1, -1) => return Some(HandleKind::TopRight),
        (1, 1) => return Some(HandleKind::BottomRight),
        (-1, 1) => return Some(HandleKind::BottomLeft),
        _ => {}
    }
    if pt.x >= rect.left && pt.x <= rect.right {
        match side(pt.y, rect.top, rect.bottom, tol) {
            -1 => return Some(HandleKind::Top),
            1 => return Some(HandleKind::Bottom),
            _ => {}
        }
    }
    if pt.y >= rect.top && pt.y <= rect.bottom {
        match side(pt.x, rect.left, rect.right, tol) {
            -1 => return Some(HandleKind::Left),
            1 => return Some(HandleKind::Right),
            _ => {}
        }
    }
    None
}

pub fn resize_rect_from_origin(orig: RectF, handle: HandleKind, to: PointF, constrain: bool) -> RectF {
    let (mut l, mut t, mut r, mut b) = (orig.left, orig.top, orig.right, orig.bottom);
    let aspect = (orig.width().max(1.0)) / (orig.height().max(1.0));
    match handle {
        HandleKind::TopLeft => {
            if constrain {
                let dx = r - to.x;
                let dy = b - to.y;
                let s = dx.abs().max(dy.abs() * aspect);
                l = r - s.copysign(dx);
                t = b - (s / aspect).copysign(dy);
            } else {
                l = to.x;
                t = to.y;
            }
        }
        HandleKind::Top => t = to.y,
        HandleKind::TopRight => {
            if constrain {
                let dx = to.x - l;
                let dy = b - to.y;
                let s = dx.abs().max(dy.abs() * aspect);
                r = l + s.copysign(dx);
                t = b - (s / aspect).copysign(dy);
            } else {
                r = to.x;
                t = to.y;
            }
        }
        HandleKind::Right => r = to.x,
        HandleKind::BottomRight => {
            if constrain {
                let dx = to.x - l;
                let dy = to.y - t;
                let s = dx.abs().max(dy.abs() * aspect);
                r = l + s.copysign(dx);
                b = t + (s / aspect).copysign(dy);
            } else {
                r = to.x;
                b = to.y;
            }
        }
        HandleKind::Bottom => b = to.y,
        HandleKind::BottomLeft => {
            if constrain {
                let dx = r - to.x;
                let dy = to.y - t;
                let s = dx.abs().max(dy.abs() * aspect);
                l = r - s.copysign(dx);
                b = t + (s / aspect).copysign(dy);
            } else {
                l = to.x;
                b = to.y;
            }
        }
        HandleKind::Left => l = to.x,
        _ => {}
    }
    RectF::normalized(l, t, r, b)
}

pub fn point_to_segment_dist(p: PointF, a: PointF, b: PointF) -> f32 {
    let vx = b.x - a.x;
    let vy = b.y - a.y;
    let wx = p.x - a.x;
    let wy = p.y - a.y;
    let len_sq = vx * vx + vy * vy;
    if len_sq <= 1e-6 {
        return p.dist(a);
    }
    let t = ((wx * vx + wy * vy) / len_sq).clamp(0.0, 1.0);
    let proj = PointF::new(a.x + t * vx, a.y + t * vy);
    p.dist(proj)
}

/// Snaps an endpoint to the nearest 45-degree angle when Shift is held.
pub fn snap_45_deg(origin: PointF, target: PointF) -> PointF {
    let dx = target.x - origin.x;
    let dy = target.y - origin.y;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < 1.0 {
        return target;
    }
    let angle = dy.atan2(dx);
    let step = std::f32::consts::FRAC_PI_4;
    let snapped = (angle / step).round() * step;
    PointF::new(origin.x + dist * snapped.cos(), origin.y + dist * snapped.sin())
}

/// Everything that Undo brings back.
#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    items: Vec<AnnotationItem>,
    kept: Option<Kept>,
    frame: Option<RectF>,
}

/// Non-destructive annotation document with bounded Undo/Redo history.
#[derive(Debug, Clone)]
pub struct AnnotationDocument {
    items: Vec<AnnotationItem>,
    /// Only for a recording: the parts that are kept.
    kept: Option<Kept>,
    /// Only for a recording: its crop, in pixels of the full picture, applied on export. The
    /// crop of a still picture cuts the picture itself and is kept by the editor.
    frame: Option<RectF>,
    selected_id: Option<u64>,
    next_id: u64,
    next_step_number: u32,
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
    /// Bumped by every new edit (never by undo/redo); see [`Self::edit_serial`].
    edit_serial: u64,
    /// Only for a recording: the moment looked at. Marks that are not there then cannot be hit.
    moment: Option<Moment>,
}

impl Default for AnnotationDocument {
    fn default() -> Self {
        Self::new()
    }
}

impl AnnotationDocument {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            kept: None,
            frame: None,
            selected_id: None,
            next_id: 1,
            next_step_number: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            edit_serial: 0,
            moment: None,
        }
    }

    /// The document of a recording of this length, in 100 ns.
    pub fn for_recording(length: i64) -> Self {
        Self { kept: Some(Kept::all(length)), ..Self::new() }
    }

    pub fn kept(&self) -> Option<&Kept> {
        self.kept.as_ref()
    }

    pub fn frame(&self) -> Option<RectF> {
        self.frame
    }

    /// Changes the kept parts as one step of Undo. False if nothing changed.
    pub fn change_kept(&mut self, change: impl FnOnce(&mut Kept) -> bool) -> bool {
        let Some(mut kept) = self.kept.clone() else { return false };
        if !change(&mut kept) {
            return false;
        }
        self.push_undo_snapshot();
        self.kept = Some(kept);
        true
    }

    /// Sets or removes the crop of a recording as one step of Undo.
    pub fn set_frame(&mut self, frame: Option<RectF>) -> bool {
        if self.kept.is_none() || self.frame == frame {
            return false;
        }
        self.push_undo_snapshot();
        self.frame = frame;
        true
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot { items: self.items.clone(), kept: self.kept.clone(), frame: self.frame }
    }

    /// Puts a snapshot in place and hands back what was there.
    fn swap(&mut self, to: Snapshot) -> Snapshot {
        let now = self.snapshot();
        (self.items, self.kept, self.frame) = (to.items, to.kept, to.frame);
        if self.selected_id.is_some_and(|sel| !self.items.iter().any(|i| i.id == sel)) {
            self.selected_id = None;
        }
        self.recompute_next_step();
        now
    }

    /// Changes whenever a new edit is recorded, but not on undo/redo. Lets the editor tell
    /// whether redo steps kept outside this document are still valid.
    pub fn edit_serial(&self) -> u64 {
        self.edit_serial
    }

    pub fn items(&self) -> &[AnnotationItem] {
        &self.items
    }

    /// Tells which moment of the recording is on the screen.
    pub fn look_at(&mut self, moment: Option<Moment>) {
        self.moment = moment;
    }

    pub fn is_there(&self, item: &AnnotationItem) -> bool {
        self.moment.is_none_or(|m| item.is_there(m))
    }

    /// The marks that are there at the moment looked at, from the back to the front.
    pub fn visible(&self) -> impl DoubleEndedIterator<Item = &AnnotationItem> {
        self.items.iter().filter(|i| self.is_there(i))
    }

    /// The same marks as a document of their own, without a history.
    pub fn of_moment(&self, moment: Option<Moment>) -> Self {
        let items = self.items.iter().filter(|i| moment.is_none_or(|m| i.is_there(m))).cloned().collect();
        Self { items, ..Self::new() }
    }

    /// Changes when the selected mark is shown, as one step of Undo. Never less than a flicker,
    /// and never outside the recording.
    pub fn set_selected_shown(&mut self, shown: Option<Span>, push_undo: bool) -> bool {
        let Some(length) = self.kept.as_ref().map(Kept::source_length) else { return false };
        let shown = shown.map(|s| {
            let from = s.from.clamp(0, (length - kept::SHORTEST).max(0));
            Span { from, to: s.to.clamp((from + kept::SHORTEST).min(length), length) }
        });
        let shown = shown.filter(|s| s.length() < length);
        if self.selected_item().is_none_or(|i| i.shown == shown) {
            return false;
        }
        if push_undo {
            self.push_undo_snapshot();
        }
        if let Some(i) = self.selected_item_mut() {
            i.shown = shown;
        }
        true
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn selected_id(&self) -> Option<u64> {
        self.selected_id
    }

    pub fn selected_item(&self) -> Option<&AnnotationItem> {
        let id = self.selected_id?;
        self.items.iter().find(|it| it.id == id)
    }

    pub fn selected_item_mut(&mut self) -> Option<&mut AnnotationItem> {
        let id = self.selected_id?;
        self.items.iter_mut().find(|it| it.id == id)
    }

    pub fn select(&mut self, id: Option<u64>) {
        self.selected_id = id;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn next_step_number(&self) -> u32 {
        self.next_step_number
    }

    /// Saves a snapshot before beginning a multi-step drag/edit mutation.
    pub fn push_undo_snapshot(&mut self) {
        self.undo_stack.push(self.snapshot());
        if self.undo_stack.len() > 80 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
        self.edit_serial += 1;
    }

    pub fn add_item(&mut self, color: ColorRgba, stroke_width: f32, shape: AnnotationShape) -> u64 {
        self.push_undo_snapshot();
        let id = self.next_id;
        self.next_id += 1;
        if let AnnotationShape::Step { number, .. } = shape {
            self.next_step_number = self.next_step_number.max(number + 1);
        }
        self.items.push(AnnotationItem {
            id,
            color,
            stroke_width,
            shape,
            shown: None,
        });
        self.selected_id = Some(id);
        id
    }

    pub fn add_step(&mut self, center: PointF, color: ColorRgba, radius_px: f32) -> u64 {
        let num = self.next_step_number;
        self.next_step_number += 1;
        self.add_item(
            color,
            2.5,
            AnnotationShape::Step {
                center,
                number: num,
                radius_px,
            },
        )
    }

    pub fn delete_selected(&mut self) -> bool {
        let Some(id) = self.selected_id else {
            return false;
        };
        if let Some(pos) = self.items.iter().position(|it| it.id == id) {
            self.push_undo_snapshot();
            self.items.remove(pos);
            self.selected_id = None;
            self.recompute_next_step();
            return true;
        }
        false
    }

    pub fn duplicate_selected(&mut self, offset_px: f32) -> Option<u64> {
        let cloned = self.selected_item()?.clone();
        self.push_undo_snapshot();
        let id = self.next_id;
        self.next_id += 1;
        let mut copy = cloned;
        copy.id = id;
        copy.translate(offset_px, offset_px);
        if let AnnotationShape::Step { ref mut number, .. } = copy.shape {
            *number = self.next_step_number;
            self.next_step_number += 1;
        }
        self.items.push(copy);
        self.selected_id = Some(id);
        Some(id)
    }

    pub fn set_selected_color(&mut self, color: ColorRgba) -> bool {
        // Re-picking the current color is not an edit.
        if self.selected_item().is_none_or(|it| it.color == color) {
            return false;
        }
        self.push_undo_snapshot();
        if let Some(it) = self.selected_item_mut() {
            it.color = color;
            return true;
        }
        false
    }

    pub fn set_selected_preset(&mut self, preset: StrokePreset, scale: f32) -> bool {
        if self.selected_id.is_none() {
            return false;
        }
        self.push_undo_snapshot();
        if let Some(it) = self.selected_item_mut() {
            match &mut it.shape {
                AnnotationShape::Highlight { .. } => {
                    it.stroke_width = preset.highlight_px(scale);
                }
                AnnotationShape::Text { font_px, .. } => {
                    *font_px = preset.font_px(scale);
                }
                AnnotationShape::Step { radius_px, .. } => {
                    *radius_px = preset.step_radius_px(scale);
                }
                _ => {
                    it.stroke_width = preset.stroke_px(scale);
                }
            }
            return true;
        }
        false
    }

    pub fn set_selected_redact_mode(&mut self, mode: RedactMode) -> bool {
        let is_redact = matches!(
            self.selected_item().map(|i| &i.shape),
            Some(AnnotationShape::Redact { mode: m, .. }) if *m != mode
        );
        if !is_redact {
            return false;
        }
        self.push_undo_snapshot();
        if let Some(it) = self.selected_item_mut() {
            if let AnnotationShape::Redact { mode: ref mut m, .. } = it.shape {
                *m = mode;
                return true;
            }
        }
        false
    }

    /// Translates all items when the user resizes the selection rect's top/left edge.
    pub fn shift_all(&mut self, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        for item in &mut self.items {
            item.translate(dx, dy);
        }
    }

    /// Drops Undo/Redo history (used when the image itself changes and older snapshots
    /// would refer to a different coordinate space).
    pub fn clear_history(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    pub fn clear_redo(&mut self) {
        self.redo_stack.clear();
    }

    /// Removes a text item that ended up blank. Snapshots that only recorded its blank
    /// state are dropped too, so an abandoned text box leaves no empty Undo steps.
    /// Returns true if nothing about the item remains undoable (it was newly placed).
    pub fn discard_blank_text(&mut self, id: u64) -> bool {
        self.items.retain(|it| it.id != id);
        if self.selected_id == Some(id) {
            self.selected_id = None;
        }
        self.recompute_next_step();
        let blank = |it: &AnnotationItem| {
            matches!(&it.shape, AnnotationShape::Text { text, .. } if text.trim().is_empty())
        };
        while self.undo_stack.last().is_some_and(|snap| {
            snap.items.iter().all(|it| it.id != id || blank(it))
                && snap.items.iter().filter(|it| it.id != id).eq(self.items.iter())
                && (&snap.kept, snap.frame) == (&self.kept, self.frame)
        }) {
            self.undo_stack.pop();
        }
        !self
            .undo_stack
            .last()
            .is_some_and(|snap| snap.items.iter().any(|it| it.id == id))
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else { return false };
        let now = self.swap(prev);
        self.redo_stack.push(now);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else { return false };
        let now = self.swap(next);
        self.undo_stack.push(now);
        true
    }

    pub fn set_selected_size_value(&mut self, val: f32, push_undo: bool) -> bool {
        if self.selected_id.is_none() {
            return false;
        }
        if push_undo {
            self.push_undo_snapshot();
        }
        if let Some(it) = self.selected_item_mut() {
            it.set_size_value(val);
            return true;
        }
        false
    }

    /// Returns `(0-based z-index, total items)` for the currently selected annotation.
    pub fn selected_z_position(&self) -> Option<(usize, usize)> {
        let id = self.selected_id?;
        let idx = self.items.iter().position(|it| it.id == id)?;
        Some((idx, self.items.len()))
    }

    /// Reorders the currently selected annotation in Z-order with full Undo/Redo support.
    pub fn reorder_selected(&mut self, action: ZOrderAction) -> bool {
        let Some(id) = self.selected_id else {
            return false;
        };
        let Some(idx) = self.items.iter().position(|it| it.id == id) else {
            return false;
        };
        let last = self.items.len().saturating_sub(1);
        let target_idx = match action {
            ZOrderAction::BringForward => (idx + 1).min(last),
            ZOrderAction::SendBackward => idx.saturating_sub(1),
            ZOrderAction::BringToFront => last,
            ZOrderAction::SendToBack => 0,
        };
        if target_idx == idx {
            return false;
        }
        self.push_undo_snapshot();
        let item = self.items.remove(idx);
        self.items.insert(target_idx, item);
        true
    }

    /// Cycles selection across annotations (e.g., `Tab` / `Shift+Tab` in Select mode).
    pub fn cycle_selection(&mut self, forward: bool) -> Option<u64> {
        if self.items.is_empty() {
            self.selected_id = None;
            return None;
        }
        let next_idx = match self
            .selected_id
            .and_then(|id| self.items.iter().position(|it| it.id == id))
        {
            Some(i) => {
                if forward {
                    (i + 1) % self.items.len()
                } else {
                    (i + self.items.len() - 1) % self.items.len()
                }
            }
            None => {
                if forward {
                    self.items.len() - 1
                } else {
                    0
                }
            }
        };
        let id = self.items[next_idx].id;
        self.selected_id = Some(id);
        Some(id)
    }

    /// Topmost hit test (reverse Z-order).
    pub fn hit_test_topmost(&self, pt: PointF, tolerance: f32) -> Option<u64> {
        self.visible()
            .rev()
            .find(|it| it.hit_test(pt, tolerance))
            .map(|it| it.id)
    }

    /// Predictable selection hit-test: checks strict geometry in reverse Z-order first,
    /// then falls back to the currently selected item's interior bounding box so moving
    /// an already-selected unfilled shape or stroke works effortlessly from anywhere inside.
    pub fn hit_test_predictable(&self, pt: PointF, tolerance: f32) -> Option<u64> {
        if let Some(id) = self.hit_test_topmost(pt, tolerance) {
            return Some(id);
        }
        if let Some(sel) = self.selected_item().filter(|i| self.is_there(i)) {
            if sel.bounds().inflated(tolerance * 0.5).contains(pt) {
                return Some(sel.id);
            }
        }
        None
    }

    pub fn clear(&mut self) {
        if !self.items.is_empty() {
            self.push_undo_snapshot();
            self.items.clear();
            self.selected_id = None;
            self.next_step_number = 1;
        }
    }

    fn recompute_next_step(&mut self) {
        let max_num = self
            .items
            .iter()
            .filter_map(|i| match i.shape {
                AnnotationShape::Step { number, .. } => Some(number),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        self.next_step_number = max_num + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_crop_and_cuts_share_one_history() {
        let mut d = AnnotationDocument::for_recording(100_000_000);
        d.add_step(PointF { x: 9.0, y: 9.0 }, INK_PALETTE[0], 12.0);
        assert!(d.change_kept(|k| k.cut(0, 20_000_000)));
        let frame = Some(RectF::normalized(0.0, 0.0, 64.0, 32.0));
        assert!(d.set_frame(frame) && !d.set_frame(frame), "the same crop again is no step");
        assert!(!d.change_kept(|k| k.cut(0, 20_000_000)), "nor is the same cut");
        let state = |d: &AnnotationDocument| (d.len(), d.kept().unwrap().length(), d.frame().is_some());
        let steps = [(1, 80_000_000, true), (1, 80_000_000, false), (1, 100_000_000, false), (0, 100_000_000, false)];
        assert_eq!(state(&d), steps[0]);
        for s in &steps[1..] {
            assert!(d.undo());
            assert_eq!(state(&d), *s);
        }
        assert!(!d.undo());
        for s in steps[..3].iter().rev() {
            assert!(d.redo());
            assert_eq!(state(&d), *s);
        }
        assert!(!d.redo());
    }

    #[test]
    fn marks_are_there_in_their_time() {
        const S: i64 = 10_000_000;
        let mut d = AnnotationDocument::for_recording(10 * S);
        let rect = RectF::normalized(0.0, 0.0, 50.0, 50.0);
        let mark = d.add_item(INK_PALETTE[0], 2.0, AnnotationShape::Rect { rect, filled: true });
        let time = |from: i64, to: i64| Some(Span { from: from * S, to: to * S });
        assert!(d.set_selected_shown(time(2, 5), true) && !d.set_selected_shown(time(2, 5), true));
        let hide = d.add_item(INK_PALETTE[0], 1.0, AnnotationShape::Redact { rect, mode: RedactMode::Opaque });
        assert!(d.set_selected_shown(time(2, 5), false));
        // One long picture from 1 to 6.
        let long = |at: i64| Moment { at: at * S, picture: Span { from: S, to: 6 * S } };
        let ids = |d: &AnnotationDocument| d.visible().map(|i| i.id).collect::<Vec<_>>();
        assert_eq!(ids(&d), [mark, hide], "no moment: everything");
        for (at, there) in [(1, vec![hide]), (2, vec![mark, hide]), (4, vec![mark, hide]), (5, vec![hide])] {
            d.look_at(Some(long(at)));
            assert_eq!(ids(&d), there, "at {at}: hidden in the whole picture, the mark only in time");
            assert_eq!(ids(&d.of_moment(Some(long(at)))), there);
        }
        // The picture before and the one after are not touched.
        for (at, from, to) in [(1, 0, 2), (5, 5, 7)] {
            d.look_at(Some(Moment { at: at * S, picture: Span { from: from * S, to: to * S } }));
            assert!(ids(&d).is_empty() && d.hit_test_predictable(PointF::new(9.0, 9.0), 4.0).is_none());
        }
        // Always inside the recording, and never nothing.
        assert!(d.set_selected_shown(time(-3, 99), true));
        assert_eq!(d.selected_item().unwrap().shown, None);
        assert!(d.set_selected_shown(time(12, 12), true));
        assert_eq!(d.selected_item().unwrap().shown, Some(Span { from: 10 * S - kept::SHORTEST, to: 10 * S }));
        assert!(d.undo() && d.undo() && d.selected_item().unwrap().shown == time(2, 5));
        assert!(!AnnotationDocument::new().set_selected_shown(time(0, 1), true), "a picture has no time");
    }

    #[test]
    fn a_picture_has_no_kept_parts() {
        let mut d = AnnotationDocument::new();
        assert!(!d.change_kept(|k| k.cut(0, 1)) && !d.set_frame(Some(RectF::normalized(0.0, 0.0, 9.0, 9.0))) && !d.can_undo());
    }
}
