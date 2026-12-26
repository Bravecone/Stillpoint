use super::*;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXMAXTRACK, SM_CYMAXTRACK};

/// Every control and card inside the window, and nothing on top of anything else. The open menu
/// lies above the rest and is checked for itself.
pub(super) fn check_controls(l: &Layout, w: u32, h: u32) -> Result<(), String> {
    let window = Rect::new(0, 0, w as i32, h as i32);
    let inside = |r: Rect, o: Rect| {
        r.width() > 0 && r.height() > 0 && r.left >= o.left && r.top >= o.top && r.right <= o.right && r.bottom <= o.bottom
    };
    let overlap = |a: Rect, b: Rect| a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
    for r in l.cards.iter().chain(&l.menu).chain(&l.welcome) {
        if !inside(*r, window) {
            return Err(format!("a card leaves the {w} x {h} window: {r:?}"));
        }
    }
    for (i, a) in l.cards.iter().enumerate() {
        if let Some(b) = l.cards[i + 1..].iter().find(|b| overlap(*a, **b)) {
            return Err(format!("cards overlap: {a:?} and {b:?}"));
        }
    }
    for (i, a) in l.controls.iter().enumerate() {
        let what = |c: &Control| format!("{:?} at {:?}", c.look, c.rect);
        let ground = if a.in_menu {
            inside(a.rect, l.menu.unwrap_or(window))
        } else {
            inside(a.rect, l.title_bar) || l.cards.iter().chain(&l.welcome).chain(l.strip.as_ref().map(|s| &s.panel)).any(|c| inside(a.rect, *c))
        };
        if !ground || !inside(a.rect, window) {
            return Err(format!("outside its card: {}", what(a)));
        }
        let hidden = |b: &&Control| b.in_menu == a.in_menu && overlap(a.rect, b.rect);
        if let Some(b) = l.controls[i + 1..].iter().find(hidden) {
            return Err(format!("{} overlaps {}", what(a), what(b)));
        }
        if !a.in_menu && overlap(a.rect, l.name) {
            return Err(format!("{} covers the name", what(a)));
        }
    }
    Ok(())
}

pub(super) fn dump_backbuffer_if_requested(st: &mut EditorState, name: &str) -> Result<(), String> {
    let Ok(dir) = std::env::var("STILLPOINT_DUMP_EDITOR_LAYOUTS") else {
        return Ok(());
    };
    if dir.trim().is_empty() {
        return Ok(());
    }
    let dir_path = PathBuf::from(dir);
    std::fs::create_dir_all(&dir_path)
        .map_err(|e| format!("create dump dir: {e}"))?;
    st.render_frame(false);
    let (bw, bh, mut bgra) = st.gpu.readback_backbuffer_bgra()?;
    for px in bgra.chunks_exact_mut(4) {
        px[3] = 255;
    }
    let img = BgraImage {
        width: bw,
        height: bh,
        bgra,
    };
    img.save_to_file(&dir_path.join(format!("{name}.png")))?;
    Ok(())
}

pub(super) fn pixel_is_nonblack(px: &[u8]) -> bool {
    px[0] > 4 || px[1] > 4 || px[2] > 4
}

/// Drives the interactive Crop tool through real window messages across zoom levels and
/// DPI scales: full-image init, every edge/corner, off-handle edge grabs, move, redraw,
/// cursors, Enter/Esc/Tab, annotation alignment, undo, and export pixel exclusion.
pub(super) fn run_crop_self_test(work_dir: &Path) -> Result<(), String> {
    const W: u32 = 400;
    const H: u32 = 260;
    let mut bgra = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        for x in 0..W {
            bgra.extend_from_slice(&[(x % 256) as u8, (y % 256) as u8, (x / 256) as u8, 255]);
        }
    }
    let source = BgraImage {
        width: W,
        height: H,
        bgra,
    };
    let opts = EditorLaunchOptions {
        initial_image: Some(source.clone()),
        default_dir: Some(work_dir.to_path_buf()),
        dark_theme: Some(true),
        ..Default::default()
    };
    let (hwnd, state) = create_editor_state(opts, false)?;
    let raw = Box::into_raw(state);
    let result = unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        crop_self_test_steps(hwnd, raw, &source, work_dir)
    };
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(raw));
    }
    result
}

pub(super) unsafe fn crop_self_test_steps(
    hwnd: HWND,
    raw: *mut EditorState,
    source: &BgraImage,
    work_dir: &Path,
) -> Result<(), String> {
    let (w, h) = (source.width as f32, source.height as f32);
    let full = RectF::normalized(0.0, 0.0, w, h);
    let send = |msg: u32, wp: usize, p: Point| {
        let lp = LPARAM(((p.y & 0xFFFF) << 16 | (p.x & 0xFFFF)) as isize);
        let _ = unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(lp)) };
    };
    let key = |vk: usize| send(WM_KEYDOWN, vk, Point::new(0, 0));
    // Centers the view on the grab point `a` (clear of the toolbars), then returns their client positions.
    let place = move |a: PointF, b: PointF| -> (Point, Point) {
        let st = unsafe { &mut *raw };
        st.pan_x = (w * 0.5 - a.x) * st.zoom;
        st.pan_y = (h * 0.5 - a.y) * st.zoom;
        // Align to whole client pixels so integer mouse positions map back exactly.
        let (ox, oy) = st.image_origin();
        st.pan_x += ox.round() - ox;
        st.pan_y += oy.round() - oy;
        let (ox, oy) = st.image_origin();
        let z = st.zoom;
        let to = |p: PointF| {
            Point::new((ox + p.x * z).round() as i32, (oy + p.y * z).round() as i32)
        };
        (to(a), to(b))
    };
    let drag = |a: PointF, b: PointF, grab_offset: (i32, i32)| {
        let (pa, pb) = place(a, b);
        let off = |p: Point| Point::new(p.x + grab_offset.0, p.y + grab_offset.1);
        send(WM_MOUSEMOVE, 0, off(pa));
        send(WM_LBUTTONDOWN, 0, off(pa));
        send(WM_MOUSEMOVE, 0, off(pb));
        send(WM_LBUTTONUP, 0, off(pb));
    };
    let region = move || unsafe { (*raw).pending_crop };
    let pt = PointF::new;

    for scale in [1.0f32, 1.25, 1.5, 2.0, 3.0] {
        for zoom in [0.5f32, 1.0, 2.0, 5.0] {
            let ctx = format!("crop test @ scale {scale}, zoom {zoom}");
            let check = |what: &str, want: RectF| -> Result<(), String> {
                let got = region().ok_or_else(|| format!("{ctx}: {what}: no region"))?;
                // One screen pixel of cursor rounding is tolerated when zoomed out.
                let tol = if zoom < 1.0 { 1.0 / zoom } else { 0.0 };
                let close = (got.left - want.left).abs() <= tol
                    && (got.top - want.top).abs() <= tol
                    && (got.right - want.right).abs() <= tol
                    && (got.bottom - want.bottom).abs() <= tol;
                if close {
                    Ok(())
                } else {
                    Err(format!("{ctx}: {what}: expected {want:?}, got {got:?}"))
                }
            };
            {
                let st = unsafe { &mut *raw };
                st.scale = scale;
            }
            key(0x56);
            key(0x43);
            {
                // Zoom chosen by the user while already cropping
                let st = unsafe { &mut *raw };
                st.auto_fit = false;
                st.zoom = zoom;
            }
            if region() != Some(full) || unsafe { (*raw).crop_removes_pixels() } {
                return Err(format!("{ctx}: Crop did not start on the full image"));
            }

            // Edges grabbed away from midpoint handles, and slightly off the line.
            let near = (3.0 * scale) as i32;
            drag(pt(0.0, 90.0), pt(60.0, 90.0), (near, 0));
            check("left edge", RectF::normalized(60.0, 0.0, 400.0, 260.0))?;
            drag(pt(300.0, 0.0), pt(300.0, 40.0), (0, -near));
            check("top edge", RectF::normalized(60.0, 40.0, 400.0, 260.0))?;
            drag(pt(400.0, 110.0), pt(340.0, 110.0), (near, 0));
            check("right edge", RectF::normalized(60.0, 40.0, 340.0, 260.0))?;
            drag(pt(270.0, 260.0), pt(270.0, 220.0), (0, near));
            check("bottom edge", RectF::normalized(60.0, 40.0, 340.0, 220.0))?;
            // Corners
            drag(pt(60.0, 40.0), pt(80.0, 60.0), (0, 0));
            drag(pt(340.0, 60.0), pt(320.0, 50.0), (0, 0));
            drag(pt(320.0, 220.0), pt(330.0, 210.0), (0, 0));
            drag(pt(80.0, 210.0), pt(70.0, 200.0), (0, 0));
            check("corners", RectF::normalized(70.0, 50.0, 330.0, 200.0))?;
            // Move, then clamp against the image corner without resizing
            drag(pt(200.0, 125.0), pt(220.0, 135.0), (0, 0));
            check("move", RectF::normalized(90.0, 60.0, 350.0, 210.0))?;
            drag(pt(220.0, 135.0), pt(20.0, -40.0), (0, 0));
            check("move clamp", RectF::normalized(0.0, 0.0, 260.0, 150.0))?;
            // A plain click keeps the region; edges stop at the minimum and image bounds
            drag(pt(380.0, 240.0), pt(380.0, 240.0), (0, 0));
            check("click outside", RectF::normalized(0.0, 0.0, 260.0, 150.0))?;
            drag(pt(260.0, 70.0), pt(-90.0, 70.0), (0, 0));
            check("minimum width", RectF::normalized(0.0, 0.0, MIN_CROP_PX, 150.0))?;
            drag(pt(390.0, 250.0), pt(100.0, 30.0), (0, 0));
            check("redraw", RectF::normalized(100.0, 30.0, 390.0, 250.0))?;
            drag(pt(390.0, 90.0), pt(470.0, 90.0), (0, 0));
            check("image bounds", RectF::normalized(100.0, 30.0, 400.0, 250.0))?;

            // Directional cursors for each zone (region: 100,30 .. 400,250)
            for (p, want, name) in [
                (pt(100.0, 30.0), IDC_SIZENWSE, "top-left"),
                (pt(400.0, 30.0), IDC_SIZENESW, "top-right"),
                (pt(180.0, 30.0), IDC_SIZENS, "top"),
                (pt(100.0, 90.0), IDC_SIZEWE, "left"),
                (pt(250.0, 140.0), IDC_SIZEALL, "inside"),
                (pt(40.0, 140.0), IDC_CROSS, "outside"),
            ] {
                let (sp, _) = place(p, p);
                send(WM_MOUSEMOVE, 0, sp);
                let _ = unsafe {
                    SendMessageW(
                        hwnd,
                        WM_SETCURSOR,
                        Some(WPARAM(hwnd.0 as usize)),
                        Some(LPARAM(HTCLIENT as isize)),
                    )
                };
                let expected = unsafe { LoadCursorW(None, want) }
                    .map_err(|e| format!("LoadCursorW: {e}"))?;
                if unsafe { GetCursor() } != expected {
                    return Err(format!("{ctx}: wrong cursor over {name}"));
                }
            }

            // Live dimensions while the button is still down
            let (a, b) = place(pt(400.0, 90.0), pt(360.0, 90.0));
            send(WM_LBUTTONDOWN, 0, a);
            send(WM_MOUSEMOVE, 0, b);
            let live = region().map(|r| format!("{} × {}", r.width(), r.height()));
            let shown = |l: &str| {
                let layout = unsafe { &(*raw).layout };
                layout.controls.iter().any(|c| matches!(&c.look, Look::Label { text, .. } if text == l))
            };
            if !live.as_deref().is_some_and(shown) {
                return Err(format!("{ctx}: live size {live:?} is not shown"));
            }
            send(WM_LBUTTONUP, 0, b);

            // A fast second press arrives as a double-click and must still drag
            let (a, b) = place(pt(360.0, 90.0), pt(350.0, 90.0));
            send(WM_LBUTTONDBLCLK, 0, a);
            send(WM_MOUSEMOVE, 0, b);
            send(WM_LBUTTONUP, 0, b);
            check("double-click drag", RectF::normalized(100.0, 30.0, 350.0, 250.0))?;

            // Esc cancels without touching the image
            key(VK_ESCAPE.0 as usize);
            let st = unsafe { &*raw };
            if st.pending_crop.is_some()
                || st.active_tool != ToolKind::Select
                || st.image_dims() != (source.width, source.height)
            {
                return Err(format!("{ctx}: Esc did not cancel the crop"));
            }
        }
    }

    // Pictures of the crop at the monitor's real scaling, and a crop held to a shape
    {
        let st = unsafe { &mut *raw };
        st.scale = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0;
        st.fit_to_window();
        st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
        st.render_frame(false); // the layout follows the scaling, as after every message
        dump_backbuffer_if_requested(st, "20_crop_whole_picture")?;
        st.handle_action(EditorAction::SetCropShape(CropShape::Square));
        if st.crop_region().is_none_or(|r| r.width() != 260.0 || r.height() != 260.0) {
            return Err(format!("A square crop is {:?}", st.crop_region()));
        }
        st.render_frame(false);
        dump_backbuffer_if_requested(st, "21_crop_square")?;
        let (ox, oy) = st.image_origin();
        let (z, r) = (st.zoom, st.pending_crop.unwrap());
        let at = |x: f32, y: f32| Point::new((ox + x * z).round() as i32, (oy + y * z).round() as i32);
        send(WM_LBUTTONDOWN, 0, at(r.right, r.bottom));
        send(WM_MOUSEMOVE, 0, at(r.right - 90.0, r.bottom - 20.0));
        send(WM_LBUTTONUP, 0, at(r.right - 90.0, r.bottom - 20.0));
        let st = unsafe { &mut *raw };
        if st.crop_region().is_none_or(|r| r.width() != r.height() || r.width() >= 260.0) {
            return Err(format!("A pulled square is {:?}", st.crop_region()));
        }
        st.handle_action(EditorAction::ResetCrop);
        if st.crop_removes_pixels() || st.active_tool != ToolKind::Crop {
            return Err("Reset did not bring back the whole picture".into());
        }
        // Another tool accepts the crop, like Done; Undo brings the picture back.
        st.pending_crop = Some(RectF::normalized(70.0, 50.0, 330.0, 200.0));
        st.handle_action(EditorAction::SelectTool(ToolKind::Arrow));
        if st.image_dims() != (260, 150) || st.active_tool != ToolKind::Arrow {
            return Err("Changing the tool did not accept the crop".into());
        }
        st.handle_action(EditorAction::Undo);
        if st.image_dims() != (source.width, source.height) || st.can_undo() {
            return Err("Undo did not bring back the picture".into());
        }
    }

    // Annotate, crop with Enter, then undo: the crop reverts first, annotation intact.
    let rect_of = |st: &EditorState| match st.doc.items().first().map(|i| &i.shape) {
        Some(AnnotationShape::Rect { rect, .. }) => Some(*rect),
        _ => None,
    };
    let mark = RectF::normalized(150.0, 100.0, 200.0, 140.0);
    let crop = RectF::normalized(100.0, 50.0, 300.0, 200.0);
    let st = unsafe { &mut *raw };
    st.doc.add_item(
        INK_PALETTE[0],
        4.0,
        AnnotationShape::Rect {
            rect: mark,
            filled: false,
        },
    );
    st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
    st.pending_crop = Some(crop);
    key(VK_RETURN.0 as usize);
    let st = unsafe { &mut *raw };
    if st.image_dims() != (200, 150) || rect_of(st) != Some(mark.translate(-100.0, -50.0)) {
        return Err("Crop did not keep annotations aligned".into());
    }
    st.handle_action(EditorAction::Undo);
    if st.image_dims() != (source.width, source.height) || rect_of(st) != Some(mark) {
        return Err("Undo after crop did not restore the image and annotation".into());
    }
    st.handle_action(EditorAction::Undo);
    if !st.doc.is_empty() {
        return Err("Annotation history was lost across crop undo".into());
    }

    // Tab to an annotation leaves Crop without a stale region
    st.handle_action(EditorAction::Redo);
    st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
    key(VK_TAB.0 as usize);
    let st = unsafe { &mut *raw };
    if st.active_tool != ToolKind::Select || st.pending_crop.is_some() {
        return Err("Tab left a stale crop region behind".into());
    }
    st.handle_action(EditorAction::Undo);

    // Full-image crop is a no-op; exporting an adjusted crop contains only its pixels.
    st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
    st.apply_crop();
    if !st.image_undo.is_empty() || st.image_dims() != (source.width, source.height) {
        return Err("Full-image crop should change nothing".into());
    }
    st.pending_crop = Some(crop);
    let out_path = work_dir.join("crop_export.png");
    st.save_flattened_to(&out_path, false);
    let saved = BgraImage::load_from_file(&out_path)?;
    let expected = source.crop(100, 50, 200, 150)?;
    if (saved.width, saved.height) != (200, 150) || saved.bgra != expected.bgra {
        return Err("Saved crop does not match exactly the selected pixels".into());
    }
    audit_png_no_trailing_or_metadata(
        &std::fs::read(&out_path).map_err(|e| format!("read crop_export.png: {e}"))?,
    )?;
    // Same path the clipboard copy uses (without touching the user's clipboard)
    st.handle_action(EditorAction::Undo);
    st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
    st.pending_crop = Some(crop);
    match st.flatten_for_export() {
        Some(f) if f.bgra == expected.bgra => {}
        _ => return Err("Clipboard export includes cropped-out pixels".into()),
    }
    if st.image_dims() != (source.width, source.height) || st.pending_crop != Some(crop) {
        return Err("Copy must leave the crop selection adjustable".into());
    }
    // A failed save must not apply the crop either
    st.save_flattened_to(&out_path.join("x.png"), false);
    if st.image_dims() != (source.width, source.height) || st.pending_crop != Some(crop) {
        return Err("Failed save must leave the crop selection adjustable".into());
    }
    st.handle_action(EditorAction::CancelCrop);
    unsafe { crop_history_self_test(hwnd, raw, source) }
}

/// Undo/redo ordering across crops, annotations, and later edits; crop-view restore; and
/// keyboard/mouse edge cases.
pub(super) unsafe fn crop_history_self_test(
    hwnd: HWND,
    raw: *mut EditorState,
    source: &BgraImage,
) -> Result<(), String> {
    let send = |msg: u32, wp: usize, x: i32, y: i32| {
        let lp = LPARAM(((y & 0xFFFF) << 16 | (x & 0xFFFF)) as isize);
        let _ = unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(lp)) };
    };
    let key = |vk: usize| send(WM_KEYDOWN, vk, 0, 0);
    let ensure = |ok: bool, what: &str| if ok { Ok(()) } else { Err(what.to_string()) };
    let rect_item = |x: f32| AnnotationShape::Rect {
        rect: RectF::normalized(x, 60.0, x + 20.0, 90.0),
        filled: false,
    };
    // Everything the user can see: image pixels and annotations
    type Snap = (Vec<u8>, Vec<AnnotationItem>);
    let snap = |st: &EditorState| -> Snap {
        (
            st.image.as_ref().map(|i| i.bgra.clone()).unwrap_or_default(),
            st.doc.items().to_vec(),
        )
    };

    let st = unsafe { &mut *raw };
    st.load_content(Content::Picture(source.clone()), None);
    st.handle_action(EditorAction::SelectTool(ToolKind::Select));

    // annotate, crop, annotate, crop, annotate: walk all the way back and forward, twice
    let mut states = vec![snap(st)];
    st.doc.add_item(INK_PALETTE[0], 4.0, rect_item(120.0));
    states.push(snap(st));
    for (crop, x) in [
        (RectF::normalized(40.0, 20.0, 360.0, 240.0), 100.0),
        (RectF::normalized(30.0, 10.0, 250.0, 180.0), 50.0),
    ] {
        st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
        st.pending_crop = Some(crop);
        st.apply_crop();
        states.push(snap(st));
        st.doc.add_item(INK_PALETTE[1], 4.0, rect_item(x));
        states.push(snap(st));
    }
    for round in 0..2 {
        for (i, want) in states.iter().enumerate().rev().skip(1) {
            st.handle_action(EditorAction::Undo);
            ensure(snap(st) == *want, &format!("round {round}: undo to step {i} mismatch"))?;
        }
        ensure(!st.can_undo(), "Undo should be exhausted")?;
        for (i, want) in states.iter().enumerate().skip(1) {
            st.handle_action(EditorAction::Redo);
            ensure(snap(st) == *want, &format!("round {round}: redo to step {i} mismatch"))?;
        }
        ensure(!st.can_redo(), "Redo should be exhausted")?;
    }

    // A new edit after undoing a crop invalidates that crop's redo
    st.handle_action(EditorAction::Undo);
    st.handle_action(EditorAction::Undo);
    ensure(st.can_redo(), "Undone crop should be redoable")?;
    st.doc.add_item(INK_PALETTE[2], 4.0, rect_item(10.0));
    ensure(!st.can_redo(), "New edit must invalidate crop redo")?;
    let edited = snap(st);
    st.handle_action(EditorAction::Redo);
    ensure(snap(st) == edited, "Stale redo must change nothing")?;
    st.handle_action(EditorAction::Undo);
    ensure(st.image_redo.is_empty(), "Stale crop redo must be dropped")?;

    // While cropping, undo/redo step through region adjustments first
    st.load_content(Content::Picture(source.clone()), None);
    st.doc.add_item(INK_PALETTE[0], 4.0, rect_item(120.0));
    st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
    let full = st.pending_crop;
    let small = Some(RectF::normalized(100.0, 50.0, 300.0, 200.0));
    st.pending_crop = small;
    st.record_crop_change(full);
    key(VK_RIGHT.0 as usize);
    let st = unsafe { &mut *raw };
    let nudged = small.map(|r| r.translate(1.0, 0.0));
    // Shift may be physically held on a live desktop, so accept the 10 px step too.
    let nudged = if is_shift_down() { small.map(|r| r.translate(10.0, 0.0)) } else { nudged };
    ensure(st.pending_crop == nudged, "Arrow key should nudge the crop region")?;
    st.handle_action(EditorAction::Undo);
    ensure(st.pending_crop == small, "Undo should revert the nudge")?;
    st.handle_action(EditorAction::Undo);
    ensure(st.pending_crop == full && st.doc.len() == 1, "Undo should restore the full region")?;
    st.handle_action(EditorAction::Redo);
    st.handle_action(EditorAction::Redo);
    ensure(st.pending_crop == nudged, "Redo should replay region adjustments")?;
    st.handle_action(EditorAction::Undo);
    st.handle_action(EditorAction::Undo);
    st.handle_action(EditorAction::Undo);
    ensure(
        st.doc.is_empty() && st.active_tool == ToolKind::Select && st.pending_crop.is_none(),
        "Further undo should leave Crop and revert the annotation",
    )?;

    // Zoomed-in activation fits temporarily; cancel and tool switches restore the view
    for zoom in [1.0f32, 3.0, 8.0] {
        for scale in [1.0f32, 1.5, 2.0] {
            st.scale = scale;
            for leave in [EditorAction::CancelCrop, EditorAction::SelectTool(ToolKind::Arrow)] {
                st.auto_fit = false;
                (st.zoom, st.pan_x, st.pan_y) = (zoom, 900.0, -700.0);
                st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
                ensure(st.image_edges_reachable(), "Crop edges must be reachable on activation")?;
                st.handle_action(leave);
                ensure(
                    !st.auto_fit && (st.zoom, st.pan_x, st.pan_y) == (zoom, 900.0, -700.0),
                    "Leaving Crop should restore the previous view",
                )?;
            }
        }
    }
    // A view the user changed while cropping is kept
    st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
    st.handle_action(EditorAction::ZoomIn);
    let chosen = (st.zoom, st.pan_x, st.pan_y);
    st.handle_action(EditorAction::CancelCrop);
    ensure((st.zoom, st.pan_x, st.pan_y) == chosen, "User-chosen view must be kept")?;
    // An already reachable image is not re-fitted
    st.auto_fit = false;
    (st.zoom, st.pan_x, st.pan_y) = (0.5, 0.0, 0.0);
    st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
    ensure(st.zoom == 0.5, "Visible edges need no re-fit")?;
    st.handle_action(EditorAction::CancelCrop);

    // Near-100% fits must not snap the image past the canvas edges at any window ratio
    for (w, h) in [(1040u32, 300u32), (1000, 640), (2000, 1000), (3000, 4000), (9000, 300)] {
        let img = BgraImage { width: w, height: h, bgra: vec![90; (w * h * 4) as usize] };
        st.load_content(Content::Picture(img), None);
        st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
        ensure(st.image_edges_reachable(), &format!("{w}x{h} edges not reachable after fit"))?;
        st.handle_action(EditorAction::CancelCrop);
    }

    // Commands during a mouse drag are ignored; Esc abandons only the drag
    st.load_content(Content::Picture(source.clone()), None);
    st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
    let (ox, oy) = st.image_origin();
    let (z, x, y) = (st.zoom, ox as i32, (oy + 70.0 * st.zoom) as i32);
    send(WM_LBUTTONDOWN, 0, x, y);
    send(WM_MOUSEMOVE, 0, x + (50.0 * z) as i32, y);
    ensure(unsafe { &*raw }.crop_removes_pixels(), "Edge drag should shrink the region")?;
    key(VK_RETURN.0 as usize);
    key(0x56);
    let st = unsafe { &mut *raw };
    ensure(
        st.active_tool == ToolKind::Crop && st.image_undo.is_empty(),
        "Keys must not interrupt a drag",
    )?;
    key(VK_ESCAPE.0 as usize);
    send(WM_LBUTTONUP, 0, x, y);
    let st = unsafe { &mut *raw };
    ensure(
        st.active_tool == ToolKind::Crop && st.pending_crop == full,
        "Esc should abandon only the drag",
    )?;
    // Losing capture mid-drag ends the drag and keeps the adjustment undoable
    send(WM_LBUTTONDOWN, 0, x, y);
    send(WM_MOUSEMOVE, 0, x + (50.0 * z) as i32, y);
    let _ = unsafe { SendMessageW(hwnd, WM_CAPTURECHANGED, Some(WPARAM(0)), Some(LPARAM(0))) };
    let st = unsafe { &mut *raw };
    ensure(
        matches!(st.drag, CanvasDrag::None) && st.crop_region_undo.len() == 1,
        "Capture loss should finish the drag",
    )?;
    st.handle_action(EditorAction::CancelCrop);

    // Abandoned text leaves no phantom steps; re-editing text is one undoable step
    let (ox, oy) = st.image_origin();
    let (tx, ty) = ((ox + 100.0 * st.zoom) as i32, (oy + 100.0 * st.zoom) as i32);
    key(0x54);
    send(WM_LBUTTONDOWN, 0, tx, ty);
    key(VK_ESCAPE.0 as usize);
    let st = unsafe { &mut *raw };
    ensure(st.doc.is_empty() && !st.can_undo(), "Blank text must leave no Undo step")?;
    send(WM_LBUTTONDOWN, 0, tx, ty);
    for c in "Hey".chars() {
        send(WM_CHAR, c as usize, 0, 0);
    }
    key(VK_ESCAPE.0 as usize);
    let text_of = |st: &EditorState| match st.doc.items().first().map(|i| &i.shape) {
        Some(AnnotationShape::Text { text, .. }) => Some(text.clone()),
        _ => None,
    };
    let st = unsafe { &mut *raw };
    let (ox, oy) = st.image_origin();
    let b = st.doc.items()[0].bounds();
    let cx = (ox + (b.left + b.right) * 0.5 * st.zoom) as i32;
    let cy = (oy + (b.top + b.bottom) * 0.5 * st.zoom) as i32;
    send(WM_LBUTTONDBLCLK, 0, cx, cy);
    send(WM_CHAR, 0x7F, 0, 0); // Ctrl+Backspace control character is not text
    send(WM_CHAR, '!' as usize, 0, 0);
    let st = unsafe { &mut *raw };
    ensure(text_of(st).as_deref() == Some("Hey!"), "Re-edit should append text")?;
    st.handle_action(EditorAction::Undo);
    ensure(text_of(st).as_deref() == Some("Hey"), "Undo should revert the re-edit")?;
    send(WM_LBUTTONDBLCLK, 0, cx, cy);
    for _ in 0..3 {
        key(VK_BACK.0 as usize);
    }
    let st = unsafe { &mut *raw };
    st.handle_action(EditorAction::Undo);
    ensure(text_of(st).as_deref() == Some("Hey"), "Undo should restore erased text")?;

    // The second of two quick presses on a toolbar button counts
    let sc = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0;
    let (ww, wh) = ((1100.0 * sc) as i32, (700.0 * sc) as i32);
    let _ = unsafe { SetWindowPos(hwnd, None, 0, 0, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE) };
    let st = unsafe { &mut *raw };
    st.doc.add_item(INK_PALETTE[0], 4.0, rect_item(200.0));
    st.render_frame(false);
    let undo = place_of(st, EditorAction::Undo)?;
    send(WM_LBUTTONDOWN, 0, undo.left + 4, undo.top + 4);
    send(WM_LBUTTONUP, 0, undo.left + 4, undo.top + 4);
    send(WM_LBUTTONDBLCLK, 0, undo.left + 4, undo.top + 4);
    let st = unsafe { &mut *raw };
    ensure(st.doc.is_empty(), "Rapid Undo clicks should both register")
}

/// Where the control with this action is.
fn place_of(st: &EditorState, action: EditorAction) -> Result<Rect, String> {
    let found = st.layout.controls.iter().rev().find(|c| c.action.as_ref() == Some(&action));
    found.map(|c| c.rect).ok_or_else(|| format!("no control for {action:?}"))
}

/// Automated hidden-window interactive workflow self-test for the real Editor
/// (`WM_LBUTTONDOWN` / `WM_MOUSEMOVE` / `WM_LBUTTONUP` / `WM_CHAR` / `WM_SIZE` /
/// `WM_PAINT` / `WM_MBUTTONDOWN`), verifying:
/// 1. Empty welcome-card launch, paint, hover, and resize
/// 2. Full annotation tool workflow (short 2..80px Arrow drag regression, Rect,
///    Ellipse, Line, Pen, Highlight, Step, Text edit, Opaque Redact)
/// 3. Select/Move/Undo/Redo/Crop/Undo-Crop/Zoom/Pan/Minimize-Restore
/// 4. Multi-format WIC Save Copy (PNG, JPEG, BMP) + reload + original preservation
///    + bit-exact irreversible opaque redaction verification.
pub fn run_editor_workflow_self_test(work_dir: &Path) -> Result<String, String> {
    on_private_desktop(|| editor_workflow(work_dir))?
}

fn editor_workflow(work_dir: &Path) -> Result<String, String> {
    std::fs::create_dir_all(work_dir)
        .map_err(|e| format!("create_dir_all(editor_test): {e}"))?;

    let make_lparam = |x: i32, y: i32| LPARAM(((y & 0xFFFF) << 16 | (x & 0xFFFF)) as isize);

    // 0. Verify empty-state Welcome Card startup, paint, hover, resize, and clean destroy
    {
        let (empty_hwnd, empty_state) = create_editor_state(
            EditorLaunchOptions {
                default_dir: Some(work_dir.to_path_buf()),
                dark_theme: Some(true),
                ..Default::default()
            },
            false,
        )?;
        let empty_raw = Box::into_raw(empty_state);
        unsafe {
            SetWindowLongPtrW(empty_hwnd, GWLP_USERDATA, empty_raw as isize);
            let _ = SendMessageW(empty_hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
            let _ = SendMessageW(empty_hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(make_lparam(420, 360)));
            let _ = SendMessageW(empty_hwnd, WM_SIZE, Some(WPARAM(0)), Some(make_lparam(920, 620)));
            SetWindowLongPtrW(empty_hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(empty_hwnd);
            drop(Box::from_raw(empty_raw));
        }
    }

    run_crop_self_test(work_dir)?;

    // 1. Create an original screenshot on disk
    let mut bgra = Vec::with_capacity(400 * 260 * 4);
    for y in 0..260u32 {
        for x in 0..400u32 {
            bgra.extend_from_slice(&[(x % 255) as u8, (y % 255) as u8, 200, 255]);
        }
    }
    let orig_img = BgraImage {
        width: 400,
        height: 260,
        bgra,
    };
    let orig_path = work_dir.join("original_shot.png");
    orig_img.save_to_file(&orig_path)?;
    let orig_bytes_before = std::fs::read(&orig_path)
        .map_err(|e| format!("read orig before: {e}"))?;

    // 2. Launch a real (hidden) Editor HWND loading the original screenshot
    let opts = EditorLaunchOptions {
        source_path: Some(orig_path.clone()),
        default_dir: Some(work_dir.to_path_buf()),
        dark_theme: Some(true),
        ..Default::default()
    };
    let (hwnd, state) = create_editor_state(opts, false)?;
    let raw = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
    }

    let (ox, oy, zoom) = unsafe {
        let st = &*raw;
        let (ox, oy) = st.image_origin();
        (ox, oy, st.zoom)
    };
    let pt = |ix: f32, iy: f32| {
        make_lparam(
            (ox + ix * zoom).round() as i32,
            (oy + iy * zoom).round() as i32,
        )
    };

    // 3. Drive REAL Win32 mouse & keyboard messages through `editor_wndproc`:
    unsafe {
        // (a) Short-to-long Arrow drag (2..80px — Stage 2 0xc0000409 regression)
        let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(pt(50.0, 50.0)));
        for dx in [2.0f32, 3.0, 5.0, 10.0, 15.0, 18.0, 80.0] {
            let _ = SendMessageW(
                hwnd,
                WM_MOUSEMOVE,
                Some(WPARAM(0)),
                Some(pt(50.0 + dx, 50.0 + dx * 0.5)),
            );
        }
        let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(pt(130.0, 90.0)));

        // (b) Rectangle ('R')
        let _ = SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(0x52)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(pt(20.0, 110.0)));
        let _ = SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(pt(110.0, 165.0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(pt(110.0, 165.0)));

        // (c) Ellipse ('E')
        let _ = SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(0x45)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(pt(280.0, 30.0)));
        let _ = SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(pt(360.0, 75.0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(pt(360.0, 75.0)));

        // (d) Freehand Pen ('P')
        let _ = SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(0x50)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(pt(20.0, 210.0)));
        let _ = SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(pt(55.0, 225.0)));
        let _ = SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(pt(95.0, 205.0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(pt(95.0, 205.0)));

        // (e) Step badge ('N')
        let _ = SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(0x4E)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(pt(340.0, 200.0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(pt(340.0, 200.0)));

        // (f) Opaque Redact ('X') over [160..260, 80..150]
        let _ = SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(0x58)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(pt(160.0, 80.0)));
        let _ = SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(pt(260.0, 150.0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(pt(260.0, 150.0)));

        // (g) Text ('T'), type "OK!", backspace '!', press Escape to commit
        let _ = SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(0x54)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(pt(140.0, 185.0)));
        let _ = SendMessageW(hwnd, WM_CHAR, Some(WPARAM('O' as usize)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_CHAR, Some(WPARAM('K' as usize)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_CHAR, Some(WPARAM('!' as usize)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_BACK.0 as usize)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_ESCAPE.0 as usize)), Some(LPARAM(0)));

        // (h) Select ('V') + click + drag Step badge slightly, then Undo & Redo
        let _ = SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(0x56)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(pt(340.0, 200.0)));
        let _ = SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(pt(350.0, 208.0)));
        let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(pt(350.0, 208.0)));

        // (i) Middle-mouse Pan + 100% ('1') + Fit ('0')
        let _ = SendMessageW(hwnd, WM_MBUTTONDOWN, Some(WPARAM(0)), Some(pt(200.0, 130.0)));
        let _ = SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(pt(224.0, 146.0)));
        let _ = SendMessageW(hwnd, WM_MBUTTONUP, Some(WPARAM(0)), Some(pt(224.0, 146.0)));
        let _ = SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(0x31)), Some(LPARAM(0)));
        let _ = SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(0x30)), Some(LPARAM(0)));

        // (j) Minimized, then every kind of window at the screen's own scaling
        let _ = SendMessageW(hwnd, WM_SIZE, Some(WPARAM(SIZE_MINIMIZED as usize)), Some(LPARAM(0)));
        let max_mon = enumerate_monitors()
            .into_iter()
            .find(|m| m.is_primary)
            .map(|m| (m.work_area.width().max(1920), m.work_area.height().max(1000)))
            .unwrap_or((2400, 1360));
        for (name, w, h) in [("compact", 640.0f32, 440.0f32), ("two_rows", 1000.0, 640.0), ("standard", 1200.0, 740.0), ("wide", 1500.0, 860.0)] {
            let sc = (&*raw).scale;
            let size = make_lparam((w * sc).round() as i32, (h * sc).round() as i32);
            let _ = SendMessageW(hwnd, WM_SIZE, Some(WPARAM(0)), Some(size));
            if let Err(e) = layouts_self_test(&mut *raw, name) {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                drop(Box::from_raw(raw));
                return Err(format!("{name}: {e}"));
            }
        }

        // 3) MAXIMIZED layout @ actual monitor work area via real SetWindowPos (exercises Windows'
        //    real WM_WINDOWPOSCHANGED -> WM_SIZE pipeline!) WITH ACTUAL GPU BACKBUFFER PIXEL READBACK!
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            max_mon.0,
            max_mon.1,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let mut expanded_rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut expanded_rc);
        let expand_w = (expanded_rc.right - expanded_rc.left).max(0) as u32;
        let expand_h = (expanded_rc.bottom - expanded_rc.top).max(0) as u32;
        // Windows lets no window grow much beyond the screens, however small they are.
        let limit = |m, border: i32| (GetSystemMetrics(m) - border).max(0) as u32;
        if expand_w < limit(SM_CXMAXTRACK, 40).min(1800) || expand_h < limit(SM_CYMAXTRACK, 60).min(900) {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(raw));
            return Err(format!(
                "Real SetWindowPos resize produced unexpected client rect {expand_w}x{expand_h}"
            ));
        }
        {
            let st = &mut *raw;
            if st.gpu.width != expand_w || st.gpu.height != expand_h {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                drop(Box::from_raw(raw));
                return Err(format!(
                    "EditorGpu failed to resize swapchain to {expand_w}x{expand_h} after real SetWindowPos (stayed {}x{})",
                    st.gpu.width, st.gpu.height
                ));
            }
            check_controls(&st.layout, st.gpu.width, st.gpu.height).map_err(|e| format!("maximized: {e}"))?;
            // Render without Present() so DXGI FLIP_DISCARD preserves backbuffer 0 for pixel readback
            st.render_frame(false);
            dump_backbuffer_if_requested(st, "07_maximized")?;
            let (bb_w, bb_h, bb_bgra) = st.gpu.readback_backbuffer_bgra()?;
            if bb_w != expand_w || bb_h != expand_h {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                drop(Box::from_raw(raw));
                return Err(format!(
                    "Actual DXGI backbuffer dimensions {bb_w}x{bb_h} != real HWND client {expand_w}x{expand_h}"
                ));
            }
            let sample_px = |x: u32, y: u32| -> &[u8] {
                let off = ((y as usize) * (bb_w as usize) + (x as usize)) * 4;
                &bb_bgra[off..off + 4]
            };
            // The new parts of a window that grew must be drawn: the end of the title bar, the right
            // side, and the lower edge.
            let top_right_bar = sample_px(expand_w - 24, 18);
            let far_right_canvas = sample_px(expand_w - 40, expand_h / 2);
            let bottom_status = sample_px(expand_w / 2, expand_h - 10);
            if !pixel_is_nonblack(top_right_bar)
                || !pixel_is_nonblack(far_right_canvas)
                || !pixel_is_nonblack(bottom_status)
            {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                drop(Box::from_raw(raw));
                return Err(format!(
                    "Expanded resized Editor backbuffer contains unrendered black region: top_right={top_right_bar:?}, right_canvas={far_right_canvas:?}, bottom_status={bottom_status:?}"
                ));
            }
            // Verify auto_fit scaled the 400x260 image up cleanly inside the expanded canvas
            if st.zoom <= 1.5 {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                drop(Box::from_raw(raw));
                return Err(format!(
                    "Expected auto_fit to scale canvas up in expanded {expand_w}x{expand_h} window, got zoom={:.2}",
                    st.zoom
                ));
            }
            // The same window at 150 and 200% scaling, whatever the screen has
            let real = st.scale;
            for scale in [1.5f32, 2.0] {
                st.scale = scale;
                st.fit_to_window();
                let res = layouts_self_test(st, &format!("scaled_{}", (scale * 100.0) as u32));
                if let Err(e) = res {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                    drop(Box::from_raw(raw));
                    return Err(format!("at {scale}: {e}"));
                }
            }
            st.scale = real;
            st.fit_to_window();
            // Present cleanly after readback
            st.render();

            st.doc.select(None);
            st.render();
        }
        // Verify invisible inner edge & corner resize hit targets via real WM_NCHITTEST
        {
            let mut origin = POINT { x: 0, y: 0 };
            let _ = ClientToScreen(hwnd, &mut origin);
            let test_nc = |cx: i32, cy: i32| -> isize {
                let sx = origin.x + cx;
                let sy = origin.y + cy;
                SendMessageW(
                    hwnd,
                    WM_NCHITTEST,
                    Some(WPARAM(0)),
                    Some(make_lparam(sx, sy)),
                )
                .0
            };
            let nc_left = test_nc(3, (expand_h / 2) as i32);
            let nc_right = test_nc((expand_w as i32) - 3, (expand_h / 2) as i32);
            let nc_bottom = test_nc((expand_w / 2) as i32, (expand_h as i32) - 3);
            let nc_bl = test_nc(4, (expand_h as i32) - 4);
            let nc_br = test_nc((expand_w as i32) - 4, (expand_h as i32) - 4);
            let nc_center = test_nc((expand_w / 2) as i32, (expand_h / 2) as i32);
            // The title bar is drawn by the editor, but moves the window and has real buttons.
            let title = {
                let st = &*raw;
                let middle = |a| place_of(st, a).map(|r| ((r.left + r.right) / 2, (r.top + r.bottom) / 2));
                [
                    ("name", Ok(((expand_w / 2) as i32, (22.0 * st.scale) as i32)), HTCAPTION),
                    ("minimize", middle(EditorAction::MinimizeWindow), HTMINBUTTON),
                    ("maximize", middle(EditorAction::MaximizeWindow), HTMAXBUTTON),
                    ("close", middle(EditorAction::CloseWindow), HTCLOSE),
                    ("undo", middle(EditorAction::Undo), HTCLIENT),
                    ("top edge", Ok(((expand_w / 2) as i32, 2)), HTTOP),
                ]
            };
            for (name, at, want) in title {
                let got = at.map(|(x, y)| test_nc(x, y));
                if got != Ok(want as isize) {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                    drop(Box::from_raw(raw));
                    return Err(format!("Title bar, {name}: expected {want}, got {got:?}"));
                }
            }
            if nc_left != HTLEFT as isize
                || nc_right != HTRIGHT as isize
                || nc_bottom != HTBOTTOM as isize
                || nc_bl != HTBOTTOMLEFT as isize
                || nc_br != HTBOTTOMRIGHT as isize
                || nc_center != HTCLIENT as isize
            {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                drop(Box::from_raw(raw));
                return Err(format!(
                    "WM_NCHITTEST edge resize targets mismatch: left={nc_left}, right={nc_right}, bottom={nc_bottom}, bl={nc_bl}, br={nc_br}, center={nc_center}"
                ));
            }
        }
        let _ = SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
    }

    // Verify undo/redo, contextual sizing, Z-order, & crop/aCropalypse overwrite audit cleanly
    let edited_png = suggest_edited_copy_path(&orig_path);
    let edited_jpg = work_dir.join("original_shot-edited.jpg");
    let edited_bmp = work_dir.join("original_shot-edited.bmp");
    let doc_len = unsafe {
        let st = &mut *raw;
        st.handle_action(EditorAction::Undo); // undo move
        st.handle_action(EditorAction::Redo); // redo move

        // Verify contextual size control and Z-order operations on selected annotation
        if let Some(first_id) = st.doc.items().first().map(|i| i.id) {
            st.doc.select(Some(first_id));
            let before_sz = st.contextual_size_spec().map(|s| s.value);
            st.step_contextual_size(1);
            let after_sz = st.contextual_size_spec().map(|s| s.value);
            if before_sz == after_sz {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                drop(Box::from_raw(raw));
                return Err("A step up did not update selected annotation size".into());
            }
            st.handle_action(EditorAction::Reorder(ZOrderAction::BringToFront));
            if st.doc.items().last().map(|i| i.id) != Some(first_id) {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                drop(Box::from_raw(raw));
                return Err("ZOrderAction::BringToFront did not move item to top".into());
            }
            // Restore order so opaque redaction remains above earlier items for pixel check
            st.handle_action(EditorAction::Undo);
            st.handle_action(EditorAction::Undo);
        }

        let len = st.doc.len();

        // Save non-destructive edited copies as PNG, JPEG, and BMP BEFORE crop
        st.save_flattened_to(&edited_png, false);
        st.save_flattened_to(&edited_jpg, false);
        st.save_flattened_to(&edited_bmp, false);

        // Also test Crop + aCropalypse-safe overwrite of a larger copy file!
        st.pending_crop = Some(RectF::normalized(20.0, 20.0, 320.0, 220.0));
        st.apply_crop();
        let cropped_dims = st.image_dims();
        if cropped_dims != (300, 200) {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(raw));
            return Err(format!("Expected 300x200 after crop, got {cropped_dims:?}"));
        }
        // Overwrite a larger pre-existing copy with the smaller cropped image and audit trailing bytes
        let overwrite_png = work_dir.join("overwrite_audit.png");
        std::fs::write(&overwrite_png, vec![0xAAu8; 250_000])
            .map_err(|e| format!("write overwrite seed: {e}"))?;
        st.save_flattened_to(&overwrite_png, true);
        let ow_bytes = std::fs::read(&overwrite_png)
            .map_err(|e| format!("read overwrite_audit.png: {e}"))?;
        let (ow_w, ow_h) = audit_png_no_trailing_or_metadata(&ow_bytes)?;
        if (ow_w, ow_h) != (300, 200) {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(raw));
            return Err(format!("Overwrite audit PNG dims mismatch: {ow_w}x{ow_h}"));
        }

        // Also verify WIC reload & container audits of saved JPEG and BMP inside Editor
        audit_jpeg_no_trailing_or_exif(
            &std::fs::read(&edited_jpg).map_err(|e| format!("read edited jpg: {e}"))?,
        )?;
        audit_bmp_no_trailing(
            &std::fs::read(&edited_bmp).map_err(|e| format!("read edited bmp: {e}"))?,
        )?;
        st.load_file_from_path(edited_jpg.clone());
        if st.image_dims() != (400, 260) {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(raw));
            return Err("Editor failed to reload saved JPEG via WIC".into());
        }
        st.load_file_from_path(edited_bmp.clone());
        if st.image_dims() != (400, 260) {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(raw));
            return Err("Editor failed to reload saved BMP via WIC".into());
        }
        len
    };

    // Cleanly destroy hidden editor window and reclaim raw state
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(raw));
    }

    if doc_len != 7 {
        return Err(format!("Expected 7 annotations drawn in Editor, got {doc_len}"));
    }

    let orig_bytes_after = std::fs::read(&orig_path)
        .map_err(|e| format!("read orig after: {e}"))?;
    if orig_bytes_before != orig_bytes_after {
        return Err("Original screenshot was unexpectedly modified!".into());
    }
    let decoded_png = BgraImage::load_from_file(&edited_png)?;
    if decoded_png.width != 400 || decoded_png.height != 260 {
        return Err("Saved edited PNG had mismatched dimensions".into());
    }
    audit_png_no_trailing_or_metadata(
        &std::fs::read(&edited_png).map_err(|e| format!("read edited_png: {e}"))?,
    )?;

    // Verify center of opaque redaction box in saved PNG is exact #090D14
    let mid_off = (115usize * 400 + 210) * 4;
    let px = &decoded_png.bgra[mid_off..mid_off + 4];
    if px != [REDACT_SWATCHES[0].b, REDACT_SWATCHES[0].g, REDACT_SWATCHES[0].r, 255] {
        return Err(format!("Editor opaque redaction pixel mismatch: {px:?}"));
    }

    Ok(
        "PASS (Viewfinder layout in five window sizes, dark and light, every menu and property card, drawn title bar with real buttons, resizable edges, pixel readback, size, order, 7 tools incl. 2..80px arrow drag, text, solid redaction, zoom at the pointer, export format and size, crop with shapes at 5 scalings x 4 zooms, undo/redo across crops and marks, clean PNG/JPG/BMP files, original unchanged)"
            .to_string(),
    )
}

/// One window size: all tools visible, nothing overlapping, in every state and with every menu.
fn layouts_self_test(st: &mut EditorState, name: &str) -> Result<(), String> {
    let first = st.doc.items().first().map(|i| i.id);
    let check = |st: &mut EditorState, what: &str, dump: bool| -> Result<(), String> {
        st.render_frame(false);
        check_controls(&st.layout, st.gpu.width, st.gpu.height).map_err(|e| format!("{what}: {e}"))?;
        if dump { dump_backbuffer_if_requested(st, &format!("{name}_{what}")) } else { Ok(()) }
    };
    st.active_tool = ToolKind::Arrow;
    st.doc.select(None);
    check(st, "arrow", true)?;
    let tools = st.layout.controls.iter().filter(|c| matches!(c.action, Some(EditorAction::SelectTool(_)))).count();
    if tools != 11 {
        return Err(format!("{tools} of 11 tools are visible"));
    }
    // A press on the picture must reach the picture: no card over its fitted place.
    if st.auto_fit {
        let (ox, oy) = st.image_origin();
        let (w, h) = st.image_size_f();
        let corners = [(ox, oy), (ox + w * st.zoom - 1.0, oy + h * st.zoom - 1.0)];
        if corners.iter().any(|(x, y)| st.point_in_chrome(Point::new(*x as i32, *y as i32))) {
            return Err("something covers the fitted picture".into());
        }
    }
    let item_ids: Vec<u64> = st.doc.items().iter().map(|i| i.id).collect();
    for id in item_ids {
        st.doc.select(Some(id));
        check(st, "selected mark", false)?;
    }
    st.doc.select(first);
    check(st, "selected", true)?;
    for (menu, what) in [(Menu::File, "menu_file"), (Menu::Zoom, "menu_zoom"), (Menu::Mark, "menu_mark"), (Menu::Output, "menu_output")] {
        st.handle_action(EditorAction::ToggleMenu(menu));
        check(st, what, true)?;
        if st.layout.menu.is_none() {
            return Err(format!("{what} did not open"));
        }
        // Everything under an open menu is out of reach.
        let m = st.layout.menu.unwrap();
        let under = st.control_at(Point::new((m.left + m.right) / 2, m.top + 2));
        if under.is_some_and(|c| !c.in_menu) {
            return Err(format!("{what}: a press goes through the menu"));
        }
        st.handle_action(EditorAction::ToggleMenu(menu));
        if st.menu != Menu::None {
            return Err(format!("{what} did not close"));
        }
    }
    st.doc.select(None);
    st.active_tool = ToolKind::Redact;
    for (mode, what) in [(RedactMode::Opaque, "hide_solid"), (RedactMode::VisualBlur, "hide_blur")] {
        st.redact_mode = mode;
        check(st, what, true)?;
    }
    st.redact_mode = RedactMode::Opaque;
    st.dark = false;
    st.active_tool = ToolKind::Text;
    st.say("Saved example.png: 400 × 260, 12 KB");
    check(st, "light", true)?;
    st.dark = true;
    st.notice = false;
    st.active_tool = ToolKind::Arrow;

    // The point under the pointer stays there while zooming
    let r = st.canvas_rect();
    let at = Point::new((r.left + (r.right - r.left) * 0.3) as i32, (r.top + (r.bottom - r.top) * 0.6) as i32);
    let under = |st: &EditorState| {
        let ((ox, oy), z) = (st.exact_origin(), st.zoom);
        PointF::new((at.x as f32 - ox) / z, (at.y as f32 - oy) / z)
    };
    let (before, first) = (under(st), st.zoom);
    for (round, by) in std::iter::once(1.7).chain([1.0 / 1.1, 1.1].into_iter().cycle().take(40)).enumerate() {
        st.zoom_at((at.x as f32, at.y as f32), st.zoom * by);
        let after = under(st);
        if before.dist(after) > 0.05 {
            return Err(format!("zooming {round} moved the picture under the pointer: {before:?}, {after:?}"));
        }
        // It is drawn on whole pixels, so at most half of one beside its exact place.
        let ((x, y), (ex, ey)) = (st.image_origin(), st.exact_origin());
        if (x, y) != (x.trunc(), y.trunc()) || (x - ex).abs() > 0.5 || (y - ey).abs() > 0.5 {
            return Err(format!("drawn at {x}, {y} instead of {ex}, {ey}"));
        }
    }
    if (st.zoom / first / 1.7 - 1.0).abs() > 0.001 {
        return Err(format!("zoom {} instead of {}", st.zoom, first * 1.7));
    }
    st.zoom = 0.9;
    st.zoom_at((at.x as f32, at.y as f32), 1.2);
    if st.zoom != 1.0 {
        return Err("zooming should stop at 100%".into());
    }
    st.zoom_at((at.x as f32, at.y as f32), 1.01);
    if st.zoom != 1.01 {
        return Err("zooming should go on from 100%".into());
    }
    st.handle_action(EditorAction::ZoomFit);

    // Half the size: the mark that hides stays solid in the middle
    st.handle_action(EditorAction::SetExportSize(50));
    let (small, dims) = (st.export_image().map(|i| i.into_owned()), st.export_dims());
    st.saved_copy_path = Some(PathBuf::from("full.png"));
    st.handle_action(EditorAction::SetExportSize(50));
    let kept = st.saved_copy_path.is_some();
    st.handle_action(EditorAction::SetExportSize(100));
    if !kept || st.saved_copy_path.is_some() {
        return Err("a copy of another size must not replace the last one".into());
    }
    let small = small.ok_or("nothing to export")?;
    let px = &small.bgra[((57 * small.width + 105) * 4) as usize..][..3];
    let solid = REDACT_SWATCHES[0];
    if (small.width, small.height) != dims || dims != (200, 130) || px != [solid.b, solid.g, solid.r] {
        return Err(format!("export at 50%: {} × {}, expected {dims:?}, hidden pixel {px:?}", small.width, small.height));
    }
    st.menu = Menu::None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Closing asks about edits that were neither saved nor copied, and only about those.
    #[test]
    fn close_protects_edits_that_exist_nowhere_else() {
        on_private_desktop(close_protects_edits).unwrap();
    }

    fn close_protects_edits() {
        let opts = EditorLaunchOptions {
            initial_image: Some(BgraImage {
                width: 64,
                height: 48,
                bgra: vec![200; 64 * 48 * 4],
            }),
            ..Default::default()
        };
        let (hwnd, mut state) = create_editor_state(opts, false).unwrap();
        let me = std::process::id();
        let unsaved = || open_editors().iter().any(|e| e.pid == me && e.unsaved);
        assert!(!state.has_edits_to_lose(), "an untouched image has nothing to lose");
        assert!(!unsaved(), "an untouched image is reported as unsaved");
        state.mark_edited();
        assert!(unsaved(), "installers must learn about unsaved edits");
        let raw = Box::into_raw(state);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
            SendMessageW(hwnd, WM_CLOSE, None, None);
            let st = &mut *raw;
            assert_eq!(st.pending_dialog.take(), Some(PendingDialog::ConfirmClose));
            assert!(GetClientRect(hwnd, &mut RECT::default()).is_ok(), "window closed unasked");
            st.edits_copied = true;
            assert!(!st.has_edits_to_lose(), "copied edits are safe to close");
            st.mark_edited();
            assert!(st.has_edits_to_lose(), "editing after a copy is unsaved again");
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(raw));
        }
    }

    /// Another picture never takes the place of edits unasked, and never asks without a reason.
    #[test]
    fn another_picture_asks_only_when_edits_would_be_lost() {
        on_private_desktop(another_picture).unwrap();
    }

    fn another_picture() {
        let pic = |w: u32| BgraImage { width: w, height: 48, bgra: vec![200; (w * 48 * 4) as usize] };
        let opts = EditorLaunchOptions { initial_image: Some(pic(64)), ..Default::default() };
        let (hwnd, mut st) = create_editor_state(opts, false).unwrap();
        st.replace_content(Content::Picture(pic(65)), None);
        assert_eq!((st.image_dims().0, st.pending_dialog.take()), (65, None), "an untouched picture");
        let arrow = AnnotationShape::Arrow { start: PointF::new(5.0, 5.0), end: PointF::new(40.0, 30.0) };
        st.doc.add_item(INK_PALETTE[0], 4.0, arrow);
        st.mark_edited();
        // Dropped files and the Open dialog arrive here; an unreadable one changes nothing.
        st.load_file_from_path(PathBuf::from("does-not-exist.png"));
        assert_eq!((st.image_dims().0, st.pending_dialog.take()), (65, None), "an unreadable file");
        st.replace_content(Content::Picture(pic(66)), None);
        assert_eq!((st.image_dims().0, st.pending_dialog.take()), (65, Some(PendingDialog::ConfirmReplace)), "a mark");
        assert!(st.doc.items().len() == 1 && st.incoming.take().is_some_and(|i| matches!(&i.0, Content::Picture(p) if p.width == 66)));
        st.edits_copied = true;
        st.replace_content(Content::Picture(pic(67)), None);
        assert_eq!((st.image_dims().0, st.pending_dialog.take()), (67, None), "a copied mark");
        // A crop that was pulled but not accepted counts too.
        st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
        assert!(!st.has_edits_to_lose(), "choosing the tool changes nothing");
        st.handle_action(EditorAction::SetCropShape(CropShape::Square));
        assert!(st.has_edits_to_lose(), "a pulled crop");
        st.handle_action(EditorAction::ResetCrop);
        assert!(!st.has_edits_to_lose(), "the whole picture again");
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
    }

    /// Real hidden window and swap chain: toolbar layouts at every width, tools, save, close.
    #[test]
    fn editor_workflow_and_toolbar_layouts() {
        let dir = std::env::temp_dir().join(format!("stillpoint_editor_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let res = run_editor_workflow_self_test(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        res.unwrap();
    }

    #[test]
    fn crop_workflow_through_window_messages() {
        let dir = std::env::temp_dir().join(format!("stillpoint_crop_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let res = on_private_desktop(|| run_crop_self_test(&dir)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        res.unwrap();
    }

    #[test]
    fn crop_resize_is_safe_on_images_smaller_than_the_minimum() {
        let orig = RectF::normalized(0.0, 0.0, 2.0, 3.0);
        for h in [HandleKind::TopLeft, HandleKind::BottomRight, HandleKind::Left] {
            assert_eq!(resized_crop_region(orig, h, (50.0, 50.0), (2.0, 3.0)), orig);
            assert_eq!(resized_crop_region(orig, h, (-50.0, -50.0), (2.0, 3.0)), orig);
        }
    }

    #[test]
    fn tiny_regions_keep_distinct_edges_and_a_movable_interior() {
        let r = RectF::normalized(100.0, 100.0, 112.0, 112.0);
        let hit = |x, y| hit_test_rect_perimeter(r, PointF::new(x, y), 9.0);
        assert_eq!(hit(106.0, 106.0), None);
        assert_eq!(hit(106.0, 118.0), Some(HandleKind::Bottom));
        assert_eq!(hit(106.0, 94.0), Some(HandleKind::Top));
        assert_eq!(hit(119.0, 106.0), Some(HandleKind::Right));
        assert_eq!(hit(118.0, 118.0), Some(HandleKind::BottomRight));
        assert_eq!(hit(140.0, 106.0), None);
    }
}
