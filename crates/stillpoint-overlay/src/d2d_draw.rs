//! Shared Direct2D/DirectWrite drawing primitives for Stillpoint's Optical
//! Precision visual identity:
//! - Dark & Light theme palettes
//! - Recognizable crisp vector icons (zero bitmap blurriness at any DPI)
//! - Non-destructive annotation rendering (matching CPU/GPU export 1:1)
//! - High-quality Direct2D/DirectWrite offscreen export with guaranteed CPU
//!   opaque-redaction post-pass


use stillpoint_annotate::{
    AnnotationDocument, AnnotationItem, AnnotationShape, ColorRgba, ContextualSizeSpec, PointF,
    RedactMode, ToolKind, flatten_annotations, purge_base_under_opaque_redactions,
    raster::arrow_head_vertices,
};
use stillpoint_output::BgraImage;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_RECT_U, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_NONE,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_CAP_STYLE_ROUND,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_LINE_JOIN_ROUND,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1CreateFactory, ID2D1DeviceContext,
    ID2D1Factory, ID2D1Factory1, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::core::{Interface, w};
use windows_numerics::Vector2;

#[derive(Debug, Clone, Copy)]
pub struct ThemeColors {
    pub is_dark: bool,
    pub pill_bg: D2D1_COLOR_F,
    pub pill_border: D2D1_COLOR_F,
    pub subpill_bg: D2D1_COLOR_F,
    pub divider: D2D1_COLOR_F,
    pub hover_bg: D2D1_COLOR_F,
    pub active_bg: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub accent_soft: D2D1_COLOR_F,
    pub text: D2D1_COLOR_F,
    pub muted: D2D1_COLOR_F,
    pub hint_bg: D2D1_COLOR_F,
    pub primary_btn: D2D1_COLOR_F,
    pub primary_btn_hover: D2D1_COLOR_F,
    pub primary_btn_text: D2D1_COLOR_F,
    pub danger_btn: D2D1_COLOR_F,
    pub canvas_bg: D2D1_COLOR_F,
    pub tooltip_bg: D2D1_COLOR_F,
}

impl ThemeColors {
    pub fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                is_dark: true,
                pill_bg: rgba_f(18, 22, 31, 0.95),
                pill_border: rgba_f(68, 84, 108, 0.85),
                subpill_bg: rgba_f(22, 27, 38, 0.95),
                divider: rgba_f(64, 78, 99, 0.70),
                hover_bg: rgba_f(44, 54, 72, 0.92),
                active_bg: rgba_f(14, 116, 178, 0.34),
                accent: rgba_f(56, 189, 248, 1.0), // #38BDF8
                accent_soft: rgba_f(56, 189, 248, 0.06),
                text: rgba_f(241, 246, 252, 1.0),
                muted: rgba_f(152, 168, 190, 1.0),
                hint_bg: rgba_f(33, 41, 56, 0.95),
                primary_btn: rgba_f(14, 132, 199, 1.0),
                primary_btn_hover: rgba_f(26, 152, 222, 1.0),
                primary_btn_text: rgba_f(255, 255, 255, 1.0),
                danger_btn: rgba_f(220, 68, 68, 0.85),
                canvas_bg: rgba_f(15, 18, 25, 1.0),
                tooltip_bg: rgba_f(12, 16, 24, 0.97),
            }
        } else {
            Self {
                is_dark: false,
                pill_bg: rgba_f(248, 250, 253, 0.96),
                pill_border: rgba_f(192, 204, 220, 0.95),
                subpill_bg: rgba_f(241, 245, 250, 0.96),
                divider: rgba_f(203, 213, 225, 0.95),
                hover_bg: rgba_f(226, 232, 240, 0.95),
                active_bg: rgba_f(2, 132, 199, 0.16),
                accent: rgba_f(2, 132, 199, 1.0), // #0284C7
                accent_soft: rgba_f(2, 132, 199, 0.06),
                text: rgba_f(15, 23, 42, 1.0),
                muted: rgba_f(100, 116, 139, 1.0),
                hint_bg: rgba_f(226, 232, 240, 0.95),
                primary_btn: rgba_f(2, 132, 199, 1.0),
                primary_btn_hover: rgba_f(3, 105, 161, 1.0),
                primary_btn_text: rgba_f(255, 255, 255, 1.0),
                danger_btn: rgba_f(220, 38, 38, 0.90),
                canvas_bg: rgba_f(229, 234, 241, 1.0),
                tooltip_bg: rgba_f(15, 23, 42, 0.96),
            }
        }
    }
}

#[inline]
pub fn rgba_f(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

#[inline]
pub fn color_to_d2d(c: ColorRgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: c.a as f32 / 255.0,
    }
}

pub fn create_round_stroke_style(factory: &ID2D1Factory1) -> Option<ID2D1StrokeStyle> {
    let props = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_ROUND,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 10.0,
        ..Default::default()
    };
    unsafe { ID2D1Factory::CreateStrokeStyle(factory, &props, None).ok() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Tool(ToolKind),
    More,
    Undo,
    Redo,
    Editor,
    Save,
    Open,
    Copy,
    Paste,
    Cancel,
    Delete,
    Grip,
    ZoomIn,
    ZoomOut,
    ZoomFit,
    ShieldOpaque,
    BlurVisual,
    BringForward,
    SendBackward,
    BringToFront,
    SendToBack,
    ChevronDown,
    ChevronUp,
    FilledBox,
    TextPlate,
    Mark,
    Camera,
    Record,
    Play,
    Pause,
    Stop,
    Film,
    /// Scissors.
    Cut,
    /// A stretch between two ends.
    Keep,
    Window,
    Monitor,
    Monitors,
    /// An area, and a line that moves through it.
    Scrolling,
    Region,
    Timer,
    Camcorder,
    Picture,
}

/// Renders a sleek, visually intuitive contextual size slider track with active fill,
/// draggable thumb, and proportional ink-colored size preview dot.
#[allow(clippy::too_many_arguments)]
pub fn draw_contextual_size_slider(
    ctx: &ID2D1DeviceContext,
    track_rect: D2D_RECT_F,
    spec: ContextualSizeSpec,
    preview_color: ColorRgba,
    track_brush: &ID2D1SolidColorBrush,
    accent_brush: &ID2D1SolidColorBrush,
    thumb_border: &ID2D1SolidColorBrush,
    is_hovered: bool,
    scale: f32,
) {
    let frac = spec.fraction();
    let cy = (track_rect.top + track_rect.bottom) * 0.5;
    let pad = 6.0 * scale;
    let x0 = track_rect.left + pad;
    let x1 = (track_rect.right - pad).max(x0 + 4.0);
    let thumb_x = x0 + (x1 - x0) * frac;
    let rail_h = 3.0 * scale;

    unsafe {
        // Background rail
        let rail = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x0,
                top: cy - rail_h * 0.5,
                right: x1,
                bottom: cy + rail_h * 0.5,
            },
            radiusX: rail_h * 0.5,
            radiusY: rail_h * 0.5,
        };
        ctx.FillRoundedRectangle(&rail, track_brush);

        // Filled active portion
        if thumb_x > x0 {
            let fill = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x0,
                    top: cy - rail_h * 0.5,
                    right: thumb_x,
                    bottom: cy + rail_h * 0.5,
                },
                radiusX: rail_h * 0.5,
                radiusY: rail_h * 0.5,
            };
            ctx.FillRoundedRectangle(&fill, accent_brush);
        }

        // Thumb circle (scaled subtly with value/hover for immediate tactile feedback)
        let thumb_r = if is_hovered { 6.2 * scale } else { 5.2 * scale };
        let thumb_col = color_to_d2d(preview_color);
        if let Ok(tb) = ctx.CreateSolidColorBrush(&thumb_col, None) {
            ctx.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: thumb_x, Y: cy },
                    radiusX: thumb_r,
                    radiusY: thumb_r,
                },
                &tb,
            );
        } else {
            ctx.FillEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2 { X: thumb_x, Y: cy },
                    radiusX: thumb_r,
                    radiusY: thumb_r,
                },
                accent_brush,
            );
        }
        ctx.DrawEllipse(
            &D2D1_ELLIPSE {
                point: Vector2 { X: thumb_x, Y: cy },
                radiusX: thumb_r,
                radiusY: thumb_r,
            },
            thumb_border,
            1.4 * scale,
            None,
        );
    }
}

/// Draws a single `AnnotationItem` in Direct2D/DirectWrite, mapping image-local
/// coordinates via `(origin_x + x * zoom, origin_y + y * zoom)`.
#[allow(clippy::too_many_arguments)]
pub fn draw_annotation_d2d(
    factory: &ID2D1Factory1,
    ctx: &ID2D1DeviceContext,
    dwrite: &IDWriteFactory,
    item: &AnnotationItem,
    origin_x: f32,
    origin_y: f32,
    zoom: f32,
    round_stroke: Option<&ID2D1StrokeStyle>,
    is_selected: bool,
    editing_text_caret: bool,
    ui_scale: f32,
) {
    let tx = |p: PointF| Vector2 {
        X: origin_x + p.x * zoom,
        Y: origin_y + p.y * zoom,
    };
    let tr = |r: stillpoint_annotate::RectF| D2D_RECT_F {
        left: origin_x + r.left * zoom,
        top: origin_y + r.top * zoom,
        right: origin_x + r.right * zoom,
        bottom: origin_y + r.bottom * zoom,
    };

    unsafe {
        let Ok(brush) = ctx.CreateSolidColorBrush(&color_to_d2d(item.color), None) else {
            return;
        };
        let sw = (item.stroke_width * zoom).max(1.2);

        match &item.shape {
            AnnotationShape::Arrow { start, end } => {
                if let Some((shaft_end, tip, left, right)) =
                    arrow_head_vertices(*start, *end, item.stroke_width)
                {
                    ctx.DrawLine(tx(*start), tx(shaft_end), &brush, sw, round_stroke);
                    if let Ok(path) = factory.CreatePathGeometry() {
                        if let Ok(sink) = path.Open() {
                            sink.BeginFigure(tx(tip), D2D1_FIGURE_BEGIN_FILLED);
                            sink.AddLine(tx(left));
                            sink.AddLine(tx(right));
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            let _ = sink.Close();
                            ctx.FillGeometry(&path, &brush, None);
                        }
                    }
                } else {
                    ctx.DrawLine(tx(*start), tx(*end), &brush, sw, round_stroke);
                }
            }
            AnnotationShape::Line { start, end } => {
                ctx.DrawLine(tx(*start), tx(*end), &brush, sw, round_stroke);
            }
            AnnotationShape::Rect { rect, filled } => {
                let r = tr(*rect);
                if *filled {
                    let mut fc = color_to_d2d(item.color);
                    fc.a = 0.24;
                    if let Ok(fb) = ctx.CreateSolidColorBrush(&fc, None) {
                        ctx.FillRectangle(&r, &fb);
                    }
                }
                ctx.DrawRectangle(&r, &brush, sw, round_stroke);
            }
            AnnotationShape::Ellipse { rect } => {
                let r = tr(*rect);
                let e = D2D1_ELLIPSE {
                    point: Vector2 {
                        X: (r.left + r.right) * 0.5,
                        Y: (r.top + r.bottom) * 0.5,
                    },
                    radiusX: ((r.right - r.left) * 0.5).max(1.0),
                    radiusY: ((r.bottom - r.top) * 0.5).max(1.0),
                };
                ctx.DrawEllipse(&e, &brush, sw, round_stroke);
            }
            AnnotationShape::Pen { points } => {
                for seg in points.windows(2) {
                    ctx.DrawLine(tx(seg[0]), tx(seg[1]), &brush, sw, round_stroke);
                }
            }
            AnnotationShape::Highlight { points } => {
                let mut hc = color_to_d2d(item.color);
                hc.a = 0.36;
                if let Ok(hb) = ctx.CreateSolidColorBrush(&hc, None) {
                    for seg in points.windows(2) {
                        ctx.DrawLine(tx(seg[0]), tx(seg[1]), &hb, sw, round_stroke);
                    }
                }
            }
            AnnotationShape::Text {
                origin,
                text,
                font_px,
                with_pill,
            } => {
                let display_str = if editing_text_caret {
                    format!("{text}|")
                } else if text.is_empty() {
                    "Text".to_string()
                } else {
                    text.clone()
                };
                let b = tr(item.bounds());
                if *with_pill {
                    if let Ok(bg) = ctx.CreateSolidColorBrush(&rgba_f(11, 15, 23, 0.86), None) {
                        let rr = D2D1_ROUNDED_RECT {
                            rect: b,
                            radiusX: 5.0 * zoom,
                            radiusY: 5.0 * zoom,
                        };
                        ctx.FillRoundedRectangle(&rr, &bg);
                    }
                }
                if let Ok(fmt) = dwrite.CreateTextFormat(
                    w!("Segoe UI Variable"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    (*font_px * zoom).max(10.0),
                    w!("en-US"),
                ) {
                    let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
                    let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
                    let pad = 6.0 * zoom;
                    let text_box = D2D_RECT_F {
                        left: origin_x + origin.x * zoom + pad,
                        top: origin_y + origin.y * zoom + pad * 0.5,
                        right: b.right + 400.0 * zoom,
                        bottom: b.bottom + 200.0 * zoom,
                    };
                    let wide: Vec<u16> = display_str.encode_utf16().collect();
                    // Subtle dark shadow for contrast when pill is off
                    if !*with_pill {
                        if let Ok(sh) = ctx.CreateSolidColorBrush(&rgba_f(8, 12, 18, 0.85), None) {
                            let sh_box = D2D_RECT_F {
                                left: text_box.left + 1.2 * zoom,
                                top: text_box.top + 1.2 * zoom,
                                right: text_box.right + 1.2 * zoom,
                                bottom: text_box.bottom + 1.2 * zoom,
                            };
                            ctx.DrawText(
                                &wide,
                                &fmt,
                                &sh_box,
                                &sh,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                        }
                    }
                    ctx.DrawText(
                        &wide,
                        &fmt,
                        &text_box,
                        &brush,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }
            AnnotationShape::Step {
                center,
                number,
                radius_px,
            } => {
                let c = tx(*center);
                let r = (*radius_px * zoom).max(8.0);
                if let Ok(halo) = ctx.CreateSolidColorBrush(&rgba_f(9, 13, 20, 0.92), None) {
                    ctx.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: c,
                            radiusX: r + 2.2 * zoom,
                            radiusY: r + 2.2 * zoom,
                        },
                        &halo,
                    );
                }
                ctx.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: c,
                        radiusX: r,
                        radiusY: r,
                    },
                    &brush,
                );
                if let Ok(fmt) = dwrite.CreateTextFormat(
                    w!("Segoe UI Variable"),
                    None,
                    DWRITE_FONT_WEIGHT_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    (r * 1.15).max(9.0),
                    w!("en-US"),
                ) {
                    let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                    let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                    if let Ok(white) = ctx.CreateSolidColorBrush(&rgba_f(255, 255, 255, 1.0), None) {
                        let txt: Vec<u16> = number.to_string().encode_utf16().collect();
                        let tbox = D2D_RECT_F {
                            left: c.X - r,
                            top: c.Y - r,
                            right: c.X + r,
                            bottom: c.Y + r,
                        };
                        ctx.DrawText(
                            &txt,
                            &fmt,
                            &tbox,
                            &white,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }
            }
            AnnotationShape::Redact { rect, mode } => {
                let r = tr(*rect);
                match mode {
                    RedactMode::Opaque => {
                        // Solid 100% opaque fill (never blended!)
                        ctx.FillRectangle(&r, &brush);
                    }
                    RedactMode::VisualBlur => {
                        // Interactive visual blur preview (pixelated frosted veil + clear label)
                        if let Ok(veil) =
                            ctx.CreateSolidColorBrush(&rgba_f(140, 155, 178, 0.62), None)
                        {
                            ctx.FillRectangle(&r, &veil);
                        }
                        if let Ok(grid) =
                            ctx.CreateSolidColorBrush(&rgba_f(22, 30, 44, 0.35), None)
                        {
                            ctx.DrawRectangle(&r, &grid, 1.5 * zoom, None);
                            let step = (10.0 * zoom).max(6.0);
                            let mut gx = r.left + step;
                            while gx < r.right {
                                ctx.DrawLine(
                                    Vector2 { X: gx, Y: r.top },
                                    Vector2 { X: gx, Y: r.bottom },
                                    &grid,
                                    1.0,
                                    None,
                                );
                                gx += step;
                            }
                            let mut gy = r.top + step;
                            while gy < r.bottom {
                                ctx.DrawLine(
                                    Vector2 { X: r.left, Y: gy },
                                    Vector2 { X: r.right, Y: gy },
                                    &grid,
                                    1.0,
                                    None,
                                );
                                gy += step;
                            }
                        }
                    }
                }
            }
        }

        // Selection frame & editable handles (NEVER rendered during export!)
        if is_selected {
            let b = tr(item.bounds());
            if let Ok(sel_b) = ctx.CreateSolidColorBrush(&rgba_f(56, 189, 248, 0.95), None) {
                ctx.DrawRectangle(&b, &sel_b, 1.4 * ui_scale, None);
            }
            let hs = 4.2 * ui_scale;
            if let (Ok(fill_w), Ok(stroke_d)) = (
                ctx.CreateSolidColorBrush(&rgba_f(255, 255, 255, 1.0), None),
                ctx.CreateSolidColorBrush(&rgba_f(10, 15, 24, 0.95), None),
            ) {
                for (_, hp) in item.handles() {
                    let p = tx(hp);
                    let hr = D2D_RECT_F {
                        left: p.X - hs,
                        top: p.Y - hs,
                        right: p.X + hs,
                        bottom: p.Y + hs,
                    };
                    ctx.FillRectangle(&hr, &fill_w);
                    ctx.DrawRectangle(&hr, &stroke_d, 1.2 * ui_scale, None);
                }
            }
        }
    }
}

/// Renders an `AnnotationDocument` onto `base` using Direct2D/DirectWrite for
/// razor-sharp Windows typography and vector shapes in exact Z-order.
///
/// Security guarantee:
/// 1. `purge_base_under_opaque_redactions` irreversibly overwrites every base-image
///    pixel inside any `RedactMode::Opaque` box BEFORE uploading to Direct2D.
/// 2. At each `RedactMode::Opaque` item's Z-order position, Direct2D switches to
///    `D2D1_ANTIALIAS_MODE_ALIASED` and fills exact integer `floor/ceil` bounds,
///    obliterating lower-Z annotations with zero anti-aliased fringe while allowing
///    higher-Z callouts placed on top of the solid fill to remain visible.
pub fn flatten_annotations_high_quality(base: &BgraImage, doc: &AnnotationDocument) -> BgraImage {
    flatten_onto(base.clone(), doc).unwrap_or_else(|_| flatten_annotations(base, doc))
}

/// The same without another copy of the picture. After an error, nothing of it is left.
pub(crate) fn flatten_onto(base: BgraImage, doc: &AnnotationDocument) -> Result<BgraImage, String> {
    if doc.is_empty() { Ok(base) } else { render_annotations_d2d_offscreen(base, doc, MOST_AT_ONCE) }
}

/// Direct3D 11 has no larger textures. What is larger is drawn in parts.
const MOST_AT_ONCE: u32 = 16_384;
/// Size of such a part in the direction that is too long.
const PART: u32 = 4096;

/// Draws all marks in their order onto the current target, at full size. The caller has already
/// painted over what is hidden with Solid and has computed Blur.
///
/// # Safety
/// `ctx` must be between `BeginDraw` and `EndDraw`.
pub(crate) unsafe fn draw_marks(
    factory: &ID2D1Factory1,
    ctx: &ID2D1DeviceContext,
    dwrite: &IDWriteFactory,
    round_stroke: Option<&ID2D1StrokeStyle>,
    doc: &AnnotationDocument,
    (w, h): (u32, u32),
    // What is at the upper left corner of the target
    (left, top): (f32, f32),
) {
    unsafe {
        for item in doc.items() {
            // Blur changes the picture itself, so the caller has done it already
            if matches!(
                item.shape,
                AnnotationShape::Redact {
                    mode: RedactMode::VisualBlur,
                    ..
                }
            ) {
                continue;
            }
            if let AnnotationShape::Redact {
                rect,
                mode: RedactMode::Opaque,
            } = item.shape
            {
                // Exact aliased integer fill matches `fill_opaque_rect` bit-for-bit,
                // completely covering lower-Z annotations with zero AA fringe.
                ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
                if let Ok(rb) = ctx.CreateSolidColorBrush(&color_to_d2d(item.color), None) {
                    let snapped = D2D_RECT_F {
                        left: rect.left.floor().clamp(0.0, w as f32) - left,
                        top: rect.top.floor().clamp(0.0, h as f32) - top,
                        right: rect.right.ceil().clamp(0.0, w as f32) - left,
                        bottom: rect.bottom.ceil().clamp(0.0, h as f32) - top,
                    };
                    ctx.FillRectangle(&snapped, &rb);
                }
                ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                continue;
            }
            draw_annotation_d2d(
                factory,
                ctx,
                dwrite,
                item,
                -left,
                -top,
                1.0,
                round_stroke,
                false,
                false,
                1.0,
            );
        }
    }
}

fn render_annotations_d2d_offscreen(
    mut prepared: BgraImage,
    doc: &AnnotationDocument,
    most: u32,
) -> Result<BgraImage, String> {
    // 1. Security pre-pass: physically destroy all original pixels under any Opaque
    //    redaction BEFORE GPU compositing, and apply custom-radius visual blurs on CPU.
    purge_base_under_opaque_redactions(&mut prepared, doc);
    for item in doc.items() {
        if let AnnotationShape::Redact {
            rect,
            mode: RedactMode::VisualBlur,
        } = item.shape
        {
            let rad = if item.stroke_width >= 4.0 {
                item.stroke_width.round() as i32
            } else {
                10
            };
            stillpoint_annotate::raster::apply_visual_blur_rect(&mut prepared, rect, rad);
        }
    }

    let (all_w, all_h) = (prepared.width, prepared.height);
    // The first part is as large as any.
    let (w, h) = (if all_w > most { PART.min(most) } else { all_w }, if all_h > most { PART.min(most) } else { all_h });
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            None,
            crate::driver_type(),
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .map_err(|e| format!("D3D11CreateDevice(export): {e}"))?;
    }
    let device = device.ok_or("No D3D11 device")?;
    let context = context.ok_or("No D3D11 context")?;
    let dxgi_dev: IDXGIDevice = device.cast().map_err(|e| format!("IDXGIDevice: {e}"))?;

    let d2d_factory: ID2D1Factory1 = unsafe {
        D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            .map_err(|e| format!("D2D1CreateFactory: {e}"))?
    };
    let d2d_dev = unsafe {
        d2d_factory
            .CreateDevice(&dxgi_dev)
            .map_err(|e| format!("D2D CreateDevice: {e}"))?
    };
    let ctx = unsafe {
        d2d_dev
            .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
            .map_err(|e| format!("D2D CreateDeviceContext: {e}"))?
    };
    let dwrite: IDWriteFactory = unsafe {
        DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
            .map_err(|e| format!("DWriteCreateFactory: {e}"))?
    };
    let round_stroke = create_round_stroke_style(&d2d_factory);

    let rt_desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut rt_tex: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&rt_desc, None, Some(&mut rt_tex))
            .map_err(|e| format!("CreateTexture2D(rt): {e}"))?;
    }
    let rt_tex = rt_tex.ok_or("No RT texture")?;
    let rt_surf: IDXGISurface = rt_tex.cast().map_err(|e| format!("IDXGISurface: {e}"))?;

    let target_props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
        ..Default::default()
    };
    let target_bmp = unsafe {
        ctx.CreateBitmapFromDxgiSurface(&rt_surf, Some(&target_props))
            .map_err(|e| format!("CreateBitmapFromDxgiSurface(rt): {e}"))?
    };

    let src_props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        ..Default::default()
    };
    let base_bmp = unsafe {
        ctx.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &src_props)
            .map_err(|e| format!("CreateBitmap(base): {e}"))?
    };

    // Read back rendered BGRA pixels via staging texture
    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            .map_err(|e| format!("CreateTexture2D(staging): {e}"))?;
    }
    let staging = staging.ok_or("No staging texture")?;
    let stride = all_w as usize * 4;
    // Each part comes back to where it was taken from, so no second picture is needed.
    for top in (0..all_h).step_by(h as usize) {
        for left in (0..all_w).step_by(w as usize) {
            let (pw, ph) = (w.min(all_w - left), h.min(all_h - top));
            let start = top as usize * stride + left as usize * 4;
            let area = D2D_RECT_F { left: 0.0, top: 0.0, right: pw as f32, bottom: ph as f32 };
            unsafe {
                base_bmp
                    .CopyFromMemory(Some(&D2D_RECT_U { left: 0, top: 0, right: pw, bottom: ph }), prepared.bgra[start..].as_ptr().cast(), stride as u32)
                    .map_err(|e| format!("CopyFromMemory: {e}"))?;
                ctx.SetDpi(96.0, 96.0);
                ctx.SetTarget(&target_bmp);
                ctx.BeginDraw();
                ctx.DrawBitmap(&base_bmp, Some(&area), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, Some(&area), None);
                draw_marks(&d2d_factory, &ctx, &dwrite, round_stroke.as_ref(), doc, (all_w, all_h), (left as f32, top as f32));
                ctx.EndDraw(None, None).map_err(|e| format!("EndDraw(export): {e}"))?;
                context.CopyResource(&staging, &rt_tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(|e| format!("Map(staging): {e}"))?;
                let (src, pitch, bytes) = (mapped.pData as *const u8, mapped.RowPitch as usize, pw as usize * 4);
                for (y, row) in prepared.bgra[start..].chunks_mut(stride).take(ph as usize).enumerate() {
                    row[..bytes].copy_from_slice(std::slice::from_raw_parts(src.add(y * pitch), bytes));
                    // Ensure alpha = 255 for opaque output
                    row[..bytes].iter_mut().skip(3).step_by(4).for_each(|alpha| *alpha = 255);
                }
                context.Unmap(&staging, 0);
            }
        }
    }
    Ok(prepared)
}

pub fn create_ui_text_format(
    dwrite: &IDWriteFactory,
    size_px: f32,
    bold: bool,
    centered: bool,
) -> Option<IDWriteTextFormat> {
    unsafe {
        let fmt = dwrite
            .CreateTextFormat(
                w!("Segoe UI Variable"),
                None,
                if bold {
                    DWRITE_FONT_WEIGHT_SEMI_BOLD
                } else {
                    DWRITE_FONT_WEIGHT_NORMAL
                },
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size_px,
                w!("en-US"),
            )
            .ok()?;
        let _ = fmt.SetTextAlignment(if centered {
            DWRITE_TEXT_ALIGNMENT_CENTER
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        });
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        Some(fmt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stillpoint_annotate::{INK_PALETTE, PointF, REDACT_SWATCHES, RectF};

    #[test]
    fn an_export_in_parts_is_the_same_as_all_at_once() {
        let (w, h) = (900u32, 1300u32);
        let base = BgraImage { width: w, height: h, bgra: (0..w * h).flat_map(|i| [i as u8, (i >> 8) as u8, (i * 7) as u8, 255]).collect() };
        let mut doc = AnnotationDocument::new();
        let everywhere = RectF::normalized(40.3, 30.7, 860.2, 1270.5);
        let (from, to) = (PointF::new(30.0, 40.0), PointF::new(850.0, 1260.0));
        for shape in [
            AnnotationShape::Redact { rect: RectF::normalized(200.0, 100.0, 420.0, 900.0), mode: RedactMode::VisualBlur },
            AnnotationShape::Rect { rect: everywhere, filled: false },
            AnnotationShape::Ellipse { rect: everywhere },
            AnnotationShape::Arrow { start: from, end: to },
            AnnotationShape::Line { start: to, end: from },
            AnnotationShape::Redact { rect: RectF::normalized(300.5, 380.5, 600.5, 790.5), mode: RedactMode::Opaque },
            AnnotationShape::Step { center: PointF::new(512.0, 768.0), number: 7, radius_px: 40.0 },
        ] {
            let colour = if matches!(shape, AnnotationShape::Redact { .. }) { REDACT_SWATCHES[0] } else { INK_PALETTE[0] };
            doc.add_item(colour, 9.0, shape);
        }
        let mut device = None;
        unsafe { D3D11CreateDevice(None, crate::driver_type(), HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, None) }.unwrap();
        let device = device.unwrap();
        let once = render_annotations_d2d_offscreen(base.clone(), &doc, MOST_AT_ONCE).unwrap();
        assert!(once.bgra != base.bgra);
        for most in [256, 1000] {
            let parts = render_annotations_d2d_offscreen(base.clone(), &doc, most).unwrap();
            let apart = |i: usize| (i * 4..i * 4 + 4).map(|c| once.bgra[c].abs_diff(parts.bgra[c])).max().unwrap();
            let differ: Vec<_> = (0..(w * h) as usize).filter(|i| apart(*i) > 2).map(|i| (i as u32 % w, i as u32 / w, apart(i))).collect();
            if !crate::is_software(&device) {
                assert!(differ.is_empty(), "parts of {most}: {differ:?}");
                continue;
            }
            // The software renderer places the flattest pixels of a curve a little differently in
            // every drawing. These are very few and pale, and never where two parts meet.
            let drawn = (0..(w * h) as usize).filter(|i| once.bgra[i * 4..i * 4 + 4] != base.bgra[i * 4..i * 4 + 4]).count();
            assert!(differ.len() * 1000 <= drawn && differ.iter().all(|d| d.2 <= 40), "parts of {most}: {} of {drawn}: {differ:?}", differ.len());
            let meets = |at: u32, all: u32| all > most && (at + 2) % most < 4;
            assert!(!differ.iter().any(|d| meets(d.0, w) || meets(d.1, h)), "parts of {most}, where they meet: {differ:?}");
        }
    }
}
