use super::*;

pub(super) fn loword_i32(lparam: LPARAM) -> i32 {
    (lparam.0 & 0xFFFF) as i16 as i32
}

pub(super) fn hiword_i32(lparam: LPARAM) -> i32 {
    ((lparam.0 >> 16) & 0xFFFF) as i16 as i32
}

pub(super) fn is_alt_down() -> bool {
    unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 }
}

pub(super) fn is_ctrl_down() -> bool {
    unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 }
}

pub(super) fn is_shift_down() -> bool {
    unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 }
}

pub(super) fn is_space_down() -> bool {
    unsafe { (GetKeyState(VK_SPACE.0 as i32) as u16 & 0x8000) != 0 }
}

pub(super) fn handle_dropped_files(st: &mut EditorState, hdrop: HDROP) {
    let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, None) };
    if count > 0 {
        let len = unsafe { DragQueryFileW(hdrop, 0, None) };
        if len > 0 {
            let mut buf = vec![0u16; (len + 1) as usize];
            let got = unsafe { DragQueryFileW(hdrop, 0, Some(&mut buf)) };
            if got > 0 {
                let path = PathBuf::from(String::from_utf16_lossy(&buf[..got as usize]));
                st.load_file_from_path(path);
                st.render();
            }
        }
    }
    unsafe { DragFinish(hdrop) };
}

pub(super) fn handle_cursor(handle: HandleKind) -> PCWSTR {
    match handle {
        HandleKind::TopLeft | HandleKind::BottomRight => IDC_SIZENWSE,
        HandleKind::TopRight | HandleKind::BottomLeft => IDC_SIZENESW,
        HandleKind::Top | HandleKind::Bottom => IDC_SIZENS,
        HandleKind::Left | HandleKind::Right => IDC_SIZEWE,
        HandleKind::Start | HandleKind::End => IDC_HAND,
    }
}

/// Gives the title bar of Windows to the canvas. The frame on the other sides stays, and with it
/// the shadow, the round corners, and resizing.
unsafe fn without_caption(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let rect = lparam.0 as *mut NCCALCSIZE_PARAMS;
    unsafe {
        let top = (*rect).rgrc[0].top;
        let res = DefWindowProcW(hwnd, WM_NCCALCSIZE, wparam, lparam);
        (*rect).rgrc[0].top = top;
        if IsZoomed(hwnd).as_bool() {
            // A maximized window reaches beyond the screen by the width of its frame.
            let dpi = GetDpiForWindow(hwnd).max(96);
            (*rect).rgrc[0].top += GetSystemMetricsForDpi(SM_CYFRAME, dpi)
                + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        }
        res
    }
}

/// What the button of the title bar under this hit code does.
fn caption_action(hit: u32) -> Option<EditorAction> {
    match hit {
        HTMINBUTTON => Some(EditorAction::MinimizeWindow),
        HTMAXBUTTON => Some(EditorAction::MaximizeWindow),
        HTCLOSE => Some(EditorAction::CloseWindow),
        _ => None,
    }
}

impl EditorState {
    /// Remembers what is under the pointer. Returns whether that changes the picture.
    fn hover(&mut self, p: Point) -> bool {
        self.last_mouse = p;
        let now = self.control_at(p).and_then(|c| c.action.clone());
        if now == self.hovered {
            return false;
        }
        self.show_tooltip = false;
        unsafe {
            if now.is_some() {
                SetTimer(Some(self.hwnd), TOOLTIP_TIMER, 500, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TOOLTIP_TIMER);
            }
        }
        self.hovered = now;
        true
    }

    /// Asks for one message when the pointer leaves the window or its title bar.
    fn track_leaving(&self, title_bar: bool) {
        let mut t = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: if title_bar { TME_LEAVE | TME_NONCLIENT } else { TME_LEAVE },
            hwndTrack: self.hwnd,
            dwHoverTime: 0,
        };
        let _ = unsafe { TrackMouseEvent(&mut t) };
    }

    /// Which part of the window a point of the screen belongs to: edges to resize, buttons of
    /// the title bar (Windows shows its layouts over Maximize), the title bar, or the canvas.
    fn frame_hit(&self, sx: i32, sy: i32) -> LRESULT {
        let hwnd = self.hwnd;
        let lparam = LPARAM(((sy & 0xFFFF) << 16 | (sx & 0xFFFF)) as isize);
        let def = unsafe { DefWindowProcW(hwnd, WM_NCHITTEST, WPARAM(0), lparam) };
        if def.0 != HTCLIENT as isize {
            return def;
        }
        let mut p = POINT { x: sx, y: sy };
        let mut rc = RECT::default();
        unsafe {
            let _ = ScreenToClient(hwnd, &mut p);
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let (x, y, w, h) = (p.x, p.y, rc.right, rc.bottom);
        let hit = |code: u32| LRESULT(code as isize);
        let px = |dip: f32| (dip * self.scale).round() as i32;
        let (edge, corner, top) = (px(8.0), px(16.0), px(6.0));
        let action = self.control_at(Point::new(x, y)).filter(|c| !c.disabled).and_then(|c| c.action.as_ref());

        if !unsafe { IsZoomed(hwnd).as_bool() } && w > corner * 2 && h > corner * 2 {
            // The top edge wins over the buttons, as in every other window.
            if y < top {
                return hit(if x < corner {
                    HTTOPLEFT
                } else if x >= w - corner {
                    HTTOPRIGHT
                } else {
                    HTTOP
                });
            }
            if action.is_none() {
                let (left, right, bottom) = (x < edge, x >= w - edge, y >= h - edge);
                if (x < corner && bottom) || (left && y >= h - corner) {
                    return hit(HTBOTTOMLEFT);
                }
                if (x >= w - corner && bottom) || (right && y >= h - corner) {
                    return hit(HTBOTTOMRIGHT);
                }
                if left {
                    return hit(HTLEFT);
                }
                if right {
                    return hit(HTRIGHT);
                }
                if bottom {
                    return hit(HTBOTTOM);
                }
            }
        }
        match action {
            Some(EditorAction::MinimizeWindow) => hit(HTMINBUTTON),
            Some(EditorAction::MaximizeWindow) => hit(HTMAXBUTTON),
            Some(EditorAction::CloseWindow) => hit(HTCLOSE),
            None if self.layout.title_bar.contains(x, y) => hit(HTCAPTION),
            _ => def,
        }
    }
}

pub(super) unsafe extern "system" fn editor_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCALCSIZE && wparam.0 != 0 {
        return unsafe { without_caption(hwnd, wparam, lparam) };
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut EditorState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let res = catch_unwind(AssertUnwindSafe(|| {
        let st = unsafe { &mut *ptr };
        // Only double-clicking text has its own meaning. Otherwise the second of two quick
        // presses (Undo, zoom, strokes, crop edges) must act as a normal press.
        let msg = if msg == WM_LBUTTONDBLCLK
            && st
                .text_item_at(Point::new(loword_i32(lparam), hiword_i32(lparam)))
                .is_none()
        {
            WM_LBUTTONDOWN
        } else {
            msg
        };

        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_NCHITTEST => st.frame_hit(loword_i32(lparam), hiword_i32(lparam)),
            WM_NCMOUSEMOVE => {
                let mut p = POINT { x: loword_i32(lparam), y: hiword_i32(lparam) };
                let _ = unsafe { ScreenToClient(hwnd, &mut p) };
                st.track_leaving(true);
                if st.hover(Point::new(p.x, p.y)) {
                    st.render();
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_MOUSELEAVE | WM_NCMOUSELEAVE => {
                // Moving between the title bar and the canvas also sends this; then the next
                // move sets it again.
                st.caption_pressed = None;
                if st.hover(Point::new(-1, -1)) {
                    st.render();
                }
                LRESULT(0)
            }
            WM_NCLBUTTONDOWN => {
                if st.menu != Menu::None {
                    st.menu = Menu::None;
                    st.render();
                }
                let hit = wparam.0 as u32;
                if caption_action(hit).is_some() {
                    // Windows would draw its own old buttons here.
                    st.caption_pressed = Some(hit);
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCLBUTTONUP => {
                let hit = wparam.0 as u32;
                let pressed = st.caption_pressed.take();
                if let Some(action) = caption_action(hit) {
                    if pressed == Some(hit) {
                        st.handle_action(action);
                    }
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            clip::WM_FILM => {
                if let Some(c) = &mut st.clip {
                    c.take_film(&st.gpu);
                    st.render();
                }
                LRESULT(0)
            }
            WM_TIMER => {
                let _ = unsafe { KillTimer(Some(hwnd), wparam.0) };
                match wparam.0 {
                    clip::REST_TIMER => st.sharpen(),
                    NOTICE_TIMER => st.notice = false,
                    TOOLTIP_TIMER => st.show_tooltip = true,
                    _ => return LRESULT(0),
                }
                st.render();
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                if lparam.0 != 0 {
                    let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                    let sc = dpi as f32 / 96.0;
                    mmi.ptMinTrackSize.x = (640.0 * sc).round() as i32;
                    mmi.ptMinTrackSize.y = (440.0 * sc).round() as i32;
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let new_dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
                st.scale = new_dpi as f32 / 96.0;
                if lparam.0 != 0 {
                    let suggested = unsafe { *(lparam.0 as *const RECT) };
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            suggested.left,
                            suggested.top,
                            suggested.right - suggested.left,
                            suggested.bottom - suggested.top,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rc);
                }
                let w = (rc.right - rc.left).max(0) as u32;
                let h = (rc.bottom - rc.top).max(0) as u32;
                if w > 0 && h > 0 {
                    st.menu = Menu::None;
                    let _ = st.gpu.resize(w, h);
                    if st.auto_fit {
                        st.fit_to_window();
                    }
                    st.render();
                }
                LRESULT(0)
            }
            WM_SIZE => {
                if wparam.0 == SIZE_MINIMIZED as usize {
                    return LRESULT(0);
                }
                let w = (lparam.0 & 0xFFFF) as u32;
                let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                if w > 0 && h > 0 {
                    st.menu = Menu::None;
                    let row = st.first_row();
                    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                    st.scale = dpi as f32 / 96.0;
                    if let Err(e) = st.gpu.resize(w, h) {
                        st.say(e);
                    }
                    st.refit(row);
                    st.render();
                }
                LRESULT(0)
            }
            WM_PAINT => {
                st.render();
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_DROPFILES => {
                handle_dropped_files(st, HDROP(wparam.0 as *mut _));
                LRESULT(0)
            }
            WM_SETCURSOR => {
                // Delegate non-client edge/corner resize cursors cleanly to Windows so
                // native directional resize arrows appear immediately on all hit zones.
                let hit_code = (lparam.0 & 0xFFFF) as u16 as u32;
                if hit_code != HTCLIENT {
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                }
                let p = st.last_mouse;
                let cid = if st.control_at(p).is_some_and(|c| !c.disabled) {
                    IDC_HAND
                } else if let Some(drag) = st.time_hit(p).filter(|_| matches!(st.menu, Menu::None | Menu::Range)) {
                    match drag {
                        TimeDrag::Select { .. } => IDC_IBEAM,
                        TimeDrag::Mark { part: clip::BarPart::All, .. } => IDC_HAND,
                        _ => IDC_SIZEWE,
                    }
                } else if st.is_open()
                    && !st.point_in_chrome(p)
                    && st.menu == Menu::None
                {
                    if is_space_down() {
                        IDC_SIZEALL
                    } else if st.scroll_bar_at(p).is_some() {
                        IDC_ARROW
                    } else if st.active_tool == ToolKind::Crop {
                        match st.crop_hit_at(p) {
                            CropHit::Resize(hk) => handle_cursor(hk),
                            CropHit::Move => IDC_SIZEALL,
                            CropHit::Draw => IDC_CROSS,
                        }
                    } else {
                        let img_pt = st.screen_to_img(p);
                        let tol = 9.0 / st.zoom.max(0.25);
                        if let Some(it) = st.doc.selected_item().filter(|i| st.doc.is_there(i)) {
                            if let Some(hk) = it.hit_test_handle(img_pt, tol) {
                                handle_cursor(hk)
                            } else if st.active_tool == ToolKind::Select {
                                if st.doc.hit_test_predictable(img_pt, tol).is_some() {
                                    IDC_SIZEALL
                                } else {
                                    IDC_ARROW
                                }
                            } else if st.active_tool == ToolKind::Text {
                                IDC_IBEAM
                            } else {
                                IDC_CROSS
                            }
                        } else {
                            match st.active_tool {
                                ToolKind::Select => {
                                    if st.doc.hit_test_predictable(img_pt, tol).is_some() {
                                        IDC_SIZEALL
                                    } else {
                                        IDC_ARROW
                                    }
                                }
                                ToolKind::Text => IDC_IBEAM,
                                _ => IDC_CROSS,
                            }
                        }
                    }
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
                let p = Point::new(loword_i32(lparam), hiword_i32(lparam));
                st.track_leaving(false);
                let mut dirty = st.hover(p);

                if let CanvasDrag::Time(drag) = st.drag {
                    st.time_drag(drag, p);
                    dirty = true;
                } else if st.is_open() {
                    let (img_w, img_h) = st.image_size_f();
                    let img_pt = st.screen_to_img(p);

                    // Predictable hover outline in Select mode before clicking
                    let new_hover_item = if matches!(st.drag, CanvasDrag::None)
                        && st.active_tool == ToolKind::Select
                        && st.menu == Menu::None
                        && !st.point_in_chrome(p)
                    {
                        let tol = 9.0 / st.zoom.max(0.25);
                        st.doc.hit_test_topmost(img_pt, tol)
                    } else {
                        None
                    };
                    if new_hover_item != st.hovered_item_id {
                        st.hovered_item_id = new_hover_item;
                        dirty = true;
                    }

                    match &mut st.drag {
                        CanvasDrag::None | CanvasDrag::Time(_) => {}
                        CanvasDrag::Pan { last_x, last_y } => {
                            st.auto_fit = false;
                            st.pan_x += (p.x - *last_x) as f32;
                            st.pan_y += (p.y - *last_y) as f32;
                            *last_x = p.x;
                            *last_y = p.y;
                            dirty = true;
                        }
                        CanvasDrag::ScrollBar { last_y } => {
                            let dy = p.y - std::mem::replace(last_y, p.y);
                            st.drag_scroll_bar(dy as f32);
                            dirty = true;
                        }
                        CanvasDrag::DragSizeSlider {
                            track_rect,
                            pushed_undo,
                        } => {
                            let tr = *track_rect;
                            let need_push = !*pushed_undo && st.doc.selected_id().is_some();
                            if need_push {
                                *pushed_undo = true;
                            }
                            st.apply_slider_at_x(tr, p.x, need_push);
                            dirty = true;
                        }
                        CanvasDrag::MoveItem {
                            last_img,
                            pushed_undo,
                        } => {
                            let dx = img_pt.x - last_img.x;
                            let dy = img_pt.y - last_img.y;
                            if dx.abs() > 0.2 || dy.abs() > 0.2 {
                                *last_img = img_pt;
                                if !*pushed_undo {
                                    st.doc.push_undo_snapshot();
                                    *pushed_undo = true;
                                }
                                if let Some(it) = st.doc.selected_item_mut() {
                                    it.translate(dx, dy);
                                    st.mark_edited();
                                    dirty = true;
                                }
                            }
                        }
                        CanvasDrag::ResizeHandle {
                            handle,
                            orig_item,
                            pushed_undo,
                        } => {
                            let h = *handle;
                            let orig = orig_item.clone();
                            if !*pushed_undo {
                                st.doc.push_undo_snapshot();
                                *pushed_undo = true;
                            }
                            if let Some(it) = st.doc.selected_item_mut() {
                                it.drag_handle_from_origin(&orig, h, img_pt, is_shift_down());
                                st.mark_edited();
                                dirty = true;
                            }
                        }
                        CanvasDrag::DrawShape {
                            tool,
                            origin,
                            current,
                            points,
                        } => {
                            let pt = if is_shift_down()
                                && matches!(tool, ToolKind::Arrow | ToolKind::Line)
                            {
                                snap_45_deg(*origin, img_pt)
                            } else {
                                img_pt
                            };
                            *current = pt;
                            if matches!(tool, ToolKind::Pen | ToolKind::Highlight) {
                                if points.last().is_none_or(|lp| lp.dist(pt) >= 2.0) {
                                    points.push(pt);
                                }
                            }
                            dirty = true;
                        }
                        CanvasDrag::DrawCrop { current, .. } => {
                            *current = PointF::new(
                                img_pt.x.clamp(0.0, img_w),
                                img_pt.y.clamp(0.0, img_h),
                            );
                            dirty = true;
                        }
                        CanvasDrag::MoveCrop { start, orig } => {
                            let delta = (img_pt.x - start.x, img_pt.y - start.y);
                            let next = moved_crop_region(*orig, delta, (img_w, img_h));
                            if st.pending_crop != Some(next) {
                                st.pending_crop = Some(next);
                                dirty = true;
                            }
                        }
                        CanvasDrag::ResizeCrop {
                            handle,
                            start,
                            orig,
                        } => {
                            let delta = (img_pt.x - start.x, img_pt.y - start.y);
                            let size = (img_w, img_h);
                            let next = resized_crop_region(*orig, *handle, delta, size);
                            let next = st.crop_shape.held(next, *handle, size);
                            if st.pending_crop != Some(next) {
                                st.pending_crop = Some(next);
                                dirty = true;
                            }
                        }
                    }
                }
                if dirty {
                    st.render();
                }
                LRESULT(0)
            }
            WM_MBUTTONDOWN => {
                // A middle press must not replace a left-button drag in progress.
                if st.is_open() && matches!(st.drag, CanvasDrag::None) {
                    let p = Point::new(loword_i32(lparam), hiword_i32(lparam));
                    unsafe { SetCapture(hwnd) };
                    st.drag = CanvasDrag::Pan {
                        last_x: p.x,
                        last_y: p.y,
                    };
                }
                LRESULT(0)
            }
            WM_MBUTTONUP => {
                if matches!(st.drag, CanvasDrag::Pan { .. }) {
                    st.drag = CanvasDrag::None;
                    let _ = unsafe { ReleaseCapture() };
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                // Capture was taken away (Alt+Tab, dialog, UAC): the button-up will never
                // arrive, so end the drag instead of leaving it stuck to the cursor.
                if lparam.0 != hwnd.0 as isize && !matches!(st.drag, CanvasDrag::None) {
                    let drag = std::mem::replace(&mut st.drag, CanvasDrag::None);
                    st.finish_crop_drag(&drag);
                    if let CanvasDrag::Time(d) = drag {
                        st.finish_time_drag(d);
                    }
                    st.render();
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let p = Point::new(loword_i32(lparam), hiword_i32(lparam));
                if let Some(id) = st.text_item_at(p) {
                    if st.editing_text_id != Some(id) {
                        st.finish_text_edit();
                        st.doc.select(Some(id));
                        st.editing_text_id = Some(id);
                        st.text_edit_needs_snapshot = true;
                    }
                    st.render();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let p = Point::new(loword_i32(lparam), hiword_i32(lparam));
                st.last_mouse = p;

                if let Some(c) = st.control_at(p).cloned() {
                    let Some(action) = c.action.filter(|_| !c.disabled) else {
                        return LRESULT(0);
                    };
                    st.show_tooltip = false;
                    if action == EditorAction::SizeSlider {
                        st.menu = Menu::None;
                        let pushed = st.doc.selected_id().is_some();
                        st.apply_slider_at_x(c.rect, p.x, pushed);
                        unsafe { SetCapture(hwnd) };
                        st.drag = CanvasDrag::DragSizeSlider {
                            track_rect: c.rect,
                            pushed_undo: pushed,
                        };
                    } else {
                        st.handle_action(action);
                    }
                    st.render();
                    return LRESULT(0);
                }

                // A press beside an open menu closes it and does nothing else.
                // The one over the film opens by itself, so a press there simply starts anew.
                let was = std::mem::replace(&mut st.menu, Menu::None);
                if was != Menu::None && (was != Menu::Range || st.time_hit(p).is_none()) {
                    if let (Menu::Range, Some(c)) = (was, &mut st.clip) {
                        c.range = None;
                    }
                    st.render();
                    return LRESULT(0);
                }

                if st.time_press(p) {
                    st.render();
                    return LRESULT(0);
                }

                if st.point_in_chrome(p) || !st.is_open() {
                    return LRESULT(0);
                }
                let (img_w, img_h) = st.image_size_f();

                if is_space_down() {
                    st.space_plays = false;
                    unsafe { SetCapture(hwnd) };
                    st.drag = CanvasDrag::Pan {
                        last_x: p.x,
                        last_y: p.y,
                    };
                    return LRESULT(0);
                }

                if let Some(bar) = st.scroll_bar_at(p) {
                    unsafe { SetCapture(hwnd) };
                    st.grab_scroll_bar(bar, p.y);
                    st.render();
                    return LRESULT(0);
                }

                // A mark belongs to a picture that stands still.
                st.pause();
                let img_pt = st.screen_to_img(p);
                let tol = 9.0 / st.zoom.max(0.25);

                // Allow immediate handle adjustment of the currently selected annotation
                // even while a drawing tool is active (no extra tool switch needed).
                if st.active_tool != ToolKind::Crop {
                    if let Some(it) = st.doc.selected_item().filter(|i| st.doc.is_there(i)).cloned() {
                        if let Some(hk) = it.hit_test_handle(img_pt, tol) {
                            st.finish_text_edit();
                            unsafe { SetCapture(hwnd) };
                            st.drag = CanvasDrag::ResizeHandle {
                                handle: hk,
                                orig_item: it,
                                pushed_undo: false,
                            };
                            st.render();
                            return LRESULT(0);
                        }
                    }
                }

                match st.active_tool {
                    ToolKind::Select => {
                        st.finish_text_edit();
                        if let Some(id) = st.doc.hit_test_predictable(img_pt, tol) {
                            st.doc.select(Some(id));
                            unsafe { SetCapture(hwnd) };
                            st.drag = CanvasDrag::MoveItem {
                                last_img: img_pt,
                                pushed_undo: false,
                            };
                        } else {
                            st.doc.select(None);
                        }
                    }
                    ToolKind::Crop => {
                        st.finish_text_edit();
                        let clamped = PointF::new(
                            img_pt.x.clamp(0.0, img_w),
                            img_pt.y.clamp(0.0, img_h),
                        );
                        unsafe { SetCapture(hwnd) };
                        st.drag = match (st.crop_hit_at(p), st.pending_crop) {
                            (CropHit::Resize(handle), Some(orig)) => CanvasDrag::ResizeCrop {
                                handle,
                                start: img_pt,
                                orig,
                            },
                            (CropHit::Move, Some(orig)) => CanvasDrag::MoveCrop {
                                start: img_pt,
                                orig,
                            },
                            _ => CanvasDrag::DrawCrop {
                                origin: clamped,
                                current: clamped,
                            },
                        };
                    }
                    ToolKind::Step => {
                        st.finish_text_edit();
                        st.doc.add_step(
                            img_pt,
                            st.active_color,
                            st.sizing.step_radius_px(),
                        );
                        st.give_time_to_new_mark();
                        st.mark_edited();
                    }
                    ToolKind::Text => {
                        st.finish_text_edit();
                        let id = st.doc.add_item(
                            st.active_color,
                            2.0,
                            AnnotationShape::Text {
                                origin: img_pt,
                                text: String::new(),
                                font_px: st.sizing.font_px,
                                with_pill: st.text_pill,
                            },
                        );
                        st.give_time_to_new_mark();
                        st.editing_text_id = Some(id);
                        st.mark_edited();
                    }
                    tool => {
                        st.finish_text_edit();
                        st.doc.select(None);
                        unsafe { SetCapture(hwnd) };
                        st.drag = CanvasDrag::DrawShape {
                            tool,
                            origin: img_pt,
                            current: img_pt,
                            points: vec![img_pt],
                        };
                    }
                }
                st.render();
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let drawn = st.current_draft_item();
                // Take the drag first: releasing capture re-enters via WM_CAPTURECHANGED.
                let drag = std::mem::replace(&mut st.drag, CanvasDrag::None);
                let _ = unsafe { ReleaseCapture() };
                match drag {
                    CanvasDrag::DrawShape { origin, current, points, .. } => {
                        // A click without a movement draws nothing.
                        if let Some(item) = drawn.filter(|_| origin.dist(current) >= 3.0 || points.len() >= 2) {
                            st.doc.add_item(item.color, item.stroke_width, item.shape);
                            st.give_time_to_new_mark();
                            st.mark_edited();
                        }
                    }
                    d if d.is_crop() => st.finish_crop_drag(&d),
                    CanvasDrag::Time(d) => st.finish_time_drag(d),
                    _ => {}
                }
                st.render();
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                // The wheel zooms at the pointer; over the size slider it changes the size, and over
                // the time strip it moves through time.
                if st.is_open() && matches!(st.drag, CanvasDrag::None) {
                    let delta = ((wparam.0 >> 16) as u16) as i16;
                    let mut p = POINT { x: loword_i32(lparam), y: hiword_i32(lparam) };
                    let _ = unsafe { ScreenToClient(hwnd, &mut p) };
                    let p = Point::new(p.x, p.y);
                    if st.control_at(p).is_some_and(|c| c.action == Some(EditorAction::SizeSlider)) {
                        st.step_contextual_size(delta.signum() as i32);
                    } else if st.layout.strip.is_some_and(|s| s.panel.contains(p.x, p.y)) {
                        let far = if is_shift_down() { clip::SECOND } else { clip::SECOND / 10 };
                        st.step_time(if delta < 0 { far } else { -far });
                    } else if !st.point_in_chrome(p) && st.is_long() && wparam.0 & MK_CONTROL == 0 {
                        // Like a page. With Ctrl it zooms, as everywhere else.
                        st.menu = Menu::None;
                        st.scroll_by(-delta as f32 * st.scale);
                    } else if !st.point_in_chrome(p) {
                        st.menu = Menu::None;
                        st.zoom_at((p.x as f32, p.y as f32), st.zoom * (delta as f32 / 500.0).exp());
                    }
                    st.render();
                }
                LRESULT(0)
            }
            WM_CHAR => {
                if st.editing_text_id.is_some() {
                    if let Some(c) = char::from_u32(wparam.0 as u32).filter(|c| !c.is_control()) {
                        st.edit_text(|t| t.push(c));
                        st.render();
                    }
                }
                LRESULT(0)
            }
            WM_KEYUP => {
                if wparam.0 as u16 == VK_SPACE.0 && std::mem::take(&mut st.space_plays) {
                    st.toggle_play();
                    st.render();
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                let ctrl = is_ctrl_down();
                let shift = is_shift_down();

                // Commands never interrupt a mouse drag half-way; Esc abandons a crop or a
                // shape that is still being drawn.
                if !matches!(st.drag, CanvasDrag::None | CanvasDrag::Pan { .. }) {
                    if vk == VK_ESCAPE.0 {
                        match st.drag {
                            CanvasDrag::MoveCrop { orig, .. }
                            | CanvasDrag::ResizeCrop { orig, .. } => st.pending_crop = Some(orig),
                            CanvasDrag::DrawCrop { .. } | CanvasDrag::DrawShape { .. } => {}
                            CanvasDrag::Time(_) => st.abandon_time_drag(),
                            _ => return LRESULT(0),
                        }
                        st.drag = CanvasDrag::None;
                        let _ = unsafe { ReleaseCapture() };
                        st.render();
                    }
                    return LRESULT(0);
                }

                // Save, Copy, Undo, and Redo keep working while typing (AltGr excluded).
                let text_command =
                    ctrl && !is_alt_down() && matches!(vk, 0x53 | 0x43 | 0x5A | 0x59);
                if st.editing_text_id.is_some() && !text_command {
                    if vk == VK_ESCAPE.0 || (vk == VK_RETURN.0 && ctrl) {
                        st.finish_text_edit();
                    } else if vk == VK_RETURN.0 {
                        st.edit_text(|t| t.push('\n'));
                    } else if vk == VK_BACK.0 {
                        st.edit_text(|t| {
                            t.pop();
                        });
                    }
                    st.render();
                    return LRESULT(0);
                }

                if ctrl {
                    match vk {
                        0x4F => st.handle_action(EditorAction::OpenFile),
                        0x56 => st.handle_action(EditorAction::PasteClipboard),
                        0x53 => {
                            if shift {
                                st.handle_action(EditorAction::SaveAs);
                            } else {
                                st.handle_action(EditorAction::SaveCopy);
                            }
                        }
                        0x43 => st.handle_action(EditorAction::CopyClipboard),
                        0x5A => {
                            if shift {
                                st.handle_action(EditorAction::Redo);
                            } else {
                                st.handle_action(EditorAction::Undo);
                            }
                        }
                        0x59 => st.handle_action(EditorAction::Redo),
                        0x44 => st.handle_action(EditorAction::Duplicate),
                        0x30 => st.handle_action(EditorAction::ZoomFit),
                        0xBB | 0x6B => st.handle_action(EditorAction::ZoomIn), // + on both keypads
                        0xBD | 0x6D => st.handle_action(EditorAction::ZoomOut),
                        0x31 => st.handle_action(EditorAction::ZoomTo(100)),
                        0xDB => {
                            let act = if shift {
                                ZOrderAction::SendToBack
                            } else {
                                ZOrderAction::SendBackward
                            };
                            st.handle_action(EditorAction::Reorder(act));
                        }
                        0xDD => {
                            let act = if shift {
                                ZOrderAction::BringToFront
                            } else {
                                ZOrderAction::BringForward
                            };
                            st.handle_action(EditorAction::Reorder(act));
                        }
                        _ => {}
                    }
                    st.render();
                    return LRESULT(0);
                }

                if st.scroll_key(VIRTUAL_KEY(vk)) {
                    st.render();
                    return LRESULT(0);
                }

                // Keys of a recording. Marks and a crop being adjusted keep the arrow keys.
                if st.clip.is_some() {
                    let arrows = st.doc.selected_item().is_none_or(|i| !st.doc.is_there(i)) && st.pending_crop.is_none();
                    let has_range = st.clip.as_ref().is_some_and(|c| c.range.is_some());
                    let handled = match vk {
                        v if v == VK_SPACE.0 => {
                            // Held down it moves the picture; repeats of the key do not count.
                            if lparam.0 & (1 << 30) == 0 {
                                st.space_plays = true;
                            }
                            true
                        }
                        v if arrows && (v == VK_LEFT.0 || v == VK_RIGHT.0) => {
                            let forward = v == VK_RIGHT.0;
                            if shift {
                                st.step_time(if forward { clip::SECOND } else { -clip::SECOND });
                            } else {
                                st.step_picture(forward);
                            }
                            true
                        }
                        v if v == VK_HOME.0 || v == VK_END.0 => {
                            st.go_to_end(v == VK_END.0);
                            true
                        }
                        v if has_range && (v == VK_DELETE.0 || v == VK_BACK.0) => {
                            st.handle_action(EditorAction::CutOut);
                            true
                        }
                        v if has_range && v == VK_ESCAPE.0 => {
                            st.menu = Menu::None;
                            if let Some(c) = &mut st.clip {
                                c.range = None;
                            }
                            true
                        }
                        _ => false,
                    };
                    if handled {
                        st.render();
                        return LRESULT(0);
                    }
                }

                if st.is_open() {
                    match vk {
                        v if v == VK_RETURN.0 => {
                            if st.active_tool == ToolKind::Crop {
                                st.apply_crop();
                            }
                        }
                        v if v == VK_ESCAPE.0 => {
                            if st.menu != Menu::None {
                                st.menu = Menu::None;
                            } else if st.active_tool == ToolKind::Crop {
                                st.handle_action(EditorAction::CancelCrop);
                            } else {
                                st.doc.select(None);
                            }
                        }
                        v if v == VK_TAB.0 => {
                            if st.doc.cycle_selection(!shift).is_some() {
                                if st.active_tool == ToolKind::Crop {
                                    st.leave_crop(ToolKind::Select);
                                    st.say("Crop cancelled");
                                }
                                st.active_tool = ToolKind::Select;
                                st.show_selected_mark();
                            }
                        }
                        v if v == VK_LEFT.0
                            || v == VK_RIGHT.0
                            || v == VK_UP.0
                            || v == VK_DOWN.0 =>
                        {
                            if st.doc.selected_id().is_some() || st.pending_crop.is_some() {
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
                                if let Some(r) = st.pending_crop {
                                    let dims = st.image_size_f();
                                    st.pending_crop = Some(moved_crop_region(r, (dx, dy), dims));
                                    st.record_crop_change(Some(r));
                                    st.render();
                                    return LRESULT(0);
                                }
                                st.doc.push_undo_snapshot();
                                if let Some(it) = st.doc.selected_item_mut() {
                                    it.translate(dx, dy);
                                }
                                st.mark_edited();
                            }
                        }
                        v if v == VK_DELETE.0 || v == VK_BACK.0 => {
                            if st.doc.delete_selected() {
                                st.mark_edited();
                            }
                        }
                        0x56 => st.handle_action(EditorAction::SelectTool(ToolKind::Select)),
                        0x43 => st.handle_action(EditorAction::SelectTool(ToolKind::Crop)),
                        0x41 => st.handle_action(EditorAction::SelectTool(ToolKind::Arrow)),
                        0x52 => st.handle_action(EditorAction::SelectTool(ToolKind::Rect)),
                        0x45 => st.handle_action(EditorAction::SelectTool(ToolKind::Ellipse)),
                        0x4C => st.handle_action(EditorAction::SelectTool(ToolKind::Line)),
                        0x50 => st.handle_action(EditorAction::SelectTool(ToolKind::Pen)),
                        0x54 => st.handle_action(EditorAction::SelectTool(ToolKind::Text)),
                        0x4E => st.handle_action(EditorAction::SelectTool(ToolKind::Step)),
                        0x48 => st.handle_action(EditorAction::SelectTool(ToolKind::Highlight)),
                        0x58 => st.handle_action(EditorAction::SelectTool(ToolKind::Redact)),
                        0x30 => st.handle_action(EditorAction::ZoomFit),
                        0x31 => st.handle_action(EditorAction::ZoomTo(100)),
                        _ => {}
                    }
                    st.render();
                }
                LRESULT(0)
            }
            saving::WM_SAVING => {
                st.saving_went_on();
                st.render();
                LRESULT(0)
            }
            still::WM_LOOKING => {
                st.looking_went_on();
                st.render();
                LRESULT(0)
            }
            WM_CLOSE if st.saving.as_ref().is_some_and(|s| !st.has_edits_to_lose() || (!s.changed && !s.other)) => {
                if let Some(s) = &mut st.saving {
                    s.then = Then::Close;
                }
                st.say("Closes when the recording is saved");
                st.render();
                LRESULT(0)
            }
            WM_CLOSE if st.has_edits_to_lose() => {
                // Asked from the outer loop, like every other dialog.
                st.pending_dialog = Some(PendingDialog::ConfirmClose);
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }));

    res.unwrap_or(LRESULT(0))
}
