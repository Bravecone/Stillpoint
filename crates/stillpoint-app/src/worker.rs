//! On-demand GPU capture worker process (`stillpoint --worker --pipe <name> --parent-pid <pid>`).
//!
//! Isolates all D3D11/DXGI/Direct2D driver memory inside this disposable worker so
//! the resident tray host stays at ~3-5 MB private RAM when idle.

use std::path::Path;
use std::time::{Duration, Instant};

use stillpoint_capture::{DxgiCaptureEngine, capture_frozen_with_fallback};
use stillpoint_core::{
    CaptureMode, CaptureTarget, DEFAULT_FILENAME_PATTERN, FilenameContext, Rect, WorkerRequest,
    WorkerResponse, format_filename_stem, pattern_uses_process_name, pattern_uses_window_title,
};
use stillpoint_core::protocol::Preview;
use stillpoint_core::recording::{EncoderSupport, RecordingTarget};
use stillpoint_ipc::WorkerPipeClient;
use stillpoint_output::{
    BgraImage, copy_image_to_clipboard, copy_with_png, current_local_timestamp, save_png_pattern_collision_safe,
    write_bytes_atomic_clean,
};
use stillpoint_overlay::{
    CommitAction, OverlayOptions, OverlayOutcome, RecordingBar, flatten_annotations_high_quality,
    run_interactive_overlay,
};
use stillpoint_windows::{
    active_window_target, enumerate_monitors, query_window_naming_metadata, sample_process_metrics,
    snapshot_windows, trim_process_working_set,
};

pub fn run_worker_loop(pipe_name: &str) -> Result<(), String> {
    let mut client = WorkerPipeClient::connect(pipe_name, Duration::from_secs(5))?;
    let mut dxgi: Option<DxgiCaptureEngine> = None;

    while let Some(req) = client.recv_request()? {
        match req {
            WorkerRequest::Ping => {
                if dxgi.is_none() {
                    dxgi = DxgiCaptureEngine::initialize().ok();
                }
                let metrics = sample_process_metrics();
                let adapters = dxgi
                    .as_ref()
                    .map(|e| e.adapters().to_vec())
                    .unwrap_or_default();
                let resp = WorkerResponse::Pong {
                    pid: std::process::id(),
                    dxgi_ready: dxgi.is_some(),
                    private_mb: metrics.private_mb,
                    working_set_mb: metrics.working_set_mb,
                    gdi_objects: metrics.gdi_objects,
                    user_objects: metrics.user_objects,
                    adapters,
                };
                client.send_response(&resp)?;
            }

            WorkerRequest::Capture {
                mode,
                target,
                delay_ms,
                clipboard_enabled,
                auto_save_dir,
                filename_prefix,
                filename_pattern,
                show_magnifier,
                drag_threshold_dip,
                show_shortcut_hints,
                dark_theme,
                default_color_hex,
                default_stroke_size,
                default_stroke_width_px,
                default_font_size_px,
                default_highlight_width_px,
                default_redaction_mode,
                ephemeral_last_capture_path,
                quick_capture_adjustable,
                hide_from_capture,
            } => {
                if delay_ms > 0 {
                    std::thread::sleep(Duration::from_millis(delay_ms as u64));
                }
                let overlay_opts = OverlayOptions {
                    start_in_annotate_mode: mode == CaptureMode::Annotate,
                    quick_capture_adjustable,
                    show_magnifier,
                    drag_threshold_dip,
                    show_shortcut_hints,
                    dark_theme,
                    default_color_hex,
                    default_stroke_size,
                    default_stroke_width_px,
                    default_font_size_px,
                    default_highlight_width_px,
                    default_redaction_mode,
                    recording: None,
                    scrolling: false,
                    preselected: None,
                    hide_from_capture,
                };
                let resp = execute_capture(
                    &mut dxgi,
                    target,
                    clipboard_enabled,
                    auto_save_dir.as_deref(),
                    &filename_prefix,
                    filename_pattern
                        .as_deref()
                        .unwrap_or(DEFAULT_FILENAME_PATTERN),
                    ephemeral_last_capture_path.as_deref(),
                    overlay_opts,
                );
                client.send_response(&resp)?;
                if let Some(ref engine) = dxgi {
                    engine.trim_gpu_memory();
                }
                trim_process_working_set();
            }

            WorkerRequest::CopyImage { path } => {
                let answer = match copy_image(Path::new(&path)) {
                    Ok(()) => WorkerResponse::Copied,
                    Err(message) => WorkerResponse::Error { stage: "copy".into(), message },
                };
                client.send_response(&answer)?;
                trim_process_working_set();
            }

            WorkerRequest::SelectRecording {
                options,
                preselected,
                filename_prefix,
                filename_pattern,
                delay_ms,
                show_magnifier,
                drag_threshold_dip,
                show_shortcut_hints,
                dark_theme,
            } => {
                std::thread::sleep(Duration::from_millis(delay_ms as u64));
                let overlay = OverlayOptions {
                    recording: Some(RecordingBar::new(options, screens_with_encoders())),
                    preselected,
                    show_magnifier,
                    drag_threshold_dip,
                    show_shortcut_hints,
                    dark_theme,
                    ..Default::default()
                };
                let resp = select_recording(&mut dxgi, overlay, &filename_prefix, &filename_pattern)
                    .unwrap_or_else(|message| WorkerResponse::Error { stage: "recording".into(), message });
                client.send_response(&resp)?;
                if let Some(ref engine) = dxgi {
                    engine.trim_gpu_memory();
                }
                trim_process_working_set();
            }

            WorkerRequest::SelectScrolling { delay_ms, show_magnifier, drag_threshold_dip, show_shortcut_hints, dark_theme, hide_from_capture } => {
                std::thread::sleep(Duration::from_millis(delay_ms as u64));
                let overlay = OverlayOptions { scrolling: true, show_magnifier, drag_threshold_dip, show_shortcut_hints, dark_theme, hide_from_capture, ..Default::default() };
                let resp = select_scrolling(&mut dxgi, overlay)
                    .unwrap_or_else(|message| WorkerResponse::Error { stage: "scrolling".into(), message });
                client.send_response(&resp)?;
                if let Some(ref engine) = dxgi {
                    engine.trim_gpu_memory();
                }
                trim_process_working_set();
            }

            WorkerRequest::SelfCheck {
                rect,
                write_clipboard,
                save_dir,
            } => {
                let resp = execute_self_check(
                    &mut dxgi,
                    rect,
                    write_clipboard,
                    save_dir.as_deref(),
                );
                client.send_response(&resp)?;
                if let Some(ref engine) = dxgi {
                    engine.trim_gpu_memory();
                }
            }

            WorkerRequest::Shutdown => {
                if let Some(ref engine) = dxgi {
                    engine.trim_gpu_memory();
                }
                drop(dxgi);
                let _ = client.send_response(&WorkerResponse::Ack);
                break;
            }
        }
    }

    Ok(())
}

/// Every screen with what the graphics card behind it can encode in hardware.
fn screens_with_encoders() -> Vec<(Rect, EncoderSupport)> {
    let mf = stillpoint_record::MediaFoundation::start();
    enumerate_monitors()
        .iter()
        .map(|m| {
            let support = mf.as_ref().ok().and_then(|_| {
                let (monitor, _) = stillpoint_record::monitor_for(m.bounds)?;
                stillpoint_record::encoder_support(monitor).ok()
            });
            (m.bounds, support.unwrap_or_default())
        })
        .collect()
}

fn select_scrolling(dxgi: &mut Option<DxgiCaptureEngine>, overlay: OverlayOptions) -> Result<WorkerResponse, String> {
    let snapshot = snapshot_windows(true);
    let frozen = capture_frozen_with_fallback(dxgi, 200)?;
    let backend = frozen.backend().as_str().to_string();
    let (outcome, setup) = run_interactive_overlay(&frozen, &snapshot, overlay)?;
    let OverlayOutcome::Committed { rect, picked_hwnd, .. } = outcome else {
        return Ok(WorkerResponse::Cancelled { backend, freeze_ms: 0.0, overlay_setup_ms: setup.as_secs_f64() * 1000.0 });
    };
    let window = picked_hwnd.or_else(|| snapshot.best_window_for_rect(rect).map(|w| w.hwnd));
    let window = window.ok_or("Mark an area inside one window.")?;
    Ok(WorkerResponse::ScrollingSelected { window, area: rect })
}

fn select_recording(
    dxgi: &mut Option<DxgiCaptureEngine>,
    overlay: OverlayOptions,
    prefix: &str,
    pattern: &str,
) -> Result<WorkerResponse, String> {
    let snapshot = snapshot_windows(true);
    let frozen = capture_frozen_with_fallback(dxgi, 200)?;
    let backend = frozen.backend().as_str().to_string();
    let bar = overlay.recording.clone();
    let (outcome, setup) = run_interactive_overlay(&frozen, &snapshot, overlay)?;
    let OverlayOutcome::Committed { rect, picked_hwnd, picked_pid, action: CommitAction::Record(options), .. } = outcome else {
        return Ok(WorkerResponse::Cancelled { backend, freeze_ms: 0.0, overlay_setup_ms: setup.as_secs_f64() * 1000.0 });
    };
    let mut bar = bar.ok_or("no recording options")?;
    bar.options = options;
    let output = bar.plan(rect)?.output;
    let (title, process) = (pattern_uses_window_title(pattern), pattern_uses_process_name(pattern));
    // As for screenshots: names are asked for only if the user's pattern contains them.
    let meta = match (picked_hwnd, picked_pid) {
        (Some(h), Some(p)) if title || process => query_window_naming_metadata(h, p, title, process),
        _ => Default::default(),
    };
    let stem = format_filename_stem(pattern, &FilenameContext {
        prefix,
        timestamp: current_local_timestamp(),
        width: output.0,
        height: output.1,
        mode: "recording",
        window_title: meta.window_title.as_deref(),
        process_name: meta.process_name.as_deref(),
        counter: None,
    });
    let target = match picked_hwnd {
        Some(hwnd) => RecordingTarget::Window { hwnd, bounds: rect },
        None => RecordingTarget::Region { bounds: rect },
    };
    Ok(WorkerResponse::RecordingSelected { target, options, stem })
}

#[allow(clippy::too_many_arguments)]
pub fn execute_capture(
    dxgi: &mut Option<DxgiCaptureEngine>,
    target: CaptureTarget,
    clipboard_enabled: bool,
    auto_save_dir: Option<&str>,
    filename_prefix: &str,
    filename_pattern: &str,
    ephemeral_last_capture_path: Option<&str>,
    overlay_opts: OverlayOptions,
) -> WorkerResponse {
    let t_win = Instant::now();
    let snapshot = snapshot_windows(true);
    let window_snap_ms = t_win.elapsed().as_secs_f64() * 1000.0;

    let t_freeze = Instant::now();
    let frozen = match capture_frozen_with_fallback(dxgi, 200) {
        Ok(f) => f,
        Err(e) => {
            return WorkerResponse::Error {
                stage: "freeze".into(),
                message: e,
            };
        }
    };
    let freeze_ms = t_freeze.elapsed().as_secs_f64() * 1000.0;
    let backend_name = frozen.backend().as_str().to_string();

    let (
        selected_rect,
        was_window_pick,
        target_window,
        capture_mode_label,
        annotate_used,
        overlay_setup_ms,
        annotations,
        action,
    ) = match target {
        CaptureTarget::Interactive => {
            match run_interactive_overlay(&frozen, &snapshot, overlay_opts) {
                Ok((OverlayOutcome::Cancelled, setup_d)) => {
                    return WorkerResponse::Cancelled {
                        backend: backend_name,
                        freeze_ms,
                        overlay_setup_ms: setup_d.as_secs_f64() * 1000.0,
                    };
                }
                Ok((
                    OverlayOutcome::Committed {
                        rect,
                        was_window_pick,
                        picked_hwnd,
                        picked_pid,
                        annotate_mode,
                        annotations,
                        action,
                    },
                    setup_d,
                )) => {
                    let target_win = match (picked_hwnd, picked_pid) {
                        (Some(h), Some(p)) => Some((h, p)),
                        _ => snapshot.best_window_for_rect(rect).map(|w| (w.hwnd, w.pid)),
                    };
                    let mode_lbl = if annotate_mode || !annotations.is_empty() {
                        "annotated"
                    } else if was_window_pick {
                        "window"
                    } else {
                        "region"
                    };
                    (
                        rect,
                        was_window_pick,
                        target_win,
                        mode_lbl,
                        annotate_mode,
                        setup_d.as_secs_f64() * 1000.0,
                        annotations,
                        action,
                    )
                }
                Err(e) => {
                    return WorkerResponse::Error {
                        stage: "overlay".into(),
                        message: e,
                    };
                }
            }
        }
        CaptureTarget::ActiveWindow => {
            let (rect, win_pair) = if let Some((b, h, p)) = active_window_target() {
                (b, Some((h, p)))
            } else if let Some(w) = snapshot.windows.first() {
                (w.bounds, Some((w.hwnd, w.pid)))
            } else {
                (frozen.virtual_bounds(), None)
            };
            (
                rect,
                true,
                win_pair,
                "window",
                false,
                0.0,
                stillpoint_annotate::AnnotationDocument::new(),
                CommitAction::DefaultOutput,
            )
        }
        CaptureTarget::PrimaryMonitor => {
            let monitors = enumerate_monitors();
            let rect = monitors
                .iter()
                .find(|m| m.is_primary)
                .or_else(|| monitors.first())
                .map(|m| m.bounds)
                .unwrap_or_else(|| frozen.virtual_bounds());
            (
                rect,
                false,
                None,
                "screen",
                false,
                0.0,
                stillpoint_annotate::AnnotationDocument::new(),
                CommitAction::DefaultOutput,
            )
        }
        CaptureTarget::AllMonitors => (
            frozen.virtual_bounds(),
            false,
            None,
            "screen",
            false,
            0.0,
            stillpoint_annotate::AnnotationDocument::new(),
            CommitAction::DefaultOutput,
        ),
        CaptureTarget::Region(r) => {
            let clamped = r.clamp_to(frozen.virtual_bounds());
            let win_pair = snapshot
                .best_window_for_rect(clamped)
                .map(|w| (w.hwnd, w.pid));
            (
                clamped,
                false,
                win_pair,
                "region",
                false,
                0.0,
                stillpoint_annotate::AnnotationDocument::new(),
                CommitAction::DefaultOutput,
            )
        }
    };

    let t_out = Instant::now();
    let cropped = match frozen.crop_to_bgra(selected_rect) {
        Ok(img) => img,
        Err(e) => {
            return WorkerResponse::Error {
                stage: "crop".into(),
                message: e,
            };
        }
    };

    let annotation_count = annotations.len();

    // If user requested "Open in Image Editor", pass the clean cropped base image +
    // editable annotations JSON via a private short-lived handoff file (deleted right after load).
    if matches!(action, CommitAction::OpenInEditor) {
        let base_png = match cropped.encode_png() {
            Ok(b) => b,
            Err(e) => {
                return WorkerResponse::Error {
                    stage: "encode_png".into(),
                    message: e,
                };
            }
        };
        // Beside the rest of our data, so a portable copy leaves nothing in %TEMP%.
        let handoff_dir = ephemeral_last_capture_path
            .and_then(|p| Path::new(p).parent())
            .map(|cache| cache.join("handoff"))
            .unwrap_or_else(|| std::env::temp_dir().join("stillpoint_editor_handoff"));
        let _ = std::fs::create_dir_all(&handoff_dir);
        let stem = format!(
            "edit_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
        let img_path = handoff_dir.join(format!("{stem}.png"));
        if let Err(e) = std::fs::write(&img_path, &base_png) {
            return WorkerResponse::Error {
                stage: "editor_handoff".into(),
                message: format!("Failed writing editor handoff PNG: {e}"),
            };
        }
        if !annotations.is_empty() {
            if let Ok(json) = serde_json::to_string(annotations.items()) {
                let _ = std::fs::write(img_path.with_extension("json"), json);
            }
        }
        let commit_to_output_ms = t_out.elapsed().as_secs_f64() * 1000.0;
        return WorkerResponse::Captured {
            rect: selected_rect,
            width: cropped.width,
            height: cropped.height,
            backend: backend_name,
            was_window_pick,
            annotate_mode: annotate_used,
            window_snap_ms,
            freeze_ms,
            overlay_setup_ms,
            commit_to_output_ms,
            png_bytes_len: base_png.len(),
            saved_path: None,
            clipboard_ok: false,
            clipboard_error: None,
            save_error: None,
            annotation_count,
            open_editor_path: Some(img_path.display().to_string()),
            last_capture_cache_path: None,
            preview: None,
        };
    }

    // Flatten annotations (zero-cost pass-through when empty; guaranteed irreversible
    // opaque redaction when redaction annotations exist).
    let final_image = if annotations.is_empty() {
        cropped
    } else {
        flatten_annotations_high_quality(&cropped, &annotations)
    };

    let png_bytes = match final_image.encode_png() {
        Ok(b) => b,
        Err(e) => {
            return WorkerResponse::Error {
                stage: "encode_png".into(),
                message: e,
            };
        }
    };

    let mut clipboard_ok = false;
    let mut clipboard_error = None;
    if clipboard_enabled {
        match copy_with_png(&final_image, &png_bytes) {
            Ok(()) => clipboard_ok = true,
            Err(e) => clipboard_error = Some(e),
        }
    }

    let mut saved_path = None;
    let mut save_error = None;
    if let CommitAction::SaveAs(explicit_path) = action {
        match final_image.save_to_file(&explicit_path) {
            Ok(_) => saved_path = Some(explicit_path.display().to_string()),
            Err(e) => save_error = Some(format!("Failed saving {}: {e}", explicit_path.display())),
        }
    } else if let Some(dir) = auto_save_dir {
        if !dir.trim().is_empty() {
            // Privacy guarantee: only query window title / process name if the user's
            // filename pattern explicitly opted into those tokens. Never logged.
            let want_title = pattern_uses_window_title(filename_pattern);
            let want_proc = pattern_uses_process_name(filename_pattern);
            let win_meta = match target_window {
                Some((h, p)) if want_title || want_proc => {
                    query_window_naming_metadata(h, p, want_title, want_proc)
                }
                _ => Default::default(),
            };
            let ctx = FilenameContext {
                prefix: filename_prefix,
                timestamp: current_local_timestamp(),
                width: final_image.width,
                height: final_image.height,
                mode: capture_mode_label,
                window_title: win_meta.window_title.as_deref(),
                process_name: win_meta.process_name.as_deref(),
                counter: None,
            };
            match save_png_pattern_collision_safe(Path::new(dir), filename_pattern, &ctx, &png_bytes)
            {
                Ok(p) => saved_path = Some(p.display().to_string()),
                Err(e) => save_error = Some(e),
            }
        }
    }

    // If auto-save was not enabled (no durable file saved), persist a single private
    // ephemeral cache file atomically (zero trailing bytes) so "Edit Last Capture" works.
    let mut last_capture_cache_path = None;
    if saved_path.is_none() {
        if let Some(cache_p) = ephemeral_last_capture_path {
            let cp = Path::new(cache_p);
            if write_bytes_atomic_clean(cp, &png_bytes).is_ok() {
                last_capture_cache_path = Some(cache_p.to_string());
            }
        }
    }

    let commit_to_output_ms = t_out.elapsed().as_secs_f64() * 1000.0;

    WorkerResponse::Captured {
        rect: selected_rect,
        width: final_image.width,
        height: final_image.height,
        backend: backend_name,
        was_window_pick,
        annotate_mode: annotate_used,
        window_snap_ms,
        freeze_ms,
        overlay_setup_ms,
        commit_to_output_ms,
        png_bytes_len: png_bytes.len(),
        saved_path,
        clipboard_ok,
        clipboard_error,
        save_error,
        annotation_count,
        open_editor_path: None,
        last_capture_cache_path,
        // From the finished picture, so that nothing hidden in it shows here.
        preview: small_picture(&final_image),
    }
}

fn small_picture(image: &BgraImage) -> Option<Preview> {
    Preview::build(image.width, image.height, |x, y| {
        let at = ((y as usize) * image.width as usize + x as usize) * 4;
        [image.bgra[at], image.bgra[at + 1], image.bgra[at + 2]]
    })
}

fn copy_image(path: &Path) -> Result<(), String> {
    copy_image_to_clipboard(&BgraImage::load_from_file(path)?)
}

fn execute_self_check(
    dxgi: &mut Option<DxgiCaptureEngine>,
    rect: Rect,
    write_clipboard: bool,
    save_dir: Option<&str>,
) -> WorkerResponse {
    execute_capture(
        dxgi,
        CaptureTarget::Region(rect),
        write_clipboard,
        save_dir,
        "Stillpoint_SelfCheck",
        DEFAULT_FILENAME_PATTERN,
        None,
        OverlayOptions::default(),
    )
}
