//! "Install on this computer" for an unpacked download, and "Go back" and "Remove" for the
//! installed copy. `stillpoint.exe` does the work; this window only asks and shows the result.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use slint::ComponentHandle;
use stillpoint_setup::{APP, Offer, Paths, SETTINGS, Situation, cannot_remove, situation};

use crate::SettingsWindow;

pub fn connect(ui: &SettingsWindow) {
    let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)) else { return };
    let Ok(paths) = Paths::current() else { return };
    show(ui, &paths, &dir);

    let (weak, app) = (ui.as_weak(), dir.join(APP));
    ui.on_setup_install(move || {
        let Some(w) = weak.upgrade() else { return };
        w.set_setup_busy(true);
        w.set_setup_result("".into());
        let (shortcuts, startup) = (w.get_setup_shortcuts(), w.get_setup_startup());
        let (weak, app) = (weak.clone(), app.clone());
        // Not in this thread: the window has to stay usable while captures are copied.
        std::thread::spawn(move || {
            let (done, text) = install(&app, shortcuts, startup);
            let _ = weak.upgrade_in_event_loop(move |w| {
                w.set_setup_busy(false);
                w.set_setup_done(done);
                w.set_setup_result(text.into());
            });
        });
    });

    let (weak, installed) = (ui.as_weak(), paths.install_dir.join(SETTINGS));
    ui.on_setup_open_installed(move || {
        // Only one Settings window exists at a time, so this one goes first.
        let Some(w) = weak.upgrade() else { return };
        let _ = w.hide();
        OPEN_NEXT.set(Some(installed.clone()));
    });
    for (go_back, argument) in [(true, "--rollback"), (false, "--uninstall")] {
        let app = dir.join(APP);
        let start = move || {
            let _ = Command::new(&app).arg(argument).spawn(); // asks and reports by itself
        };
        if go_back { ui.on_setup_go_back(start) } else { ui.on_setup_remove(start) }
    }
}

thread_local! {
    static OPEN_NEXT: std::cell::Cell<Option<PathBuf>> = const { std::cell::Cell::new(None) };
}

/// The installed Settings, once this window has given up its place.
pub fn open_next() {
    if let Some(next) = OPEN_NEXT.take() {
        let _ = Command::new(next).spawn();
    }
}

fn show(ui: &SettingsWindow, paths: &Paths, dir: &Path) {
    match situation(paths, dir) {
        Situation::Other => {}
        Situation::Installed { version, previous, .. } => {
            ui.set_setup_kind(2);
            ui.set_setup_title("This installation".into());
            let mut note = format!("Stillpoint {version} in {}.", dir.display());
            match cannot_remove(paths) {
                Some(why) => {
                    note += &format!(" {why}");
                    ui.set_setup_can_remove(false);
                }
                None => note += " Going back and removing leave captures, recordings, and settings alone.",
            }
            ui.set_setup_note(note.into());
            ui.set_setup_previous(previous.map(short).unwrap_or_default().into());
        }
        Situation::Download { offer, shortcuts, startup, data_there } => {
            ui.set_setup_kind(1);
            ui.set_setup_shortcuts(shortcuts);
            ui.set_setup_startup(startup);
            let data = if data_there { "The settings and captures that are already installed stay; those of this copy are not taken over." } else { "Settings and captures of this copy are copied along; the originals stay here." };
            let (title, note, button) = match offer {
                Offer::Install => ("Install on this computer", format!("For your user account, in {}. No administrator rights needed. {data}", paths.install_dir.display()), "Install"),
                Offer::Update { from } => ("Update the installed Stillpoint", format!("{} is installed. It is saved first, so that you can go back. {data}", short(from)), "Update"),
                Offer::Repair => ("Stillpoint is installed", "This version is installed on this computer already. Installing it again repairs it.".into(), "Install again"),
                Offer::No(why) => ("Install on this computer", why, ""),
            };
            ui.set_setup_title(title.into());
            ui.set_setup_note(note.into());
            ui.set_setup_button(button.into());
        }
    }
}

/// `0.11.0+git.1234567` as people say it.
fn short(version: String) -> String {
    version.split('+').next().unwrap_or(&version).to_string()
}

fn install(app: &Path, shortcuts: bool, startup: bool) -> (bool, String) {
    let on = |b: bool| if b { "on" } else { "off" };
    let run = || -> std::io::Result<(i32, String)> {
        let mut child = Command::new(app)
            .args(["--install", "--shortcuts", on(shortcuts), "--startup", on(startup)])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        // One line, not until the end: programs started by it could hold the pipe open.
        let mut line = String::new();
        if let Some(out) = child.stdout.take() {
            std::io::BufReader::new(out).read_line(&mut line)?;
        }
        Ok((child.wait()?.code().unwrap_or(1), line))
    };
    match run() {
        Err(e) => (false, format!("stillpoint.exe could not be started: {e}")),
        Ok((code, line)) => tell(code, &serde_json::from_str(&line).unwrap_or_default()),
    }
}

fn tell(code: i32, answer: &serde_json::Value) -> (bool, String) {
    let message = answer["message"].as_str().unwrap_or_default();
    if !matches!(code, 0 | 4) {
        return (false, if message.is_empty() { format!("The installation ended without a result (code {code}).") } else { message.into() });
    }
    let version = short(answer["version"].as_str().unwrap_or_default().into());
    let mut text = if code == 0 { format!("Stillpoint {version} is installed and running.") } else { format!("Stillpoint {version} is installed. {message}") };
    let (files, apart) = (answer["files"].as_u64().unwrap_or(0), answer["kept_apart"].as_u64().unwrap_or(0));
    match (answer["settings"] == true, files) {
        (true, 0) => text += " Your settings were copied.",
        (true, n) => text += &format!(" Your settings and {n} captured files were copied."),
        (false, 0) => {}
        (false, n) => text += &format!(" {n} captured files were copied."),
    }
    if apart > 0 {
        text += &format!(" {apart} files stay only in this folder, because others with the same names are there already.");
    }
    (true, text + " This window still belongs to the unpacked copy.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_result_is_told_in_words() {
        let ok = json!({ "version": "0.11.0+git.x", "message": "", "settings": true, "files": 2, "kept_apart": 1 });
        let (done, text) = tell(0, &ok);
        assert!(done && text.contains("0.11.0 is installed and running") && text.contains("2 captured files") && text.contains("1 files stay"));
        assert!(!text.contains("git"));
        assert_eq!(tell(5, &json!({ "message": "An editor has unsaved edits." })), (false, "An editor has unsaved edits.".into()));
        assert!(!tell(1, &serde_json::Value::Null).0);
        let (done, text) = tell(4, &json!({ "version": "0.11.0", "message": "No icon." }));
        assert!(done && text.contains("No icon."));
    }
}
