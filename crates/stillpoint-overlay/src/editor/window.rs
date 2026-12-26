use super::*;

pub(super) fn create_editor_state(
    opts: EditorLaunchOptions,
    show_window: bool,
) -> Result<(HWND, Box<EditorState>), String> {
    let dark = opts.dark_theme.unwrap_or_else(is_system_dark_mode);
    let mut problem = None;
    let mut original_path = opts.source_path.clone();

    let image = if let Some(img) = opts.initial_image {
        Some(img)
    } else if let Some(ref p) = opts.source_path.as_ref().filter(|p| !clip::is_recording(p)) {
        match BgraImage::load_from_file(p) {
            Ok(img) => Some(img),
            Err(e) => {
                original_path = None;
                problem = Some(format!("Could not open file: {e}"));
                None
            }
        }
    } else {
        None
    };

    let hinst = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };
    let cls = EDITOR_CLASS;
    unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(editor_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassW(&wc);
    }

    // Compute DPI-aware, monitor-centered initial window bounds so the Editor opens
    // at a comfortable, generous size on high-DPI displays (e.g. 5K2K @ 200% DPI)
    // as well as standard 1080p/laptop monitors without overflowing the work area.
    let monitors = enumerate_monitors();
    let mut cursor_pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut cursor_pt) };
    let target_mon = monitors
        .iter()
        .find(|m| m.bounds.contains(cursor_pt.x, cursor_pt.y))
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .or_else(|| monitors.first());

    let (init_x, init_y, init_w, init_h) = if let Some(mon) = target_mon {
        let sc = mon.scale().max(1.0);
        let work_w = mon.work_area.width().max(800);
        let work_h = mon.work_area.height().max(600);
        let max_w = ((work_w as f32) * 0.86).round() as i32;
        let max_h = ((work_h as f32) * 0.86).round() as i32;
        let min_w = ((1040.0 * sc).round() as i32).min((work_w as f32 * 0.92).round() as i32);
        let min_h = ((680.0 * sc).round() as i32).min((work_h as f32 * 0.92).round() as i32);
        // Its size is not known yet; most recordings fill the window.
        let recording = opts.source_path.as_deref().is_some_and(clip::is_recording).then_some((2560, 1440));
        let (want_w, want_h) = if let Some((w, h)) = image.as_ref().map(|i| (i.width, i.height)).or(recording) {
            // Room around the picture for the title bar and the cards below it.
            let pad_w = (60.0 * sc).round() as i32;
            let pad_h = (160.0 * sc).round() as i32;
            (
                (w as i32 + pad_w).clamp(min_w.min(max_w), max_w.max(min_w)),
                (h as i32 + pad_h).clamp(min_h.min(max_h), max_h.max(min_h)),
            )
        } else {
            let def_w = ((1100.0 * sc).round() as i32).clamp(min_w.min(max_w), max_w.max(min_w));
            let def_h = ((720.0 * sc).round() as i32).clamp(min_h.min(max_h), max_h.max(min_h));
            (def_w, def_h)
        };
        let x = mon.work_area.left + ((work_w - want_w).max(0)) / 2;
        let y = mon.work_area.top + ((work_h - want_h).max(0)) / 2;
        (x, y, want_w, want_h)
    } else {
        (120, 80, 1180, 760)
    };

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            cls,
            w!("Stillpoint Editor"),
            WS_OVERLAPPEDWINDOW,
            init_x,
            init_y,
            init_w,
            init_h,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW(editor): {e}"))?
    };

    // Windows sizes a new window before it asks for the frame (WM_NCCALCSIZE without the flag), so
    // the caption goes only now. The canvas below must already have its final size.
    unsafe {
        let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | keep);
    }

    let owned_icons = apply_embedded_window_icons(hwnd);
    if owned_icons.0.is_none() && owned_icons.1.is_none() {
        if let Some(icon_raw) = opts.window_icon {
            let hicon = HICON(icon_raw as *mut _);
            unsafe {
                let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(hicon.0 as isize)));
                let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(hicon.0 as isize)));
            }
        }
    }

    unsafe {
        DragAcceptFiles(hwnd, true);
    }

    apply_window_dark_titlebar(hwnd, dark);

    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let scale = dpi as f32 / 96.0;
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let cw = (rc.right - rc.left).max(64) as u32;
    let ch = (rc.bottom - rc.top).max(64) as u32;

    let mut gpu = EditorGpu::new(hwnd, cw, ch)?;
    if let Some(ref img) = image {
        gpu.upload_image(img);
    }

    let default_color = opts
        .default_color_hex
        .as_deref()
        .and_then(ColorRgba::from_hex)
        .unwrap_or(INK_PALETTE[0]);
    let default_sizing = ToolSizing::from_config(
        opts.default_stroke_size.as_deref(),
        opts.default_stroke_width_px,
        opts.default_font_size_px,
        opts.default_highlight_width_px,
    );
    let default_redact = opts
        .default_redaction_mode
        .as_deref()
        .map(RedactMode::from_str_lossy)
        .unwrap_or(RedactMode::Opaque);

    let initial_doc = opts.initial_annotations.unwrap_or_default();
    let has_unsaved = !initial_doc.is_empty();
    let format = original_path.as_deref().map_or(ExportFormat::Png, ExportFormat::of);

    let mut state = Box::new(EditorState {
        hwnd,
        gpu,
        dark,
        scale,
        image,
        clip: None,
        saving: None,
        looking: None,
        image_undo: Vec::new(),
        image_redo: Vec::new(),
        doc: initial_doc,
        active_tool: ToolKind::Arrow,
        active_color: default_color,
        active_redact_color: REDACT_SWATCHES[0],
        sizing: default_sizing,
        rect_filled: false,
        text_pill: true,
        redact_mode: default_redact,
        show_shortcut_hints: opts.show_shortcut_hints,
        zoom: 1.0,
        pan_x: 0.0,
        pan_y: 0.0,
        auto_fit: true,
        by_width: false,
        pending_crop: None,
        crop_shape: CropShape::Free,
        crop_region_undo: Vec::new(),
        crop_region_redo: Vec::new(),
        view_before_crop: None,
        drag: CanvasDrag::None,
        editing_text_id: None,
        text_edit_needs_snapshot: false,
        layout: Layout::default(),
        menu: Menu::None,
        format,
        export_percent: 100,
        hovered: None,
        show_tooltip: false,
        caption_pressed: None,
        hovered_item_id: None,
        last_mouse: Point::new(0, 0),
        status_text: String::new(),
        notice: false,
        original_path,
        saved_copy_path: None,
        default_dir: opts.default_dir,
        filename_prefix: opts.filename_prefix,
        filename_pattern: opts
            .filename_pattern
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_FILENAME_PATTERN.into()),
        has_unsaved_edits: has_unsaved,
        edits_copied: false,
        pending_dialog: None,
        incoming: None,
        space_plays: false,
        owned_icons,
    });
    let recording = state.original_path.take_if(|p| clip::is_recording(p));
    if let Some(path) = recording {
        state.load_file_from_path(path);
    }
    state.open_view();
    state.update_window_title();
    if let Some(problem) = problem {
        state.say(problem);
    }

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *state as *mut EditorState as isize);
        if show_window {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
    }
    state.render();
    Ok((hwnd, state))
}

/// Executes a modal Win32 file/confirmation dialog with ZERO live `&mut EditorState`
/// reference on the stack so nested `WM_PAINT` / `WM_SIZE` callbacks never alias.
pub(super) unsafe fn execute_pending_dialog_raw(raw: *mut EditorState, dlg: PendingDialog) {
    if matches!(dlg, PendingDialog::ConfirmClose | PendingDialog::ConfirmReplace) {
        let hwnd = unsafe { (*raw).hwnd };
        let question = if dlg == PendingDialog::ConfirmClose {
            w!("Save your edits before closing?")
        } else {
            w!("Save your edits before something else takes their place?")
        };
        let go_on = match confirm_unsaved_edits_dialog(Some(hwnd), question) {
            None => false,
            Some(false) => true,
            Some(true) => {
                // A cancelled Save dialog or a failed save keeps the edits.
                unsafe { execute_pending_dialog_raw(raw, PendingDialog::SaveCopy) };
                let st = unsafe { &mut *raw };
                if let Some(s) = &mut st.saving {
                    // A recording takes longer; what waits goes on when it is saved.
                    s.then = if dlg == PendingDialog::ConfirmClose { Then::Close } else { Then::Load };
                    return st.render();
                }
                !st.has_edits_to_lose()
            }
        };
        if dlg == PendingDialog::ConfirmReplace {
            let st = unsafe { &mut *raw };
            if let Some((content, path)) = st.incoming.take().filter(|_| go_on) {
                st.load_content(content, path);
            }
            st.render();
        } else if go_on {
            let st = unsafe { &mut *raw };
            if let Some(s) = &mut st.saving {
                // An earlier version is still being saved, as the user asked.
                s.then = Then::Close;
                (st.has_unsaved_edits, s.changed) = (false, false);
                return st.render();
            }
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        return;
    }

    enum DialogPlan {
        None,
        Open {
            hwnd: HWND,
            init_dir: Option<PathBuf>,
        },
        SaveAs {
            hwnd: HWND,
            default_name: String,
            init_dir: Option<PathBuf>,
        },
        ConfirmOverwrite {
            hwnd: HWND,
            orig: PathBuf,
            fname: String,
        },
    }

    let plan = {
        let st = unsafe { &mut *raw };
        st.finish_text_edit();
        match dlg {
            PendingDialog::ConfirmClose | PendingDialog::ConfirmReplace => DialogPlan::None,
            PendingDialog::OpenFile => {
                let init_dir = st
                    .original_path
                    .as_deref()
                    .and_then(|p| p.parent())
                    .map(|p| p.to_path_buf())
                    .or_else(|| st.default_dir.clone());
                DialogPlan::Open {
                    hwnd: st.hwnd,
                    init_dir,
                }
            }
            PendingDialog::SaveCopy => {
                if let Some(copy_path) = st.saved_copy_path.clone() {
                    if st.original_path.as_ref() != Some(&copy_path) {
                        st.save_flattened_to(&copy_path, false);
                        st.render();
                        return;
                    }
                }
                match st.prepare_save_as_dialog() {
                    Some((hwnd, default_name, init_dir)) => DialogPlan::SaveAs {
                        hwnd,
                        default_name,
                        init_dir,
                    },
                    None => DialogPlan::None,
                }
            }
            PendingDialog::SaveAs => match st.prepare_save_as_dialog() {
                Some((hwnd, default_name, init_dir)) => DialogPlan::SaveAs {
                    hwnd,
                    default_name,
                    init_dir,
                },
                None => DialogPlan::None,
            },
            PendingDialog::OverwriteOriginal => {
                if let Some(orig) = st.original_path.clone() {
                    let fname = orig
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("original image")
                        .to_string();
                    let (w, h) = st.export_dims();
                    let recording = st.clip.is_some();
                    let fname = match (st.pending_crop_dims(), st.export_percent) {
                        (Some(_), _) => format!(
                            "{fname}\nCropped to {w} × {h} px — everything outside the selection is removed."
                        ),
                        _ if recording => format!("{fname}\nWhat you cut out, cropped, or hid is gone for good."),
                        (None, 100) => fname,
                        _ => format!("{fname}\nMade smaller: {w} × {h} px. The full size is lost."),
                    };
                    DialogPlan::ConfirmOverwrite {
                        hwnd: st.hwnd,
                        orig,
                        fname,
                    }
                } else {
                    match st.prepare_save_as_dialog() {
                        Some((hwnd, default_name, init_dir)) => DialogPlan::SaveAs {
                            hwnd,
                            default_name,
                            init_dir,
                        },
                        None => DialogPlan::None,
                    }
                }
            }
        }
    };

    // NOTE: No `&mut EditorState` borrow is live while the Win32 modal dialog pumps messages!
    match plan {
        DialogPlan::None => {}
        DialogPlan::Open { hwnd, init_dir } => {
            if let Some(path) = pick_open_image_dialog(
                Some(hwnd),
                "Open a picture or a recording",
                init_dir.as_deref(),
            ) {
                let st = unsafe { &mut *raw };
                st.load_file_from_path(path);
            }
        }
        DialogPlan::SaveAs {
            hwnd,
            default_name,
            init_dir,
        } => {
            let pick = if unsafe { (*raw).clip.is_some() } { pick_save_recording_dialog } else { pick_save_image_dialog };
            if let Some(chosen) = pick(
                Some(hwnd),
                "Save a copy",
                &default_name,
                init_dir.as_deref(),
            ) {
                let st = unsafe { &mut *raw };
                let is_original = st
                    .original_path
                    .as_ref()
                    .is_some_and(|orig| paths_match_case_insensitive(orig, &chosen));
                st.save_flattened_to(&chosen, is_original);
            }
        }
        DialogPlan::ConfirmOverwrite { hwnd, orig, fname } => {
            let confirmed = confirm_overwrite_original_dialog(Some(hwnd), &fname);
            let st = unsafe { &mut *raw };
            if confirmed {
                st.save_flattened_to(&orig, true);
            } else {
                st.say("The original was not changed");
            }
        }
    }

    let st = unsafe { &mut *raw };
    st.render();
}

/// Launches the standalone sleek native Direct2D Image Editor window.
pub fn run_image_editor(opts: EditorLaunchOptions) -> Result<(), String> {
    let (hwnd, state) = create_editor_state(opts, true)?;
    let raw = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
    }

    let mut msg = MSG::default();
    unsafe {
        loop {
            // While a recording plays, the time between messages belongs to its pictures.
            let mut waiting = true;
            if (*raw).is_playing() {
                waiting = PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool();
                if waiting && msg.message == WM_QUIT {
                    break;
                }
            } else if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                break;
            }
            if waiting {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            } else {
                (&mut *raw).play_and_render();
            }

            // Execute modal file/confirmation dialogs strictly OUTSIDE `editor_wndproc`
            // and with ZERO live `&mut EditorState` reference on the stack.
            let pending = (&mut *raw).pending_dialog.take();
            if let Some(dlg) = pending {
                (&mut *raw).pause();
                execute_pending_dialog_raw(raw, dlg);
            }
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(raw));
    }
    Ok(())
}
