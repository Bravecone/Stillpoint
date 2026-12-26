//! Aperture split-pill annotation toolbar, `More ▾` overflow popover,
//! contextual properties sub-pill, and floating tooltips with optional
//! shortcut hints.

use stillpoint_annotate::{
    AnnotationDocument, ColorRgba, ContextualSizeSpec, INK_PALETTE, REDACT_SWATCHES, RedactMode,
    ToolKind, ToolSizing, ZOrderAction,
};
use stillpoint_core::{Point, Rect, ToolbarPlacementEdge, place_toolbar};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_ROUNDED_RECT, ID2D1DeviceContext,
    ID2D1Factory1, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{DWRITE_MEASURING_MODE_NATURAL, IDWriteFactory};
use windows_numerics::Vector2;

use crate::icons::draw_icon;
use crate::record_bar::{RecordChip, RecordMode, RecordingBar};
use crate::d2d_draw::{
    IconKind, ThemeColors, color_to_d2d, create_ui_text_format, draw_contextual_size_slider,
    rgba_f,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolbarAction {
    DragGrip,
    SelectTool(ToolKind),
    ToggleOverflow,
    Undo,
    Redo,
    OpenEditor,
    SaveAs,
    UpgradeToAnnotate,
    CopyAndDone,
    Cancel,
    SetColor(ColorRgba),
    SizeStepDown,
    SizeSlider,
    SizeStepUp,
    ToggleRectFill,
    ToggleTextPill,
    SetRedactMode(RedactMode),
    Reorder(ZOrderAction),
    DeleteSelected,
    Record(RecordChip),
}

#[derive(Debug, Clone)]
pub struct ToolbarHit {
    pub rect: Rect,
    pub action: ToolbarAction,
    pub tooltip: String,
    pub disabled: bool,
}

#[derive(Debug, Clone)]
pub struct ApertureLayout {
    pub primary_rect: Rect,
    pub subpill_rect: Option<Rect>,
    pub overflow_rect: Option<Rect>,
    pub placed_inside: bool,
    pub hits: Vec<ToolbarHit>,
}

impl ApertureLayout {
    pub fn hit_test(&self, pt: Point) -> Option<&ToolbarHit> {
        // Test overflow popover first (on top), then subpill/primary hits
        self.hits.iter().rev().find(|h| h.rect.contains(pt.x, pt.y))
    }

    pub fn contains_any(&self, pt: Point) -> bool {
        self.primary_rect.contains(pt.x, pt.y)
            || self.subpill_rect.is_some_and(|r| r.contains(pt.x, pt.y))
            || self.overflow_rect.is_some_and(|r| r.contains(pt.x, pt.y))
    }
}

pub struct ApertureVisualState {
    pub active_tool: ToolKind,
    pub active_color: ColorRgba,
    pub active_redact_color: ColorRgba,
    pub sizing: ToolSizing,
    pub rect_filled: bool,
    pub text_pill: bool,
    pub redact_mode: RedactMode,
    pub overflow_open: bool,
    pub show_shortcut_hints: bool,
    pub quick_adjust_mode: bool,
    pub manual_offset: Option<Point>,
    pub hovered_action: Option<ToolbarAction>,
    /// Set while choosing what to record instead of taking a screenshot.
    pub recording: Option<RecordingBar>,
    /// Marking the area for a scrolling capture
    pub scrolling: bool,
}

impl ApertureVisualState {
    pub fn contextual_tool(&self, doc: &AnnotationDocument) -> Option<ToolKind> {
        if self.active_tool.has_contextual_properties() {
            Some(self.active_tool)
        } else {
            doc.selected_item().map(|i| i.tool_kind())
        }
    }

    /// Returns the active contextual size spec (reflecting the selected item if one
    /// is selected, or the active drawing tool otherwise).
    pub fn contextual_size_spec(&self, doc: &AnnotationDocument) -> Option<ContextualSizeSpec> {
        if let Some(sel) = doc.selected_item() {
            return sel.size_spec();
        }
        self.sizing.spec_for_tool(self.active_tool, self.redact_mode)
    }
}

/// Computes the compact confirmation pill for **Adjustable Quick Capture** mode:
/// strictly NO full annotation toolbar, NO contextual properties sub-pill, and NO
/// overflow popover — just Capture (confirm), Save As, optional upgrade to Annotate,
/// and Cancel, anchored cleanly near the release point.
pub fn compute_quick_adjust_layout(
    selection: Rect,
    release_point: Point,
    monitor_bounds: Rect,
    scale: f32,
    state: &ApertureVisualState,
) -> ApertureLayout {
    let s = |dip: f32| (dip * scale).round() as i32;
    let btn_w = s(32.0);
    let btn_h = s(30.0);
    let gap = s(4.0);
    let pad = s(6.0);
    let div_w = s(9.0);
    let pill_h = s(42.0);
    let confirm_w = s(90.0);
    let annotate_w = s(78.0);
    let grip_w = s(18.0);

    // [Capture ↵] [Save] | [Annotate] [×]
    let base_w = pad * 2 + confirm_w + gap + btn_w + div_w + annotate_w + gap + btn_w;

    let probe = place_toolbar(
        selection,
        release_point,
        base_w,
        pill_h,
        monitor_bounds,
        s(10.0),
        s(8.0),
    );
    let placed_inside = matches!(
        probe.edge,
        ToolbarPlacementEdge::InsideBottom | ToolbarPlacementEdge::InsideTop
    );
    let total_w = if placed_inside || state.manual_offset.is_some() {
        base_w + grip_w + gap
    } else {
        base_w
    };

    let primary_rect = if let Some(top_left) = state.manual_offset {
        let min_x = monitor_bounds.left + s(6.0);
        let max_x = (monitor_bounds.right - s(6.0) - total_w).max(min_x);
        let min_y = monitor_bounds.top + s(6.0);
        let max_y = (monitor_bounds.bottom - s(6.0) - pill_h).max(min_y);
        Rect::from_xywh(
            top_left.x.clamp(min_x, max_x),
            top_left.y.clamp(min_y, max_y),
            total_w,
            pill_h,
        )
    } else {
        place_toolbar(
            selection,
            release_point,
            total_w,
            pill_h,
            monitor_bounds,
            s(10.0),
            s(8.0),
        )
        .rect
    };

    let mut hits = Vec::with_capacity(6);
    let mut cx = primary_rect.left + pad;
    let cy = primary_rect.top + (pill_h - btn_h) / 2;

    if placed_inside || state.manual_offset.is_some() {
        hits.push(ToolbarHit {
            rect: Rect::from_xywh(cx, cy, grip_w, btn_h),
            action: ToolbarAction::DragGrip,
            tooltip: "Drag to reposition confirmation bar".into(),
            disabled: false,
        });
        cx += grip_w + gap;
    }

    hits.push(ToolbarHit {
        rect: Rect::from_xywh(cx, cy, confirm_w, btn_h),
        action: ToolbarAction::CopyAndDone,
        tooltip: if state.show_shortcut_hints {
            "Confirm Capture (Enter / Double-Click)".into()
        } else {
            "Confirm Capture".into()
        },
        disabled: false,
    });
    cx += confirm_w + gap;

    hits.push(ToolbarHit {
        rect: Rect::from_xywh(cx, cy, btn_w, btn_h),
        action: ToolbarAction::SaveAs,
        tooltip: if state.show_shortcut_hints {
            "Save PNG As... (Ctrl+S)".into()
        } else {
            "Save PNG As...".into()
        },
        disabled: false,
    });
    cx += btn_w + div_w;

    hits.push(ToolbarHit {
        rect: Rect::from_xywh(cx, cy, annotate_w, btn_h),
        action: ToolbarAction::UpgradeToAnnotate,
        tooltip: if state.show_shortcut_hints {
            "Switch to Annotate Toolbar (Space)".into()
        } else {
            "Switch to Annotate Toolbar".into()
        },
        disabled: false,
    });
    cx += annotate_w + gap;

    hits.push(ToolbarHit {
        rect: Rect::from_xywh(cx, cy, btn_w, btn_h),
        action: ToolbarAction::Cancel,
        tooltip: if state.show_shortcut_hints {
            "Cancel (Esc)".into()
        } else {
            "Cancel".into()
        },
        disabled: false,
    });

    ApertureLayout {
        primary_rect,
        subpill_rect: None,
        overflow_rect: None,
        placed_inside,
        hits,
    }
}

/// Computes the exact layout & hit targets of the Aperture Primary Pill,
/// optional Contextual Properties Sub-Pill, and optional `More ▾` overflow popover.
#[allow(clippy::too_many_arguments)]
pub fn compute_aperture_layout(
    selection: Rect,
    release_point: Point,
    monitor_bounds: Rect,
    scale: f32,
    state: &ApertureVisualState,
    doc: &AnnotationDocument,
) -> ApertureLayout {
    let s = |dip: f32| (dip * scale).round() as i32;
    let btn_w = s(36.0);
    let btn_h = s(36.0);
    let gap = s(3.0);
    let pad = s(6.0);
    let div_w = s(9.0);
    let pill_h = s(48.0);
    let copy_w = s(76.0);
    let grip_w = s(18.0);

    // Core 6 tools + More + div + Undo + Redo + div + Editor + Save + Copy + Esc
    let base_w = pad * 2
        + 7 * btn_w
        + 6 * gap
        + div_w
        + 2 * btn_w
        + gap
        + div_w
        + 2 * btn_w
        + 2 * gap
        + copy_w
        + gap
        + btn_w;

    // First test placement to see if we're docked inside a maximized/full-screen selection
    let probe = place_toolbar(
        selection,
        release_point,
        base_w,
        pill_h,
        monitor_bounds,
        s(10.0),
        s(8.0),
    );
    let placed_inside = matches!(
        probe.edge,
        ToolbarPlacementEdge::InsideBottom | ToolbarPlacementEdge::InsideTop
    );
    let total_w = if placed_inside || state.manual_offset.is_some() {
        base_w + grip_w + gap
    } else {
        base_w
    };

    let primary_rect = if let Some(top_left) = state.manual_offset {
        let min_x = monitor_bounds.left + s(6.0);
        let max_x = (monitor_bounds.right - s(6.0) - total_w).max(min_x);
        let min_y = monitor_bounds.top + s(6.0);
        let max_y = (monitor_bounds.bottom - s(6.0) - pill_h).max(min_y);
        Rect::from_xywh(
            top_left.x.clamp(min_x, max_x),
            top_left.y.clamp(min_y, max_y),
            total_w,
            pill_h,
        )
    } else {
        place_toolbar(
            selection,
            release_point,
            total_w,
            pill_h,
            monitor_bounds,
            s(10.0),
            s(8.0),
        )
        .rect
    };

    let mut hits = Vec::with_capacity(32);
    let mut cx = primary_rect.left + pad;
    let cy = primary_rect.top + (pill_h - btn_h) / 2;

    if placed_inside || state.manual_offset.is_some() {
        hits.push(ToolbarHit {
            rect: Rect::from_xywh(cx, cy, grip_w, btn_h),
            action: ToolbarAction::DragGrip,
            tooltip: "Drag to reposition toolbar".into(),
            disabled: false,
        });
        cx += grip_w + gap;
    }

    let primary_tools = [
        ToolKind::Select,
        ToolKind::Arrow,
        ToolKind::Rect,
        ToolKind::Text,
        ToolKind::Step,
        ToolKind::Redact,
    ];
    for tool in primary_tools {
        hits.push(ToolbarHit {
            rect: Rect::from_xywh(cx, cy, btn_w, btn_h),
            action: ToolbarAction::SelectTool(tool),
            tooltip: tool.tooltip(state.show_shortcut_hints),
            disabled: false,
        });
        cx += btn_w + gap;
    }

    // More overflow button
    let more_rect = Rect::from_xywh(cx, cy, btn_w, btn_h);
    hits.push(ToolbarHit {
        rect: more_rect,
        action: ToolbarAction::ToggleOverflow,
        tooltip: if state.show_shortcut_hints {
            "More tools: Ellipse (E), Line (L), Pen (P), Highlight (H)".into()
        } else {
            "More tools: Ellipse, Line, Pen, Highlight".into()
        },
        disabled: false,
    });
    cx += btn_w + div_w;

    // Undo / Redo
    hits.push(ToolbarHit {
        rect: Rect::from_xywh(cx, cy, btn_w, btn_h),
        action: ToolbarAction::Undo,
        tooltip: if state.show_shortcut_hints {
            "Undo (Ctrl+Z)".into()
        } else {
            "Undo".into()
        },
        disabled: !doc.can_undo(),
    });
    cx += btn_w + gap;
    hits.push(ToolbarHit {
        rect: Rect::from_xywh(cx, cy, btn_w, btn_h),
        action: ToolbarAction::Redo,
        tooltip: if state.show_shortcut_hints {
            "Redo (Ctrl+Y)".into()
        } else {
            "Redo".into()
        },
        disabled: !doc.can_redo(),
    });
    cx += btn_w + div_w;

    // Open in Editor / Save / Copy / Cancel
    hits.push(ToolbarHit {
        rect: Rect::from_xywh(cx, cy, btn_w, btn_h),
        action: ToolbarAction::OpenEditor,
        tooltip: if state.show_shortcut_hints {
            "Open in Image Editor (Ctrl+E)".into()
        } else {
            "Open in Image Editor".into()
        },
        disabled: false,
    });
    cx += btn_w + gap;
    hits.push(ToolbarHit {
        rect: Rect::from_xywh(cx, cy, btn_w, btn_h),
        action: ToolbarAction::SaveAs,
        tooltip: if state.show_shortcut_hints {
            "Save PNG As... (Ctrl+S)".into()
        } else {
            "Save PNG As...".into()
        },
        disabled: false,
    });
    cx += btn_w + gap;
    hits.push(ToolbarHit {
        rect: Rect::from_xywh(cx, cy, copy_w, btn_h),
        action: ToolbarAction::CopyAndDone,
        tooltip: if state.show_shortcut_hints {
            "Copy & Finish (Enter / Ctrl+C)".into()
        } else {
            "Copy & Finish".into()
        },
        disabled: false,
    });
    cx += copy_w + gap;
    hits.push(ToolbarHit {
        rect: Rect::from_xywh(cx, cy, btn_w, btn_h),
        action: ToolbarAction::Cancel,
        tooltip: if state.show_shortcut_hints {
            "Cancel (Esc)".into()
        } else {
            "Cancel".into()
        },
        disabled: false,
    });

    // Contextual Properties Sub-Pill (ONLY shown for active drawing tool or selected item)
    let subpill_rect = if let Some(ctx_tool) = state.contextual_tool(doc) {
        let sub_h = s(36.0);
        let sub_gap = s(6.0);
        let sw_sz = s(22.0);
        let step_btn_w = s(22.0);
        let slider_w = s(86.0);
        let readout_w = s(42.0);
        let size_spec = state.contextual_size_spec(doc);
        let size_group_w = if size_spec.is_some() {
            div_w + step_btn_w + gap + slider_w + gap + step_btn_w + gap + readout_w
        } else {
            0
        };
        let has_delete = doc.selected_id().is_some();
        let has_reorder = doc.selected_id().is_some() && doc.len() > 1;
        let reorder_w = if has_reorder {
            div_w + s(26.0) + gap + s(26.0)
        } else {
            0
        };

        let sub_w = match ctx_tool {
            ToolKind::Redact => {
                pad * 2
                    + s(72.0)
                    + gap
                    + s(80.0)
                    + div_w
                    + 2 * sw_sz
                    + gap
                    + size_group_w
                    + reorder_w
                    + if has_delete { div_w + s(28.0) } else { 0 }
            }
            ToolKind::Rect | ToolKind::Text => {
                pad * 2
                    + 5 * sw_sz
                    + 4 * gap
                    + size_group_w
                    + div_w
                    + s(44.0)
                    + reorder_w
                    + if has_delete { div_w + s(28.0) } else { 0 }
            }
            _ => {
                pad * 2
                    + 5 * sw_sz
                    + 4 * gap
                    + size_group_w
                    + reorder_w
                    + if has_delete { div_w + s(28.0) } else { 0 }
            }
        };

        let below_y = primary_rect.bottom + sub_gap;
        let above_y = primary_rect.top - sub_gap - sub_h;
        let sy = if below_y + sub_h <= monitor_bounds.bottom - s(6.0) {
            below_y
        } else if above_y >= monitor_bounds.top + s(6.0) {
            above_y
        } else {
            below_y.min(monitor_bounds.bottom - sub_h - s(4.0))
        };
        let sx = primary_rect.left.clamp(
            monitor_bounds.left + s(6.0),
            (monitor_bounds.right - s(6.0) - sub_w).max(monitor_bounds.left + s(6.0)),
        );
        let sr = Rect::from_xywh(sx, sy, sub_w, sub_h);
        let mut scx = sr.left + pad;
        let scy = sr.top + (sub_h - s(24.0)) / 2;
        let item_h = s(24.0);

        match ctx_tool {
            ToolKind::Redact => {
                hits.push(ToolbarHit {
                    rect: Rect::from_xywh(scx, scy, s(72.0), item_h),
                    action: ToolbarAction::SetRedactMode(RedactMode::Opaque),
                    tooltip: "Opaque Redaction — Irreversible solid pixel fill (Recommended)".into(),
                    disabled: false,
                });
                scx += s(72.0) + gap;
                hits.push(ToolbarHit {
                    rect: Rect::from_xywh(scx, scy, s(80.0), item_h),
                    action: ToolbarAction::SetRedactMode(RedactMode::VisualBlur),
                    tooltip: "Visual Blur — Softening only (not secure redaction)".into(),
                    disabled: false,
                });
                scx += s(80.0) + div_w;
                for (idx, col) in REDACT_SWATCHES.iter().enumerate() {
                    hits.push(ToolbarHit {
                        rect: Rect::from_xywh(scx, sr.top + (sub_h - sw_sz) / 2, sw_sz, sw_sz),
                        action: ToolbarAction::SetColor(*col),
                        tooltip: if idx == 0 {
                            "Solid Obsidian Redaction (#090D14)".into()
                        } else {
                            "Solid White Redaction (#F8FAFC)".into()
                        },
                        disabled: false,
                    });
                    scx += sw_sz + gap;
                }
            }
            _ => {
                let swatch_names = ["Signal Red", "Stillpoint Cyan", "Amber", "Emerald", "White"];
                for (col, name) in INK_PALETTE.iter().zip(swatch_names.iter()) {
                    hits.push(ToolbarHit {
                        rect: Rect::from_xywh(scx, sr.top + (sub_h - sw_sz) / 2, sw_sz, sw_sz),
                        action: ToolbarAction::SetColor(*col),
                        tooltip: format!("{name} ({})", col.to_hex()),
                        disabled: false,
                    });
                    scx += sw_sz + gap;
                }
            }
        }

        if let Some(spec) = size_spec {
            scx += div_w - gap;
            hits.push(ToolbarHit {
                rect: Rect::from_xywh(scx, scy, step_btn_w, item_h),
                action: ToolbarAction::SizeStepDown,
                tooltip: format!("Decrease {} size (-{} {})", spec.label, spec.step as i32, spec.unit),
                disabled: spec.value <= spec.min + 0.01,
            });
            scx += step_btn_w + gap;
            hits.push(ToolbarHit {
                rect: Rect::from_xywh(scx, scy, slider_w, item_h),
                action: ToolbarAction::SizeSlider,
                tooltip: format!(
                    "{}: {} (drag slider or scroll wheel)",
                    spec.label,
                    spec.format_readout()
                ),
                disabled: false,
            });
            scx += slider_w + gap;
            hits.push(ToolbarHit {
                rect: Rect::from_xywh(scx, scy, step_btn_w, item_h),
                action: ToolbarAction::SizeStepUp,
                tooltip: format!("Increase {} size (+{} {})", spec.label, spec.step as i32, spec.unit),
                disabled: spec.value >= spec.max - 0.01,
            });
            scx += step_btn_w + gap + readout_w;
        }

        if ctx_tool == ToolKind::Rect {
            scx += div_w - gap;
            hits.push(ToolbarHit {
                rect: Rect::from_xywh(scx, scy, s(44.0), item_h),
                action: ToolbarAction::ToggleRectFill,
                tooltip: "Toggle subtle translucent fill".into(),
                disabled: false,
            });
            scx += s(44.0) + gap;
        } else if ctx_tool == ToolKind::Text {
            scx += div_w - gap;
            hits.push(ToolbarHit {
                rect: Rect::from_xywh(scx, scy, s(44.0), item_h),
                action: ToolbarAction::ToggleTextPill,
                tooltip: "Toggle high-contrast text backdrop".into(),
                disabled: false,
            });
            scx += s(44.0) + gap;
        }

        if has_reorder {
            let zpos = doc.selected_z_position();
            let at_back = zpos.is_some_and(|(i, _)| i == 0);
            let at_front = zpos.is_some_and(|(i, len)| i + 1 >= len);
            scx += div_w - gap;
            hits.push(ToolbarHit {
                rect: Rect::from_xywh(scx, scy, s(26.0), item_h),
                action: ToolbarAction::Reorder(ZOrderAction::SendBackward),
                tooltip: if state.show_shortcut_hints {
                    "Send Backward (Ctrl+[)".into()
                } else {
                    "Send Backward".into()
                },
                disabled: at_back,
            });
            scx += s(26.0) + gap;
            hits.push(ToolbarHit {
                rect: Rect::from_xywh(scx, scy, s(26.0), item_h),
                action: ToolbarAction::Reorder(ZOrderAction::BringForward),
                tooltip: if state.show_shortcut_hints {
                    "Bring Forward (Ctrl+])".into()
                } else {
                    "Bring Forward".into()
                },
                disabled: at_front,
            });
            scx += s(26.0) + gap;
        }

        if has_delete {
            scx += div_w - gap;
            hits.push(ToolbarHit {
                rect: Rect::from_xywh(scx, scy, s(28.0), item_h),
                action: ToolbarAction::DeleteSelected,
                tooltip: if state.show_shortcut_hints {
                    "Delete Selected (Del)".into()
                } else {
                    "Delete Selected".into()
                },
                disabled: false,
            });
        }

        Some(sr)
    } else {
        None
    };

    // Overflow `More ▾` popover (4 secondary tools)
    let overflow_rect = if state.overflow_open {
        let ov_tools = [
            ToolKind::Ellipse,
            ToolKind::Line,
            ToolKind::Pen,
            ToolKind::Highlight,
        ];
        let ov_w = pad * 2 + 4 * btn_w + 3 * gap;
        let ov_h = s(48.0);
        let below_y = primary_rect.bottom + s(6.0);
        let above_y = primary_rect.top - s(6.0) - ov_h;
        let oy = if above_y >= monitor_bounds.top + s(6.0) {
            above_y
        } else {
            below_y.min(monitor_bounds.bottom - ov_h - s(4.0))
        };
        let ox = (more_rect.left - ov_w / 2 + btn_w / 2).clamp(
            monitor_bounds.left + s(6.0),
            (monitor_bounds.right - s(6.0) - ov_w).max(monitor_bounds.left + s(6.0)),
        );
        let or = Rect::from_xywh(ox, oy, ov_w, ov_h);
        let mut ocx = or.left + pad;
        let ocy = or.top + (ov_h - btn_h) / 2;
        for tool in ov_tools {
            hits.push(ToolbarHit {
                rect: Rect::from_xywh(ocx, ocy, btn_w, btn_h),
                action: ToolbarAction::SelectTool(tool),
                tooltip: tool.tooltip(state.show_shortcut_hints),
                disabled: false,
            });
            ocx += btn_w + gap;
        }
        Some(or)
    } else {
        None
    };

    ApertureLayout {
        primary_rect,
        subpill_rect,
        overflow_rect,
        placed_inside,
        hits,
    }
}

/// Renders the Aperture Primary Pill, Contextual Sub-Pill, Overflow Popover, and Tooltip.
#[allow(clippy::too_many_arguments)]
pub fn render_aperture_toolbar(
    factory: &ID2D1Factory1,
    ctx: &ID2D1DeviceContext,
    dwrite: &IDWriteFactory,
    vb: Rect,
    monitor_bounds: Rect,
    scale: f32,
    theme: &ThemeColors,
    state: &ApertureVisualState,
    doc: &AnnotationDocument,
    layout: &ApertureLayout,
    round_stroke: Option<&ID2D1StrokeStyle>,
) {
    let to_local = |r: Rect| D2D_RECT_F {
        left: (r.left - vb.left) as f32,
        top: (r.top - vb.top) as f32,
        right: (r.right - vb.left) as f32,
        bottom: (r.bottom - vb.top) as f32,
    };

    unsafe {
        let Ok(pill_bg) = ctx.CreateSolidColorBrush(&theme.pill_bg, None) else { return };
        let Ok(sub_bg) = ctx.CreateSolidColorBrush(&theme.subpill_bg, None) else { return };
        let Ok(border) = ctx.CreateSolidColorBrush(&theme.pill_border, None) else { return };
        let Ok(accent) = ctx.CreateSolidColorBrush(&theme.accent, None) else { return };
        let Ok(hover_b) = ctx.CreateSolidColorBrush(&theme.hover_bg, None) else { return };
        let Ok(active_b) = ctx.CreateSolidColorBrush(&theme.active_bg, None) else { return };
        let Ok(text_b) = ctx.CreateSolidColorBrush(&theme.text, None) else { return };
        let Ok(muted_b) = ctx.CreateSolidColorBrush(&theme.muted, None) else { return };
        let Ok(primary_b) = ctx.CreateSolidColorBrush(&theme.primary_btn, None) else { return };
        let Ok(primary_h) = ctx.CreateSolidColorBrush(&theme.primary_btn_hover, None) else { return };
        let Ok(primary_t) = ctx.CreateSolidColorBrush(&theme.primary_btn_text, None) else { return };
        let Ok(danger_b) = ctx.CreateSolidColorBrush(&theme.danger_btn, None) else { return };
        let Ok(tip_bg) = ctx.CreateSolidColorBrush(&theme.tooltip_bg, None) else { return };
        let Ok(tip_txt) = ctx.CreateSolidColorBrush(&rgba_f(241, 246, 252, 1.0), None) else { return };

        let ui_fmt = create_ui_text_format(dwrite, 11.5 * scale, true, true);
        let tip_fmt = create_ui_text_format(dwrite, 11.0 * scale, false, true);

        // Draw Primary Pill background with soft optical drop shadow
        let pr = to_local(layout.primary_rect);
        if let Ok(shadow_b) = ctx.CreateSolidColorBrush(&rgba_f(4, 8, 16, 0.34), None) {
            let spr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: pr.left,
                    top: pr.top + 3.0 * scale,
                    right: pr.right,
                    bottom: pr.bottom + 3.5 * scale,
                },
                radiusX: 11.5 * scale,
                radiusY: 11.5 * scale,
            };
            ctx.FillRoundedRectangle(&spr, &shadow_b);
        }
        let prr = D2D1_ROUNDED_RECT {
            rect: pr,
            radiusX: 11.0 * scale,
            radiusY: 11.0 * scale,
        };
        ctx.FillRoundedRectangle(&prr, &pill_bg);
        ctx.DrawRoundedRectangle(&prr, &border, 1.15 * scale, None);

        // Draw Contextual Sub-Pill background (if visible)
        if let Some(sr_world) = layout.subpill_rect {
            let sr = to_local(sr_world);
            if let Ok(shadow_b) = ctx.CreateSolidColorBrush(&rgba_f(4, 8, 16, 0.28), None) {
                let ssr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: sr.left,
                        top: sr.top + 2.5 * scale,
                        right: sr.right,
                        bottom: sr.bottom + 3.0 * scale,
                    },
                    radiusX: 9.5 * scale,
                    radiusY: 9.5 * scale,
                };
                ctx.FillRoundedRectangle(&ssr, &shadow_b);
            }
            let srr = D2D1_ROUNDED_RECT {
                rect: sr,
                radiusX: 9.0 * scale,
                radiusY: 9.0 * scale,
            };
            ctx.FillRoundedRectangle(&srr, &sub_bg);
            ctx.DrawRoundedRectangle(&srr, &border, 1.0 * scale, None);
        }

        // Draw Overflow Popover background (if open)
        if let Some(or_world) = layout.overflow_rect {
            let or = to_local(or_world);
            let orr = D2D1_ROUNDED_RECT {
                rect: or,
                radiusX: 9.0 * scale,
                radiusY: 9.0 * scale,
            };
            ctx.FillRoundedRectangle(&orr, &pill_bg);
            ctx.DrawRoundedRectangle(&orr, &accent, 1.15 * scale, None);
        }

        let current_color = doc
            .selected_item()
            .map(|i| i.color)
            .unwrap_or_else(|| {
                if state.active_tool == ToolKind::Redact {
                    state.active_redact_color
                } else {
                    state.active_color
                }
            });
        let current_redact_mode = match doc.selected_item().map(|i| &i.shape) {
            Some(stillpoint_annotate::AnnotationShape::Redact { mode, .. }) => *mode,
            _ => state.redact_mode,
        };

        let overflow_tool_active = matches!(
            state.active_tool,
            ToolKind::Ellipse | ToolKind::Line | ToolKind::Pen | ToolKind::Highlight
        );

        let mut hovered_tip: Option<(Rect, &str)> = None;

        for hit in &layout.hits {
            let r = to_local(hit.rect);
            let is_hovered = state.hovered_action.as_ref() == Some(&hit.action) && !hit.disabled;
            if is_hovered {
                hovered_tip = Some((hit.rect, hit.tooltip.as_str()));
            }
            let rr = D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: 6.0 * scale,
                radiusY: 6.0 * scale,
            };

            match hit.action {
                ToolbarAction::Record(ref chip) => {
                    let Some((label, _, _, on)) = state.recording.as_ref().map(|r| r.describe(chip)) else { continue };
                    let start = *chip == RecordChip::Start;
                    if let RecordChip::Mode(mode) = chip {
                        // One outline around the three modes; the active one is filled.
                        if *mode == RecordMode::ALL[0] {
                            let group = layout.hits.iter().filter(|h| matches!(h.action, ToolbarAction::Record(RecordChip::Mode(_))));
                            let right = group.map(|h| to_local(h.rect).right).fold(r.right, f32::max);
                            let outline = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { right, ..r }, ..rr };
                            ctx.DrawRoundedRectangle(&outline, &border, 1.0 * scale, None);
                        }
                        if on {
                            ctx.FillRoundedRectangle(&rr, &active_b);
                            ctx.DrawRoundedRectangle(&rr, &accent, 1.15 * scale, None);
                        } else if is_hovered {
                            ctx.FillRoundedRectangle(&rr, &hover_b);
                        }
                        if let Some(ref f) = ui_fmt {
                            let wtxt: Vec<u16> = label.encode_utf16().collect();
                            let brush = if on { &accent } else { &text_b };
                            ctx.DrawText(&wtxt, f, &r, brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                        }
                        continue;
                    }
                    if start {
                        ctx.FillRoundedRectangle(&rr, if hit.disabled { &active_b } else if is_hovered { &primary_h } else { &primary_b });
                    } else {
                        if is_hovered {
                            ctx.FillRoundedRectangle(&rr, &hover_b);
                        }
                        ctx.DrawRoundedRectangle(&rr, if on { &accent } else { &border }, 1.0 * scale, None);
                    }
                    if let Some(ref f) = ui_fmt {
                        let wtxt: Vec<u16> = label.encode_utf16().collect();
                        let brush = if hit.disabled { &muted_b } else if start { &primary_t } else { &text_b };
                        ctx.DrawText(&wtxt, f, &r, brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                    }
                }
                ToolbarAction::DragGrip => {
                    if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    draw_icon(
                        factory,
                        ctx,
                        IconKind::Grip,
                        r,
                        &muted_b,
                        &accent,
                        round_stroke,
                    );
                }
                ToolbarAction::SelectTool(tool) => {
                    let is_active = state.active_tool == tool;
                    if is_active {
                        ctx.FillRoundedRectangle(&rr, &active_b);
                        ctx.DrawRoundedRectangle(&rr, &accent, 1.15 * scale, None);
                    } else if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    let icon_b = if is_active { &accent } else { &text_b };
                    draw_icon(
                        factory,
                        ctx,
                        IconKind::Tool(tool),
                        r,
                        icon_b,
                        &accent,
                        round_stroke,
                    );
                }
                ToolbarAction::ToggleOverflow => {
                    if state.overflow_open || overflow_tool_active {
                        ctx.FillRoundedRectangle(&rr, &active_b);
                        ctx.DrawRoundedRectangle(&rr, &accent, 1.15 * scale, None);
                    } else if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    let icon = if overflow_tool_active {
                        IconKind::Tool(state.active_tool)
                    } else {
                        IconKind::More
                    };
                    let icon_b = if state.overflow_open || overflow_tool_active {
                        &accent
                    } else {
                        &text_b
                    };
                    draw_icon(factory, ctx, icon, r, icon_b, &accent, round_stroke);
                }
                ToolbarAction::Undo => {
                    if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    let b = if hit.disabled { &muted_b } else { &text_b };
                    draw_icon(factory, ctx, IconKind::Undo, r, b, &accent, round_stroke);
                }
                ToolbarAction::Redo => {
                    if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    let b = if hit.disabled { &muted_b } else { &text_b };
                    draw_icon(factory, ctx, IconKind::Redo, r, b, &accent, round_stroke);
                }
                ToolbarAction::OpenEditor => {
                    if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    draw_icon(factory, ctx, IconKind::Editor, r, &text_b, &accent, round_stroke);
                }
                ToolbarAction::SaveAs => {
                    if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    draw_icon(factory, ctx, IconKind::Save, r, &text_b, &accent, round_stroke);
                }
                ToolbarAction::UpgradeToAnnotate => {
                    if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    ctx.DrawRoundedRectangle(&rr, &border, 0.9 * scale, None);
                    if let Some(ref f) = ui_fmt {
                        let wtxt: Vec<u16> = "Annotate".encode_utf16().collect();
                        ctx.DrawText(
                            &wtxt,
                            f,
                            &r,
                            &text_b,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }
                ToolbarAction::CopyAndDone => {
                    ctx.FillRoundedRectangle(&rr, if is_hovered { &primary_h } else { &primary_b });
                    if let Some(ref f) = ui_fmt {
                        let lbl = if state.quick_adjust_mode {
                            if state.show_shortcut_hints { "Capture ↵" } else { "Capture" }
                        } else if state.show_shortcut_hints {
                            "Copy ↵"
                        } else {
                            "Copy"
                        };
                        let wtxt: Vec<u16> = lbl.encode_utf16().collect();
                        ctx.DrawText(
                            &wtxt,
                            f,
                            &r,
                            &primary_t,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }
                ToolbarAction::Cancel => {
                    if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    draw_icon(factory, ctx, IconKind::Cancel, r, &muted_b, &accent, round_stroke);
                }
                ToolbarAction::SetColor(col) => {
                    let cx = (r.left + r.right) * 0.5;
                    let cy = (r.top + r.bottom) * 0.5;
                    let rad = ((r.right - r.left) * 0.36).max(5.0);
                    if let Ok(sb) = ctx.CreateSolidColorBrush(&color_to_d2d(col), None) {
                        ctx.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2 { X: cx, Y: cy },
                                radiusX: rad,
                                radiusY: rad,
                            },
                            &sb,
                        );
                    }
                    let ring_b = if current_color == col {
                        &accent
                    } else if is_hovered {
                        &text_b
                    } else {
                        &border
                    };
                    let ring_w = if current_color == col { 2.0 * scale } else { 1.0 * scale };
                    ctx.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: cx, Y: cy },
                            radiusX: rad + 1.5 * scale,
                            radiusY: rad + 1.5 * scale,
                        },
                        ring_b,
                        ring_w,
                        None,
                    );
                }
                ToolbarAction::SizeStepDown | ToolbarAction::SizeStepUp => {
                    if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    let icon = if hit.action == ToolbarAction::SizeStepDown {
                        IconKind::ZoomOut
                    } else {
                        IconKind::ZoomIn
                    };
                    draw_icon(
                        factory,
                        ctx,
                        icon,
                        r,
                        if hit.disabled { &muted_b } else { &text_b },
                        &accent,
                        round_stroke,
                    );
                    // Draw exact numeric readout right next to SizeStepUp
                    if hit.action == ToolbarAction::SizeStepUp {
                        if let (Some(spec), Some(f)) = (state.contextual_size_spec(doc), &ui_fmt) {
                            let lr = D2D_RECT_F {
                                left: r.right + 3.0 * scale,
                                top: r.top,
                                right: r.right + 44.0 * scale,
                                bottom: r.bottom,
                            };
                            let lbl = spec.format_readout();
                            let wtxt: Vec<u16> = lbl.encode_utf16().collect();
                            ctx.DrawText(
                                &wtxt,
                                f,
                                &lr,
                                &text_b,
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                        }
                    }
                }
                ToolbarAction::SizeSlider => {
                    if let Some(spec) = state.contextual_size_spec(doc) {
                        draw_contextual_size_slider(
                            ctx,
                            r,
                            spec,
                            current_color,
                            &border,
                            &accent,
                            &text_b,
                            is_hovered,
                            scale,
                        );
                    }
                }
                ToolbarAction::Reorder(zact) => {
                    if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    let icon = match zact {
                        ZOrderAction::BringForward => IconKind::BringForward,
                        ZOrderAction::SendBackward => IconKind::SendBackward,
                        ZOrderAction::BringToFront => IconKind::BringToFront,
                        ZOrderAction::SendToBack => IconKind::SendToBack,
                    };
                    draw_icon(
                        factory,
                        ctx,
                        icon,
                        r,
                        if hit.disabled { &muted_b } else { &text_b },
                        &accent,
                        round_stroke,
                    );
                }
                ToolbarAction::ToggleRectFill => {
                    if state.rect_filled {
                        ctx.FillRoundedRectangle(&rr, &active_b);
                        ctx.DrawRoundedRectangle(&rr, &accent, 1.0 * scale, None);
                    } else if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    if let Some(ref f) = ui_fmt {
                        let wtxt: Vec<u16> = "Fill".encode_utf16().collect();
                        ctx.DrawText(
                            &wtxt,
                            f,
                            &r,
                            if state.rect_filled { &accent } else { &muted_b },
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }
                ToolbarAction::ToggleTextPill => {
                    if state.text_pill {
                        ctx.FillRoundedRectangle(&rr, &active_b);
                        ctx.DrawRoundedRectangle(&rr, &accent, 1.0 * scale, None);
                    } else if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    if let Some(ref f) = ui_fmt {
                        let wtxt: Vec<u16> = "Pill".encode_utf16().collect();
                        ctx.DrawText(
                            &wtxt,
                            f,
                            &r,
                            if state.text_pill { &accent } else { &muted_b },
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }
                ToolbarAction::SetRedactMode(mode) => {
                    let is_active = current_redact_mode == mode;
                    if is_active {
                        ctx.FillRoundedRectangle(&rr, &active_b);
                        ctx.DrawRoundedRectangle(&rr, &accent, 1.0 * scale, None);
                    } else if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &hover_b);
                    }
                    if let Some(ref f) = ui_fmt {
                        let lbl = match mode {
                            RedactMode::Opaque => "Opaque",
                            RedactMode::VisualBlur => "Blur (vis)",
                        };
                        let wtxt: Vec<u16> = lbl.encode_utf16().collect();
                        ctx.DrawText(
                            &wtxt,
                            f,
                            &r,
                            if is_active { &accent } else { &muted_b },
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }
                ToolbarAction::DeleteSelected => {
                    if is_hovered {
                        ctx.FillRoundedRectangle(&rr, &danger_b);
                    }
                    draw_icon(
                        factory,
                        ctx,
                        IconKind::Delete,
                        r,
                        if is_hovered { &primary_t } else { &muted_b },
                        &accent,
                        round_stroke,
                    );
                }
            }
        }

        // Draw floating hover tooltip cleanly inside monitor bounds
        if let (Some((target, text)), Some(tf)) = (hovered_tip, &tip_fmt) {
            let tw = ((text.chars().count() as f32 * 6.5 + 18.0) * scale).max(70.0 * scale);
            let th = 24.0 * scale;
            let mid_x = ((target.left + target.right) as f32 * 0.5) - vb.left as f32;
            let mon_l = (monitor_bounds.left - vb.left) as f32 + 6.0 * scale;
            let mon_r = (monitor_bounds.right - vb.left) as f32 - 6.0 * scale;
            let mon_t = (monitor_bounds.top - vb.top) as f32 + 6.0 * scale;

            let tx = (mid_x - tw * 0.5).clamp(mon_l, (mon_r - tw).max(mon_l));
            let above = (target.top - vb.top) as f32 - th - 6.0 * scale;
            let below = (target.bottom - vb.top) as f32 + 6.0 * scale;
            let ty = if above >= mon_t { above } else { below };

            let tr = D2D_RECT_F {
                left: tx,
                top: ty,
                right: tx + tw,
                bottom: ty + th,
            };
            let trr = D2D1_ROUNDED_RECT {
                rect: tr,
                radiusX: 5.0 * scale,
                radiusY: 5.0 * scale,
            };
            ctx.FillRoundedRectangle(&trr, &tip_bg);
            ctx.DrawRoundedRectangle(&trr, &border, 0.9 * scale, None);
            let wtxt: Vec<u16> = text.encode_utf16().collect();
            ctx.DrawText(
                &wtxt,
                tf,
                &tr,
                &tip_txt,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}
