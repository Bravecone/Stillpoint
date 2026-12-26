//! Stillpoint — Capture-first Windows screenshot utility.
//!
//! Default (no args): launches the lightweight resident system-tray host (~3-5 MB idle).
//! Internal `--worker`: runs the on-demand, Job-Object-owned GPU capture worker.
//! Direct CLI actions: `--capture`, `--annotate`, `--editor`, `--settings`, `--verify-e2e`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod boundary;
mod icon;
mod lifecycle;
mod recorder;
mod recorder_host;
mod recorder_ui;
mod scroll_drive;
mod scroller;
mod scroller_ui;
mod setup;
mod toast;
mod tray;
mod tray_menu;
mod canvas;
mod verify;
mod worker;

use std::path::PathBuf;

use stillpoint_annotate::{AnnotationDocument, AnnotationItem};
use stillpoint_capture::DxgiCaptureEngine;
use stillpoint_core::{
    AppConfig, CaptureTarget, QuickCaptureBehavior, ThemePreference, WorkerResponse, version,
};
use stillpoint_output::BgraImage;
use stillpoint_overlay::{EditorLaunchOptions, OverlayOptions, run_image_editor};
use stillpoint_windows::enable_per_monitor_v2_dpi;
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;

fn attach_parent_console_if_cli() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn print_usage() {
    println!(
        "Stillpoint v{} (PE {}) — Windows Screenshot Utility",
        version::DISPLAY_VERSION,
        version::PE_VERSION
    );
    println!("Usage:");
    println!("  stillpoint [--portable]                     Start lightweight system-tray host (~3-5 MB idle)");
    println!("  stillpoint --version | -V                   Print build version, PE version, and revision");
    println!("  stillpoint --capture [--annotate] [--save-dir <DIR>] [--magnifier]");
    println!("                                               Run a direct interactive capture");
    println!("  stillpoint --capture-active-window [--save-dir <DIR>]");
    println!("                                               Capture current foreground window immediately");
    println!("  stillpoint --editor [--file <IMAGE>]        Open the native Direct2D Image Editor");
    println!("  stillpoint --settings [--portable]          Open the on-demand Settings UI");
    println!("  stillpoint --health [FILE]                  Report whether the tray host is visible and responding (JSON)");
    println!("  stillpoint --quit                           Gracefully exit a running tray host");
    println!("  stillpoint --install [--shortcuts on|off] [--startup on|off]");
    println!("                                               Install this copy for the current user, or update the installation");
    println!("  stillpoint --rollback [--quiet]             Go back to the version before the installed one");
    println!("  stillpoint --uninstall [--quiet]            Remove the installation; captures and settings stay");
    println!("  stillpoint --restart                        Restart the tray host");
    println!("  stillpoint --history                        Show the last starts and why Stillpoint ended");
    println!("  stillpoint --verify-e2e [N] [--test-clipboard]");
    println!("                                               Run full E2E, editor, toast & worker verification");
}

fn resolve_theme_override(pref: ThemePreference) -> Option<bool> {
    match pref {
        ThemePreference::System => None,
        ThemePreference::Dark => Some(true),
        ThemePreference::Light => Some(false),
    }
}

fn main() {
    enable_per_monitor_v2_dpi();

    let args: Vec<String> = std::env::args().skip(1).collect();

    // Internal on-demand worker mode (no console attachment!)
    if args.iter().any(|a| a == "--worker") {
        let pipe = args
            .windows(2)
            .find(|w| w[0] == "--pipe")
            .map(|w| w[1].clone());
        if let Some(pipe_name) = pipe {
            if let Err(e) = worker::run_worker_loop(&pipe_name) {
                eprintln!("Worker error: {e}");
                std::process::exit(1);
            }
            return;
        }
        std::process::exit(2);
    }

    // One screen recording, controlled by the tray host through standard input and output.
    if args.iter().any(|a| a == "--scroller") {
        std::process::exit(scroller::run());
    }

    if args.iter().any(|a| a == "--recorder") {
        std::process::exit(recorder::run());
    }

    let portable = args.iter().any(|a| a == "--portable");
    let is_tray_launch = args.is_empty() || (args.len() == 1 && portable);

    if is_tray_launch {
        let run = std::panic::catch_unwind(|| tray::run_tray_host(portable)).unwrap_or_else(|error| {
            lifecycle::finish("internal_error");
            std::panic::resume_unwind(error)
        });
        if let Err(e) = run {
            attach_parent_console_if_cli();
            eprintln!("Stillpoint tray error: {e}");
            std::process::exit(e.exit_code());
        }
        return;
    }

    // Health of the running tray host as seen from this desktop (no console flash)
    if let Some(pos) = args.iter().position(|a| a == "--health") {
        let (report, healthy) = tray::health_report();
        match args.get(pos + 1) {
            Some(out) => {
                // Rename into place so a waiting script never reads half a file.
                let tmp = format!("{out}.tmp");
                let written = std::fs::write(&tmp, report.to_string())
                    .and_then(|()| std::fs::rename(&tmp, out));
                if written.is_err() {
                    std::process::exit(2);
                }
            }
            None => {
                attach_parent_console_if_cli();
                println!("{report}");
            }
        }
        std::process::exit(if healthy { 0 } else { 1 });
    }

    // Graceful shutdown of an existing tray host (no console flash)
    if args.iter().any(|a| a == "--quit" || a == "--shutdown") {
        let reason = args.windows(2).find(|w| w[0] == "--reason").map(|w| w[1].as_str());
        let _ = tray::request_tray_shutdown(reason);
        return;
    }

    // Installing, going back, removing, restarting
    if let Some(code) = setup::run(&args, portable) {
        std::process::exit(code);
    }

    // When the tray host started and why it ended
    if args.iter().any(|a| a == "--history") {
        attach_parent_console_if_cli();
        if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)) {
            let config = AppConfig::resolve_path(&dir, portable);
            print!("{}", lifecycle::describe(config.parent().unwrap_or(&dir)));
        }
        return;
    }

    // Standalone sleek Image Editor window (no console flash!)
    if args.iter().any(|a| a == "--editor") {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        let cfg_path = args
            .windows(2)
            .find(|w| w[0] == "--config")
            .map(|w| PathBuf::from(&w[1]))
            .unwrap_or_else(|| AppConfig::resolve_path(&exe_dir, portable));
        let (cfg, _) = AppConfig::load_or_default(&cfg_path);

        let file_arg = args
            .windows(2)
            .find(|w| w[0] == "--file")
            .map(|w| PathBuf::from(&w[1]));
        let delete_after_load = args.iter().any(|a| a == "--delete-after-load");
        let is_ephemeral = delete_after_load || args.iter().any(|a| a == "--ephemeral");

        let mut initial_image = None;
        let mut initial_annotations = None;
        let mut source_path = if is_ephemeral { None } else { file_arg.clone() };

        if let Some(ref p) = file_arg {
            if let Ok(img) = BgraImage::load_from_file(p) {
                initial_image = Some(img);
            } else if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")) {
                source_path = None;
            }
            let ann_path = p.with_extension("json");
            if delete_after_load {
                if let Ok(raw_json) = std::fs::read_to_string(&ann_path) {
                    if let Ok(items) = serde_json::from_str::<Vec<AnnotationItem>>(&raw_json) {
                        let mut doc = AnnotationDocument::new();
                        for it in items {
                            doc.add_item(it.color, it.stroke_width, it.shape);
                        }
                        doc.select(None);
                        initial_annotations = Some(doc);
                    }
                }
                let _ = std::fs::remove_file(p);
                let _ = std::fs::remove_file(&ann_path);
            }
        }

        let app_icon = icon::create_tray_icon().ok();
        let default_dir = Some(cfg.effective_capture_dir(&cfg_path));
        let opts = EditorLaunchOptions {
            initial_image,
            initial_annotations,
            source_path,
            default_dir,
            filename_prefix: cfg.filename_prefix,
            filename_pattern: Some(cfg.filename_pattern),
            dark_theme: resolve_theme_override(cfg.theme),
            show_shortcut_hints: cfg.show_shortcut_hints,
            default_color_hex: Some(cfg.default_annotation_color),
            default_stroke_size: Some(cfg.default_stroke_size),
            default_stroke_width_px: Some(cfg.default_stroke_width_px),
            default_font_size_px: Some(cfg.default_font_size_px),
            default_highlight_width_px: Some(cfg.default_highlight_width_px),
            default_redaction_mode: Some(cfg.default_redaction_mode),
            window_icon: app_icon.map(|h| h.0 as isize),
        };
        let res = run_image_editor(opts);
        if let Some(h) = app_icon {
            unsafe {
                let _ = DestroyIcon(h);
            }
        }
        if let Err(e) = res {
            attach_parent_console_if_cli();
            eprintln!("Stillpoint Editor error: {e}");
            std::process::exit(1);
        }
        return;
    }

    // On-demand Slint Settings UI launcher
    if args.iter().any(|a| a == "--settings") {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        let cfg_path = AppConfig::resolve_path(&exe_dir, portable);
        let settings_exe = exe_dir.join("stillpoint-settings.exe");
        if settings_exe.exists() {
            let _ = std::process::Command::new(&settings_exe)
                .arg("--config")
                .arg(&cfg_path)
                .spawn();
        } else {
            attach_parent_console_if_cli();
            eprintln!(
                "Could not locate sibling '{}' next to stillpoint.exe",
                settings_exe.display()
            );
            std::process::exit(1);
        }
        return;
    }

    attach_parent_console_if_cli();

    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{}", version::cli_version_line("stillpoint"));
        return;
    }

    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_usage();
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--verify-e2e") {
        let iters = args
            .get(pos + 1)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(25);
        let test_cb = args.iter().any(|a| a == "--test-clipboard");
        if let Err(e) = verify::run_e2e_verification(iters, test_cb) {
            eprintln!("VERIFICATION FAILED: {e}");
            std::process::exit(1);
        }
        return;
    }

    let annotate = args.iter().any(|a| a == "--annotate");
    let show_mag = args.iter().any(|a| a == "--magnifier");
    let save_dir = args
        .windows(2)
        .find(|w| w[0] == "--save-dir")
        .map(|w| PathBuf::from(&w[1]).display().to_string());

    if args.iter().any(|a| a == "--capture" || a == "--capture-active-window") {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        let cfg_path = AppConfig::resolve_path(&exe_dir, portable);
        let (cfg, _) = AppConfig::load_or_default(&cfg_path);

        let target = if args.iter().any(|a| a == "--capture-active-window") {
            CaptureTarget::ActiveWindow
        } else {
            CaptureTarget::Interactive
        };
        let overlay_opts = OverlayOptions {
            start_in_annotate_mode: annotate,
            quick_capture_adjustable: cfg.quick_capture_behavior == QuickCaptureBehavior::Adjustable,
            show_magnifier: show_mag || cfg.show_magnifier_by_default,
            drag_threshold_dip: cfg.drag_threshold_dip,
            show_shortcut_hints: cfg.show_shortcut_hints,
            dark_theme: resolve_theme_override(cfg.theme),
            default_color_hex: Some(cfg.default_annotation_color.clone()),
            default_stroke_size: Some(cfg.default_stroke_size.clone()),
            default_stroke_width_px: Some(cfg.default_stroke_width_px),
            default_font_size_px: Some(cfg.default_font_size_px),
            default_highlight_width_px: Some(cfg.default_highlight_width_px),
            default_redaction_mode: Some(cfg.default_redaction_mode.clone()),
            ..Default::default()
        };

        let mut dxgi = DxgiCaptureEngine::initialize().ok();
        let resp = worker::execute_capture(
            &mut dxgi,
            target,
            true,
            save_dir.as_deref(),
            &cfg.filename_prefix,
            &cfg.filename_pattern,
            None,
            overlay_opts,
        );
        match resp {
            WorkerResponse::Captured {
                width,
                height,
                backend,
                window_snap_ms,
                freeze_ms,
                overlay_setup_ms,
                commit_to_output_ms,
                png_bytes_len,
                saved_path,
                clipboard_ok,
                clipboard_error,
                save_error,
                annotation_count,
                open_editor_path,
                ..
            } => {
                if let Some(editor_file) = open_editor_path {
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = std::process::Command::new(exe)
                            .arg("--editor")
                            .arg("--file")
                            .arg(&editor_file)
                            .arg("--delete-after-load")
                            .spawn();
                    }
                    println!("Opened {width}x{height} capture in Stillpoint Image Editor.");
                    return;
                }
                println!(
                    "Captured {width}x{height} via {backend} ({annotation_count} annotations) | trigger-to-overlay={:.1}ms (win={window_snap_ms:.1}ms, freeze={freeze_ms:.1}ms, d2d={overlay_setup_ms:.1}ms) | commit-to-output={commit_to_output_ms:.1}ms ({:.1} KB PNG) | clipboard_ok={clipboard_ok}",
                    window_snap_ms + freeze_ms + overlay_setup_ms,
                    png_bytes_len as f64 / 1024.0
                );
                if let Some(p) = saved_path {
                    println!("Saved: {p}");
                }
                if let Some(e) = clipboard_error {
                    eprintln!("Clipboard warning: {e}");
                }
                if let Some(e) = save_error {
                    eprintln!("Save warning: {e}");
                }
            }
            WorkerResponse::Cancelled {
                backend,
                freeze_ms,
                overlay_setup_ms,
            } => {
                println!(
                    "Cancelled (backend={backend}, freeze={freeze_ms:.1}ms, d2d={overlay_setup_ms:.1}ms)."
                );
            }
            WorkerResponse::Error { stage, message } => {
                eprintln!("Capture error ({stage}): {message}");
                std::process::exit(1);
            }
            _ => {}
        }
        return;
    }

    print_usage();
}
