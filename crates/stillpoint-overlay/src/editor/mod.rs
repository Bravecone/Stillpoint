//! The Stillpoint Editor window (`stillpoint --editor`): native Direct2D, one process per window.
//!
//! - [`viewfinder`] places everything; it is pure and knows nothing about the window.
//! - `render` draws the canvas and that layout, `input` turns messages into actions,
//!   `logic` holds the document (marks, crop, undo, saving), `window` creates and runs it.
//! - [`clip`] is an open recording: the picture shown, playing, the film strip, and cutting.
//! - [`saving`] writes an edited recording in the background, and [`still`] looks for its still
//!   parts.
//! - `gpu` owns the swap chain and the picture on the graphics card.
//!
//! Guarantees kept by the self-tests in `selftest`: the original file is never changed unless
//! the user confirms it, "Solid" hides pixels for good, a saved crop holds no cropped-away
//! pixels, and undo and redo walk through marks and crops in the order they were made.
//! Dialogs run outside the window procedure, and no panic crosses into Windows.

mod clip;
mod crop;
mod gpu;
mod input;
mod logic;
mod render;
mod saving;
mod scroll;
mod still;
mod tiles;
#[cfg(test)]
mod long_test;
mod selftest;
mod viewfinder;
mod window;

pub use selftest::run_editor_workflow_self_test;
pub use window::run_image_editor;

use clip::{Clip, TimeDrag};
use saving::{Goal, Saving, Then};
use still::Looking;
use crop::*;
use gpu::EditorGpu;
use input::{editor_wndproc, is_shift_down};
use logic::paths_match_case_insensitive;
use window::create_editor_state;
use viewfinder::{Busy, CaptionButton, Control, Joined, Layout, Look, Menu, Model, Props};

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use stillpoint_annotate::{
    AnnotationDocument, AnnotationItem, AnnotationShape, ColorRgba, ContextualSizeSpec, HandleKind,
    INK_PALETTE, PointF, REDACT_SWATCHES, RectF, RedactMode, Span, ToolKind, ToolSizing, ZOrderAction,
    flatten_annotations, hit_test_rect_perimeter, resize_rect_from_origin, snap_45_deg,
};
use stillpoint_core::{
    DEFAULT_FILENAME_PATTERN, FilenameContext, Point, Rect,
    format_filename_stem,
};
use stillpoint_output::{
    BgraImage, audit_bmp_no_trailing, audit_jpeg_no_trailing_or_exif,
    audit_png_no_trailing_or_metadata, current_local_timestamp, suggest_edited_copy_path,
    copy_image_to_clipboard,
};
use stillpoint_windows::{
    apply_embedded_window_icons, apply_window_dark_titlebar, on_private_desktop, confirm_overwrite_original_dialog, confirm_unsaved_edits_dialog,
    enumerate_monitors, is_system_dark_mode, pick_open_image_dialog, pick_save_image_dialog, pick_save_recording_dialog,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_INTERPOLATION_MODE, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Bitmap1,
    ID2D1Device, ID2D1DeviceContext, ID2D1Factory1, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory,
    IDWriteFactory,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2,
    IDXGISurface, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, ClientToScreen, EndPaint, PAINTSTRUCT, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME,
    VIRTUAL_KEY, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyWindow, DispatchMessageW, EnumWindows, GWLP_USERDATA, GetClassNameW, GetClientRect, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId, HICON, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION,
    HTCLIENT, HTCLOSE, HTLEFT, HTMAXBUTTON, HTMINBUTTON, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, ICON_BIG, ICON_SMALL, IDC_ARROW,
    IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE,
    IDC_SIZEWE, GetCursor, IsZoomed, KillTimer, LoadCursorW, MINMAXINFO, MSG, NCCALCSIZE_PARAMS, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW,
    SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE, SM_CXPADDEDBORDER, SM_CYFRAME, SetTimer, SIZE_MINIMIZED, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetCursor,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, WM_CAPTURECHANGED, WM_CHAR,
    WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_PAINT, WM_QUIT, WM_SETCURSOR, WM_SETICON, WM_SIZE, WM_SYSCOMMAND, WM_TIMER, WNDCLASSW,
    WS_OVERLAPPEDWINDOW,
};
use windows::core::{BOOL, Interface, PCWSTR, w};
use windows_numerics::Vector2;

use crate::icons::draw_icon;
use crate::d2d_draw::{
    IconKind, color_to_d2d, create_round_stroke_style, create_ui_text_format, draw_annotation_d2d,
    draw_contextual_size_slider, flatten_annotations_high_quality, flatten_onto, rgba_f,
};

const EDITOR_CLASS: PCWSTR = w!("StillpointImageEditorClass");

/// Starts the title of an editor window whose edits have not been saved.
const UNSAVED_TITLE_MARK: &str = "• ";

/// An Image Editor window on the caller's desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenEditor {
    pub pid: u32,
    pub unsaved: bool,
}

/// Lists open Image Editor windows, so an update can leave unsaved work alone. Reads only the
/// title mark, which editors of every version set, and never returns the title itself.
pub fn open_editors() -> Vec<OpenEditor> {
    // Collected first: walking from window to window ends early if one closes meanwhile.
    unsafe extern "system" fn collect(hwnd: HWND, found: LPARAM) -> BOOL {
        let mut class = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
        if class[..len] == *unsafe { EDITOR_CLASS.as_wide() } {
            unsafe { (*(found.0 as *mut Vec<HWND>)).push(hwnd) };
        }
        true.into()
    }
    let mut windows: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&raw mut windows as isize));
    }
    windows
        .into_iter()
        .filter_map(|hwnd| {
            let mut pid = 0u32;
            let mut title = [0u16; 8];
            if unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) } == 0 {
                return None; // closed meanwhile
            }
            let len = unsafe { GetWindowTextW(hwnd, &mut title) } as usize;
            let unsaved = String::from_utf16_lossy(&title[..len]).starts_with(UNSAVED_TITLE_MARK);
            Some(OpenEditor { pid, unsaved })
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct EditorLaunchOptions {
    pub initial_image: Option<BgraImage>,
    pub initial_annotations: Option<AnnotationDocument>,
    /// Original on-disk file path if opened from a durable screenshot/image file.
    /// `None` for ephemeral captures or blank welcome canvas.
    pub source_path: Option<PathBuf>,
    /// Default directory suggested for Open/Save dialogs.
    pub default_dir: Option<PathBuf>,
    pub filename_prefix: String,
    pub filename_pattern: Option<String>,
    pub dark_theme: Option<bool>,
    pub show_shortcut_hints: bool,
    pub default_color_hex: Option<String>,
    pub default_stroke_size: Option<String>,
    pub default_stroke_width_px: Option<f32>,
    pub default_font_size_px: Option<f32>,
    pub default_highlight_width_px: Option<f32>,
    pub default_redaction_mode: Option<String>,
    pub window_icon: Option<isize>,
}

impl Default for EditorLaunchOptions {
    fn default() -> Self {
        Self {
            initial_image: None,
            initial_annotations: None,
            source_path: None,
            default_dir: None,
            filename_prefix: "Stillpoint".into(),
            filename_pattern: None,
            dark_theme: None,
            show_shortcut_hints: true,
            default_color_hex: None,
            default_stroke_size: None,
            default_stroke_width_px: None,
            default_font_size_px: None,
            default_highlight_width_px: None,
            default_redaction_mode: None,
            window_icon: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EditorAction {
    OpenFile,
    PasteClipboard,
    SaveCopy,
    SaveAs,
    OverwriteOriginal,
    CopyClipboard,
    /// The current picture of a recording.
    CopyFrame,
    CancelSaving,
    SelectTool(ToolKind),
    /// Opens a menu, or closes it if it is open.
    ToggleMenu(Menu),
    Undo,
    Redo,
    ZoomOut,
    ZoomFit,
    ZoomIn,
    /// Percent; at 100 one pixel of the picture is one pixel of the screen.
    ZoomTo(u32),
    SetColor(ColorRgba),
    SizeSlider,
    ToggleRectFill,
    ToggleTextPill,
    SetRedactMode(RedactMode),
    Reorder(ZOrderAction),
    Duplicate,
    DeleteSelected,
    SetCropShape(CropShape),
    ResetCrop,
    ApplyCrop,
    CancelCrop,
    TogglePlay,
    /// Cuts the chosen stretch out of the recording.
    CutOut,
    KeepOnly,
    /// The removed part that begins at this time.
    BringBack(i64),
    /// When the selected mark of a recording is there.
    SetShown(ShownFor),
    RemoveStill,
    CancelLooking,
    SetFormat(ExportFormat),
    SetExportSize(u32),
    MinimizeWindow,
    MaximizeWindow,
    CloseWindow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShownFor {
    Always,
    ThreeSeconds,
    Rest,
}

/// File format offered first when a copy is saved. The last two are for recordings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportFormat {
    Png,
    Jpg,
    Bmp,
    Mp4,
    Gif,
}

impl ExportFormat {
    /// The format of an existing file; PNG for formats that are only read.
    fn of(path: &Path) -> Self {
        match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
            Some("jpg" | "jpeg") => Self::Jpg,
            Some("bmp") => Self::Bmp,
            Some("mp4") => Self::Mp4,
            _ => Self::Png,
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpg => "jpg",
            Self::Bmp => "bmp",
            Self::Mp4 => "mp4",
            Self::Gif => "gif",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingDialog {
    OpenFile,
    SaveCopy,
    SaveAs,
    OverwriteOriginal,
    ConfirmClose,
    /// `EditorState::incoming` waits for an answer about unsaved edits.
    ConfirmReplace,
}

#[derive(Debug, Clone)]
enum CanvasDrag {
    None,
    Pan {
        last_x: i32,
        last_y: i32,
    },
    ScrollBar {
        last_y: i32,
    },
    DragSizeSlider {
        track_rect: Rect,
        pushed_undo: bool,
    },
    MoveItem {
        last_img: PointF,
        pushed_undo: bool,
    },
    ResizeHandle {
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
    DrawCrop {
        origin: PointF,
        current: PointF,
    },
    MoveCrop {
        start: PointF,
        orig: RectF,
    },
    ResizeCrop {
        handle: HandleKind,
        start: PointF,
        orig: RectF,
    },
    /// On the time strip of a recording.
    Time(TimeDrag),
}

impl CanvasDrag {
    fn is_crop(&self) -> bool {
        matches!(
            self,
            Self::DrawCrop { .. } | Self::MoveCrop { .. } | Self::ResizeCrop { .. }
        )
    }
}

/// What a press at a given point does while the Crop tool is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CropHit {
    Resize(HandleKind),
    Move,
    Draw,
}

/// What can be open in the editor.
enum Content {
    Picture(BgraImage),
    Recording(Box<Clip>),
}

/// State before a crop, restored by Undo.
struct CropUndo {
    rest: scroll::Rest,
    doc: AnnotationDocument,
    rect: RectF,
}

/// An undone crop. The pixels are re-cropped on Redo instead of being kept in memory.
struct CropRedo {
    rect: RectF,
    /// Annotations after the crop, including their own Undo/Redo history.
    doc: AnnotationDocument,
    /// `edit_serial` of the document the crop applies to; newer edits invalidate it.
    base_serial: u64,
}

const MIN_ZOOM: f32 = 0.05;
const MAX_ZOOM: f32 = 8.0;
/// Timers of the window: the message goes away, the tooltip appears.
const NOTICE_TIMER: usize = 1;
const TOOLTIP_TIMER: usize = 2;
/// `WM_MOUSELEAVE`; the crate has it only together with all common controls.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// In the messages of the mouse: Ctrl is held down.
const MK_CONTROL: usize = 8;

struct EditorState {
    hwnd: HWND,
    gpu: EditorGpu,
    dark: bool,
    scale: f32,
    /// A picture or a recording is open, never both.
    image: Option<BgraImage>,
    clip: Option<Box<Clip>>,
    saving: Option<Saving>,
    looking: Option<Looking>,
    image_undo: Vec<CropUndo>,
    image_redo: Vec<CropRedo>,
    doc: AnnotationDocument,
    active_tool: ToolKind,
    active_color: ColorRgba,
    active_redact_color: ColorRgba,
    sizing: ToolSizing,
    rect_filled: bool,
    text_pill: bool,
    redact_mode: RedactMode,
    show_shortcut_hints: bool,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
    /// When `true`, resizing or maximizing the window automatically refits and centers the canvas.
    auto_fit: bool,
    /// Then it was fitted to the width, as long pictures are.
    by_width: bool,
    pending_crop: Option<RectF>,
    crop_shape: CropShape,
    /// Region adjustments within the current Crop session.
    crop_region_undo: Vec<RectF>,
    crop_region_redo: Vec<RectF>,
    /// `(zoom, pan_x, pan_y)` replaced by the temporary fit when entering Crop.
    view_before_crop: Option<(f32, f32, f32)>,
    drag: CanvasDrag,
    editing_text_id: Option<u64>,
    text_edit_needs_snapshot: bool,
    /// Where everything is, as of the last frame.
    layout: Layout,
    menu: Menu,
    format: ExportFormat,
    /// Size of a saved or copied picture, in percent.
    export_percent: u32,
    hovered: Option<EditorAction>,
    /// The pointer has rested long enough to explain the control under it.
    show_tooltip: bool,
    /// Caption button held down.
    caption_pressed: Option<u32>,
    hovered_item_id: Option<u64>,
    last_mouse: Point,
    /// Last message, and whether it is still on screen.
    status_text: String,
    notice: bool,
    /// Original file opened from disk (preserved unless explicitly overwritten).
    original_path: Option<PathBuf>,
    /// Last saved edited-copy path (updated by Save Copy / Save As).
    saved_copy_path: Option<PathBuf>,
    default_dir: Option<PathBuf>,
    filename_prefix: String,
    filename_pattern: String,
    has_unsaved_edits: bool,
    /// The current edits are on the clipboard, so closing does not lose them.
    edits_copied: bool,
    /// Deferred modal dialog executed cleanly OUTSIDE `editor_wndproc`.
    pending_dialog: Option<PendingDialog>,
    /// An opened, pasted, or dropped picture or recording, with its file.
    incoming: Option<(Content, Option<PathBuf>)>,
    /// Space is held down and has not moved the picture: letting go plays or pauses.
    space_plays: bool,
    owned_icons: (Option<HICON>, Option<HICON>),
}

impl Drop for EditorState {
    fn drop(&mut self) {
        unsafe {
            if let Some(h) = self.owned_icons.0.take() {
                let _ = DestroyIcon(h);
            }
            if let Some(h) = self.owned_icons.1.take() {
                let _ = DestroyIcon(h);
            }
        }
    }
}
