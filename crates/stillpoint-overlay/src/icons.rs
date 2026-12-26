//! Icon set: every glyph is path data on one 24 x 24 grid (ink kept within 2.5..21.5),
//! drawn by Direct2D at any DPI. One stroke weight, round caps and joins, and a soft
//! fill on closed shapes. No bitmaps, icon fonts, or SVG runtime.

use stillpoint_annotate::ToolKind;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL, D2D1_SWEEP_DIRECTION_CLOCKWISE,
    D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1PathGeometry1, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows_numerics::Vector2;

use crate::d2d_draw::IconKind;

const GRID: f32 = 24.0;
/// Share of the button's shorter side taken by the 24-unit grid (24 DIP in a 36 DIP button).
const GRID_SHARE: f32 = 2.0 / 3.0;
const STROKE: f32 = 1.75;
const SOFT_FILL_OPACITY: f32 = 0.22;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ink {
    /// Outline in the button's foreground color.
    Line,
    /// Outline in the accent color.
    Accent,
    /// Outline plus a translucent fill of the same color.
    Soft,
    /// Solid fill.
    Solid,
    /// Solid fill in the accent color.
    Dot,
    /// Translucent fill, no outline.
    Tint,
}
use Ink::{Accent, Dot, Line, Soft, Solid, Tint};

type Layers = &'static [(Ink, &'static str)];

fn layers(icon: IconKind) -> Layers {
    match icon {
        IconKind::Tool(ToolKind::Select) => {
            &[(Soft, "M6 3.5 L6 18.6 L10 14.9 L12.7 20.5 L15.2 19.3 L12.6 13.9 L18 13.5 Z")]
        }
        IconKind::Tool(ToolKind::Crop) => &[
            (Tint, "M7 7 H17 V17 H7 Z"),
            (Line, "M7 2.5 V17 H21.5"),
            (Line, "M2.5 7 H17 V21.5"),
        ],
        IconKind::Tool(ToolKind::Arrow) => {
            &[(Line, "M4.5 19.5 L19 5"), (Line, "M10 5 H19 V14")]
        }
        IconKind::Tool(ToolKind::Rect) => &[(
            Soft,
            "M5.5 5 H18.5 A2 2 0 0 1 20.5 7 V17 A2 2 0 0 1 18.5 19 H5.5 A2 2 0 0 1 3.5 17 V7 A2 2 0 0 1 5.5 5 Z",
        )],
        IconKind::Tool(ToolKind::Ellipse) => {
            &[(Soft, "M3 12 A9 7 0 0 1 21 12 A9 7 0 0 1 3 12 Z")]
        }
        // End nodes keep Line apart from Arrow at a glance.
        IconKind::Tool(ToolKind::Line) => &[
            (Line, "M7 17 L17 7"),
            (Soft, "M3.1 18.9 A2 2 0 0 1 7.1 18.9 A2 2 0 0 1 3.1 18.9 Z"),
            (Soft, "M16.9 5.1 A2 2 0 0 1 20.9 5.1 A2 2 0 0 1 16.9 5.1 Z"),
        ],
        IconKind::Tool(ToolKind::Pen) => &[
            (Soft, "M4 20 L5.2 15.2 L15.9 4.5 A1.9 1.9 0 0 1 18.6 4.5 L19.5 5.4 A1.9 1.9 0 0 1 19.5 8.1 L8.8 18.8 Z"),
            (Line, "M13.6 6.8 L17.2 10.4"),
        ],
        IconKind::Tool(ToolKind::Text) => &[
            (Line, "M5 7.5 V4.5 H19 V7.5"),
            (Line, "M12 4.5 V19.5"),
            (Line, "M9 19.5 H15"),
        ],
        IconKind::Tool(ToolKind::Step) => &[
            (Soft, "M3 12 A9 9 0 0 1 21 12 A9 9 0 0 1 3 12 Z"),
            (Line, "M9.9 9.3 L12.5 7.6 V16.4"),
        ],
        IconKind::Tool(ToolKind::Highlight) => &[
            (Soft, "M8 11.6 L15 4 L20 8.6 L13 16.2 H9.6 L8 14.7 Z"),
            (Line, "M8 14.7 L5.4 17 H9.6"),
            (Accent, "M3.5 20.7 H20.5"),
        ],
        // A line of text with the middle blacked out.
        IconKind::Tool(ToolKind::Redact) | IconKind::ShieldOpaque => &[
            (Line, "M4 5 H20"),
            (Solid, "M4 8.5 H20 A1 1 0 0 1 21 9.5 V14.5 A1 1 0 0 1 20 15.5 H4 A1 1 0 0 1 3 14.5 V9.5 A1 1 0 0 1 4 8.5 Z"),
            (Line, "M4 19 H13"),
        ],
        // Pixelation blocks.
        IconKind::BlurVisual => &[
            (Solid, "M4 4 H9.3 V9.3 H4 Z M14.7 4 H20 V9.3 H14.7 Z M9.3 9.3 H14.7 V14.7 H9.3 Z M4 14.7 H9.3 V20 H4 Z M14.7 14.7 H20 V20 H14.7 Z"),
            (Tint, "M4 4 H20 V20 H4 Z"),
        ],
        IconKind::More => &[(
            Solid,
            "M3.6 12 A1.7 1.7 0 0 1 7 12 A1.7 1.7 0 0 1 3.6 12 Z M10.3 12 A1.7 1.7 0 0 1 13.7 12 A1.7 1.7 0 0 1 10.3 12 Z M17 12 A1.7 1.7 0 0 1 20.4 12 A1.7 1.7 0 0 1 17 12 Z",
        )],
        IconKind::Undo => &[
            (Line, "M8.5 4.5 L4 9 L8.5 13.5"),
            (Line, "M4 9 H14.5 A5.25 5.25 0 0 1 14.5 19.5 H10.5"),
        ],
        IconKind::Redo => &[
            (Line, "M15.5 4.5 L20 9 L15.5 13.5"),
            (Line, "M20 9 H9.5 A5.25 5.25 0 0 0 9.5 19.5 H13.5"),
        ],
        IconKind::Editor => &[
            (Line, "M11 4.5 H6 A2 2 0 0 0 4 6.5 V18 A2 2 0 0 0 6 20 H17.5 A2 2 0 0 0 19.5 18 V13"),
            (Soft, "M9.5 14.5 L10.3 11.4 L17.7 4 A1.6 1.6 0 0 1 20 6.3 L12.6 13.7 Z"),
        ],
        IconKind::Save => &[
            (Soft, "M5.5 3.5 H16 L20.5 8 V18.5 A2 2 0 0 1 18.5 20.5 H5.5 A2 2 0 0 1 3.5 18.5 V5.5 A2 2 0 0 1 5.5 3.5 Z"),
            (Line, "M8 3.5 V8 H14.5 V3.5"),
            (Line, "M7.5 20.5 V13.5 H16.5 V20.5"),
        ],
        IconKind::Open => &[(
            Soft,
            "M3 18 V6.5 A2 2 0 0 1 5 4.5 H9 L11.5 7.5 H19 A2 2 0 0 1 21 9.5 V17.5 A2 2 0 0 1 19 19.5 H5 A2 2 0 0 1 3 17.5 Z",
        )],
        IconKind::Copy => &[
            (Soft, "M10.5 8.5 H18.5 A2 2 0 0 1 20.5 10.5 V18.5 A2 2 0 0 1 18.5 20.5 H10.5 A2 2 0 0 1 8.5 18.5 V10.5 A2 2 0 0 1 10.5 8.5 Z"),
            (Line, "M5.5 15.5 A2 2 0 0 1 3.5 13.5 V5.5 A2 2 0 0 1 5.5 3.5 H13.5 A2 2 0 0 1 15.5 5.5"),
        ],
        IconKind::Paste => &[
            (Soft, "M8 5 H6.5 A2 2 0 0 0 4.5 7 V18.5 A2 2 0 0 0 6.5 20.5 H17.5 A2 2 0 0 0 19.5 18.5 V7 A2 2 0 0 0 17.5 5 H16"),
            (Line, "M9 3.5 H15 V7 H9 Z"),
            (Line, "M8.5 12 H15.5 M8.5 16 H13"),
        ],
        IconKind::Cancel => &[(Line, "M6 6 L18 18 M18 6 L6 18")],
        IconKind::Delete => &[
            (Line, "M4 6.5 H20"),
            (Line, "M9 6.5 V4.5 A1 1 0 0 1 10 3.5 H14 A1 1 0 0 1 15 4.5 V6.5"),
            (Soft, "M6 6.5 L6.9 18.7 A2 2 0 0 0 8.9 20.5 H15.1 A2 2 0 0 0 17.1 18.7 L18 6.5"),
            (Line, "M10 10.5 V16.5 M14 10.5 V16.5"),
        ],
        IconKind::Grip => &[(
            Solid,
            "M7.5 6 A1.5 1.5 0 0 1 10.5 6 A1.5 1.5 0 0 1 7.5 6 Z M13.5 6 A1.5 1.5 0 0 1 16.5 6 A1.5 1.5 0 0 1 13.5 6 Z M7.5 12 A1.5 1.5 0 0 1 10.5 12 A1.5 1.5 0 0 1 7.5 12 Z M13.5 12 A1.5 1.5 0 0 1 16.5 12 A1.5 1.5 0 0 1 13.5 12 Z M7.5 18 A1.5 1.5 0 0 1 10.5 18 A1.5 1.5 0 0 1 7.5 18 Z M13.5 18 A1.5 1.5 0 0 1 16.5 18 A1.5 1.5 0 0 1 13.5 18 Z",
        )],
        IconKind::ZoomIn => &[(Line, "M12 5 V19 M5 12 H19")],
        IconKind::ZoomOut => &[(Line, "M5 12 H19")],
        IconKind::ZoomFit => &[(
            Line,
            "M4 9 V6 A2 2 0 0 1 6 4 H9 M15 4 H18 A2 2 0 0 1 20 6 V9 M20 15 V18 A2 2 0 0 1 18 20 H15 M9 20 H6 A2 2 0 0 1 4 18 V15",
        )],
        // One step: arrow and layer. All the way: the arrow meets a stop bar.
        IconKind::BringForward => &[
            (Soft, "M12 12.5 L20.5 16.7 L12 21 L3.5 16.7 Z"),
            (Line, "M12 9.5 V3 M8.7 6.3 L12 3 L15.3 6.3"),
        ],
        IconKind::BringToFront => &[
            (Soft, "M12 13 L20.5 17 L12 21 L3.5 17 Z"),
            (Line, "M12 11 V6 M8.7 9.3 L12 6 L15.3 9.3"),
            (Line, "M6.5 3 H17.5"),
        ],
        IconKind::SendBackward => &[
            (Soft, "M12 3 L20.5 7.3 L12 11.5 L3.5 7.3 Z"),
            (Line, "M12 14.5 V21 M8.7 17.7 L12 21 L15.3 17.7"),
        ],
        IconKind::SendToBack => &[
            (Soft, "M12 3 L20.5 7 L12 11 L3.5 7 Z"),
            (Line, "M12 13 V18 M8.7 14.7 L12 18 L15.3 14.7"),
            (Line, "M6.5 21 H17.5"),
        ],
        IconKind::ChevronDown => &[(Line, "M6 9.5 L12 15.5 L18 9.5")],
        IconKind::ChevronUp => &[(Line, "M6 14.5 L12 8.5 L18 14.5")],
        // A box that is filled, and a word on a plate.
        IconKind::FilledBox => &[
            (Solid, "M8 8 H16 V16 H8 Z"),
            (Line, "M5.5 4.5 H18.5 A1.5 1.5 0 0 1 20 6 V18 A1.5 1.5 0 0 1 18.5 19.5 H5.5 A1.5 1.5 0 0 1 4 18 V6 A1.5 1.5 0 0 1 5.5 4.5 Z"),
        ],
        IconKind::TextPlate => &[
            (Soft, "M5 5 H19 A2 2 0 0 1 21 7 V17 A2 2 0 0 1 19 19 H5 A2 2 0 0 1 3 17 V7 A2 2 0 0 1 5 5 Z"),
            (Line, "M8.5 10 V8.5 H15.5 V10 M12 8.5 V15.5"),
        ],
        // Four corners around a still point: the mark of the app.
        IconKind::Mark => &[
            (Line, "M4 9 V4 H9 M15 4 H20 V9 M20 15 V20 H15 M9 20 H4 V15"),
            (Dot, "M8.8 12 A3.2 3.2 0 0 1 15.2 12 A3.2 3.2 0 0 1 8.8 12 Z"),
        ],
        IconKind::Camera => &[
            (Soft, "M3.5 8.5 A2 2 0 0 1 5.5 6.5 H8 L9.5 4 H14.5 L16 6.5 H18.5 A2 2 0 0 1 20.5 8.5 V17.5 A2 2 0 0 1 18.5 19.5 H5.5 A2 2 0 0 1 3.5 17.5 Z"),
            (Line, "M8.6 12.8 A3.4 3.4 0 0 1 15.4 12.8 A3.4 3.4 0 0 1 8.6 12.8 Z"),
        ],
        IconKind::Record => &[
            (Line, "M3 12 A9 9 0 0 1 21 12 A9 9 0 0 1 3 12 Z"),
            (Solid, "M7.2 12 A4.8 4.8 0 0 1 16.8 12 A4.8 4.8 0 0 1 7.2 12 Z"),
        ],
        IconKind::Play => &[(Soft, "M7.5 4.5 L19 12 L7.5 19.5 Z")],
        IconKind::Pause => &[(Solid, "M6.5 5 H10 V19 H6.5 Z M14 5 H17.5 V19 H14 Z")],
        IconKind::Stop => &[(
            Solid,
            "M6.5 5 H17.5 A1.5 1.5 0 0 1 19 6.5 V17.5 A1.5 1.5 0 0 1 17.5 19 H6.5 A1.5 1.5 0 0 1 5 17.5 V6.5 A1.5 1.5 0 0 1 6.5 5 Z",
        )],
        IconKind::Film => &[
            (Soft, "M4.5 5 H19.5 V19 H4.5 Z"),
            (Line, "M8.5 5 V19 M15.5 5 V19 M4.5 12 H8.5 M15.5 12 H19.5"),
        ],
        IconKind::Cut => &[
            (Line, "M9.2 6.5 A2.7 2.7 0 0 1 3.8 6.5 A2.7 2.7 0 0 1 9.2 6.5 Z M9.2 17.5 A2.7 2.7 0 0 1 3.8 17.5 A2.7 2.7 0 0 1 9.2 17.5 Z"),
            (Line, "M8.7 8.2 L20 17.5 M8.7 15.8 L20 6.5"),
        ],
        IconKind::Keep => &[(Soft, "M7.5 7 H16.5 V17 H7.5 Z"), (Line, "M4 5 V19 M20 5 V19")],
        IconKind::Window => &[
            (Line, "M5.5 4.5 H18.5 A2 2 0 0 1 20.5 6.5 V17.5 A2 2 0 0 1 18.5 19.5 H5.5 A2 2 0 0 1 3.5 17.5 V6.5 A2 2 0 0 1 5.5 4.5 Z"),
            (Line, "M3.5 9 H20.5"),
        ],
        IconKind::Monitor => &[
            (Line, "M5 4 H19 A2 2 0 0 1 21 6 V14 A2 2 0 0 1 19 16 H5 A2 2 0 0 1 3 14 V6 A2 2 0 0 1 5 4 Z"),
            (Line, "M12 16 V20 M8 20 H16"),
        ],
        IconKind::Monitors => &[
            (Line, "M4.5 4.5 H14.5 A1.5 1.5 0 0 1 16 6 V13 A1.5 1.5 0 0 1 14.5 14.5 H4.5 A1.5 1.5 0 0 1 3 13 V6 A1.5 1.5 0 0 1 4.5 4.5 Z"),
            (Line, "M19.5 9.5 A1.5 1.5 0 0 1 21 11 V18 A1.5 1.5 0 0 1 19.5 19.5 H9.5 A1.5 1.5 0 0 1 8 18"),
        ],
        IconKind::Scrolling => &[
            (Line, "M4 8 V6 A2 2 0 0 1 6 4 H8 M16 4 H18 A2 2 0 0 1 20 6 V8 M20 16 V18 A2 2 0 0 1 18 20 H16 M8 20 H6 A2 2 0 0 1 4 18 V16"),
            (Line, "M3 12 H21"),
        ],
        IconKind::Region => &[(
            Line,
            "M4 8.5 V6 A2 2 0 0 1 6 4 H8.5 M15.5 4 H18 A2 2 0 0 1 20 6 V8.5 M20 15.5 V18 A2 2 0 0 1 18 20 H15.5 M8.5 20 H6 A2 2 0 0 1 4 18 V15.5",
        )],
        IconKind::Timer => &[
            (Line, "M4.5 13.5 A7.5 7.5 0 0 1 19.5 13.5 A7.5 7.5 0 0 1 4.5 13.5 Z"),
            (Line, "M12 13.5 V9.5 M9.5 3 H14.5"),
        ],
        IconKind::Camcorder => &[
            (Line, "M4.5 6.5 H13 A2 2 0 0 1 15 8.5 V15.5 A2 2 0 0 1 13 17.5 H4.5 A2 2 0 0 1 2.5 15.5 V8.5 A2 2 0 0 1 4.5 6.5 Z"),
            (Line, "M15 10.8 L21 7.5 V16.5 L15 13.2"),
        ],
        IconKind::Picture => &[
            (Line, "M5.5 4 H18.5 A2 2 0 0 1 20.5 6 V18 A2 2 0 0 1 18.5 20 H5.5 A2 2 0 0 1 3.5 18 V6 A2 2 0 0 1 5.5 4 Z"),
            (Line, "M4 17 L9 12 L13 16 L15.5 13.5 L20 18"),
            (Solid, "M13.8 8.8 A1.5 1.5 0 0 1 16.8 8.8 A1.5 1.5 0 0 1 13.8 8.8 Z"),
        ],
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Seg {
    Move(f32, f32),
    LineTo(f32, f32),
    Arc { rx: f32, ry: f32, clockwise: bool, x: f32, y: f32 },
    Close,
}

/// Parses the absolute `M L H V A Z` subset used above. Arcs are always the small arc.
fn parse_path(d: &str) -> Option<Vec<Seg>> {
    let mut out = Vec::with_capacity(16);
    let (mut x, mut y) = (0.0f32, 0.0f32);
    let mut cmd = ' ';
    let mut nums: Vec<f32> = Vec::with_capacity(7);
    for tok in d.split_ascii_whitespace() {
        let (head, rest) = match tok.chars().next()? {
            c if c.is_ascii_alphabetic() => (Some(c), &tok[1..]),
            _ => (None, tok),
        };
        if let Some(c) = head {
            if !nums.is_empty() {
                return None;
            }
            cmd = c;
            if c == 'Z' {
                out.push(Seg::Close);
                continue;
            }
        }
        if !rest.is_empty() {
            nums.push(rest.parse().ok()?);
        }
        match (cmd, nums.len()) {
            ('M', 2) => {
                (x, y) = (nums[0], nums[1]);
                out.push(Seg::Move(x, y));
            }
            ('L', 2) => {
                (x, y) = (nums[0], nums[1]);
                out.push(Seg::LineTo(x, y));
            }
            ('H', 1) => {
                x = nums[0];
                out.push(Seg::LineTo(x, y));
            }
            ('V', 1) => {
                y = nums[0];
                out.push(Seg::LineTo(x, y));
            }
            ('A', 7) => {
                (x, y) = (nums[5], nums[6]);
                out.push(Seg::Arc {
                    rx: nums[0],
                    ry: nums[1],
                    clockwise: nums[4] != 0.0,
                    x,
                    y,
                });
            }
            _ => continue,
        }
        nums.clear();
    }
    (nums.is_empty() && matches!(out.first(), Some(Seg::Move(..)))).then_some(out)
}

fn build_geometry(
    factory: &ID2D1Factory1,
    d: &str,
    left: f32,
    top: f32,
    unit: f32,
) -> Option<ID2D1PathGeometry1> {
    let segs = parse_path(d)?;
    let at = |x: f32, y: f32| Vector2 {
        X: left + x * unit,
        Y: top + y * unit,
    };
    unsafe {
        let path = factory.CreatePathGeometry().ok()?;
        let sink = path.Open().ok()?;
        let mut open = false;
        for seg in segs {
            match seg {
                Seg::Move(x, y) => {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                    sink.BeginFigure(at(x, y), D2D1_FIGURE_BEGIN_FILLED);
                    open = true;
                }
                Seg::LineTo(x, y) => sink.AddLine(at(x, y)),
                Seg::Arc { rx, ry, clockwise, x, y } => sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: at(x, y),
                    size: D2D_SIZE_F {
                        width: rx * unit,
                        height: ry * unit,
                    },
                    rotationAngle: 0.0,
                    sweepDirection: if clockwise {
                        D2D1_SWEEP_DIRECTION_CLOCKWISE
                    } else {
                        D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                    },
                    arcSize: D2D1_ARC_SIZE_SMALL,
                }),
                Seg::Close => {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    }
                    open = false;
                }
            }
        }
        if open {
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
        }
        sink.Close().ok()?;
        Some(path)
    }
}

/// Draws `icon` centered inside `rect`, snapped to whole pixels so straight strokes stay crisp.
pub fn draw_icon(
    factory: &ID2D1Factory1,
    ctx: &ID2D1DeviceContext,
    icon: IconKind,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
    accent: &ID2D1SolidColorBrush,
    round_stroke: Option<&ID2D1StrokeStyle>,
) {
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    // Narrow controls (the drag grip) are sized by height so the glyph stays legible.
    let side = if icon == IconKind::Grip { h } else { w.min(h) };
    let size = (side * GRID_SHARE).round().max(12.0);
    let unit = size / GRID;
    let left = ((rect.left + rect.right - size) * 0.5).round();
    let top = ((rect.top + rect.bottom - size) * 0.5).round();
    let stroke = (STROKE * unit).max(1.25);

    for (ink, d) in layers(icon) {
        let Some(geo) = build_geometry(factory, d, left, top, unit) else {
            continue;
        };
        unsafe {
            if matches!(ink, Soft | Tint) {
                let opacity = brush.GetOpacity();
                brush.SetOpacity(opacity * SOFT_FILL_OPACITY);
                ctx.FillGeometry(&geo, brush, None);
                brush.SetOpacity(opacity);
            }
            match ink {
                Line | Soft => ctx.DrawGeometry(&geo, brush, stroke, round_stroke),
                Accent => ctx.DrawGeometry(&geo, accent, stroke * 1.35, round_stroke),
                Solid => ctx.FillGeometry(&geo, brush, None),
                Dot => ctx.FillGeometry(&geo, accent, None),
                Tint => {}
            }
        }
    }
}

/// The end points of straight pieces along a path; a new list starts with every `M`.
fn flatten(segs: &[Seg]) -> Vec<Vec<(f32, f32)>> {
    let mut out: Vec<Vec<(f32, f32)>> = Vec::new();
    for seg in segs {
        match *seg {
            Seg::Move(x, y) => out.push(vec![(x, y)]),
            Seg::LineTo(x, y) => out.last_mut().into_iter().for_each(|l| l.push((x, y))),
            Seg::Close => {
                if let Some(l) = out.last_mut() {
                    l.push(l[0]);
                }
            }
            Seg::Arc { rx, ry, clockwise, x, y } => {
                let Some(line) = out.last_mut() else { continue };
                // On a circle of radius 1; the centre lies beside the middle of the chord.
                let (a, b) = (line[line.len() - 1], (x, y));
                let (a, b) = ((a.0 / rx, a.1 / ry), (b.0 / rx, b.1 / ry));
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let half = dx.hypot(dy) / 2.0;
                if half < 1e-4 {
                    continue;
                }
                let r = half.max(1.0);
                let off = (r * r - half * half).max(0.0).sqrt() / (half * 2.0) * if clockwise { 1.0 } else { -1.0 };
                let c = ((a.0 + b.0) / 2.0 - dy * off, (a.1 + b.1) / 2.0 + dx * off);
                let from = (a.1 - c.1).atan2(a.0 - c.0);
                let full = std::f32::consts::TAU;
                let turn = (b.1 - c.1).atan2(b.0 - c.0) - from;
                let turn = if clockwise { turn.rem_euclid(full) } else { turn.rem_euclid(full) - full };
                line.extend((1..=12).map(|i| {
                    let t = from + turn * i as f32 / 12.0;
                    ((c.0 + r * t.cos()) * rx, (c.1 + r * t.sin()) * ry)
                }));
            }
        }
    }
    out
}

/// Draws `icon` without Direct2D, for the tray program, which must not load a graphics driver.
/// `put` gets a pixel inside a square of `size`, how much of it is covered, and whether it has
/// the accent colour.
pub fn draw_icon_software(icon: IconKind, size: i32, mut put: impl FnMut(i32, i32, f32, bool)) {
    let unit = size as f32 / GRID;
    let stroke = (STROKE * unit).max(1.25);
    for (ink, d) in layers(icon) {
        let mut lines = flatten(&parse_path(d).unwrap_or_default());
        lines.iter_mut().flatten().for_each(|p| *p = (p.0 * unit, p.1 * unit));
        let pieces: Vec<_> = lines.iter().flat_map(|l| l.windows(2).map(|w| (w[0], w[1]))).collect();
        let distance = |x: f32, y: f32| {
            pieces.iter().fold(f32::MAX, |best, (a, b)| {
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let t = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy).max(1e-6)).clamp(0.0, 1.0);
                best.min((x - a.0 - dx * t).hypot(y - a.1 - dy * t))
            })
        };
        let inside = |x: f32, y: f32| {
            pieces.iter().filter(|(a, b)| (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0).count() % 2 == 1
        };
        for (y, x) in (0..size).flat_map(|y| (0..size).map(move |x| (y, x))) {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = distance(px, py);
            let line = |width: f32| (width / 2.0 - d + 0.5).clamp(0.0, 1.0);
            let fill = || (if inside(px, py) { d + 0.5 } else { 0.5 - d }).clamp(0.0, 1.0);
            let cover = match ink {
                Line => line(stroke),
                Accent => line(stroke * 1.35),
                Soft => line(stroke).max(fill() * SOFT_FILL_OPACITY),
                Solid | Dot => fill(),
                Tint => fill() * SOFT_FILL_OPACITY,
            };
            if cover > 0.0 {
                put(x, y, cover, matches!(ink, Accent | Dot));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [IconKind; 51] = [
        IconKind::Tool(ToolKind::Select),
        IconKind::Tool(ToolKind::Crop),
        IconKind::Tool(ToolKind::Arrow),
        IconKind::Tool(ToolKind::Rect),
        IconKind::Tool(ToolKind::Ellipse),
        IconKind::Tool(ToolKind::Line),
        IconKind::Tool(ToolKind::Pen),
        IconKind::Tool(ToolKind::Text),
        IconKind::Tool(ToolKind::Step),
        IconKind::Tool(ToolKind::Highlight),
        IconKind::Tool(ToolKind::Redact),
        IconKind::More,
        IconKind::Undo,
        IconKind::Redo,
        IconKind::Editor,
        IconKind::Save,
        IconKind::Open,
        IconKind::Copy,
        IconKind::Paste,
        IconKind::Cancel,
        IconKind::Delete,
        IconKind::Grip,
        IconKind::ZoomIn,
        IconKind::ZoomOut,
        IconKind::ZoomFit,
        IconKind::BlurVisual,
        IconKind::BringForward,
        IconKind::BringToFront,
        IconKind::SendBackward,
        IconKind::SendToBack,
        IconKind::ChevronDown,
        IconKind::ChevronUp,
        IconKind::FilledBox,
        IconKind::TextPlate,
        IconKind::Mark,
        IconKind::Camera,
        IconKind::Record,
        IconKind::Play,
        IconKind::Pause,
        IconKind::Stop,
        IconKind::Film,
        IconKind::Cut,
        IconKind::Keep,
        IconKind::Window,
        IconKind::Monitor,
        IconKind::Monitors,
        IconKind::Scrolling,
        IconKind::Region,
        IconKind::Timer,
        IconKind::Camcorder,
        IconKind::Picture,
    ];

    #[test]
    fn every_icon_parses_and_stays_on_the_grid() {
        for icon in ALL {
            assert!(!layers(icon).is_empty(), "{icon:?} has no layers");
            for (_, d) in layers(icon) {
                let segs = parse_path(d).unwrap_or_else(|| panic!("{icon:?}: bad path {d}"));
                for seg in segs {
                    let (x, y) = match seg {
                        Seg::Move(x, y) | Seg::LineTo(x, y) | Seg::Arc { x, y, .. } => (x, y),
                        Seg::Close => continue,
                    };
                    assert!(
                        (2.5..=21.5).contains(&x) && (2.5..=21.5).contains(&y),
                        "{icon:?}: ({x}, {y}) would touch the neighbouring button"
                    );
                }
            }
        }
    }

    #[test]
    fn icons_can_be_drawn_without_direct2d() {
        for icon in ALL {
            let mut ink = 0.0;
            draw_icon_software(icon, 48, |x, y, cover, _| {
                assert!((0..48).contains(&x) && (0..48).contains(&y) && cover <= 1.0, "{icon:?}");
                ink += cover;
            });
            assert!((20.0..1400.0).contains(&ink), "{icon:?}: {ink}");
        }
        // A disc of radius 4.8 of 24 units has the right area, so arcs bend the right way.
        let mut disc = 0.0;
        draw_icon_software(IconKind::Record, 240, |x, y, cover, _| {
            if (x - 120).pow(2) + (y - 120).pow(2) < 60 * 60 {
                disc += cover;
            }
        });
        assert!((disc / (std::f32::consts::PI * 48.0 * 48.0) - 1.0).abs() < 0.03, "{disc}");
    }

    #[test]
    fn malformed_paths_are_rejected() {
        for bad in ["", "L3 4", "M3", "M3 4 L5", "M3 x", "M1 2 A3 3 0 0 1 4 Z"] {
            assert!(parse_path(bad).is_none(), "accepted {bad:?}");
        }
    }
}
