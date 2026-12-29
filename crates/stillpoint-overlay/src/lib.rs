//! Native Win32 PerMonitorV2 + Direct3D11 + Direct2D + DirectWrite frozen-desktop
//! capture overlay & sleek standalone Image Editor.
//!
//! Stage 2 upgrades:
//! - Fixes Stage 1 alternating 2nd-capture bug (zero stranded `WM_QUIT` messages)
//! - Preserves immediate, toolbar-free Quick Capture workflow
//! - Full Aperture split-pill + Contextual Properties Sub-Pill + `More ▾` overflow
//!   + hover tooltips + optional shortcut hints
//! - Full Focus Strip keyboard ergonomics (`Space`/`Tab`/`M` pre-commit;
//!   `V/A/R/E/L/P/T/N/H/X`, scroll-wheel sizing, `Ctrl+Z/Y`, `Ctrl+C/S/E`, `Enter`, `Esc`)
//! - 8-handle selection adjustment + editable annotation objects + inline text
//! - Guaranteed irreversible flattened opaque redaction via `flatten_annotations_high_quality`

pub mod aperture_ui;
pub mod browser_target;
pub mod d2d_draw;
pub mod editor;
mod icons;
mod marks;
mod record_bar;

use crate::browser_target::{BrowserTargetCache, HoverTarget};

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use stillpoint_annotate::{
    AnnotationDocument, AnnotationItem, AnnotationShape, ColorRgba, HandleKind, INK_PALETTE,
    PointF, REDACT_SWATCHES, RectF, RedactMode, ToolKind, ToolSizing, ZOrderAction, snap_45_deg,
};
use stillpoint_capture::FrozenDesktop;
use stillpoint_core::geometry::{frame_around, frame_thickness};
use stillpoint_core::{MonitorInfo, Point, Rect, SelectionEngine, SelectionState};
use stillpoint_windows::{
    WindowSnapshot, current_foreground_window, enumerate_monitors, flush_dwm,
    is_system_dark_mode, pick_save_image_dialog, restore_foreground_window,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_LAYER_PARAMETERS1, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device,
    ID2D1DeviceContext, ID2D1Factory1, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE,
    VK_LEFT, VK_M, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, FindWindowW, GWLP_USERDATA, GetCursorPos, GetMessageW, GetWindowLongPtrW,
    HWND_TOPMOST, IsWindowVisible,
    IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE,
    IDC_SIZEWE, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
    SWP_SHOWWINDOW, SetCursor, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, WDA_EXCLUDEFROMCAPTURE,
    TranslateMessage, WM_CHAR, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_QUIT, WM_RBUTTONDOWN, WM_SETCURSOR,
    WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{Interface, PCWSTR, w};
use windows_numerics::{Matrix3x2, Vector2};

pub use d2d_draw::flatten_annotations_high_quality;
pub use icons::draw_icon_software;
pub use record_bar::{RecordChip, RecordMode, RecordingBar};
pub use editor::{
    EditorLaunchOptions, OpenEditor, open_editors, run_editor_workflow_self_test, run_image_editor,
};

/// The graphics card. Without one, Windows answers with its software renderer, which rounds
/// differently. Tests use that one everywhere with `STILLPOINT_TEST_SOFTWARE_GRAPHICS=1`.
pub(crate) fn driver_type() -> D3D_DRIVER_TYPE {
    #[cfg(test)]
    if std::env::var_os("STILLPOINT_TEST_SOFTWARE_GRAPHICS").is_some() {
        return windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
    }
    D3D_DRIVER_TYPE_HARDWARE
}

/// Whether Windows draws with the processor, as on a computer without a graphics card. By the
/// numbers of the "Microsoft Basic Render Driver": where it also serves the screen, it does not
/// have `DXGI_ADAPTER_FLAG_SOFTWARE`.
#[cfg(test)]
pub(crate) fn is_software(device: &ID3D11Device) -> bool {
    let about = unsafe { device.cast::<IDXGIDevice>().unwrap().GetAdapter().unwrap().GetDesc() }.unwrap();
    (about.VendorId, about.DeviceId) == (0x1414, 0x8c)
}

/// Whether a capture overlay is showing on the caller's desktop.
pub fn capture_in_progress() -> bool {
    unsafe { FindWindowW(OVERLAY_CLASS, None) }
        .is_ok_and(|h| !h.0.is_null() && unsafe { IsWindowVisible(h) }.as_bool())
}

use crate::aperture_ui::{
    ApertureLayout, ApertureVisualState, ToolbarAction, compute_aperture_layout,
    compute_quick_adjust_layout, render_aperture_toolbar,
};
use crate::d2d_draw::{ThemeColors, create_round_stroke_style, draw_annotation_d2d};

#[derive(Debug, Clone)]
pub enum CommitAction {
    DefaultOutput,
    SaveAs(PathBuf),
    OpenInEditor,
    /// Record the selection with these options.
    Record(stillpoint_core::recording::RecordingOptions),
}

#[derive(Debug, Clone)]
pub enum OverlayOutcome {
    Committed {
        rect: Rect,
        was_window_pick: bool,
        picked_hwnd: Option<isize>,
        picked_pid: Option<u32>,
        annotate_mode: bool,
        annotations: AnnotationDocument,
        action: CommitAction,
    },
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct OverlayOptions {
    pub start_in_annotate_mode: bool,
    /// When `true` and capturing in Quick mode, keeps the selection open after release
    /// with movable/resizable boundaries and compact confirmation controls (no full annotation toolbar).
    pub quick_capture_adjustable: bool,
    pub show_magnifier: bool,
    pub drag_threshold_dip: f32,
    pub show_shortcut_hints: bool,
    pub dark_theme: Option<bool>,
    pub default_color_hex: Option<String>,
    pub default_stroke_size: Option<String>,
    pub default_stroke_width_px: Option<f32>,
    pub default_font_size_px: Option<f32>,
    pub default_highlight_width_px: Option<f32>,
    pub default_redaction_mode: Option<String>,
    /// Choose what to record instead of taking a screenshot.
    pub recording: Option<RecordingBar>,
    /// Mark the area for a scrolling capture instead of taking a screenshot.
    pub scrolling: bool,
    /// Starts with this area selected.
    pub preselected: Option<Rect>,
    /// Keeps the overlay out of screen captures, so that a running recording goes on showing
    /// the desktop behind it.
    pub hide_from_capture: bool,
}

impl Default for OverlayOptions {
    fn default() -> Self {
        Self {
            start_in_annotate_mode: false,
            quick_capture_adjustable: false,
            show_magnifier: false,
            drag_threshold_dip: 4.0,
            show_shortcut_hints: true,
            dark_theme: None,
            default_color_hex: None,
            default_stroke_size: None,
            default_stroke_width_px: None,
            default_font_size_px: None,
            default_highlight_width_px: None,
            default_redaction_mode: None,
            recording: None,
            scrolling: false,
            preselected: None,
            hide_from_capture: false,
        }
    }
}

struct D2DRenderer {
    d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    ctx: ID2D1DeviceContext,
    swap_chain: IDXGISwapChain1,
    _target_bitmap: ID2D1Bitmap1,
    desktop_bitmap: ID2D1Bitmap1,
    dwrite: IDWriteFactory,
    mono_font: IDWriteTextFormat,
    round_stroke: Option<ID2D1StrokeStyle>,
    scrim_brush: ID2D1SolidColorBrush,
    halo_brush: ID2D1SolidColorBrush,
    accent_brush: ID2D1SolidColorBrush,
    annotate_accent_brush: ID2D1SolidColorBrush,
    drag_fill_brush: ID2D1SolidColorBrush,
    pill_bg_brush: ID2D1SolidColorBrush,
    pill_border_brush: ID2D1SolidColorBrush,
    text_brush: ID2D1SolidColorBrush,
    attention_brush: ID2D1SolidColorBrush,
    white_brush: ID2D1SolidColorBrush,
    theme: ThemeColors,
}

impl D2DRenderer {
    fn new(hwnd: HWND, frozen: &FrozenDesktop, scale: f32, dark: bool) -> Result<Self, String> {
        let vb = frozen.virtual_bounds();
        let w = vb.width() as u32;
        let h = vb.height() as u32;
        let theme = ThemeColors::for_mode(dark);

        let d3d_device: ID3D11Device = match frozen {
            FrozenDesktop::DxgiSingle(o) => o.device.clone(),
            FrozenDesktop::Cpu { .. } => {
                let mut dev = None;
                unsafe {
                    D3D11CreateDevice(
                        None,
                        driver_type(),
                        windows::Win32::Foundation::HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut dev),
                        None,
                        None,
                    )
                    .map_err(|e| format!("D3D11CreateDevice(overlay) failed: {e}"))?;
                }
                dev.ok_or("D3D11CreateDevice returned None")?
            }
        };

        let dxgi_device: IDXGIDevice = d3d_device
            .cast()
            .map_err(|e| format!("IDXGIDevice cast failed: {e}"))?;

        let d2d_factory: ID2D1Factory1 = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?
        };
        let d2d_device = unsafe {
            d2d_factory
                .CreateDevice(&dxgi_device)
                .map_err(|e| format!("D2D CreateDevice failed: {e}"))?
        };
        let ctx = unsafe {
            d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| format!("CreateDeviceContext failed: {e}"))?
        };
        unsafe {
            ctx.SetDpi(96.0, 96.0);
        }

        let adapter = unsafe {
            dxgi_device
                .GetAdapter()
                .map_err(|e| format!("GetAdapter failed: {e}"))?
        };
        let factory: IDXGIFactory2 = unsafe {
            adapter
                .GetParent()
                .map_err(|e| format!("GetParent(IDXGIFactory2) failed: {e}"))?
        };

        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };

        let swap_chain = unsafe {
            factory
                .CreateSwapChainForHwnd(&d3d_device, hwnd, &sc_desc, None, None)
                .map_err(|e| format!("CreateSwapChainForHwnd failed: {e}"))?
        };

        let back_buffer: IDXGISurface = unsafe {
            swap_chain
                .GetBuffer(0)
                .map_err(|e| format!("SwapChain GetBuffer failed: {e}"))?
        };

        let target_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };

        let target_bitmap = unsafe {
            ctx.CreateBitmapFromDxgiSurface(&back_buffer, Some(&target_props))
                .map_err(|e| format!("CreateBitmapFromDxgiSurface(target) failed: {e}"))?
        };
        unsafe {
            ctx.SetTarget(&target_bitmap);
        }

        let desktop_bitmap = match frozen {
            FrozenDesktop::DxgiSingle(o) => {
                let surface: IDXGISurface = o
                    .texture
                    .cast()
                    .map_err(|e| format!("Cast frozen texture to IDXGISurface failed: {e}"))?;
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
                unsafe {
                    ctx.CreateBitmapFromDxgiSurface(&surface, Some(&src_props))
                        .map_err(|e| format!("CreateBitmapFromDxgiSurface(frozen) failed: {e}"))?
                }
            }
            FrozenDesktop::Cpu { desktop, .. } => {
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
                let size = D2D_SIZE_U {
                    width: desktop.image.width,
                    height: desktop.image.height,
                };
                unsafe {
                    ctx.CreateBitmap(
                        size,
                        Some(desktop.image.bgra.as_ptr() as *const c_void),
                        desktop.image.width * 4,
                        &src_props,
                    )
                    .map_err(|e| format!("CreateBitmap(CPU desktop) failed: {e}"))?
                }
            }
        };

        let dwrite: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?
        };
        let mono_font = unsafe {
            let f = dwrite
                .CreateTextFormat(
                    w!("Cascadia Mono"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    12.0 * scale,
                    w!("en-US"),
                )
                .map_err(|e| format!("CreateTextFormat(mono) failed: {e}"))?;
            let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            f
        };

        let make_brush = |c: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush, String> {
            unsafe {
                ctx.CreateSolidColorBrush(&c, None)
                    .map_err(|e| format!("CreateSolidColorBrush failed: {e}"))
            }
        };

        let scrim_brush = make_brush(D2D1_COLOR_F {
            r: 0.039,
            g: 0.055,
            b: 0.086,
            a: 0.44,
        })?;
        let halo_brush = make_brush(D2D1_COLOR_F {
            r: 0.035,
            g: 0.051,
            b: 0.078,
            a: 0.88,
        })?;
        let accent_brush = make_brush(theme.accent)?;
        let annotate_accent_brush = make_brush(D2D1_COLOR_F {
            r: 0.490,
            g: 0.827,
            b: 0.988,
            a: 1.0,
        })?;
        let drag_fill_brush = make_brush(theme.accent_soft)?;
        let pill_bg_brush = make_brush(theme.pill_bg)?;
        let pill_border_brush = make_brush(theme.pill_border)?;
        let text_brush = make_brush(theme.text)?;
        // Amber that stays readable on the light and on the dark badge.
        let attention_brush = make_brush(if dark { d2d_draw::rgba_f(251, 191, 36, 1.0) } else { d2d_draw::rgba_f(180, 83, 9, 1.0) })?;
        let white_brush = make_brush(D2D1_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        })?;
        let round_stroke = create_round_stroke_style(&d2d_factory);

        Ok(Self {
            d2d_factory,
            _d2d_device: d2d_device,
            ctx,
            swap_chain,
            _target_bitmap: target_bitmap,
            desktop_bitmap,
            dwrite,
            mono_font,
            round_stroke,
            scrim_brush,
            halo_brush,
            accent_brush,
            annotate_accent_brush,
            drag_fill_brush,
            pill_bg_brush,
            pill_border_brush,
            text_brush,
            attention_brush,
            white_brush,
            theme,
        })
    }

    fn draw_magnifier(&self, vb: Rect, cursor: Point, scale: f32) {
        let vw = vb.width() as f32;
        let vh = vb.height() as f32;
        let cx_local = (cursor.x - vb.left) as f32;
        let cy_local = (cursor.y - vb.top) as f32;

        let radius = 58.0 * scale;
        let offset = 28.0 * scale;
        let mut lx = cx_local + offset + radius;
        let mut ly = cy_local + offset + radius;
        if lx + radius + 12.0 * scale > vw {
            lx = cx_local - offset - radius;
        }
        if ly + radius + 34.0 * scale > vh {
            ly = cy_local - offset - radius;
        }
        let lx_min = radius + 8.0 * scale;
        let lx_max = (vw - radius - 8.0 * scale).max(lx_min);
        let ly_min = radius + 8.0 * scale;
        let ly_max = (vh - radius - 34.0 * scale).max(ly_min);
        lx = lx.clamp(lx_min, lx_max);
        ly = ly.clamp(ly_min, ly_max);

        let sample_half = 8.0_f32;
        let src_rect = D2D_RECT_F {
            left: (cx_local - sample_half).clamp(0.0, (vw - 1.0).max(0.0)),
            top: (cy_local - sample_half).clamp(0.0, (vh - 1.0).max(0.0)),
            right: (cx_local + sample_half).clamp(1.0, vw.max(1.0)),
            bottom: (cy_local + sample_half).clamp(1.0, vh.max(1.0)),
        };
        let dst_rect = D2D_RECT_F {
            left: lx - radius,
            top: ly - radius,
            right: lx + radius,
            bottom: ly + radius,
        };

        let ellipse = D2D1_ELLIPSE {
            point: Vector2 { X: lx, Y: ly },
            radiusX: radius,
            radiusY: radius,
        };

        unsafe {
            if let Ok(geom) = self.d2d_factory.CreateEllipseGeometry(&ellipse) {
                let mut lp = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: dst_rect,
                    geometricMask: std::mem::ManuallyDrop::new(Some(geom.into())),
                    maskAntialiasMode:
                        windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: Matrix3x2::identity(),
                    opacity: 1.0,
                    opacityBrush: std::mem::ManuallyDrop::new(None),
                    layerOptions: windows::Win32::Graphics::Direct2D::D2D1_LAYER_OPTIONS1_NONE,
                };
                self.ctx.PushLayer(&lp, None);
                self.ctx.DrawBitmap(
                    &self.desktop_bitmap,
                    Some(&dst_rect),
                    1.0,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    Some(&src_rect),
                    None,
                );
                self.ctx.PopLayer();
                std::mem::ManuallyDrop::drop(&mut lp.geometricMask);
                std::mem::ManuallyDrop::drop(&mut lp.opacityBrush);
            }

            self.ctx
                .DrawEllipse(&ellipse, &self.halo_brush, 3.5 * scale, None);
            self.ctx
                .DrawEllipse(&ellipse, &self.accent_brush, 1.8 * scale, None);

            let ch = 8.0 * scale;
            self.ctx.DrawLine(
                Vector2 { X: lx - ch, Y: ly },
                Vector2 { X: lx + ch, Y: ly },
                &self.accent_brush,
                1.5 * scale,
                None,
            );
            self.ctx.DrawLine(
                Vector2 { X: lx, Y: ly - ch },
                Vector2 { X: lx, Y: ly + ch },
                &self.accent_brush,
                1.5 * scale,
                None,
            );

            let coord_text = format!("{}, {}", cursor.x, cursor.y);
            let pw = 104.0 * scale;
            let ph = 22.0 * scale;
            let pr = D2D_RECT_F {
                left: lx - pw * 0.5,
                top: ly + radius + 6.0 * scale,
                right: lx + pw * 0.5,
                bottom: ly + radius + 6.0 * scale + ph,
            };
            let prr = D2D1_ROUNDED_RECT {
                rect: pr,
                radiusX: 5.0 * scale,
                radiusY: 5.0 * scale,
            };
            self.ctx.FillRoundedRectangle(&prr, &self.pill_bg_brush);
            self.ctx
                .DrawRoundedRectangle(&prr, &self.pill_border_brush, 1.0 * scale, None);
            let wide: Vec<u16> = coord_text.encode_utf16().collect();
            self.ctx.DrawText(
                &wide,
                &self.mono_font,
                &pr,
                &self.text_brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &self,
        vb: Rect,
        engine: &SelectionEngine,
        annotate_mode: bool,
        is_browser_content: bool,
        show_magnifier: bool,
        cursor: Point,
        monitors: &[MonitorInfo],
        scale: f32,
        doc: &AnnotationDocument,
        draft_item: Option<&AnnotationItem>,
        editing_text_id: Option<u64>,
        ui: &ApertureVisualState,
        out_layout: &mut Option<ApertureLayout>,
    ) {
        *out_layout = None;

        let vw = vb.width() as f32;
        let vh = vb.height() as f32;
        let active_accent = if annotate_mode {
            &self.annotate_accent_brush
        } else {
            &self.accent_brush
        };

        unsafe {
            self.ctx.BeginDraw();

            let full = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: vw,
                bottom: vh,
            };
            self.ctx.DrawBitmap(
                &self.desktop_bitmap,
                Some(&full),
                1.0,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Some(&full),
                None,
            );

            if let Some(sel) = engine.active_rect() {
                let sl = (sel.left - vb.left) as f32;
                let st = (sel.top - vb.top) as f32;
                let sr = (sel.right - vb.left) as f32;
                let sb = (sel.bottom - vb.top) as f32;

                // Scrim outside selection
                if st > 0.0 {
                    self.ctx.FillRectangle(
                        &D2D_RECT_F { left: 0.0, top: 0.0, right: vw, bottom: st },
                        &self.scrim_brush,
                    );
                }
                if sb < vh {
                    self.ctx.FillRectangle(
                        &D2D_RECT_F { left: 0.0, top: sb, right: vw, bottom: vh },
                        &self.scrim_brush,
                    );
                }
                if sl > 0.0 {
                    self.ctx.FillRectangle(
                        &D2D_RECT_F { left: 0.0, top: st, right: sl, bottom: sb },
                        &self.scrim_brush,
                    );
                }
                if sr < vw {
                    self.ctx.FillRectangle(
                        &D2D_RECT_F { left: sr, top: st, right: vw, bottom: sb },
                        &self.scrim_brush,
                    );
                }

                let sel_rect = D2D_RECT_F {
                    left: sl,
                    top: st,
                    right: sr,
                    bottom: sb,
                };

                let is_committed = matches!(engine.state, SelectionState::Committed { .. });
                if !is_committed {
                    self.ctx.FillRectangle(&sel_rect, &self.drag_fill_brush);
                }

                // Render committed & draft annotations clipped cleanly inside selection bounds
                if is_committed {
                    self.ctx.PushAxisAlignedClip(
                        &sel_rect,
                        windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    );
                    for item in doc.items() {
                        let is_sel = doc.selected_id() == Some(item.id);
                        let is_edit = editing_text_id == Some(item.id);
                        draw_annotation_d2d(
                            &self.d2d_factory,
                            &self.ctx,
                            &self.dwrite,
                            item,
                            sl,
                            st,
                            1.0,
                            self.round_stroke.as_ref(),
                            is_sel,
                            is_edit,
                            scale,
                        );
                    }
                    if let Some(draft) = draft_item {
                        draw_annotation_d2d(
                            &self.d2d_factory,
                            &self.ctx,
                            &self.dwrite,
                            draft,
                            sl,
                            st,
                            1.0,
                            self.round_stroke.as_ref(),
                            false,
                            false,
                            scale,
                        );
                    }
                    self.ctx.PopAxisAlignedClip();
                }

                // Dual-contrast optical selection border
                let mut stroke = (1.75 * scale).max(2.0);
                let mut edge = sel_rect;
                if let Some(screen) = ui.recording.as_ref().and_then(|r| r.screen_of(sel)) {
                    // Exactly where the frame of the recording appears next.
                    let t = frame_thickness(scale);
                    let (outer, inner) = frame_around(sel, screen.0, t);
                    stroke = t as f32;
                    edge = D2D_RECT_F {
                        left: (outer.left + inner.left - 2 * vb.left) as f32 / 2.0,
                        top: (outer.top + inner.top - 2 * vb.top) as f32 / 2.0,
                        right: (outer.right + inner.right - 2 * vb.left) as f32 / 2.0,
                        bottom: (outer.bottom + inner.bottom - 2 * vb.top) as f32 / 2.0,
                    };
                }
                self.ctx.DrawRectangle(
                    &D2D_RECT_F {
                        left: sl - stroke * 0.6,
                        top: st - stroke * 0.6,
                        right: sr + stroke * 0.6,
                        bottom: sb + stroke * 0.6,
                    },
                    &self.halo_brush,
                    stroke * 1.4,
                    None,
                );
                self.ctx.DrawRectangle(&edge, active_accent, stroke, None);

                if matches!(engine.state, SelectionState::Hover { .. }) {
                    let b_len = (16.0 * scale).min((sr - sl) * 0.25).min((sb - st) * 0.25);
                    let bw = (3.0 * scale).max(3.0);
                    let corners = [
                        (sl, st, b_len, b_len),
                        (sr, st, -b_len, b_len),
                        (sl, sb, b_len, -b_len),
                        (sr, sb, -b_len, -b_len),
                    ];
                    for (cx, cy, dx, dy) in corners {
                        self.ctx.DrawLine(
                            Vector2 { X: cx, Y: cy },
                            Vector2 { X: cx + dx, Y: cy },
                            active_accent,
                            bw,
                            None,
                        );
                        self.ctx.DrawLine(
                            Vector2 { X: cx, Y: cy },
                            Vector2 { X: cx, Y: cy + dy },
                            active_accent,
                            bw,
                            None,
                        );
                    }
                } else if is_committed {
                    // 8 interactive selection-resize handles
                    let hs = 4.5 * scale;
                    for (_, hx, hy) in selection_handle_points(sel) {
                        let lx = (hx - vb.left) as f32;
                        let ly = (hy - vb.top) as f32;
                        let hr = D2D_RECT_F {
                            left: lx - hs,
                            top: ly - hs,
                            right: lx + hs,
                            bottom: ly + hs,
                        };
                        self.ctx.FillRectangle(&hr, &self.white_brush);
                        self.ctx
                            .DrawRectangle(&hr, &self.halo_brush, 1.3 * scale, None);
                    }
                }

                // Compact tabular dimension & mode badge
                let mode_tag = if is_committed {
                    if ui.quick_adjust_mode {
                        "ADJUST".to_string()
                    } else {
                        ui.active_tool.display_name().to_ascii_uppercase()
                    }
                } else if annotate_mode {
                    if is_browser_content && !matches!(engine.state, SelectionState::Dragging { .. })
                    {
                        "ANNOTATE · CONTENT".into()
                    } else {
                        "ANNOTATE".into()
                    }
                } else if matches!(engine.state, SelectionState::Dragging { .. }) {
                    "REGION".into()
                } else if is_browser_content {
                    "BROWSER CONTENT".into()
                } else {
                    "WINDOW".into()
                };
                let (label, attention) = match &ui.recording {
                    Some(r) => r.headline(sel),
                    None => (format!("{mode_tag}  {} × {}", sel.width(), sel.height()), false),
                };
                let badge_w = (label.chars().count() as f32 * 8.4 + 34.0) * scale;
                let badge_h = 26.0 * scale;
                let gap = 8.0 * scale;
                let bx = sl.clamp(8.0 * scale, (vw - badge_w - 8.0 * scale).max(8.0 * scale));
                let by = if st - gap - badge_h >= 8.0 * scale {
                    st - gap - badge_h
                } else {
                    (st + gap).min(vh - badge_h - 8.0 * scale)
                };
                // Without room above a large area, the size of the video belongs next to the bar,
                // where the recording is started.
                let (bx, by) = match (&ui.recording, &engine.state) {
                    (Some(r), SelectionState::Committed { rect, release_point, .. }) if st - gap - badge_h < 8.0 * scale => {
                        let screen = r.screen_at(*release_point).unwrap_or(vb);
                        let bar = r.layout(*rect, *release_point, screen, scale, ui.manual_offset).primary_rect;
                        let below = bar.top + bar.height() / 2 < (screen.top + screen.bottom) / 2;
                        let y = if below { (bar.bottom - vb.top) as f32 + gap } else { (bar.top - vb.top) as f32 - gap - badge_h };
                        ((bar.left + bar.right) as f32 / 2.0 - vb.left as f32 - badge_w / 2.0, y)
                    }
                    _ => (bx, by),
                };
                let badge_rect = D2D_RECT_F {
                    left: bx,
                    top: by,
                    right: bx + badge_w,
                    bottom: by + badge_h,
                };
                let rr = D2D1_ROUNDED_RECT {
                    rect: badge_rect,
                    radiusX: 6.0 * scale,
                    radiusY: 6.0 * scale,
                };
                self.ctx.FillRoundedRectangle(&rr, &self.pill_bg_brush);
                self.ctx
                    .DrawRoundedRectangle(&rr, &self.pill_border_brush, 1.0 * scale, None);

                let wide: Vec<u16> = label.encode_utf16().collect();
                self.ctx.DrawText(
                    &wide,
                    &self.mono_font,
                    &badge_rect,
                    if attention { &self.attention_brush } else { &self.text_brush },
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );

                // Toolbar: Compact Quick-Adjust Confirmation Pill vs Full Aperture Annotation Toolbar
                if let SelectionState::Committed {
                    rect,
                    release_point,
                    ..
                } = engine.state
                {
                    let mon_bounds = monitors
                        .iter()
                        .find(|m| m.bounds.contains(release_point.x, release_point.y))
                        .map(|m| m.bounds)
                        .unwrap_or(vb);

                    let layout = if let Some(r) = &ui.recording {
                        r.layout(rect, release_point, mon_bounds, scale, ui.manual_offset)
                    } else if ui.quick_adjust_mode {
                        compute_quick_adjust_layout(rect, release_point, mon_bounds, scale, ui)
                    } else {
                        compute_aperture_layout(rect, release_point, mon_bounds, scale, ui, doc)
                    };
                    render_aperture_toolbar(
                        &self.d2d_factory,
                        &self.ctx,
                        &self.dwrite,
                        vb,
                        mon_bounds,
                        scale,
                        &self.theme,
                        ui,
                        doc,
                        &layout,
                        self.round_stroke.as_ref(),
                    );
                    *out_layout = Some(layout);
                }
            } else {
                self.ctx.FillRectangle(&full, &self.scrim_brush);
            }

            // Non-intrusive pre-commit Focus Strip hint pill at top-center of primary monitor
            if ui.show_shortcut_hints && !matches!(engine.state, SelectionState::Committed { .. }) {
                let primary = monitors
                    .iter()
                    .find(|m| m.is_primary)
                    .or_else(|| monitors.first())
                    .map(|m| m.bounds)
                    .unwrap_or(vb);
                let record_hint = ui.recording.as_ref().map(|r| r.hint());
                let hint_txt = if let Some(hint) = &record_hint {
                    hint
                } else if ui.scrolling {
                    "Scrolling capture  ·  Click: Webpage or Window  ·  Drag: Region  ·  [Tab] Cycle  ·  [M] Magnifier  ·  [Esc] Cancel"
                } else if annotate_mode {
                    "Click: Window  ·  Drag: Region  ·  [Space] Quick  ·  [Tab] Cycle  ·  [M] Magnifier  ·  [Esc] Cancel"
                } else if ui.quick_adjust_mode {
                    "Click: Window  ·  Drag: Region (Adjustable)  ·  [Space] Annotate  ·  [Tab] Cycle  ·  [M] Magnifier  ·  [Esc] Cancel"
                } else {
                    "Click: Window  ·  Drag: Region  ·  [Space] Annotate  ·  [Tab] Cycle  ·  [M] Magnifier  ·  [Esc] Cancel"
                };
                if let Some(hint_fmt) =
                    crate::d2d_draw::create_ui_text_format(&self.dwrite, 11.5 * scale, false, true)
                {
                    let hw = ((hint_txt.chars().count() as f32 * 6.3 + 28.0) * scale)
                        .min((primary.width() as f32) - 32.0 * scale);
                    let hh = 28.0 * scale;
                    let hx = ((primary.left + primary.right) as f32 * 0.5 - vb.left as f32) - hw * 0.5;
                    let hy = (primary.top - vb.top) as f32 + 12.0 * scale;
                    let hr = D2D_RECT_F {
                        left: hx,
                        top: hy,
                        right: hx + hw,
                        bottom: hy + hh,
                    };
                    let hrr = D2D1_ROUNDED_RECT {
                        rect: hr,
                        radiusX: 14.0 * scale,
                        radiusY: 14.0 * scale,
                    };
                    self.ctx.FillRoundedRectangle(&hrr, &self.pill_bg_brush);
                    self.ctx
                        .DrawRoundedRectangle(&hrr, &self.pill_border_brush, 1.0 * scale, None);
                    let whint: Vec<u16> = hint_txt.encode_utf16().collect();
                    self.ctx.DrawText(
                        &whint,
                        &hint_fmt,
                        &hr,
                        &self.text_brush,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }

            // The modes can be chosen before anything is selected, on the screen with the pointer.
            if let (Some(r), false) = (&ui.recording, matches!(engine.state, SelectionState::Committed { .. })) {
                let screen = r.screen_at(cursor).unwrap_or(vb);
                let below_hint = ui.show_shortcut_hints && monitors.iter().any(|m| m.is_primary && m.bounds == screen);
                let layout = r.layout_choosing(screen, scale, below_hint);
                render_aperture_toolbar(
                    &self.d2d_factory,
                    &self.ctx,
                    &self.dwrite,
                    vb,
                    screen,
                    scale,
                    &self.theme,
                    ui,
                    doc,
                    &layout,
                    self.round_stroke.as_ref(),
                );
                *out_layout = Some(layout);
            }

            if show_magnifier && !matches!(engine.state, SelectionState::Committed { .. }) {
                self.draw_magnifier(vb, cursor, scale);
            }

            let _ = self.ctx.EndDraw(None, None);
            let _ = self.swap_chain.Present(0, DXGI_PRESENT(0));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

fn selection_handle_points(r: Rect) -> [(SelHandle, i32, i32); 8] {
    let mx = (r.left + r.right) / 2;
    let my = (r.top + r.bottom) / 2;
    [
        (SelHandle::TopLeft, r.left, r.top),
        (SelHandle::Top, mx, r.top),
        (SelHandle::TopRight, r.right, r.top),
        (SelHandle::Right, r.right, my),
        (SelHandle::BottomRight, r.right, r.bottom),
        (SelHandle::Bottom, mx, r.bottom),
        (SelHandle::BottomLeft, r.left, r.bottom),
        (SelHandle::Left, r.left, my),
    ]
}

fn hit_selection_handle(r: Rect, pt: Point, tol: i32) -> Option<SelHandle> {
    // 1. Prioritize corner handles first with generous tolerance
    let corner_tol = (tol + 3).max(tol);
    for (h, hx, hy) in [
        (SelHandle::TopLeft, r.left, r.top),
        (SelHandle::TopRight, r.right, r.top),
        (SelHandle::BottomRight, r.right, r.bottom),
        (SelHandle::BottomLeft, r.left, r.bottom),
    ] {
        if (pt.x - hx).abs() <= corner_tol && (pt.y - hy).abs() <= corner_tol {
            return Some(h);
        }
    }
    // 2. Generous full-edge grab strips (not just tiny midpoint squares!)
    if pt.x >= r.left - tol && pt.x <= r.right + tol {
        if (pt.y - r.top).abs() <= tol {
            return Some(SelHandle::Top);
        }
        if (pt.y - r.bottom).abs() <= tol {
            return Some(SelHandle::Bottom);
        }
    }
    if pt.y >= r.top - tol && pt.y <= r.bottom + tol {
        if (pt.x - r.left).abs() <= tol {
            return Some(SelHandle::Left);
        }
        if (pt.x - r.right).abs() <= tol {
            return Some(SelHandle::Right);
        }
    }
    None
}

#[derive(Debug, Clone)]
enum EditDrag {
    None,
    MoveSelection {
        start_cursor: Point,
        orig_rect: Rect,
    },
    ResizeSelection {
        handle: SelHandle,
        orig_rect: Rect,
    },
    DragToolbar {
        offset_x: i32,
        offset_y: i32,
    },
    DragSizeSlider {
        track_rect: Rect,
        pushed_undo: bool,
    },
    MoveItem {
        last_img_pt: PointF,
        pushed_undo: bool,
    },
    ResizeItemHandle {
        handle: HandleKind,
        orig_item: AnnotationItem,
        pushed_undo: bool,
    },
    DrawShape {
        tool: ToolKind,
        origin: PointF,
        current: PointF,
        points: Vec<PointF>,
    },
}

/// A finished selection, kept so that it can be restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeptSelection {
    rect: Rect,
    release_point: Point,
    window: Option<(isize, u32)>,
}

/// Switching between region, window, and screen while choosing what to record.
#[derive(Default)]
struct RecordChoice {
    /// Set after a mode was chosen that has nothing to restore yet.
    wanted: Option<RecordMode>,
    region: Option<KeptSelection>,
    window: Option<KeptSelection>,
    screen: Option<KeptSelection>,
    /// Where Esc leads while choosing anew.
    back: Option<RecordMode>,
    /// The bar stays under the pointer when the whole screen is chosen in it.
    held_bar: Option<Point>,
}

struct OverlayState<'a> {
    hwnd: HWND,
    vb: Rect,
    monitors: Vec<MonitorInfo>,
    scale: f32,
    snapshot: &'a WindowSnapshot,
    browser_cache: BrowserTargetCache<'a>,
    hovered_target: Option<HoverTarget>,
    engine: SelectionEngine,
    renderer: D2DRenderer,
    annotate_mode: bool,
    quick_capture_adjustable: bool,
    show_magnifier: bool,
    cycle_index: usize,
    picked_window: Option<(isize, u32)>,
    last_cursor: Point,
    doc: AnnotationDocument,
    ui: ApertureVisualState,
    layout: Option<ApertureLayout>,
    edit_drag: EditDrag,
    editing_text_id: Option<u64>,
    pending_save_as: bool,
    outcome: Option<OverlayOutcome>,
    choice: RecordChoice,
}

impl<'a> OverlayState<'a> {
    /// The mode that the present selection, or the gesture under way, belongs to.
    fn record_mode(&self) -> RecordMode {
        match self.engine.state {
            SelectionState::Committed { was_window_pick: true, .. } => RecordMode::Window,
            SelectionState::Committed { rect, .. } => match self.choice.screen {
                Some(s) if s.rect == rect => RecordMode::Screen,
                _ => RecordMode::Region,
            },
            SelectionState::Dragging { .. } => RecordMode::Region,
            _ => self.choice.wanted.unwrap_or(RecordMode::Window),
        }
    }

    fn keep_selection(&mut self) {
        let SelectionState::Committed { rect, release_point, was_window_pick } = self.engine.state else { return };
        let window = self.picked_window.filter(|_| was_window_pick);
        let kept = Some(KeptSelection { rect, release_point, window });
        match self.record_mode() {
            RecordMode::Region => self.choice.region = kept,
            RecordMode::Window => self.choice.window = kept,
            RecordMode::Screen => self.choice.screen = kept,
        }
    }

    fn restore_selection(&mut self, mode: RecordMode) -> bool {
        let kept = match mode {
            RecordMode::Region => self.choice.region,
            RecordMode::Window => self.choice.window,
            RecordMode::Screen => self.choice.screen,
        };
        let Some(KeptSelection { rect, release_point, window }) = kept else { return false };
        self.release_bar();
        self.picked_window = window;
        self.engine.state = SelectionState::Committed { rect, release_point, was_window_pick: mode == RecordMode::Window };
        self.ui.quick_adjust_mode = true;
        (self.choice.wanted, self.choice.back) = (None, None);
        true
    }

    /// The bar returns to its usual place, unless the user moved it.
    fn release_bar(&mut self) {
        if self.choice.held_bar.take().is_some_and(|at| self.ui.manual_offset == Some(at)) {
            self.ui.manual_offset = None;
        }
    }

    /// Switches what is recorded. The last selection of that mode comes back; choosing the
    /// active mode again starts a new one.
    fn choose_record_mode(&mut self, mode: RecordMode) {
        let selected = self.committed_rect().map(|_| self.record_mode());
        self.keep_selection();
        self.ui.hovered_action = None;
        if mode == RecordMode::Screen {
            if selected != Some(mode) {
                return self.select_whole_screen();
            }
            // Again: the next screen, if there is one.
            let now = self.committed_rect();
            let next = now.and_then(|r| self.ui.recording.as_ref()?.screen_after(r));
            return next.filter(|_| next != now).map_or((), |r| self.select_screen(r, false));
        }
        if selected != Some(mode) && self.restore_selection(mode) {
            return;
        }
        if selected.is_some() {
            self.choice.back = selected;
        }
        self.release_bar();
        self.choice.wanted = Some(mode);
        self.picked_window = None;
        self.engine.state = SelectionState::Hover { hovered_window: None, window_index: self.cycle_index };
    }

    /// Whether the pointer is on the bar that offers the modes before anything is selected.
    fn on_choosing_bar(&self, p: Point) -> bool {
        self.ui.recording.is_some()
            && matches!(self.engine.state, SelectionState::Hover { .. })
            && self.layout.as_ref().is_some_and(|l| l.contains_any(p))
    }

    fn browser_content_enabled(&self) -> bool {
        self.ui.recording.is_none()
    }

    /// The window (or nested browser content viewport) to offer under the pointer;
    /// none while a fixed region is requested or the pointer is on the choosing bar.
    fn resolve_hover_target(&mut self, p: Point) -> Option<HoverTarget> {
        if self.choice.wanted == Some(RecordMode::Region) || self.on_choosing_bar(p) {
            return None;
        }
        let enabled = self.browser_content_enabled();
        self.browser_cache
            .resolve_target(self.snapshot, self.vb, p, self.cycle_index, enabled)
    }

    fn is_in_quick_adjust_phase(&self) -> bool {
        !self.annotate_mode
            && self.quick_capture_adjustable
            && matches!(self.engine.state, SelectionState::Committed { .. })
    }

    fn upgrade_quick_adjust_to_annotate(&mut self) {
        self.annotate_mode = true;
        self.ui.quick_adjust_mode = false;
        self.ui.active_tool = ToolKind::Arrow;
        self.ui.manual_offset = None;
    }

    fn nudge_committed_selection(&mut self, dx: i32, dy: i32) {
        if let SelectionState::Committed {
            rect,
            release_point,
            was_window_pick,
        } = self.engine.state
        {
            let w = rect.width();
            let h = rect.height();
            let max_left = (self.vb.right - w).max(self.vb.left);
            let max_top = (self.vb.bottom - h).max(self.vb.top);
            let nl = (rect.left + dx).clamp(self.vb.left, max_left);
            let nt = (rect.top + dy).clamp(self.vb.top, max_top);
            let new_rect = Rect::from_xywh(nl, nt, w, h);
            let actual_dx = nl - rect.left;
            let actual_dy = nt - rect.top;
            self.engine.state = SelectionState::Committed {
                rect: new_rect,
                release_point: Point::new(release_point.x + actual_dx, release_point.y + actual_dy),
                was_window_pick,
            };
            self.settle_recording_area(Some(rect));
        }
    }

    fn committed_rect(&self) -> Option<Rect> {
        match self.engine.state {
            SelectionState::Committed { rect, .. } => Some(rect),
            _ => None,
        }
    }

    fn current_draft_item(&self) -> Option<AnnotationItem> {
        match &self.edit_drag {
            EditDrag::DrawShape {
                tool,
                origin,
                current,
                points,
            } => {
                let (color, stroke, shape) = match tool {
                    ToolKind::Arrow => (
                        self.ui.active_color,
                        self.ui.sizing.stroke_px * self.scale,
                        AnnotationShape::Arrow {
                            start: *origin,
                            end: *current,
                        },
                    ),
                    ToolKind::Line => (
                        self.ui.active_color,
                        self.ui.sizing.stroke_px * self.scale,
                        AnnotationShape::Line {
                            start: *origin,
                            end: *current,
                        },
                    ),
                    ToolKind::Rect => (
                        self.ui.active_color,
                        self.ui.sizing.stroke_px * self.scale,
                        AnnotationShape::Rect {
                            rect: RectF::normalized(origin.x, origin.y, current.x, current.y),
                            filled: self.ui.rect_filled,
                        },
                    ),
                    ToolKind::Ellipse => (
                        self.ui.active_color,
                        self.ui.sizing.stroke_px * self.scale,
                        AnnotationShape::Ellipse {
                            rect: RectF::normalized(origin.x, origin.y, current.x, current.y),
                        },
                    ),
                    ToolKind::Pen => (
                        self.ui.active_color,
                        self.ui.sizing.stroke_px * self.scale,
                        AnnotationShape::Pen {
                            points: points.clone(),
                        },
                    ),
                    ToolKind::Highlight => (
                        self.ui.active_color,
                        self.ui.sizing.highlight_px * self.scale,
                        AnnotationShape::Highlight {
                            points: points.clone(),
                        },
                    ),
                    ToolKind::Redact => (
                        self.ui.active_redact_color,
                        self.ui.sizing.blur_radius_px,
                        AnnotationShape::Redact {
                            rect: RectF::normalized(origin.x, origin.y, current.x, current.y),
                            mode: self.ui.redact_mode,
                        },
                    ),
                    _ => return None,
                };
                Some(AnnotationItem {
                    id: 0,
                    color,
                    stroke_width: stroke,
                    shape,
                    shown: None,
                })
            }
            _ => None,
        }
    }

    fn finish_text_edit(&mut self) {
        if let Some(id) = self.editing_text_id.take() {
            // Remove empty text items if the user clicked and typed nothing
            let is_empty = self
                .doc
                .items()
                .iter()
                .find(|i| i.id == id)
                .is_some_and(|i| match &i.shape {
                    AnnotationShape::Text { text, .. } => text.trim().is_empty(),
                    _ => false,
                });
            if is_empty {
                self.doc.select(Some(id));
                self.doc.delete_selected();
            }
        }
    }

    fn commit_with(&mut self, action: CommitAction) {
        self.finish_text_edit();
        let action = match (&self.ui.recording, self.committed_rect()) {
            // Without an encoder the reason is on the screen; there is nothing to start.
            (Some(r), Some(sel)) if r.plan(sel).is_err() => return,
            (Some(r), _) => CommitAction::Record(r.options),
            (None, _) => action,
        };
        if let SelectionState::Committed {
            rect,
            was_window_pick,
            ..
        } = self.engine.state
        {
            let (picked_hwnd, picked_pid) = if was_window_pick {
                match self.picked_window {
                    Some((h, p)) => (Some(h), Some(p)),
                    None => (None, None),
                }
            } else {
                (None, None)
            };
            self.outcome = Some(OverlayOutcome::Committed {
                rect,
                was_window_pick,
                picked_hwnd,
                picked_pid,
                annotate_mode: self.annotate_mode,
                annotations: self.doc.clone(),
                action,
            });
        }
    }

    /// Selects the whole screen the pointer is on.
    fn select_whole_screen(&mut self) {
        let Some(rect) = self.ui.recording.as_ref().and_then(|r| r.screen_at(self.last_cursor)) else { return };
        self.select_screen(rect, true);
    }

    fn select_screen(&mut self, rect: Rect, hold_bar: bool) {
        self.keep_selection();
        // In the bar the pointer is on "Screen" now. Keeping the bar there makes going back one click.
        let bar = self.layout.as_ref().filter(|_| hold_bar && self.committed_rect().is_some());
        let at = bar.map(|l| Point::new(l.primary_rect.left, l.primary_rect.top)).filter(|p| rect.contains(p.x, p.y));
        if !hold_bar {
            self.release_bar();
        }
        if let (Some(at), None) = (at, self.ui.manual_offset) {
            self.choice.held_bar = Some(at);
            self.ui.manual_offset = Some(at);
        }
        let release_point = if rect.contains(self.last_cursor.x, self.last_cursor.y) {
            self.last_cursor
        } else {
            Point::new((rect.left + rect.right) / 2, rect.bottom - 1)
        };
        self.picked_window = None;
        self.choice.screen = Some(KeptSelection { rect, release_point, window: None });
        (self.choice.wanted, self.choice.back) = (None, None);
        self.engine.state = SelectionState::Committed { rect, release_point, was_window_pick: false };
        self.ui.quick_adjust_mode = true;
    }

    /// A recording covers one screen. A window that was moved or resized by hand here is no
    /// longer that window, but a fixed area.
    fn settle_recording_area(&mut self, before: Option<Rect>) {
        let Some(r) = &self.ui.recording else { return };
        if let SelectionState::Committed { rect, release_point, was_window_pick } = self.engine.state {
            let rect = r.clamp(rect);
            let was_window_pick = was_window_pick && before.is_none_or(|b| b == rect);
            self.engine.state = SelectionState::Committed { rect, release_point, was_window_pick };
        }
    }

    fn trigger_save_as(&mut self) {
        self.finish_text_edit();
        // Defer modal Win32 Save dialog cleanly outside `overlay_wndproc`
        self.pending_save_as = true;
    }

    fn execute_deferred_save_as(&mut self) {
        self.finish_text_edit();
        // The dialog is owned by the visible topmost overlay, so it cannot open behind other
        // windows. (An unowned dialog from this background process could, and the capture
        // then waited for an answer nobody saw.) With the state pointer cleared, messages
        // pumped by the dialog go to `DefWindowProcW` instead of aliasing `self`.
        let state_ptr = unsafe { SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0) };
        let stem = stillpoint_output::default_timestamp_stem("Stillpoint");
        let chosen = pick_save_image_dialog(
            Some(self.hwnd),
            "Save Stillpoint Capture",
            &format!("{stem}.png"),
            None,
        );
        unsafe { SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, state_ptr) };
        if let Some(path) = chosen {
            self.commit_with(CommitAction::SaveAs(path));
        } else {
            unsafe {
                let _ = SetForegroundWindow(self.hwnd);
            }
            repaint(self);
        }
    }

    fn apply_contextual_size(&mut self, val: f32, push_undo: bool) {
        let ctx_tool = self.ui.contextual_tool(&self.doc).unwrap_or(self.ui.active_tool);
        let redact_mode = match self.doc.selected_item().map(|i| &i.shape) {
            Some(AnnotationShape::Redact { mode, .. }) => *mode,
            _ => self.ui.redact_mode,
        };
        let clamped = self.ui.sizing.set_for_tool(ctx_tool, redact_mode, val);
        let scaled = if matches!(ctx_tool, ToolKind::Redact) {
            clamped
        } else {
            clamped * self.scale
        };
        self.doc.set_selected_size_value(scaled, push_undo);
    }

    fn step_contextual_size(&mut self, delta_steps: i32) {
        let Some(spec) = self.ui.contextual_size_spec(&self.doc) else {
            return;
        };
        let next = (spec.value + spec.step * delta_steps as f32).clamp(spec.min, spec.max);
        let ctx_tool = self.ui.contextual_tool(&self.doc).unwrap_or(self.ui.active_tool);
        let redact_mode = match self.doc.selected_item().map(|i| &i.shape) {
            Some(AnnotationShape::Redact { mode, .. }) => *mode,
            _ => self.ui.redact_mode,
        };
        if self.doc.selected_id().is_some() {
            self.doc.set_selected_size_value(next, true);
            let unscaled = if matches!(ctx_tool, ToolKind::Redact) {
                next
            } else {
                next / self.scale.max(0.5)
            };
            self.ui.sizing.set_for_tool(ctx_tool, redact_mode, unscaled);
        } else {
            self.ui.sizing.set_for_tool(ctx_tool, redact_mode, next);
        }
    }

    fn apply_slider_at_x(&mut self, track_rect: Rect, x: i32, push_undo: bool) {
        let Some(spec) = self.ui.contextual_size_spec(&self.doc) else {
            return;
        };
        let pad = (6.0 * self.scale).round() as i32;
        let x0 = track_rect.left + pad;
        let x1 = (track_rect.right - pad).max(x0 + 4);
        let frac = ((x - x0) as f32 / (x1 - x0) as f32).clamp(0.0, 1.0);
        let val = spec.value_from_fraction(frac);
        let ctx_tool = self.ui.contextual_tool(&self.doc).unwrap_or(self.ui.active_tool);
        let redact_mode = match self.doc.selected_item().map(|i| &i.shape) {
            Some(AnnotationShape::Redact { mode, .. }) => *mode,
            _ => self.ui.redact_mode,
        };
        if self.doc.selected_id().is_some() {
            self.doc.set_selected_size_value(val, push_undo);
            let unscaled = if matches!(ctx_tool, ToolKind::Redact) {
                val
            } else {
                val / self.scale.max(0.5)
            };
            self.ui.sizing.set_for_tool(ctx_tool, redact_mode, unscaled);
        } else {
            self.apply_contextual_size(val, false);
        }
    }

    fn handle_toolbar_action(&mut self, action: ToolbarAction, hit_rect: Rect, pt: Point) {
        match action {
            ToolbarAction::DragGrip => {
                if let Some(ref lay) = self.layout {
                    self.edit_drag = EditDrag::DragToolbar {
                        offset_x: pt.x - lay.primary_rect.left,
                        offset_y: pt.y - lay.primary_rect.top,
                    };
                }
            }
            ToolbarAction::SelectTool(tool) => {
                self.finish_text_edit();
                self.ui.active_tool = tool;
                self.ui.overflow_open = false;
                if tool != ToolKind::Select {
                    self.doc.select(None);
                }
            }
            ToolbarAction::ToggleOverflow => {
                self.ui.overflow_open = !self.ui.overflow_open;
            }
            ToolbarAction::Undo => {
                self.finish_text_edit();
                self.doc.undo();
            }
            ToolbarAction::Redo => {
                self.finish_text_edit();
                self.doc.redo();
            }
            ToolbarAction::OpenEditor => {
                self.commit_with(CommitAction::OpenInEditor);
            }
            ToolbarAction::SaveAs => {
                self.trigger_save_as();
            }
            ToolbarAction::UpgradeToAnnotate => {
                self.upgrade_quick_adjust_to_annotate();
            }
            ToolbarAction::CopyAndDone => {
                self.commit_with(CommitAction::DefaultOutput);
            }
            ToolbarAction::Cancel => {
                self.outcome = Some(OverlayOutcome::Cancelled);
            }
            ToolbarAction::SetColor(col) => {
                if self.ui.active_tool == ToolKind::Redact
                    || matches!(
                        self.doc.selected_item().map(|i| i.tool_kind()),
                        Some(ToolKind::Redact)
                    )
                {
                    self.ui.active_redact_color = col;
                } else {
                    self.ui.active_color = col;
                }
                self.doc.set_selected_color(col);
            }
            ToolbarAction::SizeStepDown => {
                self.step_contextual_size(-1);
            }
            ToolbarAction::SizeStepUp => {
                self.step_contextual_size(1);
            }
            ToolbarAction::SizeSlider => {
                let pushed = self.doc.selected_id().is_some();
                self.apply_slider_at_x(hit_rect, pt.x, pushed);
                self.edit_drag = EditDrag::DragSizeSlider {
                    track_rect: hit_rect,
                    pushed_undo: pushed,
                };
            }
            ToolbarAction::Reorder(zact) => {
                self.doc.reorder_selected(zact);
            }
            ToolbarAction::ToggleRectFill => {
                self.ui.rect_filled = !self.ui.rect_filled;
                if matches!(
                    self.doc.selected_item().map(|i| &i.shape),
                    Some(AnnotationShape::Rect { .. })
                ) {
                    self.doc.push_undo_snapshot();
                    if let Some(it) = self.doc.selected_item_mut() {
                        if let AnnotationShape::Rect { ref mut filled, .. } = it.shape {
                            *filled = self.ui.rect_filled;
                        }
                    }
                }
            }
            ToolbarAction::ToggleTextPill => {
                self.ui.text_pill = !self.ui.text_pill;
                if matches!(
                    self.doc.selected_item().map(|i| &i.shape),
                    Some(AnnotationShape::Text { .. })
                ) {
                    self.doc.push_undo_snapshot();
                    if let Some(it) = self.doc.selected_item_mut() {
                        if let AnnotationShape::Text { ref mut with_pill, .. } = it.shape {
                            *with_pill = self.ui.text_pill;
                        }
                    }
                }
            }
            ToolbarAction::SetRedactMode(mode) => {
                self.ui.redact_mode = mode;
                self.doc.set_selected_redact_mode(mode);
            }
            ToolbarAction::Record(RecordChip::Start) => self.commit_with(CommitAction::DefaultOutput),
            ToolbarAction::Record(RecordChip::Mode(mode)) => self.choose_record_mode(mode),
            ToolbarAction::Record(chip) => {
                if let Some(r) = &mut self.ui.recording {
                    r.toggle(&chip);
                }
            }
            ToolbarAction::DeleteSelected => {
                self.finish_text_edit();
                self.doc.delete_selected();
            }
        }
    }
}

const OVERLAY_CLASS: PCWSTR = w!("StillpointStage2OverlayClass");

fn register_overlay_class() -> Result<(), String> {
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
        let cursor = LoadCursorW(None, IDC_CROSS).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(overlay_wndproc),
            hInstance: hinst.into(),
            hCursor: cursor,
            lpszClassName: OVERLAY_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
        Ok(())
    }
}

fn repaint(state: &mut OverlayState) {
    let (mode, can_go_back) = (state.record_mode(), state.choice.back.is_some());
    if let Some(r) = &mut state.ui.recording {
        (r.mode, r.can_go_back) = (mode, can_go_back);
    }
    let draft = state.current_draft_item();
    let is_browser_content = matches!(
        state.engine.state,
        SelectionState::Hover { .. } | SelectionState::Pressed { .. }
    ) && state
        .hovered_target
        .is_some_and(|t| t.is_browser_content);
    state.renderer.render(
        state.vb,
        &state.engine,
        state.annotate_mode,
        is_browser_content,
        state.show_magnifier,
        state.last_cursor,
        &state.monitors,
        state.scale,
        &state.doc,
        draft.as_ref(),
        state.editing_text_id,
        &state.ui,
        &mut state.layout,
    );
}

fn is_ctrl_down() -> bool {
    unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 }
}

fn is_shift_down() -> bool {
    unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 }
}

fn cursor_for_overlay(state: &OverlayState) -> PCWSTR {
    let p = state.last_cursor;
    if let Some(ref lay) = state.layout {
        if let Some(hit) = lay.hit_test(p) {
            return if hit.action == ToolbarAction::DragGrip {
                IDC_SIZEALL
            } else {
                IDC_HAND
            };
        }
        if lay.contains_any(p) {
            return IDC_ARROW;
        }
    }
    if let Some(sel) = state.committed_rect() {
        let tol = (8.0 * state.scale).round() as i32;
        if let Some(sh) = hit_selection_handle(sel, p, tol) {
            return match sh {
                SelHandle::TopLeft | SelHandle::BottomRight => IDC_SIZENWSE,
                SelHandle::TopRight | SelHandle::BottomLeft => IDC_SIZENESW,
                SelHandle::Top | SelHandle::Bottom => IDC_SIZENS,
                SelHandle::Left | SelHandle::Right => IDC_SIZEWE,
            };
        }
        if sel.contains(p.x, p.y) {
            if state.is_in_quick_adjust_phase() {
                return IDC_SIZEALL;
            }
            return match state.ui.active_tool {
                ToolKind::Select => {
                    let img_pt = PointF::new((p.x - sel.left) as f32, (p.y - sel.top) as f32);
                    if let Some(it) = state.doc.selected_item() {
                        if let Some(hk) = it.hit_test_handle(img_pt, 10.0 * state.scale) {
                            return match hk {
                                HandleKind::TopLeft | HandleKind::BottomRight => IDC_SIZENWSE,
                                HandleKind::TopRight | HandleKind::BottomLeft => IDC_SIZENESW,
                                HandleKind::Top | HandleKind::Bottom => IDC_SIZENS,
                                HandleKind::Left | HandleKind::Right => IDC_SIZEWE,
                                HandleKind::Start | HandleKind::End => IDC_HAND,
                            };
                        }
                    }
                    if state
                        .doc
                        .hit_test_predictable(img_pt, 8.0 * state.scale)
                        .is_some()
                    {
                        IDC_SIZEALL
                    } else {
                        IDC_ARROW
                    }
                }
                ToolKind::Text => IDC_IBEAM,
                _ => IDC_CROSS,
            };
        }
        return IDC_ARROW;
    }
    IDC_CROSS
}

unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut OverlayState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let res = catch_unwind(AssertUnwindSafe(|| {
    let state = unsafe { &mut *ptr };

    // Two quick clicks on the recording bar are two clicks. Taken as a double-click on the
    // selection behind it, they would start the recording.
    let on_bar = |s: &OverlayState| {
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        s.ui.recording.is_some() && s.layout.as_ref().is_some_and(|l| l.contains_any(Point::new(pt.x, pt.y)))
    };
    let msg = if msg == WM_LBUTTONDBLCLK && on_bar(state) { WM_LBUTTONDOWN } else { msg };
    match msg {
        WM_PAINT => {
            repaint(state);
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let cid = cursor_for_overlay(state);
            unsafe {
                if let Ok(c) = LoadCursorW(None, cid) {
                    SetCursor(Some(c));
                }
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };
            let p = Point::new(pt.x, pt.y);
            state.last_cursor = p;

            if let SelectionState::Committed {
                rect: sel,
                release_point,
                was_window_pick,
            } = state.engine.state
            {
                // Hover detection for toolbar tooltips
                let new_hover = state
                    .layout
                    .as_ref()
                    .and_then(|l| l.hit_test(p))
                    .map(|h| h.action.clone());
                let hover_changed = new_hover != state.ui.hovered_action;
                state.ui.hovered_action = new_hover;

                let mut need_repaint = hover_changed;
                match &mut state.edit_drag {
                    EditDrag::None => {}
                    EditDrag::DragToolbar { offset_x, offset_y } => {
                        state.ui.manual_offset = Some(Point::new(p.x - *offset_x, p.y - *offset_y));
                        need_repaint = true;
                    }
                    EditDrag::MoveSelection {
                        start_cursor,
                        orig_rect,
                    } => {
                        let w = orig_rect.width();
                        let h = orig_rect.height();
                        let max_l = (state.vb.right - w).max(state.vb.left);
                        let max_t = (state.vb.bottom - h).max(state.vb.top);
                        let nl = (orig_rect.left + (p.x - start_cursor.x)).clamp(state.vb.left, max_l);
                        let nt = (orig_rect.top + (p.y - start_cursor.y)).clamp(state.vb.top, max_t);
                        let new_rect = Rect::from_xywh(nl, nt, w, h);
                        if new_rect != sel && state.ui.recording.is_some() {
                            state.engine.state = SelectionState::Committed { rect: new_rect, release_point: Point::new(release_point.x + new_rect.left - sel.left, release_point.y + new_rect.top - sel.top), was_window_pick: false };
                            need_repaint = true;
                        } else if new_rect != sel {
                            let d_rel_x = new_rect.left - sel.left;
                            let d_rel_y = new_rect.top - sel.top;
                            state.engine.state = SelectionState::Committed {
                                rect: new_rect,
                                release_point: Point::new(
                                    release_point.x + d_rel_x,
                                    release_point.y + d_rel_y,
                                ),
                                was_window_pick,
                            };
                            need_repaint = true;
                        }
                    }
                    EditDrag::ResizeSelection { handle, orig_rect } => {
                        let mut l = orig_rect.left;
                        let mut t = orig_rect.top;
                        let mut r = orig_rect.right;
                        let mut b = orig_rect.bottom;
                        match handle {
                            SelHandle::TopLeft => {
                                l = p.x;
                                t = p.y;
                            }
                            SelHandle::Top => t = p.y,
                            SelHandle::TopRight => {
                                r = p.x;
                                t = p.y;
                            }
                            SelHandle::Right => r = p.x,
                            SelHandle::BottomRight => {
                                r = p.x;
                                b = p.y;
                            }
                            SelHandle::Bottom => b = p.y,
                            SelHandle::BottomLeft => {
                                l = p.x;
                                b = p.y;
                            }
                            SelHandle::Left => l = p.x,
                        }
                        let new_rect = Rect::normalized(l, t, r, b).clamp_to(state.vb);
                        if new_rect.width() >= 16 && new_rect.height() >= 16 {
                            let dx = (sel.left - new_rect.left) as f32;
                            let dy = (sel.top - new_rect.top) as f32;
                            if dx != 0.0 || dy != 0.0 {
                                state.doc.shift_all(dx, dy);
                            }
                            state.engine.state = SelectionState::Committed {
                                rect: new_rect,
                                release_point,
                                was_window_pick: was_window_pick && state.ui.recording.is_none(),
                            };
                            need_repaint = true;
                        }
                    }
                    EditDrag::DragSizeSlider {
                        track_rect,
                        pushed_undo,
                    } => {
                        let tr = *track_rect;
                        let already_pushed = *pushed_undo;
                        let need_push = !already_pushed && state.doc.selected_id().is_some();
                        if need_push {
                            *pushed_undo = true;
                        }
                        state.apply_slider_at_x(tr, p.x, need_push);
                        need_repaint = true;
                    }
                    EditDrag::MoveItem {
                        last_img_pt,
                        pushed_undo,
                    } => {
                        let cur = PointF::new((p.x - sel.left) as f32, (p.y - sel.top) as f32);
                        let dx = cur.x - last_img_pt.x;
                        let dy = cur.y - last_img_pt.y;
                        if dx.abs() > 0.2 || dy.abs() > 0.2 {
                            *last_img_pt = cur;
                            if !*pushed_undo {
                                state.doc.push_undo_snapshot();
                                *pushed_undo = true;
                            }
                            if let Some(it) = state.doc.selected_item_mut() {
                                it.translate(dx, dy);
                                need_repaint = true;
                            }
                        }
                    }
                    EditDrag::ResizeItemHandle {
                        handle,
                        orig_item,
                        pushed_undo,
                    } => {
                        let h = *handle;
                        let orig = orig_item.clone();
                        let cur = PointF::new(
                            (p.x - sel.left).clamp(0, sel.width()) as f32,
                            (p.y - sel.top).clamp(0, sel.height()) as f32,
                        );
                        if !*pushed_undo {
                            state.doc.push_undo_snapshot();
                            *pushed_undo = true;
                        }
                        if let Some(it) = state.doc.selected_item_mut() {
                            it.drag_handle_from_origin(&orig, h, cur, is_shift_down());
                            need_repaint = true;
                        }
                    }
                    EditDrag::DrawShape {
                        tool,
                        origin,
                        current,
                        points,
                    } => {
                        let raw = PointF::new(
                            (p.x - sel.left).clamp(0, sel.width()) as f32,
                            (p.y - sel.top).clamp(0, sel.height()) as f32,
                        );
                        let snapped =
                            if is_shift_down() && matches!(tool, ToolKind::Arrow | ToolKind::Line) {
                                snap_45_deg(*origin, raw)
                            } else {
                                raw
                            };
                        *current = snapped;
                        if matches!(tool, ToolKind::Pen | ToolKind::Highlight) {
                            if points.last().is_none_or(|lp| lp.dist(snapped) >= 2.5) {
                                points.push(snapped);
                            }
                        }
                        need_repaint = true;
                    }
                }
                if need_repaint {
                    repaint(state);
                }
                return LRESULT(0);
            }

            if state.ui.recording.is_some() {
                let on_bar = state.on_choosing_bar(p);
                let hit = state.layout.as_ref().filter(|_| on_bar).and_then(|l| l.hit_test(p));
                state.ui.hovered_action = hit.map(|h| h.action.clone());
            }
            let target = state.resolve_hover_target(p);
            if matches!(state.engine.state, SelectionState::Hover { .. }) {
                state.hovered_target = target;
            }
            state
                .engine
                .mouse_move(p, target.map(|t| t.rect), state.cycle_index);
            repaint(state);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Some(sel) = state.committed_rect() {
                let mut pt = POINT::default();
                let _ = unsafe { GetCursorPos(&mut pt) };
                if state.is_in_quick_adjust_phase() {
                    if sel.contains(pt.x, pt.y) {
                        state.commit_with(CommitAction::DefaultOutput);
                    }
                    return LRESULT(0);
                }
                // Double-click existing text annotation in Select mode to re-edit inline!
                let img_pt = PointF::new((pt.x - sel.left) as f32, (pt.y - sel.top) as f32);
                if let Some(id) = state.doc.hit_test_topmost(img_pt, 8.0 * state.scale) {
                    let is_text = state
                        .doc
                        .items()
                        .iter()
                        .find(|i| i.id == id)
                        .is_some_and(|i| matches!(i.shape, AnnotationShape::Text { .. }));
                    if is_text {
                        state.doc.select(Some(id));
                        state.editing_text_id = Some(id);
                        repaint(state);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };
            let p = Point::new(pt.x, pt.y);
            state.last_cursor = p;

            if let Some(sel) = state.committed_rect() {
                // 1. Check Aperture toolbar / subpill / overflow hits first
                if let Some(hit) = state.layout.as_ref().and_then(|l| l.hit_test(p)).cloned() {
                    if !hit.disabled {
                        if matches!(hit.action, ToolbarAction::DragGrip | ToolbarAction::SizeSlider)
                        {
                            unsafe { SetCapture(hwnd) };
                        }
                        state.handle_toolbar_action(hit.action, hit.rect, p);
                        repaint(state);
                    }
                    return LRESULT(0);
                }
                if state.layout.as_ref().is_some_and(|l| l.contains_any(p)) {
                    return LRESULT(0);
                }
                if state.ui.overflow_open {
                    state.ui.overflow_open = false;
                }

                // 2. Check 8 selection-resize perimeter handles
                let tol = (9.0 * state.scale).round() as i32;
                if let Some(handle) = hit_selection_handle(sel, p, tol) {
                    state.finish_text_edit();
                    unsafe { SetCapture(hwnd) };
                    state.edit_drag = EditDrag::ResizeSelection {
                        handle,
                        orig_rect: sel,
                    };
                    return LRESULT(0);
                }

                // 3. Inside selection canvas: move selection (Adjustable Quick mode) or draw/edit annotations
                if sel.contains(p.x, p.y) {
                    if state.is_in_quick_adjust_phase() {
                        unsafe { SetCapture(hwnd) };
                        state.edit_drag = EditDrag::MoveSelection {
                            start_cursor: p,
                            orig_rect: sel,
                        };
                        return LRESULT(0);
                    }
                    let img_pt = PointF::new((p.x - sel.left) as f32, (p.y - sel.top) as f32);
                    // Allow immediate handle adjustment of the currently selected item even
                    // while a drawing tool is active, without forcing a tool switch.
                    if let Some(it) = state.doc.selected_item().cloned() {
                        if let Some(hk) = it.hit_test_handle(img_pt, 10.0 * state.scale) {
                            state.finish_text_edit();
                            unsafe { SetCapture(hwnd) };
                            state.edit_drag = EditDrag::ResizeItemHandle {
                                handle: hk,
                                orig_item: it,
                                pushed_undo: false,
                            };
                            repaint(state);
                            return LRESULT(0);
                        }
                    }
                    match state.ui.active_tool {
                        ToolKind::Select => {
                            state.finish_text_edit();
                            if let Some(id) =
                                state.doc.hit_test_predictable(img_pt, 8.0 * state.scale)
                            {
                                state.doc.select(Some(id));
                                unsafe { SetCapture(hwnd) };
                                state.edit_drag = EditDrag::MoveItem {
                                    last_img_pt: img_pt,
                                    pushed_undo: false,
                                };
                            } else {
                                state.doc.select(None);
                            }
                            repaint(state);
                        }
                        ToolKind::Step => {
                            state.finish_text_edit();
                            state.doc.add_step(
                                img_pt,
                                state.ui.active_color,
                                state.ui.sizing.step_radius_px() * state.scale,
                            );
                            repaint(state);
                        }
                        ToolKind::Text => {
                            state.finish_text_edit();
                            let id = state.doc.add_item(
                                state.ui.active_color,
                                2.0,
                                AnnotationShape::Text {
                                    origin: img_pt,
                                    text: String::new(),
                                    font_px: state.ui.sizing.font_px * state.scale,
                                    with_pill: state.ui.text_pill,
                                },
                            );
                            state.editing_text_id = Some(id);
                            repaint(state);
                        }
                        tool => {
                            state.finish_text_edit();
                            unsafe { SetCapture(hwnd) };
                            state.edit_drag = EditDrag::DrawShape {
                                tool,
                                origin: img_pt,
                                current: img_pt,
                                points: vec![img_pt],
                            };
                            repaint(state);
                        }
                    }
                }
                return LRESULT(0);
            }

            if state.on_choosing_bar(p) {
                let hit = state.layout.as_ref().and_then(|l| l.hit_test(p)).cloned();
                if let Some(hit) = hit {
                    state.handle_toolbar_action(hit.action, hit.rect, p);
                    repaint(state);
                }
                return LRESULT(0);
            }
            unsafe { SetCapture(hwnd) };
            state.engine.mouse_down(p);
            repaint(state);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = unsafe { ReleaseCapture() };
            state.settle_recording_area(state.committed_rect());
            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };
            let p = Point::new(pt.x, pt.y);
            state.last_cursor = p;

            if matches!(state.engine.state, SelectionState::Committed { .. }) {
                let drag = std::mem::replace(&mut state.edit_drag, EditDrag::None);
                if let EditDrag::DrawShape {
                    tool,
                    origin,
                    current,
                    points,
                } = drag
                {
                    let dist = origin.dist(current);
                    if dist >= 4.0 || points.len() >= 2 {
                        let (color, stroke, shape) = match tool {
                            ToolKind::Arrow => (
                                state.ui.active_color,
                                state.ui.sizing.stroke_px * state.scale,
                                AnnotationShape::Arrow {
                                    start: origin,
                                    end: current,
                                },
                            ),
                            ToolKind::Line => (
                                state.ui.active_color,
                                state.ui.sizing.stroke_px * state.scale,
                                AnnotationShape::Line {
                                    start: origin,
                                    end: current,
                                },
                            ),
                            ToolKind::Rect => (
                                state.ui.active_color,
                                state.ui.sizing.stroke_px * state.scale,
                                AnnotationShape::Rect {
                                    rect: RectF::normalized(
                                        origin.x, origin.y, current.x, current.y,
                                    ),
                                    filled: state.ui.rect_filled,
                                },
                            ),
                            ToolKind::Ellipse => (
                                state.ui.active_color,
                                state.ui.sizing.stroke_px * state.scale,
                                AnnotationShape::Ellipse {
                                    rect: RectF::normalized(
                                        origin.x, origin.y, current.x, current.y,
                                    ),
                                },
                            ),
                            ToolKind::Pen => (
                                state.ui.active_color,
                                state.ui.sizing.stroke_px * state.scale,
                                AnnotationShape::Pen { points },
                            ),
                            ToolKind::Highlight => (
                                state.ui.active_color,
                                state.ui.sizing.highlight_px * state.scale,
                                AnnotationShape::Highlight { points },
                            ),
                            ToolKind::Redact => (
                                state.ui.active_redact_color,
                                state.ui.sizing.blur_radius_px,
                                AnnotationShape::Redact {
                                    rect: RectF::normalized(
                                        origin.x, origin.y, current.x, current.y,
                                    ),
                                    mode: state.ui.redact_mode,
                                },
                            ),
                            _ => {
                                repaint(state);
                                return LRESULT(0);
                            }
                        };
                        state.doc.add_item(color, stroke, shape);
                    }
                }
                repaint(state);
                return LRESULT(0);
            }

            if let Some((rect, _rel, was_window)) = state.engine.mouse_up(p) {
                state.picked_window = if was_window {
                    state
                        .hovered_target
                        .map(|t| (t.hwnd, t.pid))
                        .or_else(|| {
                            state
                                .snapshot
                                .hit_at(p.x, p.y, state.cycle_index)
                                .map(|w| (w.hwnd, w.pid))
                        })
                } else {
                    None
                };
                if !state.annotate_mode && !state.quick_capture_adjustable {
                    // Instant Quick Capture (default): immediate, toolbar-free commit!
                    let (picked_hwnd, picked_pid) = match state.picked_window {
                        Some((h, pid)) => (Some(h), Some(pid)),
                        None => (None, None),
                    };
                    state.outcome = Some(OverlayOutcome::Committed {
                        rect,
                        was_window_pick: was_window,
                        picked_hwnd,
                        picked_pid,
                        annotate_mode: false,
                        annotations: AnnotationDocument::new(),
                        action: CommitAction::DefaultOutput,
                    });
                } else if !state.annotate_mode && state.quick_capture_adjustable {
                    // Adjustable Quick Capture: keep selection movable/resizable with compact confirmation bar
                    state.ui.quick_adjust_mode = true;
                    state.settle_recording_area(None);
                    (state.choice.wanted, state.choice.back) = (None, None);
                    state.keep_selection();
                    repaint(state);
                } else {
                    // Annotated Capture: default to Arrow for immediate direct drawing
                    state.ui.quick_adjust_mode = false;
                    state.ui.active_tool = ToolKind::Arrow;
                    repaint(state);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            if state.editing_text_id.is_some() {
                state.finish_text_edit();
                repaint(state);
            } else {
                state.outcome = Some(OverlayOutcome::Cancelled);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if matches!(state.engine.state, SelectionState::Committed { .. }) {
                let delta = ((wparam.0 >> 16) as u16) as i16;
                state.step_contextual_size(if delta > 0 { 1 } else { -1 });
                repaint(state);
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(id) = state.editing_text_id {
                let ch_code = wparam.0 as u32;
                if ch_code >= 32 {
                    if let Some(c) = char::from_u32(ch_code) {
                        if let Some(it) = state.doc.selected_item_mut() {
                            if it.id == id {
                                if let AnnotationShape::Text { ref mut text, .. } = it.shape {
                                    text.push(c);
                                    repaint(state);
                                }
                            }
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = is_ctrl_down();
            let shift = is_shift_down();

            // Active inline text editing takes keyboard priority
            if let Some(id) = state.editing_text_id {
                if vk == VK_ESCAPE.0 {
                    state.finish_text_edit();
                    repaint(state);
                    return LRESULT(0);
                } else if vk == VK_RETURN.0 {
                    if ctrl {
                        state.finish_text_edit();
                    } else if let Some(it) = state.doc.selected_item_mut() {
                        if it.id == id {
                            if let AnnotationShape::Text { ref mut text, .. } = it.shape {
                                text.push('\n');
                            }
                        }
                    }
                    repaint(state);
                    return LRESULT(0);
                } else if vk == VK_BACK.0 {
                    if let Some(it) = state.doc.selected_item_mut() {
                        if it.id == id {
                            if let AnnotationShape::Text { ref mut text, .. } = it.shape {
                                text.pop();
                            }
                        }
                    }
                    repaint(state);
                    return LRESULT(0);
                }
                return LRESULT(0);
            }

            if vk == VK_ESCAPE.0 {
                if state.ui.overflow_open {
                    state.ui.overflow_open = false;
                    repaint(state);
                } else if state.doc.selected_id().is_some() {
                    state.doc.select(None);
                    repaint(state);
                } else if let Some(mode) = state.choice.back.take() {
                    // One step back: what was selected before choosing anew.
                    state.restore_selection(mode);
                    repaint(state);
                } else {
                    state.outcome = Some(OverlayOutcome::Cancelled);
                }
                return LRESULT(0);
            }

            // Region and window, as in the bar. Not in the middle of drawing an area.
            let resting = matches!(state.engine.state, SelectionState::Hover { .. } | SelectionState::Committed { .. })
                && matches!(state.edit_drag, EditDrag::None);
            if state.ui.recording.is_some() && !ctrl && resting && matches!(vk, 0x52 | 0x57) {
                state.choose_record_mode(if vk == 0x52 { RecordMode::Region } else { RecordMode::Window });
                repaint(state);
                return LRESULT(0);
            }

            // Pre-commit Focus Strip shortcuts
            if !matches!(state.engine.state, SelectionState::Committed { .. }) {
                if vk == 0x46 && state.ui.recording.is_some() {
                    state.select_whole_screen();
                    repaint(state);
                } else if vk == VK_SPACE.0 && (state.ui.recording.is_some() || state.ui.scrolling) {
                    return LRESULT(0);
                } else if vk == VK_SPACE.0 {
                    state.annotate_mode = !state.annotate_mode;
                    state.ui.quick_adjust_mode = !state.annotate_mode && state.quick_capture_adjustable;
                    repaint(state);
                } else if vk == VK_M.0 {
                    state.show_magnifier = !state.show_magnifier;
                    repaint(state);
                } else if vk == VK_TAB.0 && matches!(state.engine.state, SelectionState::Hover { .. })
                {
                    state.cycle_index = state.cycle_index.wrapping_add(1);
                    let target = state.resolve_hover_target(state.last_cursor);
                    state.hovered_target = target;
                    state
                        .engine
                        .set_hover(target.map(|t| t.rect), state.cycle_index);
                    repaint(state);
                }
                return LRESULT(0);
            }

            // Adjustable Quick Capture keyboard controls (no annotation tool hotkeys until upgraded)
            if state.is_in_quick_adjust_phase() {
                if state.ui.recording.is_some() {
                    if vk == 0x46 {
                        state.select_whole_screen();
                        repaint(state);
                        return LRESULT(0);
                    }
                    // Saving, editing, and annotating belong to screenshots.
                    if ctrl || vk == VK_SPACE.0 || vk == 0x41 {
                        return LRESULT(0);
                    }
                }
                if ctrl {
                    match vk {
                        0x43 => state.commit_with(CommitAction::DefaultOutput),
                        0x53 => state.trigger_save_as(),
                        0x45 => state.commit_with(CommitAction::OpenInEditor),
                        _ => {}
                    }
                    return LRESULT(0);
                }
                let step = if shift { 10 } else { 1 };
                match vk {
                    v if v == VK_RETURN.0 => state.commit_with(CommitAction::DefaultOutput),
                    v if v == VK_SPACE.0 || v == 0x41 => {
                        state.upgrade_quick_adjust_to_annotate();
                        repaint(state);
                    }
                    v if v == VK_LEFT.0 => {
                        state.nudge_committed_selection(-step, 0);
                        repaint(state);
                    }
                    v if v == VK_RIGHT.0 => {
                        state.nudge_committed_selection(step, 0);
                        repaint(state);
                    }
                    v if v == VK_UP.0 => {
                        state.nudge_committed_selection(0, -step);
                        repaint(state);
                    }
                    v if v == VK_DOWN.0 => {
                        state.nudge_committed_selection(0, step);
                        repaint(state);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }

            // Edit / Annotate mode shortcuts
            if ctrl {
                match vk {
                    0x5A => {
                        // Ctrl+Z / Ctrl+Shift+Z
                        if shift {
                            state.doc.redo();
                        } else {
                            state.doc.undo();
                        }
                        repaint(state);
                    }
                    0x59 => {
                        // Ctrl+Y
                        state.doc.redo();
                        repaint(state);
                    }
                    0x43 => {
                        // Ctrl+C -> Copy & Done
                        state.commit_with(CommitAction::DefaultOutput);
                    }
                    0x53 => {
                        // Ctrl+S -> Save As PNG
                        state.trigger_save_as();
                    }
                    0x45 => {
                        // Ctrl+E -> Open in standalone Image Editor
                        state.commit_with(CommitAction::OpenInEditor);
                    }
                    0x44 => {
                        // Ctrl+D -> Duplicate selected item
                        state.doc.duplicate_selected(18.0 * state.scale);
                        repaint(state);
                    }
                    0xDB => {
                        // Ctrl+[ / Ctrl+Shift+[ -> Send Backward / Send to Back
                        let act = if shift {
                            ZOrderAction::SendToBack
                        } else {
                            ZOrderAction::SendBackward
                        };
                        if state.doc.reorder_selected(act) {
                            repaint(state);
                        }
                    }
                    0xDD => {
                        // Ctrl+] / Ctrl+Shift+] -> Bring Forward / Bring to Front
                        let act = if shift {
                            ZOrderAction::BringToFront
                        } else {
                            ZOrderAction::BringForward
                        };
                        if state.doc.reorder_selected(act) {
                            repaint(state);
                        }
                    }
                    _ => {}
                }
                return LRESULT(0);
            }

            match vk {
                v if v == VK_RETURN.0 => state.commit_with(CommitAction::DefaultOutput),
                v if v == VK_TAB.0 => {
                    if state.doc.cycle_selection(!shift).is_some() {
                        state.ui.active_tool = ToolKind::Select;
                        repaint(state);
                    }
                }
                v if v == VK_LEFT.0 || v == VK_RIGHT.0 || v == VK_UP.0 || v == VK_DOWN.0 => {
                    if state.doc.selected_id().is_some() {
                        let step = if shift { 10.0 } else { 1.0 };
                        let (dx, dy) = if v == VK_LEFT.0 {
                            (-step, 0.0)
                        } else if v == VK_RIGHT.0 {
                            (step, 0.0)
                        } else if v == VK_UP.0 {
                            (0.0, -step)
                        } else {
                            (0.0, step)
                        };
                        state.doc.push_undo_snapshot();
                        if let Some(it) = state.doc.selected_item_mut() {
                            it.translate(dx, dy);
                        }
                        repaint(state);
                    }
                }
                v if v == VK_DELETE.0 || v == VK_BACK.0 => {
                    if state.doc.delete_selected() {
                        repaint(state);
                    }
                }
                0x56 => {
                    // V -> Select
                    state.ui.active_tool = ToolKind::Select;
                    state.ui.overflow_open = false;
                    repaint(state);
                }
                0x41 => {
                    // A -> Arrow
                    state.ui.active_tool = ToolKind::Arrow;
                    state.ui.overflow_open = false;
                    state.doc.select(None);
                    repaint(state);
                }
                0x52 => {
                    // R -> Rect
                    state.ui.active_tool = ToolKind::Rect;
                    state.ui.overflow_open = false;
                    state.doc.select(None);
                    repaint(state);
                }
                0x45 => {
                    // E -> Ellipse
                    state.ui.active_tool = ToolKind::Ellipse;
                    state.ui.overflow_open = false;
                    state.doc.select(None);
                    repaint(state);
                }
                0x4C => {
                    // L -> Line
                    state.ui.active_tool = ToolKind::Line;
                    state.ui.overflow_open = false;
                    state.doc.select(None);
                    repaint(state);
                }
                0x50 => {
                    // P -> Pen
                    state.ui.active_tool = ToolKind::Pen;
                    state.ui.overflow_open = false;
                    state.doc.select(None);
                    repaint(state);
                }
                0x54 => {
                    // T -> Text
                    state.ui.active_tool = ToolKind::Text;
                    state.ui.overflow_open = false;
                    state.doc.select(None);
                    repaint(state);
                }
                0x4E => {
                    // N -> Numbered Step
                    state.ui.active_tool = ToolKind::Step;
                    state.ui.overflow_open = false;
                    state.doc.select(None);
                    repaint(state);
                }
                0x48 => {
                    // H -> Highlight
                    state.ui.active_tool = ToolKind::Highlight;
                    state.ui.overflow_open = false;
                    state.doc.select(None);
                    repaint(state);
                }
                0x58 => {
                    // X -> Opaque Redact
                    state.ui.active_tool = ToolKind::Redact;
                    state.ui.overflow_open = false;
                    state.doc.select(None);
                    repaint(state);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    }));
    res.unwrap_or(LRESULT(0))
}

/// Drains any leftover `WM_QUIT` messages on the current thread queue so repeated
/// interactive overlays inside a warm worker process NEVER cancel immediately.
fn drain_stray_wm_quit() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}
    }
}

fn new_overlay_state<'a>(
    hwnd: HWND,
    frozen: &'a FrozenDesktop,
    snapshot: &'a WindowSnapshot,
    options: OverlayOptions,
    monitors: Vec<MonitorInfo>,
    primary_scale: f32,
) -> Result<Box<OverlayState<'a>>, String> {
    let vb = frozen.virtual_bounds();
    let dark = options.dark_theme.unwrap_or_else(is_system_dark_mode);
    let renderer = D2DRenderer::new(hwnd, frozen, primary_scale, dark)?;
    let threshold_px = (options.drag_threshold_dip.max(2.0) * primary_scale).round() as i32;
    let mut engine = SelectionEngine::new(vb, threshold_px);

    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    let start_pt = Point::new(pt.x, pt.y);
    let mut browser_cache = BrowserTargetCache::new(frozen);
    let browser_enabled = options.recording.is_none() && !options.scrolling;
    let init_target = browser_cache.resolve_target(snapshot, vb, start_pt, 0, browser_enabled);
    engine.set_hover(init_target.map(|t| t.rect), 0);

    let default_color = options
        .default_color_hex
        .as_deref()
        .and_then(ColorRgba::from_hex)
        .unwrap_or(INK_PALETTE[0]);
    let default_sizing = ToolSizing::from_config(
        options.default_stroke_size.as_deref(),
        options.default_stroke_width_px,
        options.default_font_size_px,
        options.default_highlight_width_px,
    );
    let default_redact = options
        .default_redaction_mode
        .as_deref()
        .map(RedactMode::from_str_lossy)
        .unwrap_or(RedactMode::Opaque);

    let mut state = Box::new(OverlayState {
        hwnd,
        vb,
        monitors,
        scale: primary_scale,
        snapshot,
        browser_cache,
        hovered_target: init_target,
        engine,
        renderer,
        annotate_mode: options.start_in_annotate_mode && options.recording.is_none(),
        quick_capture_adjustable: options.quick_capture_adjustable || options.recording.is_some(),
        show_magnifier: options.show_magnifier,
        cycle_index: 0,
        picked_window: None,
        last_cursor: start_pt,
        doc: AnnotationDocument::new(),
        ui: ApertureVisualState {
            active_tool: ToolKind::Arrow,
            active_color: default_color,
            active_redact_color: REDACT_SWATCHES[0],
            sizing: default_sizing,
            rect_filled: false,
            text_pill: true,
            redact_mode: default_redact,
            overflow_open: false,
            show_shortcut_hints: options.show_shortcut_hints,
            quick_adjust_mode: !options.start_in_annotate_mode && options.quick_capture_adjustable,
            manual_offset: None,
            hovered_action: None,
            recording: options.recording,
            scrolling: options.scrolling,
        },
        layout: None,
        edit_drag: EditDrag::None,
        editing_text_id: None,
        pending_save_as: false,
        outcome: None,
        choice: RecordChoice::default(),
    });
    if let Some(rect) = options.preselected {
        let rect = rect.clamp_to(vb);
        if rect.width() >= 16 && rect.height() >= 16 {
            state.engine.state = SelectionState::Committed { rect, release_point: Point::new(rect.right, rect.bottom), was_window_pick: false };
            state.ui.quick_adjust_mode = true;
            state.settle_recording_area(None);
            let whole = state.ui.recording.as_ref().is_some_and(|r| r.screens.iter().any(|s| s.0 == rect));
            if whole {
                state.choice.screen = Some(KeptSelection { rect, release_point: Point::new(rect.right - 1, rect.bottom - 1), window: None });
            }
        }
    }
    Ok(state)
}

pub fn run_interactive_overlay(
    frozen: &FrozenDesktop,
    snapshot: &WindowSnapshot,
    options: OverlayOptions,
) -> Result<(OverlayOutcome, Duration), String> {
    drain_stray_wm_quit();

    let prev_fg = current_foreground_window();
    let t0 = Instant::now();

    register_overlay_class()?;
    let vb = frozen.virtual_bounds();
    let monitors = enumerate_monitors();
    let primary_scale = monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())
        .map(|m| m.scale())
        .unwrap_or(1.0);

    let hinst = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            OVERLAY_CLASS,
            w!("Stillpoint Capture Overlay"),
            WS_POPUP,
            vb.left,
            vb.top,
            vb.width(),
            vb.height(),
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW(overlay) failed: {e}"))?
    };

    let hide_from_capture = options.hide_from_capture;
    let mut state = new_overlay_state(hwnd, frozen, snapshot, options, monitors, primary_scale)?;
    if hide_from_capture {
        let _ = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) };
    }

    repaint(&mut state);

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *state as *mut OverlayState as isize);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            vb.left,
            vb.top,
            vb.width(),
            vb.height(),
            SWP_SHOWWINDOW,
        );
        let _ = SetForegroundWindow(hwnd);
    }

    let first_frame_elapsed = t0.elapsed();

    let mut msg = MSG::default();
    unsafe {
        while state.outcome.is_none() && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if state.pending_save_as {
                state.pending_save_as = false;
                state.execute_deferred_save_as();
            }
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }

    drain_stray_wm_quit();

    let _ = restore_foreground_window(prev_fg);
    flush_dwm();

    Ok((
        state.outcome.take().unwrap_or(OverlayOutcome::Cancelled),
        first_frame_elapsed,
    ))
}

/// Non-intrusive hidden-window overlay pipeline benchmark (never flashes screen).
pub fn benchmark_overlay_pipeline_hidden(
    frozen: &FrozenDesktop,
    snapshot: &WindowSnapshot,
) -> Result<(Duration, Duration), String> {
    register_overlay_class()?;
    let vb = frozen.virtual_bounds();
    let monitors = enumerate_monitors();
    let scale = monitors
        .iter()
        .find(|m| m.is_primary)
        .map(|m| m.scale())
        .unwrap_or(1.0);

    let hinst = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };

    let t_setup = Instant::now();
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            OVERLAY_CLASS,
            w!("Stillpoint Hidden Bench Overlay"),
            WS_POPUP,
            vb.left,
            vb.top,
            vb.width(),
            vb.height(),
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW(bench) failed: {e}"))?
    };

    let renderer = D2DRenderer::new(hwnd, frozen, scale, true)?;
    let setup_dur = t_setup.elapsed();

    let mut engine = SelectionEngine::new(vb, 5);
    let sample_rect = snapshot
        .windows
        .first()
        .map(|w| w.bounds)
        .unwrap_or_else(|| Rect::from_xywh(vb.left + 200, vb.top + 200, 1332, 574));
    engine.set_hover(Some(sample_rect), 0);

    let doc = AnnotationDocument::new();
    let ui = ApertureVisualState {
        active_tool: ToolKind::Arrow,
        active_color: INK_PALETTE[0],
        active_redact_color: REDACT_SWATCHES[0],
        sizing: ToolSizing::default(),
        rect_filled: false,
        text_pill: true,
        redact_mode: RedactMode::Opaque,
        overflow_open: false,
        show_shortcut_hints: true,
        quick_adjust_mode: false,
        manual_offset: None,
        hovered_action: None,
        recording: None,
        scrolling: false,
    };
    let mut layout = None;
    let t_draw = Instant::now();
    renderer.render(
        vb,
        &engine,
        false,
        false,
        true,
        Point::new(vb.left + 400, vb.top + 400),
        &monitors,
        scale,
        &doc,
        None,
        None,
        &ui,
        &mut layout,
    );
    let draw_dur = t_draw.elapsed();

    unsafe {
        let _ = DestroyWindow(hwnd);
    }

    Ok((setup_dur, draw_dur))
}

/// Interactive hidden-window self-test for Adjustable Quick Capture mode:
/// verifies that clicking/dragging commits into adjustable bounds (NOT instant exit),
/// renders ONLY compact confirmation controls (zero annotation drawing tools),
/// supports moving, resizing via handles, arrow-key nudging, and confirms with Enter.
pub fn run_quick_adjust_self_test(
    frozen: &FrozenDesktop,
    snapshot: &WindowSnapshot,
) -> Result<String, String> {
    register_overlay_class()?;
    let vb = frozen.virtual_bounds();
    let monitors = enumerate_monitors();
    let scale = monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())
        .map(|m| m.scale())
        .unwrap_or(1.0);
    let hinst = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            OVERLAY_CLASS,
            w!("Stillpoint QuickAdjust SelfTest"),
            WS_POPUP,
            vb.left,
            vb.top,
            vb.width(),
            vb.height(),
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW(quick_adjust_test): {e}"))?
    };

    let renderer = D2DRenderer::new(hwnd, frozen, scale, true)?;
    let mut engine = SelectionEngine::new(vb, (4.0 * scale).round() as i32);
    let init_rect = Rect::from_xywh(
        vb.left + (vb.width() / 4).max(100),
        vb.top + (vb.height() / 4).max(100),
        480.min(vb.width() / 2),
        320.min(vb.height() / 2),
    );
    let rel_pt = Point::new(init_rect.right, init_rect.bottom);
    engine.state = SelectionState::Committed {
        rect: init_rect,
        release_point: rel_pt,
        was_window_pick: false,
    };

    let mut state = Box::new(OverlayState {
        hwnd,
        vb,
        monitors,
        scale,
        snapshot,
        browser_cache: BrowserTargetCache::new(frozen),
        hovered_target: None,
        engine,
        renderer,
        annotate_mode: false,
        quick_capture_adjustable: true,
        show_magnifier: false,
        cycle_index: 0,
        picked_window: None,
        last_cursor: rel_pt,
        doc: AnnotationDocument::new(),
        ui: ApertureVisualState {
            active_tool: ToolKind::Arrow,
            active_color: INK_PALETTE[0],
            active_redact_color: REDACT_SWATCHES[0],
            sizing: ToolSizing::default(),
            rect_filled: false,
            text_pill: true,
            redact_mode: RedactMode::Opaque,
            overflow_open: false,
            show_shortcut_hints: true,
            quick_adjust_mode: true,
            manual_offset: None,
            hovered_action: None,
            recording: None,
            scrolling: false,
        },
        layout: None,
        edit_drag: EditDrag::None,
        editing_text_id: None,
        pending_save_as: false,
        outcome: None,
        choice: RecordChoice::default(),
    });

    repaint(&mut state);

    // 1. Verify compact confirmation pill rendered with ZERO drawing tools and NO sub-pill
    let lay = state
        .layout
        .as_ref()
        .ok_or("Quick Adjust overlay failed to produce a confirmation layout")?;
    if lay.subpill_rect.is_some() || lay.overflow_rect.is_some() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Err("Quick Adjust unexpectedly displayed sub-pill or overflow popover".into());
    }
    if lay
        .hits
        .iter()
        .any(|h| matches!(h.action, ToolbarAction::SelectTool(_)))
    {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Err("Quick Adjust unexpectedly displayed full annotation tools".into());
    }

    // 2. Verify keyboard nudge moves selection bounds accurately
    state.nudge_committed_selection(24, -12);
    repaint(&mut state);
    let nudged = state
        .committed_rect()
        .ok_or("Selection disappeared after nudge")?;
    if nudged.left != init_rect.left + 24 || nudged.top != init_rect.top - 12 {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Err(format!(
            "Quick Adjust nudge mismatch: got {nudged:?}, expected offset (+24, -12) from {init_rect:?}"
        ));
    }

    // 3. Verify confirmation commits exact adjusted rectangle via Enter / CommitAction::DefaultOutput
    let raw = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            hwnd,
            WM_KEYDOWN,
            Some(WPARAM(VK_RETURN.0 as usize)),
            Some(LPARAM(0)),
        );
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }
    let state = unsafe { Box::from_raw(raw) };
    match state.outcome {
        Some(OverlayOutcome::Committed {
            rect,
            annotate_mode: false,
            annotations,
            ..
        }) => {
            if rect != nudged || !annotations.is_empty() {
                return Err(format!(
                    "Quick Adjust committed rect/annotations mismatch: rect={rect:?} vs {nudged:?}"
                ));
            }
            Ok(format!(
                "PASS (compact confirmation pill only, 0 annotation tools, nudge (+24,-12) -> {}x{}, Enter commit verified)",
                rect.width(),
                rect.height()
            ))
        }
        other => Err(format!(
            "Quick Adjust Enter commit produced unexpected outcome: {other:?}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::PostQuitMessage;

    #[test]
    fn drain_stray_wm_quit_prevents_second_capture_immediate_cancel() {
        // Regression test for Stage 1 live bug where a leftover WM_QUIT on the warm
        // worker thread caused every 2nd capture to exit GetMessageW immediately.
        unsafe { PostQuitMessage(0) };
        drain_stray_wm_quit();

        let mut msg = MSG::default();
        let has_quit = unsafe { PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() };
        assert!(
            !has_quit,
            "Thread message queue must contain zero leftover WM_QUIT messages between captures"
        );
    }

    #[test]
    fn d2d_offscreen_export_preserves_irreversible_opaque_redaction() {
        let mut bgra = Vec::with_capacity(240 * 160 * 4);
        for y in 0..160u32 {
            for x in 0..240u32 {
                bgra.extend_from_slice(&[(x % 255) as u8, (y % 255) as u8, 220, 255]);
            }
        }
        let base = stillpoint_output::BgraImage {
            width: 240,
            height: 160,
            bgra,
        };
        let mut doc = AnnotationDocument::new();
        doc.add_item(
            INK_PALETTE[0],
            4.0,
            AnnotationShape::Arrow {
                start: PointF::new(10.0, 10.0),
                end: PointF::new(100.0, 50.0),
            },
        );
        doc.add_item(
            REDACT_SWATCHES[0],
            1.0,
            AnnotationShape::Redact {
                rect: RectF::normalized(50.0, 60.0, 180.0, 120.0),
                mode: RedactMode::Opaque,
            },
        );
        let out = flatten_annotations_high_quality(&base, &doc);
        let stride = out.width as usize;
        for y in 60..120usize {
            for x in 50..180usize {
                let off = (y * stride + x) * 4;
                assert_eq!(
                    &out.bgra[off..off + 4],
                    &[
                        REDACT_SWATCHES[0].b,
                        REDACT_SWATCHES[0].g,
                        REDACT_SWATCHES[0].r,
                        255
                    ],
                    "GPU+CPU redaction leaked pixel at ({x},{y})"
                );
            }
        }
    }

    #[test]
    fn quick_adjust_layout_is_compact_and_excludes_annotation_tools() {
        let ui = ApertureVisualState {
            active_tool: ToolKind::Arrow,
            active_color: INK_PALETTE[0],
            active_redact_color: REDACT_SWATCHES[0],
            sizing: ToolSizing::default(),
            rect_filled: false,
            text_pill: true,
            redact_mode: RedactMode::Opaque,
            overflow_open: false,
            show_shortcut_hints: true,
            quick_adjust_mode: true,
            manual_offset: None,
            hovered_action: None,
            recording: None,
            scrolling: false,
        };
        let mon = Rect::from_xywh(0, 0, 2560, 1440);
        let sel = Rect::from_xywh(400, 300, 800, 500);
        let lay = compute_quick_adjust_layout(sel, Point::new(1200, 800), mon, 2.0, &ui);
        assert!(lay.subpill_rect.is_none(), "Quick Adjust must NOT show contextual sub-pill");
        assert!(lay.overflow_rect.is_none(), "Quick Adjust must NOT show overflow popover");
        assert!(
            lay.hits
                .iter()
                .all(|h| !matches!(h.action, ToolbarAction::SelectTool(_))),
            "Quick Adjust must NOT display annotation drawing tools"
        );
        assert!(lay.hits.iter().any(|h| h.action == ToolbarAction::CopyAndDone));
        assert!(lay.hits.iter().any(|h| h.action == ToolbarAction::SaveAs));
        assert!(lay.hits.iter().any(|h| h.action == ToolbarAction::UpgradeToAnnotate));
        assert!(lay.hits.iter().any(|h| h.action == ToolbarAction::Cancel));
        assert!(lay.primary_rect.left >= mon.left && lay.primary_rect.right <= mon.right);
        assert!(lay.primary_rect.top >= mon.top && lay.primary_rect.bottom <= mon.bottom);
        // Verify zero overlapping controls
        for i in 0..lay.hits.len() {
            for j in (i + 1)..lay.hits.len() {
                let a = lay.hits[i].rect;
                let b = lay.hits[j].rect;
                assert!(
                    !(a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top),
                    "Overlapping quick-adjust hits: {:?} vs {:?}",
                    lay.hits[i].action,
                    lay.hits[j].action
                );
            }
        }
    }

    /// Freely switching between the modes, without cancelling, on two synthetic screens.
    #[test]
    fn record_modes_can_be_switched_and_give_back_the_last_selection() {
        use stillpoint_windows::{DetectedWindow, ElevationStatus};
        use stillpoint_core::recording::{EncoderSupport, RecordingOptions};
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        use RecordMode::{Region, Screen, Window};

        register_overlay_class().unwrap();
        let (left, right) = (Rect::new(0, 0, 640, 400), Rect::new(640, 0, 1280, 400));
        let all = Rect::new(0, 0, 1280, 400);
        let frozen = FrozenDesktop::Cpu {
            desktop: stillpoint_capture::CpuFrozenDesktop {
                virtual_bounds: all,
                image: stillpoint_output::BgraImage { width: 1280, height: 400, bgra: vec![60; 1280 * 400 * 4] },
            },
            backend: stillpoint_capture::CaptureBackend::GdiBitBlt,
        };
        let window = Rect::new(40, 80, 340, 260);
        let detected = DetectedWindow {
            hwnd: 77,
            pid: 88,
            bounds: window,
            raw_rect: window,
            used_dwm_bounds: true,
            is_maximized: false,
            elevation: ElevationStatus::Normal,
        };
        let snapshot = WindowSnapshot { windows: vec![detected], stats: Default::default() };
        let hwnd = unsafe {
            CreateWindowExW(WS_EX_TOOLWINDOW, OVERLAY_CLASS, w!("Record modes"), WS_POPUP, 0, 0, 1280, 400, None, None, None, None).unwrap()
        };
        let one = enumerate_monitors()[0].clone();
        let monitors = vec![
            MonitorInfo { is_primary: true, bounds: left, work_area: left, ..one.clone() },
            MonitorInfo { is_primary: false, bounds: right, work_area: right, ..one },
        ];
        let e = EncoderSupport { h264: true, av1: false };
        let bar = RecordingBar::new(RecordingOptions::default(), vec![(left, e), (right, e)]);
        let options = OverlayOptions { recording: Some(bar), dark_theme: Some(true), ..Default::default() };
        let mut state = new_overlay_state(hwnd, &frozen, &snapshot, options, monitors, 1.0).unwrap();
        state.last_cursor = Point::new(300, 200);
        repaint(&mut state);
        let raw = Box::into_raw(state);
        let address = raw as isize;
        let s = || unsafe { &mut *(address as *mut OverlayState) };
        let key = |vk: u16| unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, address);
            SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(vk as usize)), Some(LPARAM(0)));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        };
        // Clicks the button itself, so it has to be on the bar that is shown.
        let click = |mode: RecordMode| {
            let action = ToolbarAction::Record(RecordChip::Mode(mode));
            let hit = s().layout.as_ref().unwrap().hits.iter().find(|h| h.action == action).cloned().unwrap();
            s().last_cursor = Point::new(hit.rect.left + 2, hit.rect.top + 2);
            s().handle_toolbar_action(hit.action, hit.rect, Point::new(hit.rect.left + 2, hit.rect.top + 2));
            repaint(s());
        };
        let shown = || (s().ui.recording.as_ref().unwrap().mode, s().committed_rect());
        let select = |rect: Rect, window: Option<(isize, u32)>| {
            s().picked_window = window;
            s().engine.state = SelectionState::Committed { rect, release_point: Point::new(rect.right, rect.bottom), was_window_pick: window.is_some() };
            s().ui.quick_adjust_mode = true;
            (s().choice.wanted, s().choice.back) = (None, None);
            s().keep_selection();
            repaint(s());
        };

        assert_eq!(shown(), (Window, None), "a click takes a window at first");
        click(Region);
        assert_eq!(shown(), (Region, None));
        assert_eq!(s().resolve_hover_target(Point::new(300, 200)).map(|t| t.rect), None, "no window is offered for an area");
        click(Window);
        assert_eq!(s().resolve_hover_target(Point::new(300, 200)).map(|t| t.rect), Some(window));
        assert_eq!(shown(), (Window, None));

        // The reported case: window, whole screen, back to the window.
        let area = Rect::new(100, 100, 260, 220);
        select(window, Some((77, 88)));
        let place = |mode: RecordMode| {
            let action = ToolbarAction::Record(RecordChip::Mode(mode));
            s().layout.as_ref().unwrap().hits.iter().find(|h| h.action == action).unwrap().rect
        };
        let before = place(Window);
        click(Screen);
        assert_eq!(shown(), (Screen, Some(left)));
        assert_eq!(place(Window), before, "the bar stays under the pointer");
        click(Window);
        assert_eq!((shown(), s().picked_window, place(Window)), ((Window, Some(window)), Some((77, 88)), before));

        // No area yet: choose one. Esc goes back to the window instead of cancelling.
        click(Region);
        assert_eq!(shown(), (Region, None));
        assert!(s().ui.recording.as_ref().unwrap().hint().contains("[Esc] Back"));
        key(VK_ESCAPE.0);
        assert_eq!((shown(), s().picked_window, s().outcome.is_none()), ((Window, Some(window)), Some((77, 88)), true));
        select(area, None);
        assert_eq!(shown(), (Region, Some(area)));
        for (mode, rect) in [(Window, window), (Screen, left), (Region, area), (Screen, left), (Window, window), (Region, area)] {
            click(mode);
            assert_eq!(shown(), (mode, Some(rect)));
        }
        // The same by keyboard, and the active mode again starts a new selection.
        key(0x57);
        assert_eq!(shown(), (Window, Some(window)));
        key(0x52);
        assert_eq!(shown(), (Region, Some(area)));
        key(0x52);
        assert_eq!(shown(), (Region, None));
        key(VK_ESCAPE.0);
        assert_eq!(shown(), (Region, Some(area)));

        // A window that was moved by hand is an area. The window itself can still be had.
        click(Window);
        s().nudge_committed_selection(5, 0);
        repaint(s());
        assert_eq!(shown(), (Region, Some(Rect::new(45, 80, 345, 260))));
        click(Window);
        assert_eq!((shown(), s().picked_window), ((Window, Some(window)), Some((77, 88))));

        // Screen again takes the next screen, and starting records what is shown.
        click(Screen);
        click(Screen);
        assert_eq!(shown(), (Screen, Some(right)));
        click(Screen);
        assert_eq!(shown(), (Screen, Some(left)));
        click(Window);
        key(VK_RETURN.0);
        match s().outcome.take() {
            Some(OverlayOutcome::Committed { rect, was_window_pick: true, picked_hwnd: Some(77), .. }) => assert_eq!(rect, window),
            other => panic!("{other:?}"),
        }
        key(VK_ESCAPE.0);
        assert!(matches!(s().outcome, Some(OverlayOutcome::Cancelled)), "with a selection, Esc still cancels");
        drop(unsafe { Box::from_raw(raw) });
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    /// Choosing what to record, on a synthetic desktop in a hidden window. With
    /// `STILLPOINT_TEST_PICTURES` set to a folder, the rendered overlay is saved there.
    #[test]
    fn record_mode_shows_the_size_starts_on_enter_and_never_annotates() {
        use stillpoint_core::recording::{EncoderSupport, RecordingFormat, RecordingOptions};
        use windows::Win32::Graphics::Direct3D11::*;
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

        register_overlay_class().unwrap();
        let (w, h) = (5120i32, 2160i32);
        let screen = Rect::new(0, 0, w, h);
        let bgra = (0..w * h).flat_map(|i| {
            let (x, y) = (i % w, i / w);
            if (x / 40 + y / 40) % 2 == 0 { [70, 60, 50, 255] } else { [90, 80, 70, 255] }
        }).collect();
        let frozen = FrozenDesktop::Cpu {
            desktop: stillpoint_capture::CpuFrozenDesktop {
                virtual_bounds: screen,
                image: stillpoint_output::BgraImage { width: w as u32, height: h as u32, bgra },
            },
            backend: stillpoint_capture::CaptureBackend::GdiBitBlt,
        };
        let snapshot = WindowSnapshot { windows: Vec::new(), stats: Default::default() };
        let hwnd = unsafe {
            CreateWindowExW(WS_EX_TOOLWINDOW, OVERLAY_CLASS, w!("Record test"), WS_POPUP, 0, 0, w, h, None, None, None, None).unwrap()
        };
        let monitors = vec![MonitorInfo { is_primary: true, bounds: screen, work_area: screen, ..enumerate_monitors()[0].clone() }];
        let bar = RecordingBar::new(RecordingOptions::default(), vec![(screen, EncoderSupport { h264: true, av1: true })]);
        let options = OverlayOptions { recording: Some(bar), preselected: Some(Rect::new(300, 300, 1900, 1200)), dark_theme: Some(true), start_in_annotate_mode: true, ..Default::default() };
        let mut state = new_overlay_state(hwnd, &frozen, &snapshot, options, monitors, 2.0).unwrap();
        let save = |state: &mut OverlayState, name: &str| {
            let Ok(dir) = std::env::var("STILLPOINT_TEST_PICTURES") else { return };
            repaint(state);
            repaint(state);
            unsafe {
                let back: ID3D11Texture2D = state.renderer.swap_chain.GetBuffer(0).unwrap();
                let device: ID3D11Device = state.renderer.swap_chain.GetDevice().unwrap();
                let mut d = D3D11_TEXTURE2D_DESC::default();
                back.GetDesc(&mut d);
                (d.Usage, d.BindFlags, d.MiscFlags, d.CPUAccessFlags) = (D3D11_USAGE_STAGING, 0, 0, D3D11_CPU_ACCESS_READ.0 as u32);
                let mut copy = None;
                device.CreateTexture2D(&d, None, Some(&mut copy)).unwrap();
                let (copy, ctx) = (copy.unwrap(), device.GetImmediateContext().unwrap());
                ctx.CopyResource(&copy, &back);
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                let mut bgra = Vec::with_capacity((w * h * 4) as usize);
                for y in 0..h as usize {
                    bgra.extend_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), w as usize * 4));
                }
                bgra.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                let png = stillpoint_output::BgraImage { width: w as u32, height: h as u32, bgra }.encode_png().unwrap();
                std::fs::write(std::path::Path::new(&dir).join(name), png).unwrap();
            }
        };
        repaint(&mut state);
        save(&mut state, "record-region.png");
        assert!(!state.annotate_mode);
        let actions: Vec<_> = state.layout.as_ref().unwrap().hits.iter().map(|h| h.action.clone()).collect();
        assert!(actions.contains(&ToolbarAction::Record(RecordChip::Start)) && !actions.contains(&ToolbarAction::SaveAs));

        let raw = Box::into_raw(state);
        let address = raw as isize;
        let key = |vk: u16| unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, address);
            SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(vk as usize)), Some(LPARAM(0)));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        };
        key(VK_SPACE.0);
        assert!(!unsafe { &*raw }.annotate_mode, "Space belongs to screenshots");
        key(0x46); // F
        let state: &mut OverlayState = unsafe { &mut *(address as *mut OverlayState) };
        assert_eq!(state.committed_rect(), Some(screen));
        assert_eq!(state.ui.recording.as_ref().unwrap().headline(screen).0, "5120 × 2160 → 4096 × 1728 · 60 fps");
        save(state, "record-screen.png");
        key(0x52); // R: back to the area
        assert_eq!(state.committed_rect(), Some(Rect::new(300, 300, 1900, 1200)));
        key(0x52); // again: choose a new one
        save(state, "record-choosing.png");
        key(0x46);
        state.handle_toolbar_action(ToolbarAction::Record(RecordChip::FullSize), screen, Point::new(0, 0));
        state.handle_toolbar_action(ToolbarAction::Record(RecordChip::Fps), screen, Point::new(0, 0));
        assert!(state.outcome.is_none());
        key(VK_RETURN.0);
        let mut state = unsafe { Box::from_raw(raw) };
        match state.outcome.take() {
            Some(OverlayOutcome::Committed { rect, action: CommitAction::Record(o), .. }) => {
                assert_eq!((rect, o.format, o.fps), (screen, RecordingFormat::FullSize, 30));
            }
            other => panic!("{other:?}"),
        }
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn browser_content_nested_selection_contracts_expands_and_preserves_region_drag() {
        use stillpoint_windows::{DetectedWindow, ElevationStatus};

        register_overlay_class().unwrap();
        let screen = Rect::new(0, 0, 1280, 800);
        let frozen = FrozenDesktop::Cpu {
            desktop: stillpoint_capture::CpuFrozenDesktop {
                virtual_bounds: screen,
                image: stillpoint_output::BgraImage {
                    width: 1280,
                    height: 800,
                    bgra: vec![48; 1280 * 800 * 4],
                },
            },
            backend: stillpoint_capture::CaptureBackend::GdiBitBlt,
        };
        let browser_win = Rect::new(80, 40, 1180, 760);
        let content_vp = Rect::new(84, 160, 1160, 756);
        let non_browser = Rect::new(20, 20, 1240, 780);
        let snapshot = WindowSnapshot {
            windows: vec![
                DetectedWindow {
                    hwnd: 101,
                    pid: 1001,
                    bounds: browser_win,
                    raw_rect: browser_win,
                    used_dwm_bounds: true,
                    is_maximized: false,
                    elevation: ElevationStatus::Normal,
                },
                DetectedWindow {
                    hwnd: 202,
                    pid: 2002,
                    bounds: non_browser,
                    raw_rect: non_browser,
                    used_dwm_bounds: true,
                    is_maximized: false,
                    elevation: ElevationStatus::Normal,
                },
            ],
            stats: Default::default(),
        };
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                OVERLAY_CLASS,
                w!("Browser content test"),
                WS_POPUP,
                0,
                0,
                1280,
                800,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let monitors = vec![MonitorInfo {
            is_primary: true,
            bounds: screen,
            work_area: screen,
            ..enumerate_monitors()[0].clone()
        }];
        let mut state = new_overlay_state(
            hwnd,
            &frozen,
            &snapshot,
            OverlayOptions::default(),
            monitors,
            1.0,
        )
        .unwrap();
        state.browser_cache.seed(101, vec![content_vp]);
        state.browser_cache.seed(202, vec![]);

        let move_to = |st: &mut OverlayState, p: Point| {
            st.last_cursor = p;
            let target = st.resolve_hover_target(p);
            if matches!(st.engine.state, SelectionState::Hover { .. }) {
                st.hovered_target = target;
            }
            st.engine.mouse_move(p, target.map(|t| t.rect), st.cycle_index);
            repaint(st);
        };

        // 1. Hover over browser tabs/address bar -> full browser window highlighted
        move_to(&mut state, Point::new(400, 90));
        assert_eq!(state.engine.active_rect(), Some(browser_win));
        assert!(!state.hovered_target.unwrap().is_browser_content);

        // 2. Move into rendered webpage -> contracts immediately to content viewport
        move_to(&mut state, Point::new(400, 320));
        assert_eq!(state.engine.active_rect(), Some(content_vp));
        assert!(state.hovered_target.unwrap().is_browser_content);

        // 3. Move onto right scrollbar strip -> expands back to full browser window
        move_to(&mut state, Point::new(1170, 320));
        assert_eq!(state.engine.active_rect(), Some(browser_win));
        assert!(!state.hovered_target.unwrap().is_browser_content);

        // 4. Move back over tabs/bookmarks -> remains full browser window
        move_to(&mut state, Point::new(300, 120));
        assert_eq!(state.engine.active_rect(), Some(browser_win));
        assert!(!state.hovered_target.unwrap().is_browser_content);

        // 5. Click inside webpage -> captures content viewport while keeping browser HWND/PID
        move_to(&mut state, Point::new(500, 400));
        state.engine.mouse_down(Point::new(500, 400));
        let (picked_rect, _, was_win) = state.engine.mouse_up(Point::new(501, 400)).unwrap();
        assert_eq!(picked_rect, content_vp);
        assert!(was_win);
        assert_eq!(state.hovered_target.map(|t| (t.hwnd, t.pid)), Some((101, 1001)));

        // 6. Click-and-drag inside webpage still selects arbitrary region unchanged
        state.engine = SelectionEngine::new(screen, 4);
        move_to(&mut state, Point::new(300, 300));
        state.engine.mouse_down(Point::new(300, 300));
        move_to(&mut state, Point::new(540, 480));
        let (drag_rect, _, was_win_drag) = state.engine.mouse_up(Point::new(540, 480)).unwrap();
        assert_eq!(drag_rect, Rect::new(300, 300, 540, 480));
        assert!(!was_win_drag);

        // 7. Hovering outside browser over non-browser window retains ordinary window detection
        state.engine = SelectionEngine::new(screen, 4);
        move_to(&mut state, Point::new(40, 40));
        assert_eq!(state.engine.active_rect(), Some(non_browser));
        assert!(!state.hovered_target.unwrap().is_browser_content);
        assert_eq!(state.hovered_target.unwrap().hwnd, 202);

        // 8. Scrolling capture mode also reuses browser content detection while keeping browser HWND
        state.ui.scrolling = true;
        state.engine = SelectionEngine::new(screen, 4);
        move_to(&mut state, Point::new(400, 320));
        assert_eq!(state.engine.active_rect(), Some(content_vp));
        assert!(state.hovered_target.unwrap().is_browser_content);
        assert_eq!(state.hovered_target.map(|t| (t.hwnd, t.pid)), Some((101, 1001)));
        move_to(&mut state, Point::new(400, 90));
        assert_eq!(state.engine.active_rect(), Some(browser_win));
        assert!(!state.hovered_target.unwrap().is_browser_content);

        let _ = unsafe { DestroyWindow(hwnd) };
    }
}
