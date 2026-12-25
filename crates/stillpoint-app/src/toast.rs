//! Lightweight, non-focus-stealing capture confirmation HUD (`WS_EX_NOACTIVATE`).
//!
//! Designed specifically for rapid documentation workflows:
//! - Pure Win32 GDI + DWM rounded corners (~100 KB, zero D3D11/Direct2D/Slint
//!   loaded in the resident tray host).
//! - Never steals keyboard focus (`WS_EX_NOACTIVATE`, `SW_SHOWNOACTIVATE`,
//!   `WM_MOUSEACTIVATE -> MA_NOACTIVATE`) so typing or clicking in target apps
//!   continues uninterrupted.
//! - Immediately hides when a new capture begins so consecutive captures never
//!   capture the toast or wait for it.
//! - Provides clickable inline `Edit` and `Folder` quick actions without modal friction.
//! - Clearly distinguishes success, partial warning, and error states.

use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use stillpoint_windows::{enumerate_monitors, is_system_dark_mode};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject,
    DrawTextW, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, Ellipse,
    EndPaint, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FW_MEDIUM, FW_NORMAL,
    FW_SEMIBOLD, FillRect, InvalidateRect, LineTo, MoveToEx, PAINTSTRUCT, PS_SOLID, RoundRect,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HWND_TOPMOST, IDC_ARROW, IDC_HAND, KillTimer, LWA_ALPHA, LoadCursorW,
    MA_NOACTIVATE, PostMessageW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetCursor, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, WM_DESTROY, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT,
    WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE};
use windows::core::w;

const TOAST_CLASS: windows::core::PCWSTR = w!("StillpointCaptureToastClass");
const TIMER_DISMISS: usize = 101;
const WM_MOUSELEAVE: u32 = 0x02A3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct ToastContent {
    pub kind: ToastKind,
    pub title: String,
    pub subtitle: String,
    pub can_edit: bool,
    pub folder_path: Option<PathBuf>,
    pub dark_theme: Option<bool>,
    pub duration_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastHit {
    None,
    EditBtn,
    FolderBtn,
    CloseBtn,
}

struct ToastInner {
    owner_hwnd: HWND,
    cmd_edit_msg: u32,
    cmd_folder_msg: u32,
    hwnd: HWND,
    content: ToastContent,
    /// Text of the first button.
    action_label: &'static str,
    scale: f32,
    width: i32,
    height: i32,
    edit_rect: RECT,
    folder_rect: RECT,
    close_rect: RECT,
    hovered: ToastHit,
    pointer_inside: bool,
    visible: bool,
}

pub struct CaptureToast {
    inner: Box<ToastInner>,
}

impl CaptureToast {
    pub fn new(owner_hwnd: HWND, cmd_edit_msg: u32, cmd_folder_msg: u32) -> Result<Self, String> {
        let hinst =
            unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };
        unsafe {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(toast_wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: TOAST_CLASS,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                TOAST_CLASS,
                w!("Stillpoint Notification"),
                WS_POPUP,
                0,
                0,
                320,
                72,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .map_err(|e| format!("CreateWindowExW(toast) failed: {e}"))?
        };

        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 246, LWA_ALPHA);
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                size_of::<u32>() as u32,
            );
        }

        let mut inner = Box::new(ToastInner {
            owner_hwnd,
            cmd_edit_msg,
            cmd_folder_msg,
            hwnd,
            content: ToastContent {
                kind: ToastKind::Success,
                title: String::new(),
                subtitle: String::new(),
                can_edit: false,
                folder_path: None,
                dark_theme: None,
                duration_ms: 2800,
            },
            action_label: "Edit",
            scale: 1.0,
            width: 340,
            height: 76,
            edit_rect: RECT::default(),
            folder_rect: RECT::default(),
            close_rect: RECT::default(),
            hovered: ToastHit::None,
            pointer_inside: false,
            visible: false,
        });

        unsafe {
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                &mut *inner as *mut ToastInner as isize,
            );
        }

        Ok(Self { inner })
    }

    pub fn show(&mut self, content: ToastContent) {
        self.show_with(content, "Edit", false);
    }

    /// `hide_from_capture` keeps the window out of a running recording.
    pub fn show_with(&mut self, content: ToastContent, action_label: &'static str, hide_from_capture: bool) {
        self.inner.action_label = action_label;
        let affinity = if hide_from_capture { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
        let _ = unsafe { SetWindowDisplayAffinity(self.inner.hwnd, affinity) };
        let monitors = enumerate_monitors();
        let primary = monitors
            .iter()
            .find(|m| m.is_primary)
            .or_else(|| monitors.first());
        let scale = primary.map(|m| m.scale()).unwrap_or(1.0);
        let s = |dip: f32| (dip * scale).round() as i32;

        let has_actions = content.can_edit || content.folder_path.is_some();
        let w = s(if has_actions { 376.0 } else { 340.0 });
        let h = s(if has_actions { 88.0 } else { 68.0 });
        let margin = s(16.0);

        let (x, y) = if let Some(mon) = primary {
            (mon.work_area.right - w - margin, mon.work_area.bottom - h - margin)
        } else {
            (40, 40)
        };

        let dark = content.dark_theme.unwrap_or_else(is_system_dark_mode);
        let border_col = if dark {
            COLORREF(0x0048392B) // subtle cool slate border (BGR)
        } else {
            COLORREF(0x00DCCEC2)
        };
        unsafe {
            let _ = DwmSetWindowAttribute(
                self.inner.hwnd,
                DWMWA_BORDER_COLOR,
                &border_col as *const _ as *const _,
                size_of::<COLORREF>() as u32,
            );
        }

        self.inner.scale = scale;
        self.inner.width = w;
        self.inner.height = h;
        self.inner.hovered = ToastHit::None;
        self.inner.pointer_inside = false;
        self.inner.visible = true;
        let duration_ms = content.duration_ms.clamp(1200, 12000);
        self.inner.content = content;
        self.inner.compute_rects();

        unsafe {
            let _ = KillTimer(Some(self.inner.hwnd), TIMER_DISMISS);
            let _ = SetWindowPos(
                self.inner.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.inner.hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(self.inner.hwnd), None, true);
            let _ = SetTimer(Some(self.inner.hwnd), TIMER_DISMISS, duration_ms, None);
        }
    }

    pub fn hide(&mut self) {
        if !self.inner.visible {
            return;
        }
        self.inner.visible = false;
        self.inner.hovered = ToastHit::None;
        self.inner.pointer_inside = false;
        unsafe {
            let _ = KillTimer(Some(self.inner.hwnd), TIMER_DISMISS);
            let _ = ShowWindow(self.inner.hwnd, SW_HIDE);
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.inner.hwnd
    }

    pub fn is_visible(&self) -> bool {
        self.inner.visible
    }

    /// Forces an immediate synchronous `WM_PAINT` dispatch (used by regression tests).
    pub fn force_paint_for_test(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.inner.hwnd), None, true);
            let _ = UpdateWindow(self.inner.hwnd);
        }
    }
}

impl Drop for CaptureToast {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.inner.hwnd), TIMER_DISMISS);
            SetWindowLongPtrW(self.inner.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.inner.hwnd);
        }
    }
}

fn draw_gdi_text(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    text: &str,
    rect: &mut RECT,
    format: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    // CRITICAL: In Rust, an empty Vec<u16> returns a dangling non-null pointer (0x2).
    // Windows user32.dll!DrawTextW dereferences *lpchText EVEN WHEN cchText == 0
    // (at user32!DrawTextExWorker `cmp word ptr [rdi], 0`), causing an immediate
    // 0xc0000005 AV -> 0xc000041d STATUS_FATAL_USER_CALLBACK_EXCEPTION inside WndProc.
    if text.is_empty() {
        return;
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let char_len = wide.len();
    if char_len == 0 {
        return;
    }
    // Keep a trailing NUL right past `char_len` while passing the exact non-empty slice.
    wide.push(0);
    unsafe {
        let _ = DrawTextW(hdc, &mut wide[..char_len], rect, format);
    }
}

impl ToastInner {
    fn compute_rects(&mut self) {
        let s = |dip: f32| (dip * self.scale).round() as i32;
        let close_sz = s(22.0);
        self.close_rect = RECT {
            left: self.width - s(10.0) - close_sz,
            top: s(9.0),
            right: self.width - s(10.0),
            bottom: s(9.0) + close_sz,
        };

        let btn_h = s(24.0);
        let btn_y = self.height - s(10.0) - btn_h;
        let mut bx = s(44.0);

        if self.content.can_edit {
            let bw = s(64.0);
            self.edit_rect = RECT {
                left: bx,
                top: btn_y,
                right: bx + bw,
                bottom: btn_y + btn_h,
            };
            bx += bw + s(8.0);
        } else {
            self.edit_rect = RECT::default();
        }

        if self.content.folder_path.is_some() {
            let bw = s(92.0);
            self.folder_rect = RECT {
                left: bx,
                top: btn_y,
                right: bx + bw,
                bottom: btn_y + btn_h,
            };
        } else {
            self.folder_rect = RECT::default();
        }
    }

    fn hit_test(&self, pt: POINT) -> ToastHit {
        if rect_contains(self.close_rect, pt) {
            ToastHit::CloseBtn
        } else if self.content.can_edit && rect_contains(self.edit_rect, pt) {
            ToastHit::EditBtn
        } else if self.content.folder_path.is_some() && rect_contains(self.folder_rect, pt) {
            ToastHit::FolderBtn
        } else {
            ToastHit::None
        }
    }

    fn paint(&self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        if hdc.is_invalid() {
            return;
        }
        if !self.visible {
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            return;
        }

        let dark = self.content.dark_theme.unwrap_or_else(is_system_dark_mode);
        let s = |dip: f32| (dip * self.scale).round() as i32;

        // GDI COLORREF is 0x00BBGGRR
        let bg_col = if dark {
            COLORREF(0x001F1612) // #12161F (deep slate matching Aperture)
        } else {
            COLORREF(0x00FDFBF8) // #F8FBFD
        };
        let title_col = if dark {
            COLORREF(0x00FCF6F1)
        } else {
            COLORREF(0x002A170F)
        };
        let sub_col = if dark {
            COLORREF(0x00BEA898)
        } else {
            COLORREF(0x008B7464)
        };
        let accent_col = match self.content.kind {
            ToastKind::Success => {
                if dark {
                    COLORREF(0x005EC522) // Emerald #22C55E
                } else {
                    COLORREF(0x004A9E16)
                }
            }
            ToastKind::Warning => COLORREF(0x000B9EF5), // Amber #F59E0B
            ToastKind::Error => COLORREF(0x004444EF),   // Coral-Red #EF4444
        };
        let chip_bg = if dark {
            COLORREF(0x0033261E)
        } else {
            COLORREF(0x00F0E8E2)
        };
        let chip_hover = if dark {
            COLORREF(0x004C382A)
        } else {
            COLORREF(0x00E4D6CB)
        };
        let chip_border = if dark {
            COLORREF(0x005A4535)
        } else {
            COLORREF(0x00D5C5B8)
        };
        let primary_chip_bg = if dark {
            COLORREF(0x00C7840E) // Stillpoint Cyan #0E84C7
        } else {
            COLORREF(0x00C78402)
        };
        let primary_chip_hover = if dark {
            COLORREF(0x00DE981A)
        } else {
            COLORREF(0x00A16903)
        };

        unsafe {
            let full = RECT {
                left: 0,
                top: 0,
                right: self.width,
                bottom: self.height,
            };
            let bg_brush = CreateSolidBrush(bg_col);
            let _ = FillRect(hdc, &full, bg_brush);
            let _ = DeleteObject(bg_brush.into());

            // Left crisp status accent bar
            let bar = RECT {
                left: 0,
                top: 0,
                right: s(3.5).max(3),
                bottom: self.height,
            };
            let acc_brush = CreateSolidBrush(accent_col);
            let _ = FillRect(hdc, &bar, acc_brush);

            // Status circular badge
            let badge_x = s(14.0);
            let badge_y = s(15.0);
            let badge_sz = s(20.0);
            let acc_pen = CreatePen(PS_SOLID, 1, accent_col);
            let old_brush = SelectObject(hdc, acc_brush.into());
            let old_pen = SelectObject(hdc, acc_pen.into());
            let _ = Ellipse(hdc, badge_x, badge_y, badge_x + badge_sz, badge_y + badge_sz);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(acc_brush.into());
            let _ = DeleteObject(acc_pen.into());

            // White glyph inside badge (checkmark / ! / X)
            let white_pen = CreatePen(PS_SOLID, s(2.0).max(2), COLORREF(0x00FFFFFF));
            let old_p = SelectObject(hdc, white_pen.into());
            let cx = badge_x + badge_sz / 2;
            let cy = badge_y + badge_sz / 2;
            match self.content.kind {
                ToastKind::Success => {
                    let _ = MoveToEx(hdc, cx - s(4.0), cy + s(0.5), None);
                    let _ = LineTo(hdc, cx - s(1.0), cy + s(3.5));
                    let _ = LineTo(hdc, cx + s(4.5), cy - s(3.0));
                }
                ToastKind::Warning => {
                    let _ = MoveToEx(hdc, cx, cy - s(4.0), None);
                    let _ = LineTo(hdc, cx, cy + s(1.0));
                    let _ = MoveToEx(hdc, cx, cy + s(3.5), None);
                    let _ = LineTo(hdc, cx, cy + s(4.5));
                }
                ToastKind::Error => {
                    let _ = MoveToEx(hdc, cx - s(3.5), cy - s(3.5), None);
                    let _ = LineTo(hdc, cx + s(3.5), cy + s(3.5));
                    let _ = MoveToEx(hdc, cx + s(3.5), cy - s(3.5), None);
                    let _ = LineTo(hdc, cx - s(3.5), cy + s(3.5));
                }
            }
            SelectObject(hdc, old_p);
            let _ = DeleteObject(white_pen.into());

            // Text fonts (Segoe UI Variable with ClearType)
            let _ = SetBkMode(hdc, TRANSPARENT);
            let title_font = CreateFontW(
                -s(13.5),
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI Variable Text"),
            );
            let sub_font = CreateFontW(
                -s(11.5),
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI Variable Text"),
            );
            let btn_font = CreateFontW(
                -s(11.5),
                0,
                0,
                0,
                FW_MEDIUM.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI Variable Text"),
            );

            let text_left = s(44.0);
            let text_right = self.close_rect.left - s(6.0);

            let old_f = SelectObject(hdc, title_font.into());
            let _ = SetTextColor(hdc, title_col);
            let mut tr = RECT {
                left: text_left,
                top: s(10.0),
                right: text_right,
                bottom: s(30.0),
            };
            draw_gdi_text(
                hdc,
                &self.content.title,
                &mut tr,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );

            SelectObject(hdc, sub_font.into());
            let _ = SetTextColor(hdc, sub_col);
            let mut sr = RECT {
                left: text_left,
                top: s(30.0),
                right: text_right,
                bottom: s(49.0),
            };
            draw_gdi_text(
                hdc,
                &self.content.subtitle,
                &mut sr,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );

            // Subtle close button (×)
            let cr = self.close_rect;
            if self.hovered == ToastHit::CloseBtn {
                let hb = CreateSolidBrush(chip_hover);
                let hp = CreatePen(PS_SOLID, 1, chip_hover);
                let ob = SelectObject(hdc, hb.into());
                let op = SelectObject(hdc, hp.into());
                let _ = RoundRect(hdc, cr.left, cr.top, cr.right, cr.bottom, s(5.0), s(5.0));
                SelectObject(hdc, ob);
                SelectObject(hdc, op);
                let _ = DeleteObject(hb.into());
                let _ = DeleteObject(hp.into());
            }
            let x_pen = CreatePen(
                PS_SOLID,
                s(1.4).max(1),
                if self.hovered == ToastHit::CloseBtn { title_col } else { sub_col },
            );
            let op = SelectObject(hdc, x_pen.into());
            let ccx = (cr.left + cr.right) / 2;
            let ccy = (cr.top + cr.bottom) / 2;
            let d = s(3.8).max(3);
            let _ = MoveToEx(hdc, ccx - d, ccy - d, None);
            let _ = LineTo(hdc, ccx + d + 1, ccy + d + 1);
            let _ = MoveToEx(hdc, ccx + d, ccy - d, None);
            let _ = LineTo(hdc, ccx - d - 1, ccy + d + 1);
            SelectObject(hdc, op);
            let _ = DeleteObject(x_pen.into());

            // Inline action chips (`Edit`, `Open Folder`)
            SelectObject(hdc, btn_font.into());
            if self.content.can_edit {
                let is_h = self.hovered == ToastHit::EditBtn;
                let fill = if is_h { primary_chip_hover } else { primary_chip_bg };
                let b = CreateSolidBrush(fill);
                let p = CreatePen(PS_SOLID, 1, fill);
                let ob = SelectObject(hdc, b.into());
                let op = SelectObject(hdc, p.into());
                let r = self.edit_rect;
                let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, s(6.0), s(6.0));
                SelectObject(hdc, ob);
                SelectObject(hdc, op);
                let _ = DeleteObject(b.into());
                let _ = DeleteObject(p.into());

                let _ = SetTextColor(hdc, COLORREF(0x00FFFFFF));
                let mut er = r;
                draw_gdi_text(
                    hdc,
                    self.action_label,
                    &mut er,
                    windows::Win32::Graphics::Gdi::DT_CENTER
                        | DT_VCENTER
                        | DT_SINGLELINE
                        | DT_NOPREFIX,
                );
            }

            if self.content.folder_path.is_some() {
                let is_h = self.hovered == ToastHit::FolderBtn;
                let b = CreateSolidBrush(if is_h { chip_hover } else { chip_bg });
                let p = CreatePen(PS_SOLID, 1, chip_border);
                let ob = SelectObject(hdc, b.into());
                let op = SelectObject(hdc, p.into());
                let r = self.folder_rect;
                let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, s(6.0), s(6.0));
                SelectObject(hdc, ob);
                SelectObject(hdc, op);
                let _ = DeleteObject(b.into());
                let _ = DeleteObject(p.into());

                let _ = SetTextColor(hdc, title_col);
                let mut fr = r;
                draw_gdi_text(
                    hdc,
                    "Open Folder",
                    &mut fr,
                    windows::Win32::Graphics::Gdi::DT_CENTER
                        | DT_VCENTER
                        | DT_SINGLELINE
                        | DT_NOPREFIX,
                );
            }

            SelectObject(hdc, old_f);
            let _ = DeleteObject(title_font.into());
            let _ = DeleteObject(sub_font.into());
            let _ = DeleteObject(btn_font.into());
            let _ = EndPaint(hwnd, &ps);
        }
    }
}

fn rect_contains(r: RECT, p: POINT) -> bool {
    r.right > r.left && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

unsafe extern "system" fn toast_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut ToastInner;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let res = catch_unwind(AssertUnwindSafe(|| {
        let st = unsafe { &mut *ptr };
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_PAINT => {
                st.paint(hwnd);
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let cid = if st.hovered != ToastHit::None {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                unsafe {
                    if let Ok(c) = LoadCursorW(None, cid) {
                        SetCursor(Some(c));
                    }
                }
                LRESULT(1)
            }
            WM_MOUSEMOVE => {
                if !st.pointer_inside {
                    st.pointer_inside = true;
                    // Pause auto-dismiss while the user hovers over the toast
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_DISMISS);
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut tme);
                    }
                }
                let pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let new_h = st.hit_test(pt);
                if new_h != st.hovered {
                    st.hovered = new_h;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                st.pointer_inside = false;
                if st.hovered != ToastHit::None {
                    st.hovered = ToastHit::None;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                if st.visible {
                    unsafe {
                        let _ = SetTimer(Some(hwnd), TIMER_DISMISS, 1600, None);
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let hit = st.hit_test(pt);
                st.visible = false;
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_DISMISS);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                match hit {
                    ToastHit::EditBtn => unsafe {
                        let _ = PostMessageW(Some(st.owner_hwnd), st.cmd_edit_msg, WPARAM(0), LPARAM(0));
                    },
                    ToastHit::FolderBtn => unsafe {
                        let _ = PostMessageW(Some(st.owner_hwnd), st.cmd_folder_msg, WPARAM(0), LPARAM(0));
                    },
                    ToastHit::CloseBtn | ToastHit::None => {}
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                st.visible = false;
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_DISMISS);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == TIMER_DISMISS {
                    st.visible = false;
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_DISMISS);
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => LRESULT(0),
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }));

    res.unwrap_or(LRESULT(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SendMessageW, TranslateMessage, WM_APP,
    };

    #[test]
    fn initial_hidden_and_empty_text_paint_never_crashes_drawtextw() {
        // Regression test for Stage 2.1 crash (0xc0000005 -> 0xc000041d at user32.dll+0x246b2):
        // Windows sends WM_PAINT to the newly created WS_EX_LAYERED toast HWND while title &
        // subtitle are empty. Passing an empty Rust Vec<u16> (dangling ptr 0x2, len 0) to
        // user32.dll!DrawTextW previously faulted on `cmp word ptr [rdi], 0`.
        let mut toast = CaptureToast::new(HWND::default(), WM_APP + 3, WM_APP + 4).unwrap();

        // 1. Force synchronous WM_PAINT right after creation (before show() is ever called)
        toast.force_paint_for_test();
        unsafe {
            let _ = SendMessageW(toast.hwnd(), WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
        }

        // 2. Show with empty title AND empty subtitle, force synchronous paint
        toast.show(ToastContent {
            kind: ToastKind::Success,
            title: String::new(),
            subtitle: String::new(),
            can_edit: false,
            folder_path: None,
            dark_theme: Some(true),
            duration_ms: 1500,
        });
        toast.force_paint_for_test();

        // 3. Show with title only (empty subtitle) + action chips, force synchronous paint
        toast.show(ToastContent {
            kind: ToastKind::Warning,
            title: "Copied to clipboard".into(),
            subtitle: String::new(),
            can_edit: true,
            folder_path: Some(PathBuf::from(".")),
            dark_theme: Some(false),
            duration_ms: 1500,
        });
        toast.force_paint_for_test();

        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, Some(toast.hwnd()), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        toast.hide();
    }
}
