//! Every test has a folder and a registry key of its own, and stand-ins for the programs.

use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

struct Case {
    root: PathBuf,
    paths: Paths,
}

impl Case {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!("stillpoint-setup-{}-{}-{name}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let paths = Paths::isolated(&root).unwrap();
        Self { root, paths }
    }

    /// An unpacked download with settings and two captures.
    fn download(&self, version: &str) -> PathBuf {
        let dir = self.root.join(format!("download-{version}"));
        let write = |name: &str, text: &str| {
            let at = dir.join(name);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, text).unwrap();
        };
        write(APP, &format!("Stillpoint Screenshot Utility|{version}+git.x|{version}.7|app"));
        write(SETTINGS, &format!("Stillpoint Settings|{version}+git.x|{version}.7|settings"));
        for n in ["README.txt", "config.example.toml", "THIRD-PARTY-NOTICES.txt", "LICENSE.txt", "portable.txt"] {
            write(n, &format!("{n} of {version}"));
        }
        let files: Vec<Value> = [APP, SETTINGS, "README.txt", "config.example.toml", "THIRD-PARTY-NOTICES.txt", "LICENSE.txt", "portable.txt"]
            .iter()
            .map(|n| Record::of(&dir, n).unwrap().json())
            .collect();
        write_json(&dir.join("release-manifest.json"), &json!({ "files": files })).unwrap();
        write("data\\config.toml", "clipboard_enabled = false\n");
        write("data\\captures\\one.png", "one");
        write("data\\captures\\sub\\two.mp4", "two");
        write("data\\runtime_status.json", "{}");
        write("data\\cache\\last_capture.png", "private");
        dir
    }

    fn install(&self, version: &str, programs: &mut Fake) -> Result<Done, Failure> {
        let dir = self.download(version);
        install(&self.paths, &dir, Some(&dir.join("data")), ON, programs)
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.root.join("Local").join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn in_order(&self) {
        let now = installed(&self.paths);
        assert_eq!((now.health, now.problems.len()), (Health::Verified, 0), "{:?}", now.problems);
        assert!(!self.paths.journal().exists());
        let odd: Vec<_> = fs::read_dir(&self.paths.install_dir).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == "old" || e == "new")).collect();
        assert!(odd.is_empty(), "{odd:?}");
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
        let _ = sys::delete_key(self.paths.run_key.trim_end_matches("\\Run"));
    }
}

const ON: Choices = Choices { shortcuts: true, startup: true };

#[derive(Default)]
struct Fake {
    busy: Option<String>,
    stop_fails: bool,
    calls: Vec<String>,
}

impl Programs for Fake {
    fn busy(&mut self) -> Option<String> {
        self.busy.clone()
    }
    fn stop(&mut self, reason: &str) -> Result<(), String> {
        self.calls.push(format!("stop {reason}"));
        if self.stop_fails { Err("still running".into()) } else { Ok(()) }
    }
    fn resume(&mut self) {
        self.calls.push("resume".into());
    }
    fn start(&mut self, app: &Path) -> Result<(), String> {
        self.calls.push(format!("start {}", identity(app).map_or("nothing".into(), |i| i.version)));
        Ok(())
    }
}

#[test]
fn a_portable_copy_installs_itself_with_its_settings_and_captures() {
    let c = Case::new("first");
    let mut p = Fake::default();
    let dir = c.download("0.11.0");
    let s = situation(&c.paths, &dir);
    assert_eq!(s, Situation::Download { offer: Offer::Install, shortcuts: true, startup: false, data_there: false });
    let done = c.install("0.11.0", &mut p).unwrap();
    assert_eq!(done.copied, Copied { settings: true, files: 2, kept_apart: 0 });
    assert_eq!(p.calls, ["stop update", "start 0.11.0+git.x"]);
    c.in_order();
    assert_eq!(c.read("Stillpoint\\config.toml"), "clipboard_enabled = false\n");
    assert_eq!(c.read("Stillpoint\\captures\\sub\\two.mp4"), "two");
    let there = |n: &str| c.root.join("Local").join(n).exists();
    assert!(!there("Programs\\Stillpoint\\portable.txt"), "an installation must not be portable");
    assert!(!there("Stillpoint\\cache") && !there("Stillpoint\\runtime_status.json"));
    // The portable copy is unchanged.
    assert_eq!(fs::read_to_string(dir.join("data\\captures\\one.png")).unwrap(), "one");
    let value = |n: &str| sys::read_value(&c.paths.uninstall_key, n).unwrap();
    assert_eq!(value("UninstallString"), format!("\"{}\" --uninstall", c.paths.app().display()));
    assert_eq!((value("DisplayVersion").as_str(), value("Publisher").as_str()), ("0.11.0+git.x", "Bravecone"));
    assert_eq!(c.paths.starts_with_windows().unwrap(), format!("\"{}\"", c.paths.app().display()));
    assert_eq!(situation(&c.paths, &c.paths.install_dir), Situation::Installed { version: "0.11.0+git.x".into(), previous: None, by_scripts: false });
}

#[test]
fn shortcuts_and_startup_are_a_choice_that_can_change() {
    let c = Case::new("choices");
    let dir = c.download("0.11.0");
    let off = Choices { shortcuts: false, startup: false };
    for (choices, links) in [(off, 0), (ON, 4), (off, 0)] {
        install(&c.paths, &dir, None, choices, &mut Fake::default()).unwrap();
        c.in_order();
        assert_eq!(fs::read_dir(&c.paths.start_menu).map_or(0, |d| d.count()), links);
        assert_eq!(c.paths.starts_with_windows().is_some(), choices.startup);
        let Situation::Download { offer, shortcuts, startup, .. } = situation(&c.paths, &dir) else { panic!() };
        assert_eq!((offer, shortcuts, startup), (Offer::Repair, choices.shortcuts, choices.startup));
    }
}

#[test]
fn an_update_keeps_data_and_can_be_undone_step_by_step() {
    let c = Case::new("update");
    let mut p = Fake::default();
    c.install("0.11.0", &mut p).unwrap();
    fs::write(c.paths.data_dir.join("config.toml"), "theme = \"dark\"\n").unwrap();
    assert_eq!(situation(&c.paths, &c.download("0.12.0")), Situation::Download { offer: Offer::Update { from: "0.11.0+git.x".into() }, shortcuts: true, startup: true, data_there: true });
    assert_eq!(c.install("0.12.0", &mut p).unwrap().copied, Copied::default(), "existing settings stay");
    // Backups are named by the second; two in one second would share a prefix but not a name.
    c.install("0.13.0", &mut p).unwrap();
    // Repairing must not make a version its own predecessor.
    c.install("0.13.0", &mut p).unwrap();
    c.in_order();
    assert!(matches!(c.install("0.12.0", &mut p), Err(Failure::NotDone(w)) if w.contains("newer")));
    for expected in ["0.12.0+git.x", "0.11.0+git.x"] {
        assert_eq!(rollback(&c.paths, &mut p).unwrap().version, expected);
        c.in_order();
        assert_eq!(sys::read_value(&c.paths.uninstall_key, "DisplayVersion").unwrap(), expected);
    }
    assert!(matches!(rollback(&c.paths, &mut p), Err(Failure::NotDone(_))));
    assert_eq!(c.read("Stillpoint\\config.toml"), "theme = \"dark\"\n");
    assert_eq!(c.read("Stillpoint\\captures\\one.png"), "one");
}

#[test]
fn an_installation_made_by_the_scripts_keeps_them() {
    let c = Case::new("scripts");
    c.install("0.11.0", &mut Fake::default()).unwrap();
    // As install.ps1 leaves it.
    let tool = c.paths.install_dir.join("tools\\uninstall.ps1");
    fs::create_dir_all(tool.parent().unwrap()).unwrap();
    fs::write(&tool, "script").unwrap();
    let mut m = read_json(&c.paths.manifest()).unwrap();
    m["files"].as_array_mut().unwrap().push(Record::of(&c.paths.install_dir, "tools\\uninstall.ps1").unwrap().json());
    write_json(&c.paths.manifest(), &m).unwrap();
    sys::write_text(&c.paths.uninstall_key, "UninstallString", "pwsh -File uninstall.ps1").unwrap();
    c.install("0.12.0", &mut Fake::default()).unwrap();
    c.in_order();
    assert_eq!(sys::read_value(&c.paths.uninstall_key, "UninstallString").unwrap(), "pwsh -File uninstall.ps1");
    assert!(records(&read_json(&c.paths.manifest()).unwrap()).iter().any(|r| r.name == "tools\\uninstall.ps1"));
    // Without them it goes back to removing itself.
    fs::write(&tool, "damaged").unwrap();
    c.install("0.13.0", &mut Fake::default()).unwrap();
    c.in_order();
    assert!(sys::read_value(&c.paths.uninstall_key, "UninstallString").is_some());
}

#[test]
fn it_does_not_go_back_to_a_version_that_cannot_remove_itself() {
    let c = Case::new("too-old");
    c.install("0.10.0", &mut Fake::default()).unwrap();
    c.install("0.11.0", &mut Fake::default()).unwrap();
    assert!(matches!(rollback(&c.paths, &mut Fake::default()), Err(Failure::NotDone(w)) if w.contains("0.10.0")));
    c.in_order();
}

#[test]
fn unsaved_edits_and_a_program_that_does_not_stop_change_nothing() {
    let c = Case::new("busy");
    c.install("0.11.0", &mut Fake::default()).unwrap();
    let before = fs::read_to_string(c.paths.manifest()).unwrap();
    let mut p = Fake { busy: Some("unsaved".into()), ..Fake::default() };
    assert_eq!(c.install("0.12.0", &mut p).unwrap_err().code(), 5);
    assert_eq!(uninstall(&c.paths, &mut p).unwrap_err().code(), 5);
    assert!(p.calls.is_empty());
    let mut p = Fake { stop_fails: true, ..Fake::default() };
    assert_eq!(c.install("0.12.0", &mut p).unwrap_err().code(), 1);
    assert_eq!(uninstall(&c.paths, &mut p).unwrap_err().code(), 1);
    assert_eq!(p.calls, ["stop update", "resume", "stop uninstall", "resume"]);
    assert_eq!(fs::read_to_string(c.paths.manifest()).unwrap(), before);
    c.in_order();
}

#[test]
fn a_file_that_cannot_be_replaced_brings_everything_back() {
    let c = Case::new("locked");
    c.install("0.11.0", &mut Fake::default()).unwrap();
    // Open without permission to rename it, as a virus scanner might.
    let held = fs::File::options().read(true).share_mode(1).open(c.paths.install_dir.join(SETTINGS)).unwrap();
    let mut p = Fake::default();
    assert!(matches!(c.install("0.12.0", &mut p), Err(Failure::NotDone(w)) if w.contains("back")));
    assert_eq!(p.calls, ["stop update", "resume"]);
    c.in_order();
    assert_eq!(installed(&c.paths).version, "0.11.0+git.x");
    drop(held);
    c.install("0.12.0", &mut p).unwrap();
    c.in_order();
}

#[test]
fn an_unfinished_registration_is_reported_and_finished_later() {
    let c = Case::new("registration");
    fs::create_dir_all(c.paths.start_menu.parent().unwrap()).unwrap();
    fs::write(&c.paths.start_menu, "in the way").unwrap();
    let mut p = Fake::default();
    assert_eq!(c.install("0.11.0", &mut p).unwrap_err().code(), 3);
    assert_eq!(p.calls, ["stop update", "start 0.11.0+git.x"], "the user is not left without the program");
    assert!(c.paths.journal().exists());
    fs::remove_file(&c.paths.start_menu).unwrap();
    c.install("0.11.0", &mut p).unwrap();
    c.in_order();
}

#[test]
fn a_damaged_download_or_a_foreign_program_is_refused() {
    let c = Case::new("damaged");
    let dir = c.download("0.11.0");
    let mut p = Fake::default();
    let go = |p: &mut Fake| install(&c.paths, &dir, None, ON, p);
    fs::write(dir.join("README.txt"), "changed").unwrap();
    assert!(matches!(situation(&c.paths, &dir), Situation::Download { offer: Offer::No(_), .. }));
    assert_eq!(go(&mut p).unwrap_err().code(), 1);
    c.download("0.11.0");
    fs::create_dir_all(&c.paths.install_dir).unwrap();
    fs::write(c.paths.app(), "Stillpoint Mouse|1|1.0.0.0|").unwrap();
    assert!(matches!(go(&mut p), Err(Failure::NotDone(_))));
    assert_eq!(fs::read_to_string(c.paths.app()).unwrap(), "Stillpoint Mouse|1|1.0.0.0|");
    fs::write(dir.join(APP), "Stillpoint Screenshot Utility (dev)|1|0.11.0.7|").unwrap();
    assert!(p.calls.is_empty());
    assert_eq!(situation(&c.paths, &c.root), Situation::Other);
}

#[test]
fn removing_leaves_captures_settings_and_files_of_others() {
    let c = Case::new("remove");
    let mut p = Fake::default();
    c.install("0.11.0", &mut p).unwrap();
    c.install("0.12.0", &mut p).unwrap();
    let mine = c.paths.install_dir.join("my notes.txt");
    fs::write(&mine, "mine").unwrap();
    let other = c.paths.backups_dir.join("holiday");
    fs::create_dir_all(&other).unwrap();
    fs::create_dir_all(c.paths.data_dir.join("cache")).unwrap();
    assert_eq!(uninstall(&c.paths, &mut p).unwrap(), std::slice::from_ref(&mine));
    assert_eq!(fs::read_dir(&c.paths.install_dir).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&c.paths.backups_dir).unwrap().count(), 1);
    assert!(!c.paths.start_menu.exists() && c.paths.starts_with_windows().is_none());
    assert!(sys::read_value(&c.paths.uninstall_key, "DisplayVersion").is_none());
    assert_eq!(c.read("Stillpoint\\config.toml"), "clipboard_enabled = false\n");
    forget_settings(&c.paths).unwrap();
    assert!(!c.paths.data_dir.join("config.toml").exists());
    assert_eq!((c.read("Stillpoint\\captures\\one.png").as_str(), c.read("Stillpoint\\captures\\sub\\two.mp4").as_str()), ("one", "two"));
    assert!(matches!(uninstall(&c.paths, &mut p), Err(Failure::NotDone(_))));
}

#[test]
fn an_installation_that_replaced_aetherlight_is_left_to_its_script() {
    let c = Case::new("former");
    c.install("0.11.0", &mut Fake::default()).unwrap();
    fs::write(c.paths.former(), "{}").unwrap();
    assert!(matches!(uninstall(&c.paths, &mut Fake::default()), Err(Failure::NotDone(w)) if w.contains("uninstall.ps1")));
    c.in_order();
}

#[test]
fn only_one_installation_runs_at_a_time() {
    let c = Case::new("lock");
    let held = c.paths.lock().unwrap_or_else(|_| panic!());
    let other = std::thread::scope(|s| s.spawn(|| c.install("0.11.0", &mut Fake::default())).join().unwrap());
    assert_eq!(other.unwrap_err().code(), 1);
    drop(held);
    c.install("0.11.0", &mut Fake::default()).unwrap();
}

#[test]
fn a_save_folder_goes_on_pointing_to_the_same_captures() {
    // (setting, what it must be afterwards, whether its content is copied)
    for (written, copied) in [("shots", true), ("shots/deep", true), ("ABS\\data\\shots", true), ("..\\outside", false), ("ABS\\elsewhere", false)] {
        let c = Case::new("folder");
        let (from, to) = (c.root.join("data"), c.root.join("Local\\Stillpoint"));
        let setting = written.replace("ABS", &c.root.display().to_string());
        let folder = std::path::absolute(from.join(setting.replace('/', "\\"))).unwrap();
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.png"), "a").unwrap();
        let config = stillpoint_core::AppConfig { save_directory: Some(setting.clone()), ..Default::default() };
        config.save_atomic(&from.join("config.toml")).unwrap();
        let done = data::copy(&from, &to).unwrap();
        let at = to.join("config.toml");
        let (now, warning) = stillpoint_core::AppConfig::load_or_default(&at);
        assert!(warning.is_none());
        let used = std::path::absolute(now.effective_capture_dir(&at)).unwrap();
        assert_eq!(fs::read_to_string(used.join("a.png")).unwrap(), "a", "{written}");
        assert_eq!((used.starts_with(&to), done.files), (copied, usize::from(copied)), "{written}");
        let rest = |c| format!("{:?}", stillpoint_core::AppConfig { save_directory: None, ..c });
        assert_eq!(rest(now), rest(config));
    }
}

#[test]
fn copying_never_overwrites_and_cleans_up_after_a_failure() {
    let c = Case::new("copy");
    let dir = c.download("0.11.0").join("data");
    let to = &c.paths.data_dir;
    fs::create_dir_all(to.join("captures")).unwrap();
    fs::write(to.join("captures\\one.png"), "another").unwrap();
    let held = fs::File::options().read(true).share_mode(0).open(dir.join("captures\\sub\\two.mp4")).unwrap();
    assert!(data::copy(&dir, to).is_err());
    let left: Vec<_> = fs::read_dir(to.join("captures")).unwrap().flatten().map(|f| f.file_name()).collect();
    assert_eq!(left, ["one.png"]);
    drop(held);
    assert_eq!(data::copy(&dir, to).unwrap(), Copied { settings: true, files: 1, kept_apart: 1 });
    assert_eq!(fs::read_to_string(to.join("captures\\one.png")).unwrap(), "another");
    assert_eq!(data::copy(&dir, to).unwrap(), Copied::default());
}
