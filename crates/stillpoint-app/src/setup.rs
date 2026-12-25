//! `--install`, `--rollback`, `--uninstall`, and `--restart`: the installation from inside the
//! program. The work is in `stillpoint-setup`; here are the running copies and the messages.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use stillpoint_core::AppConfig;
use stillpoint_setup::{self as setup, Choices, Failure, Paths, Programs, Situation};
use stillpoint_windows::{ask_to_close, current_desktop_name, hidden_desktop_test, is_process_alive, is_user_desktop, process_path, processes_in};
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_YESNO, MESSAGEBOX_STYLE, MessageBoxW,
};
use windows::core::HSTRING;

use crate::tray;

/// The running copies on this desktop. In a test only those below its own folder count, so that a
/// test can never stop the Stillpoint that somebody uses.
struct Running<'a> {
    paths: &'a Paths,
    root: Option<PathBuf>,
    /// Ends Settings and refuses while an editor is open, saved or not: their files are to go.
    removing: bool,
    stopped: Option<PathBuf>,
}

impl<'a> Running<'a> {
    fn new(paths: &'a Paths, removing: bool) -> Self {
        let root = paths.isolated.then(|| std::env::var_os(setup::ISOLATED_ENV).map(PathBuf::from)).flatten();
        Self { paths, root, removing, stopped: None }
    }

    fn counts(&self, pid: u32) -> Option<PathBuf> {
        let path = process_path(pid)?;
        let inside = |dir: &Path| path.to_string_lossy().to_lowercase().starts_with(&(dir.to_string_lossy().to_lowercase() + "\\"));
        let ok = self.root.as_deref().is_none_or(inside) && (!self.removing || inside(&self.paths.install_dir));
        ok.then_some(path)
    }

    /// Processes of the installation other than this one.
    fn others(&self) -> Vec<u32> {
        processes_in(&self.paths.install_dir).into_iter().map(|(pid, _)| pid).filter(|pid| *pid != std::process::id()).collect()
    }

    fn spawn(&self, app: &Path) -> Result<u32, String> {
        if self.paths.isolated && hidden_desktop_test().is_none() {
            return Ok(0); // a test without a desktop of its own starts nothing
        }
        let mut cmd = std::process::Command::new(app);
        if let Some(dir) = app.parent() {
            cmd.current_dir(dir);
        }
        cmd.spawn().map(|c| c.id()).map_err(|e| e.to_string())
    }
}

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if done() {
            return true;
        }
        if start.elapsed() > limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl Programs for Running<'_> {
    fn busy(&mut self) -> Option<String> {
        let editors: Vec<_> = stillpoint_overlay::open_editors().into_iter().filter(|e| self.counts(e.pid).is_some()).collect();
        if editors.iter().any(|e| e.unsaved) {
            return Some("An editor has unsaved edits. Save them or close it, then try again.".into());
        }
        if self.removing && !editors.is_empty() {
            return Some("An editor is open. Close it, then try again.".into());
        }
        let tray = tray::running_tray().and_then(|pid| self.counts(pid));
        let capturing = stillpoint_overlay::capture_in_progress() || crate::recorder_ui::recording_in_progress();
        (tray.is_some() && capturing).then(|| "A capture or recording is in progress. Finish it, then try again.".into())
    }

    fn stop(&mut self, reason: &str) -> Result<(), String> {
        if let Some(pid) = tray::running_tray() {
            if let Some(path) = self.counts(pid) {
                self.stopped = Some(path);
                tray::request_tray_shutdown(Some(reason));
                if !wait_until(Duration::from_secs(10), || !is_process_alive(pid)) {
                    self.stopped = None; // still there
                    return Err("The running Stillpoint did not close. Choose Exit in its tray menu, then try again.".into());
                }
            }
        }
        if self.removing {
            self.others().into_iter().for_each(ask_to_close);
            if !wait_until(Duration::from_secs(8), || self.others().is_empty()) {
                return Err("Stillpoint is still in use. Close Settings and the editor, then try again.".into());
            }
        }
        Ok(())
    }

    fn resume(&mut self) {
        if let Some(path) = self.stopped.take() {
            let _ = self.spawn(&path);
        }
    }

    fn start(&mut self, app: &Path) -> Result<(), String> {
        let pid = self.spawn(app)?;
        if pid == 0 {
            return Ok(());
        }
        let on_user_desktop = current_desktop_name().is_some_and(|d| is_user_desktop(&d));
        let good = wait_until(Duration::from_secs(12), || {
            let (report, healthy) = tray::health_report();
            report["tray_pid"] == pid && report["responsive"] == true && (healthy || !on_user_desktop)
        });
        if good { Ok(()) } else { Err("Stillpoint was started, but its icon did not appear. Start it from the Start menu.".into()) }
    }
}

/// The children of this process must not hold the pipe on which Settings waits for the result.
fn keep_output_private() {
    use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
    use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            if let Ok(h) = GetStdHandle(which) {
                let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            }
        }
    }
}

fn message(text: &str, style: MESSAGEBOX_STYLE) -> bool {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("Stillpoint"), style | MB_SETFOREGROUND) == IDYES }
}

/// Runs one of the commands and returns its exit code: 0 done, 1 nothing changed, 3 incomplete,
/// 4 done but not started, 5 not now. They are the codes of the scripts.
pub fn run(args: &[String], portable: bool) -> Option<i32> {
    let has = |name: &str| args.iter().any(|a| a == name);
    let command = ["--install", "--rollback", "--uninstall", "--restart"].into_iter().find(|c| has(c))?;
    keep_output_private();
    let quiet = has("--quiet");
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from));
    let (exe_dir, paths) = match (exe_dir, Paths::current()) {
        (Some(dir), Ok(paths)) => (dir, paths),
        (_, paths) => {
            let why = paths.err().unwrap_or("The folder of the program is not known.".into());
            return Some(if quiet { 1 } else { message(&why, MB_OK | MB_ICONWARNING); 1 });
        }
    };
    Some(match command {
        "--install" => install(args, &exe_dir, &paths, portable),
        "--rollback" => rollback(&paths, quiet),
        "--uninstall" => uninstall(&paths, quiet),
        _ => restart(&exe_dir, &paths),
    })
}

/// Answers with one line of JSON, for Settings.
fn install(args: &[String], exe_dir: &Path, paths: &Paths, portable: bool) -> i32 {
    let switch = |name: &str| args.windows(2).find(|w| w[0] == name).map(|w| w[1] == "on");
    let now = setup::situation(paths, exe_dir);
    let (shortcuts, startup) = match &now {
        Situation::Download { shortcuts, startup, .. } => (*shortcuts, *startup),
        _ => (true, false),
    };
    let choices = Choices { shortcuts: switch("--shortcuts").unwrap_or(shortcuts), startup: switch("--startup").unwrap_or(startup) };
    let config = AppConfig::resolve_path(exe_dir, portable);
    let result = setup::install(paths, exe_dir, config.parent(), choices, &mut Running::new(paths, false));
    let (code, answer) = match result {
        Ok(done) => (
            if done.not_started.is_some() { 4 } else { 0 },
            serde_json::json!({
                "version": done.version, "message": done.not_started.unwrap_or_default(), "folder": paths.install_dir.display().to_string(),
                "settings": done.copied.settings, "files": done.copied.files, "kept_apart": done.copied.kept_apart,
            }),
        ),
        Err(e) => (e.code(), serde_json::json!({ "message": e.message() })),
    };
    crate::attach_parent_console_if_cli();
    println!("{answer}");
    code
}

fn report(failure: &Failure, quiet: bool) -> i32 {
    if quiet {
        crate::attach_parent_console_if_cli();
        println!("{}", failure.message());
    } else {
        message(failure.message(), MB_OK | MB_ICONWARNING);
    }
    failure.code()
}

fn rollback(paths: &Paths, quiet: bool) -> i32 {
    let Situation::Installed { version, previous, .. } = setup::situation(paths, &paths.install_dir) else { return 1 };
    let Some(previous) = previous else {
        return report(&Failure::NotDone("There is no earlier version to go back to.".into()), quiet);
    };
    let ask = format!("Go back from Stillpoint {version} to {previous}?\n\nSettings, captures, and recordings stay. An open Settings window closes; save your changes there first.");
    if !quiet && !message(&ask, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) {
        return 1;
    }
    let mut programs = Running::new(paths, false);
    if let Some(why) = programs.busy() {
        return report(&Failure::Busy(why), quiet);
    }
    let settings = processes_in(&paths.install_dir).into_iter().filter(|(_, p)| p.ends_with(setup::SETTINGS));
    settings.for_each(|(pid, _)| ask_to_close(pid));
    match setup::rollback(paths, &mut programs) {
        Err(e) => report(&e, quiet),
        Ok(done) => {
            let text = done.not_started.clone().unwrap_or(format!("Stillpoint {} is installed and running.", done.version));
            if !quiet {
                message(&text, MB_OK | MB_ICONINFORMATION);
            }
            if done.not_started.is_some() { 4 } else { 0 }
        }
    }
}

fn uninstall(paths: &Paths, quiet: bool) -> i32 {
    if let Some(why) = setup::cannot_remove(paths) {
        return report(&Failure::NotDone(why), quiet);
    }
    let ask = "Remove Stillpoint from this computer?\n\nThe program, its earlier versions, and its shortcuts are removed. Captures, recordings, and settings stay.";
    if !quiet && !message(ask, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) {
        return 1;
    }
    // A program whose working folder is the installation would keep that folder from going.
    let _ = std::env::set_current_dir(std::env::temp_dir());
    match setup::uninstall(paths, &mut Running::new(paths, true)) {
        Err(e) => report(&e, quiet),
        Ok(left) => {
            if !quiet {
                removed(paths, &left);
            }
            0
        }
    }
}

fn removed(paths: &Paths, left: &[PathBuf]) {
    let mut text = String::from("Stillpoint was removed.");
    if !left.is_empty() {
        text += &format!("\n\nThese files are not part of it and stay:\n{}", left.iter().take(8).map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n"));
    }
    if !paths.data_dir.join("config.toml").exists() {
        message(&text, MB_OK | MB_ICONINFORMATION);
        return;
    }
    text += &format!("\n\nCaptures, recordings, and settings are still in\n{}\n\nDelete the settings too? Captures and recordings stay in any case.", paths.data_dir.display());
    if message(&text, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) {
        if let Err(e) = setup::forget_settings(paths) {
            message(&format!("The settings could not be deleted: {e}"), MB_OK | MB_ICONWARNING);
        }
    }
}

fn restart(exe_dir: &Path, paths: &Paths) -> i32 {
    let mut programs = Running::new(paths, false);
    if let Some(why) = programs.busy() {
        return report(&Failure::Busy(why), false);
    }
    if let Err(e) = programs.stop("restart") {
        return report(&Failure::NotDone(e), false);
    }
    match programs.start(&exe_dir.join(setup::APP)) {
        Ok(()) => 0,
        Err(e) => {
            message(&e, MB_OK | MB_ICONWARNING);
            4
        }
    }
}
