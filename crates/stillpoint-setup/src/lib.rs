//! Installs, updates, rolls back, and removes the installation of the current user, from inside
//! the program and without scripts or administrator rights.
//!
//! It uses the same folders, records, backups, registry entries, and lock as `scripts\*.ps1`, so
//! that both can update, check, and roll back the same installation. What the program does with
//! running copies (asking about unsaved edits, stopping, starting) is behind [`Programs`].
//!
//! Captures and recordings are copied at most, never moved or deleted, by any function here.

mod data;
mod files;
mod sys;

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

pub use data::Copied;
pub use files::{Record, remove_leftovers};
pub use sys::{Identity, identity};

use files::{is_plain_name, problems, read_json, records, refused, replace, write_json};
use sys::{Lock, Shortcut, now};

pub const APP: &str = "stillpoint.exe";
pub const SETTINGS: &str = "stillpoint-settings.exe";
/// What a download contains and an installation keeps.
const PROGRAM_FILES: [&str; 6] = [APP, SETTINGS, "README.txt", "config.example.toml", "THIRD-PARTY-NOTICES.txt", "LICENSE.txt"];
const PUBLISHER: &str = "Bravecone";
/// Test only: keeps files, shortcuts, and registry entries below this folder and
/// `HKCU\Software\StillpointIsolated`, exactly like `-IsolatedRoot` of the scripts.
pub const ISOLATED_ENV: &str = "STILLPOINT_TEST_ISOLATED_ROOT";
const KEEP_BACKUPS: usize = 5;
/// The first version that can remove itself and restart without the scripts.
const FIRST_WITH_SETUP: [u16; 2] = [0, 11];

/// Where the installation keeps its parts.
#[derive(Debug, Clone)]
pub struct Paths {
    pub install_dir: PathBuf,
    pub data_dir: PathBuf,
    backups_dir: PathBuf,
    start_menu: PathBuf,
    run_key: String,
    uninstall_key: String,
    lock: String,
    pub isolated: bool,
}

impl Paths {
    /// Of the current user, or of the test named by [`ISOLATED_ENV`].
    pub fn current() -> Result<Self, String> {
        if let Some(root) = std::env::var_os(ISOLATED_ENV).filter(|r| !r.is_empty()) {
            return Self::isolated(Path::new(&root));
        }
        let folder = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute()).ok_or(format!("%{name}% is not set"));
        let local = folder("LOCALAPPDATA")?;
        Ok(Self {
            install_dir: local.join("Programs\\Stillpoint"),
            backups_dir: local.join("Programs\\StillpointBackups"),
            data_dir: local.join("Stillpoint"),
            start_menu: folder("APPDATA")?.join("Microsoft\\Windows\\Start Menu\\Programs\\Stillpoint"),
            run_key: "Software\\Microsoft\\Windows\\CurrentVersion\\Run".into(),
            uninstall_key: "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Stillpoint".into(),
            lock: "Local\\Stillpoint.Deployment".into(),
            isolated: false,
        })
    }

    pub fn isolated(root: &Path) -> Result<Self, String> {
        let root = std::path::absolute(root).map_err(|e| e.to_string())?;
        let root = PathBuf::from(root.to_string_lossy().trim_end_matches('\\'));
        // The same key as in Get-StillpointCanonicalPaths.
        let id: String = sys::hash_bytes(root.to_string_lossy().to_lowercase().as_bytes())?[..8].iter().map(|b| format!("{b:02X}")).collect();
        let local = root.join("Local");
        Ok(Self {
            install_dir: local.join("Programs\\Stillpoint"),
            backups_dir: local.join("Programs\\StillpointBackups"),
            data_dir: local.join("Stillpoint"),
            start_menu: root.join("StartMenu\\Stillpoint"),
            run_key: format!("Software\\StillpointIsolated\\{id}\\Run"),
            uninstall_key: format!("Software\\StillpointIsolated\\{id}\\Uninstall\\Stillpoint"),
            lock: format!("Local\\Stillpoint.Deployment.{id}"),
            isolated: true,
        })
    }

    pub fn app(&self) -> PathBuf {
        self.install_dir.join(APP)
    }
    pub fn is_install_dir(&self, dir: &Path) -> bool {
        same_path(dir, &self.install_dir)
    }
    fn manifest(&self) -> PathBuf {
        self.install_dir.join("install-manifest.json")
    }
    fn journal(&self) -> PathBuf {
        self.backups_dir.join("pending-update.json")
    }
    fn former(&self) -> PathBuf {
        self.backups_dir.join("former-aetherlight.json")
    }
    fn lock(&self) -> Result<Lock, Failure> {
        Lock::take(&self.lock).ok_or_else(|| Failure::NotDone("Another installation or removal of Stillpoint is running. Try again when it has finished.".into()))
    }
    fn starts_with_windows(&self) -> Option<String> {
        sys::read_value(&self.run_key, "Stillpoint")
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let plain = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => plain(&a) == plain(&b),
        _ => plain(a) == plain(b),
    }
}

/// Whether a program is an ordinary build of ours. Another product also ships a `Stillpoint.exe`.
fn is_ours(path: &Path) -> bool {
    identity(path).is_some_and(|i| matches!(i.description.as_str(), "Stillpoint Screenshot Utility" | "Stillpoint Settings"))
}

/// What an operation could not do, and what that means for the installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Nothing changed, or everything is back as it was.
    NotDone(String),
    /// Unsaved edits or a capture in progress. Nothing changed.
    Busy(String),
    /// Some parts are missing or wrong. Running it again finishes it.
    Incomplete(String),
}

impl Failure {
    /// The exit codes of the scripts.
    pub fn code(&self) -> i32 {
        match self {
            Self::NotDone(_) => 1,
            Self::Incomplete(_) => 3,
            Self::Busy(_) => 5,
        }
    }
    pub fn message(&self) -> &str {
        match self {
            Self::NotDone(m) | Self::Busy(m) | Self::Incomplete(m) => m,
        }
    }
}

/// What the operations need to know about, and do with, running copies of the program.
pub trait Programs {
    /// Why this is not a good moment, in words for the user.
    fn busy(&mut self) -> Option<String>;
    /// Ends the tray program. An error means that it is still running.
    fn stop(&mut self, reason: &str) -> Result<(), String>;
    /// Starts what `stop` ended, after a failure.
    fn resume(&mut self);
    /// Starts the installed program and waits until it answers.
    fn start(&mut self, app: &Path) -> Result<(), String>;
}

// ---- what is there

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Absent,
    Verified,
    Changed,
    Incomplete,
}

#[derive(Debug, Clone)]
pub struct Installed {
    pub health: Health,
    pub version: String,
    pub pe: [u16; 4],
    pub problems: Vec<String>,
    manifest: Value,
    has_both: bool,
}

pub fn installed(paths: &Paths) -> Installed {
    let manifest = read_json(&paths.manifest()).unwrap_or(Value::Null);
    let there = |n: &str| paths.install_dir.join(n).is_file();
    let listed = records(&manifest);
    let any = there(APP) || there(SETTINGS) || !manifest.is_null();
    let problems = if listed.is_empty() && any {
        [APP, SETTINGS].iter().filter(|n| !there(n)).map(|n| format!("missing: {n}")).collect()
    } else {
        problems(&paths.install_dir, &listed)
    };
    let id = identity(&paths.app());
    Installed {
        health: match () {
            () if !any => Health::Absent,
            () if problems.iter().any(|p| !p.starts_with("changed:")) => Health::Incomplete,
            () if !problems.is_empty() => Health::Changed,
            () => Health::Verified,
        },
        version: id.as_ref().map_or_else(|| text(&manifest, "product_version"), |i| i.version.clone()),
        pe: id.map_or([0; 4], |i| i.pe),
        problems,
        manifest,
        has_both: there(APP) && there(SETTINGS),
    }
}

fn text(v: &Value, name: &str) -> String {
    v[name].as_str().unwrap_or_default().to_string()
}

/// An unpacked download whose files match its own list.
#[derive(Debug, Clone)]
pub struct Release {
    dir: PathBuf,
    pub version: String,
    pub pe: [u16; 4],
    files: Vec<Record>,
}

impl Release {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let manifest = read_json(&dir.join("release-manifest.json"))
            .ok_or("This folder is not a complete download of Stillpoint: release-manifest.json is missing. Unpack the zip again.")?;
        let files: Vec<Record> = records(&manifest).into_iter().filter(|r| PROGRAM_FILES.contains(&r.name.as_str())).collect();
        if [APP, SETTINGS].iter().any(|n| !files.iter().any(|f| f.name == *n)) {
            return Err("release-manifest.json does not list both programs. Unpack the zip again.".into());
        }
        let wrong = problems(dir, &files);
        if !wrong.is_empty() {
            return Err(format!("The download is damaged or was changed. Unpack the zip again. ({})", wrong.join("; ")));
        }
        let (app, settings) = (identity(&dir.join(APP)), identity(&dir.join(SETTINGS)));
        let (Some(app), Some(settings)) = (app, settings) else { return Err("The programs have no version information.".into()) };
        if !is_ours(&dir.join(APP)) || !is_ours(&dir.join(SETTINGS)) {
            return Err(format!("This is a test build ({}). It cannot be installed.", app.description));
        }
        if app.pe != settings.pe || app.version != settings.version || app.pe == [0; 4] {
            return Err("The two programs have different versions. Unpack the zip again.".into());
        }
        Ok(Self { dir: dir.into(), version: app.version, pe: app.pe, files })
    }
}

/// For Settings: what can be done from the folder the program runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Situation {
    /// This is the installed copy.
    Installed { version: String, previous: Option<String>, by_scripts: bool },
    /// This is an unpacked download.
    Download { offer: Offer, shortcuts: bool, startup: bool, data_there: bool },
    /// A folder without the list of a download, such as a build folder.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    Install,
    Update { from: String },
    /// The same version. Installing again repairs it.
    Repair,
    /// Not possible, with the reason.
    No(String),
}

pub fn situation(paths: &Paths, exe_dir: &Path) -> Situation {
    let now = installed(paths);
    if paths.is_install_dir(exe_dir) {
        let previous = choose_backup(paths, &now, None).map(|b| b.version);
        return Situation::Installed { version: now.version.clone(), previous, by_scripts: managed_by_scripts(paths, &now) };
    }
    if !exe_dir.join("release-manifest.json").is_file() {
        return Situation::Other;
    }
    let offer = match Release::open(exe_dir) {
        Err(why) => Offer::No(why),
        Ok(r) => offer(&now, &r),
    };
    let absent = now.health == Health::Absent;
    Situation::Download {
        offer,
        shortcuts: absent || paths.start_menu.join("Stillpoint.lnk").exists(),
        startup: paths.starts_with_windows().is_some(),
        data_there: paths.data_dir.join("config.toml").exists(),
    }
}

fn offer(now: &Installed, release: &Release) -> Offer {
    match () {
        () if now.health == Health::Absent => Offer::Install,
        () if now.pe > release.pe => Offer::No(format!("Stillpoint {} is installed, which is newer than this copy.", now.version)),
        () if now.pe == release.pe && now.version == release.version => Offer::Repair,
        () => Offer::Update { from: now.version.clone() },
    }
}

/// Installed with the scripts, which are still there: then Installed Apps and the restart
/// shortcut keep pointing to them, because they also work after a rollback to before 0.11.
fn managed_by_scripts(paths: &Paths, now: &Installed) -> bool {
    records(&now.manifest).iter().any(|r| r.name == "tools\\uninstall.ps1" && r.problem(&paths.install_dir).is_none())
}

// ---- backups

#[derive(Debug, Clone)]
struct Backup {
    name: String,
    dir: PathBuf,
    version: String,
    made_by: String,
    source_state: String,
    files: Vec<Record>,
}

/// Backups with recorded hashes, newest first. Those of very old versions are left to the scripts.
fn backups(paths: &Paths) -> Vec<Backup> {
    let mut all: Vec<Backup> = fs::read_dir(&paths.backups_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|d| {
            let name = d.file_name().into_string().ok().filter(|n| !n.ends_with(".partial"))?;
            let m = read_json(&d.path().join("backup-manifest.json"))?;
            Some(Backup { name, dir: d.path(), version: text(&m, "product_version"), made_by: text(&m, "made_by"), source_state: text(&m, "source_state"), files: records(&m) })
        })
        .collect();
    all.sort_by(|a, b| b.name.cmp(&a.name));
    all
}

fn usable(b: &Backup) -> bool {
    [APP, SETTINGS].iter().all(|n| b.files.iter().any(|f| f.name == *n)) && problems(&b.dir, &b.files).is_empty()
}

fn save_backup(paths: &Paths, now: &Installed, made_by: &str) -> Result<String, String> {
    let wanted = [Record::of(&paths.install_dir, APP)?, Record::of(&paths.install_dir, SETTINGS)?];
    for b in backups(paths) {
        let same = wanted.iter().all(|w| b.files.iter().any(|f| f.name == w.name && f.sha256 == w.sha256));
        // A version that was rolled back becomes a normal backup only if it is copied again.
        if same && (made_by != "update" || b.made_by == "update") && usable(&b) {
            return Ok(b.name);
        }
    }
    let (stamp, at) = sys::now();
    let clean: String = now.version.chars().map(|c| if c.is_ascii_alphanumeric() || "._+-".contains(c) { c } else { '_' }).collect();
    let name = format!("{stamp}_{clean}");
    let (partial, target) = (paths.backups_dir.join(format!("{name}.partial")), paths.backups_dir.join(&name));
    if target.exists() || partial.exists() {
        return Err(format!("The backup folder already exists: {}", target.display()));
    }
    let make = || -> Result<(), String> {
        fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
        for r in &wanted {
            files::copy_checked(&paths.install_dir.join(&r.name), &partial.join(&r.name), &r.sha256)?;
        }
        write_json(
            &partial.join("backup-manifest.json"),
            &json!({
                "product_version": now.version, "made_by": made_by, "made_at": at,
                "source_state": match now.health { Health::Verified => "verified", Health::Changed => "changed", _ => "incomplete" },
                "install_dir": paths.install_dir.display().to_string(),
                "files": wanted.iter().map(Record::json).collect::<Vec<_>>(),
            }),
        )?;
        fs::rename(&partial, &target).map_err(|e| e.to_string())
    };
    make().map_err(|e| {
        let _ = fs::remove_dir_all(&partial);
        format!("The installed version could not be saved: {e}")
    })?;
    Ok(name)
}

/// The version a rollback goes to, by the rules of `Select-StillpointRollback`: the one before the
/// installed one; repeated rollbacks go further back and never to a version that was undone.
fn choose_backup(paths: &Paths, now: &Installed, journal: Option<&Value>) -> Option<Backup> {
    let from = text(&now.manifest, "restored_from");
    let current = records(&now.manifest).into_iter().find(|r| r.name == APP).map(|r| r.sha256);
    let repairing = journal.is_some() || now.health == Health::Incomplete;
    let candidates: Vec<Backup> = backups(paths)
        .into_iter()
        .filter(|b| b.made_by == "update" && !matches!(b.source_state.as_str(), "changed" | "incomplete"))
        .filter(|b| from.is_empty() || b.name < from)
        .filter(|b| repairing || b.files.iter().find(|f| f.name == APP).map(|f| &f.sha256) != current.as_ref())
        .collect();
    let wanted = match journal {
        Some(j) => text(j, "backup"),
        None => text(&now.manifest, "previous_backup"),
    };
    let wanted = wanted.rsplit(['\\', '/']).next().unwrap_or_default().to_string();
    let (first, rest): (Vec<_>, Vec<_>) = candidates.into_iter().partition(|b| b.name == wanted);
    first.into_iter().chain(rest).find(usable)
}

fn prune_backups(paths: &Paths, in_use: &[&str]) {
    for b in backups(paths).into_iter().skip(KEEP_BACKUPS).filter(|b| !in_use.contains(&b.name.as_str())) {
        let _ = fs::remove_dir_all(b.dir);
    }
}

// ---- registration

fn shortcuts(paths: &Paths) -> [(PathBuf, PathBuf, &'static str, &'static str); 4] {
    let (app, settings) = (paths.app(), paths.install_dir.join(SETTINGS));
    let at = |n: &str| paths.start_menu.join(format!("{n}.lnk"));
    [
        (at("Stillpoint"), app.clone(), "", "Start Stillpoint in the taskbar"),
        (at("Stillpoint Image Editor"), app.clone(), "--editor", "Open the editor"),
        (at("Stillpoint Settings"), settings, "", "Shortcuts, output, recording, and startup"),
        (at("Restart Stillpoint"), app, "--restart", "Restart Stillpoint"),
    ]
}

fn register(paths: &Paths, version: &str, choices: Choices, by_scripts: bool) -> Result<(), String> {
    let app = paths.app();
    for (at, target, arguments, description) in shortcuts(paths) {
        let restart = arguments == "--restart";
        if !choices.shortcuts {
            if at.exists() {
                fs::remove_file(&at).map_err(|e| format!("{}: {e}", at.display()))?;
            }
        } else if !(restart && by_scripts && at.exists()) {
            fs::create_dir_all(&paths.start_menu).map_err(|e| format!("{}: {e}", paths.start_menu.display()))?;
            sys::write_shortcut(&at, &Shortcut { target: &target, arguments, description })?;
        }
    }
    if !choices.shortcuts {
        let _ = fs::remove_dir(&paths.start_menu); // only if empty
    }
    let size = [APP, SETTINGS].iter().filter_map(|n| fs::metadata(paths.install_dir.join(n)).ok()).map(|m| m.len()).sum::<u64>();
    let key = &paths.uninstall_key;
    for (name, value) in [
        ("DisplayName", "Stillpoint".to_string()),
        ("DisplayVersion", version.to_string()),
        ("Publisher", PUBLISHER.to_string()),
        ("DisplayIcon", format!("{},0", app.display())),
        ("InstallLocation", paths.install_dir.display().to_string()),
    ] {
        sys::write_text(key, name, &value)?;
    }
    if !(by_scripts && sys::read_value(key, "UninstallString").is_some()) {
        sys::write_text(key, "UninstallString", &format!("\"{}\" --uninstall", app.display()))?;
        sys::write_text(key, "QuietUninstallString", &format!("\"{}\" --uninstall --quiet", app.display()))?;
    }
    sys::write_number(key, "EstimatedSize", u32::try_from(size.div_ceil(1024)).unwrap_or(u32::MAX))?;
    sys::write_number(key, "NoModify", 1)?;
    sys::write_number(key, "NoRepair", 1)?;
    if choices.startup {
        sys::write_text(&paths.run_key, "Stillpoint", &format!("\"{}\"", app.display()))
    } else {
        sys::delete_value(&paths.run_key, "Stillpoint")
    }
}

/// Compares the registration with what was chosen, by reading it back.
fn registration_problems(paths: &Paths, version: &str, choices: Choices) -> Vec<String> {
    let mut out = Vec::new();
    for (at, target, arguments, _) in shortcuts(paths) {
        let name = at.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        if at.exists() != choices.shortcuts {
            out.push(format!("Start menu shortcut {name}: {}", if choices.shortcuts { "missing" } else { "still there" }));
        } else if choices.shortcuts && arguments != "--restart" && !sys::shortcut_target(&at).is_some_and(|t| same_path(Path::new(&t), &target)) {
            out.push(format!("Start menu shortcut {name} points elsewhere"));
        }
    }
    if sys::read_value(&paths.uninstall_key, "DisplayVersion").as_deref() != Some(version) {
        out.push("the entry in Installed Apps is missing or shows another version".into());
    }
    if (paths.starts_with_windows() == Some(format!("\"{}\"", paths.app().display()))) != choices.startup {
        out.push("starting with Windows is not set as chosen".into());
    }
    out
}

fn journal(paths: &Paths, operation: &str, phase: &str, from: &str, to: &str, backup: &str) -> Result<(), String> {
    let v = json!({ "operation": operation, "phase": phase, "from_version": from, "to_version": to, "backup": backup, "written_at": now().1 });
    write_json(&paths.journal(), &v)
}

// ---- operations

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choices {
    pub shortcuts: bool,
    pub startup: bool,
}

#[derive(Debug, Clone)]
pub struct Done {
    pub version: String,
    /// What was copied from the portable copy.
    pub copied: Copied,
    /// Everything is installed, but the program did not answer after its start.
    pub not_started: Option<String>,
}

/// Installs the unpacked download in `source`, or updates the installation with it. `data` is the
/// settings folder of the portable copy; it is copied if the installation has no settings yet.
pub fn install(paths: &Paths, source: &Path, data: Option<&Path>, choices: Choices, programs: &mut dyn Programs) -> Result<Done, Failure> {
    let _lock = paths.lock()?;
    if paths.is_install_dir(source) {
        return Err(Failure::NotDone("This is the installed copy already.".into()));
    }
    let release = Release::open(source).map_err(Failure::NotDone)?;
    let before = installed(paths);
    let pending = read_json(&paths.journal());
    if let Offer::No(why) = offer(&before, &release) {
        return Err(Failure::NotDone(why));
    }
    foreign_program(paths)?;
    if let Some(why) = programs.busy() {
        return Err(Failure::Busy(why));
    }
    let names = release.files.iter().map(|f| f.name.as_str()).chain(["install-manifest.json"]);
    let blocked = refused(&paths.install_dir, names);
    if !blocked.is_empty() {
        return Err(Failure::NotDone(format!("Windows refuses to create {}. Security software may be blocking it; look at its history. Nothing was changed.", blocked.join(", "))));
    }
    // A half-finished update is not worth keeping: its backup is.
    let half = pending.as_ref().is_some_and(|j| j["phase"] == "replacing-files");
    let backup = match () {
        () if half => pending.as_ref().map(|j| text(j, "backup")).unwrap_or_default(),
        () if before.has_both => save_backup(paths, &before, "update").map_err(Failure::NotDone)?,
        () => String::new(),
    };
    // Installing the same version again must not make it its own predecessor.
    let previous = if before.pe == release.pe && before.version == release.version && !half { text(&before.manifest, "previous_backup") } else { backup.clone() };

    if let Err(e) = programs.stop("update") {
        programs.resume();
        return Err(Failure::NotDone(e));
    }
    let mut copied = Copied::default();
    if let Some(from) = data.filter(|d| !same_path(d, &paths.data_dir)) {
        match data::copy(from, &paths.data_dir) {
            Ok(c) => copied = c,
            Err(e) => {
                programs.resume();
                return Err(Failure::NotDone(format!("Settings and captures could not be copied, so nothing was installed: {e}")));
            }
        }
    }
    // The scripts of an earlier installation stay, with the hashes they were installed with.
    let kept: Vec<Record> = records(&before.manifest)
        .into_iter()
        .filter(|r| is_plain_name(&r.name) && !release.files.iter().any(|f| f.name == r.name) && r.problem(&paths.install_dir).is_none())
        .collect();
    let by_scripts = managed_by_scripts(paths, &before);
    journal(paths, "update", "replacing-files", &before.version, &release.version, &backup).map_err(|e| {
        programs.resume();
        Failure::NotDone(e)
    })?;
    if let Err(e) = replace(&release.dir, &paths.install_dir, &release.files) {
        if !e.restored || half {
            return Err(Failure::Incomplete(format!("{}. Some files could not be put back. Install again to finish.", e.cause)));
        }
        let _ = fs::remove_file(paths.journal());
        programs.resume();
        return Err(Failure::NotDone(format!("{}. The previous files are back.", e.cause)));
    }
    let record = json!({
        "product_version": release.version, "pe_version": release.pe.map(|n| n.to_string()).join("."),
        "installed_at": now().1, "install_dir": paths.install_dir.display().to_string(), "source_dir": release.dir.display().to_string(),
        "previous_version": before.version, "previous_backup": previous, "restored_from": "",
        "files": release.files.iter().chain(&kept).map(Record::json).collect::<Vec<_>>(),
    });
    finish(paths, "update", &before.version, &release.version, &backup, &record, choices, by_scripts, programs)?;
    prune_backups(paths, &[&backup, &previous]);
    Ok(Done { not_started: programs.start(&paths.app()).err(), version: release.version, copied })
}

/// Goes back to the version before the installed one. Settings, captures, and recordings stay.
pub fn rollback(paths: &Paths, programs: &mut dyn Programs) -> Result<Done, Failure> {
    let _lock = paths.lock()?;
    let before = installed(paths);
    let pending = read_json(&paths.journal());
    let chosen = choose_backup(paths, &before, pending.as_ref()).ok_or_else(|| Failure::NotDone("There is no earlier version to go back to.".into()))?;
    let by_scripts = managed_by_scripts(paths, &before);
    let id = identity(&chosen.dir.join(APP)).filter(|_| is_ours(&chosen.dir.join(APP)));
    let Some(id) = id else { return Err(Failure::NotDone(format!("The backup {} cannot be used.", chosen.name))) };
    if !by_scripts && id.pe[..2] < FIRST_WITH_SETUP[..] {
        return Err(Failure::NotDone(format!("{} cannot remove itself, so Stillpoint does not go back to it.", chosen.version)));
    }
    if let Some(why) = programs.busy() {
        return Err(Failure::Busy(why));
    }
    let half = pending.as_ref().is_some_and(|j| j["phase"] == "replacing-files");
    let saved = if before.has_both && !half { save_backup(paths, &before, "rollback").map_err(Failure::NotDone)? } else { String::new() };
    if let Err(e) = programs.stop("rollback") {
        programs.resume();
        return Err(Failure::NotDone(e));
    }
    journal(paths, "rollback", "replacing-files", &before.version, &id.version, &chosen.name).map_err(|e| {
        programs.resume();
        Failure::NotDone(e)
    })?;
    if let Err(e) = replace(&chosen.dir, &paths.install_dir, &chosen.files) {
        if !e.restored || half {
            return Err(Failure::Incomplete(format!("{}. Some files could not be put back. Install Stillpoint again to repair it.", e.cause)));
        }
        let _ = fs::remove_file(paths.journal());
        programs.resume();
        return Err(Failure::NotDone(format!("{}. The previous files are back.", e.cause)));
    }
    let others = records(&before.manifest).into_iter().filter(|r| !r.name.ends_with(".exe"));
    let record = json!({
        "product_version": id.version, "pe_version": id.pe.map(|n| n.to_string()).join("."),
        "installed_at": now().1, "install_dir": paths.install_dir.display().to_string(), "source_dir": chosen.dir.display().to_string(),
        "previous_version": before.version, "previous_backup": "", "restored_from": chosen.name,
        "files": chosen.files.iter().cloned().chain(others).map(|r| r.json()).collect::<Vec<_>>(),
    });
    let choices = Choices { shortcuts: paths.start_menu.join("Stillpoint.lnk").exists(), startup: paths.starts_with_windows().is_some() };
    finish(paths, "rollback", &before.version, &id.version, &chosen.name, &record, choices, by_scripts, programs)?;
    prune_backups(paths, &[&chosen.name, &saved]);
    Ok(Done { not_started: programs.start(&paths.app()).err(), version: id.version, copied: Copied::default() })
}

/// The part after the files are in place. It checks the result, not the steps.
#[allow(clippy::too_many_arguments)]
fn finish(paths: &Paths, operation: &str, from: &str, to: &str, backup: &str, record: &Value, choices: Choices, by_scripts: bool, programs: &mut dyn Programs) -> Result<(), Failure> {
    let run = || -> Result<(), String> {
        journal(paths, operation, "registering", from, to, backup)?;
        write_json(&paths.manifest(), record)?;
        remove_leftovers(&paths.install_dir);
        register(paths, to, choices, by_scripts)?;
        let after = installed(paths);
        let wrong: Vec<String> = after.problems.into_iter().chain(registration_problems(paths, to, choices)).collect();
        if after.health != Health::Verified || !wrong.is_empty() {
            return Err(wrong.join("; "));
        }
        fs::remove_file(paths.journal()).map_err(|e| e.to_string())
    };
    run().map_err(|e| {
        // The new files are in place and checked, so the user is not left without the program.
        let _ = programs.start(&paths.app());
        Failure::Incomplete(format!("The programs are in place, but something else is not: {e}. Do it again to finish."))
    })
}

fn foreign_program(paths: &Paths) -> Result<(), Failure> {
    let app = paths.app();
    // A damaged file of ours has no description and may be replaced.
    match identity(&app) {
        Some(i) if !i.description.is_empty() && !is_ours(&app) => Err(Failure::NotDone(format!("{} belongs to another program. Nothing was changed.", app.display()))),
        _ => Ok(()),
    }
}

/// Why the installation cannot be removed from inside the program.
pub fn cannot_remove(paths: &Paths) -> Option<String> {
    if paths.former().exists() {
        let script = paths.install_dir.join("tools\\uninstall.ps1");
        return Some(format!("Stillpoint took over from Aetherlight here. Only its script can put that back: {}", script.display()));
    }
    (installed(paths).health == Health::Absent).then(|| "Stillpoint is not installed.".into())
}

/// Removes the program, its earlier versions, shortcuts, and registry entries, and returns what
/// is left in the installation folder because the installer did not put it there. Settings,
/// captures, and recordings stay.
pub fn uninstall(paths: &Paths, programs: &mut dyn Programs) -> Result<Vec<PathBuf>, Failure> {
    let _lock = paths.lock()?;
    if let Some(why) = cannot_remove(paths) {
        return Err(Failure::NotDone(why));
    }
    foreign_program(paths)?;
    if let Some(why) = programs.busy() {
        return Err(Failure::Busy(why));
    }
    if let Err(e) = programs.stop("uninstall") {
        programs.resume();
        return Err(Failure::NotDone(e));
    }
    let mut failed: Vec<String> = Vec::new();
    let mut note = |r: Result<(), String>| failed.extend(r.err());
    note(sys::delete_value(&paths.run_key, "Stillpoint"));
    for (at, ..) in shortcuts(paths) {
        note(remove_file(&at));
    }
    let _ = fs::remove_dir(&paths.start_menu);
    // Only what an installer created, never a folder unseen.
    let listed = records(&installed(paths).manifest).into_iter().map(|r| r.name).filter(|n| is_plain_name(n));
    let own: Vec<String> = PROGRAM_FILES.iter().map(|n| n.to_string()).chain(listed).collect();
    for name in &own {
        note(remove_file(&paths.install_dir.join(name)));
    }
    remove_leftovers(&paths.install_dir);
    for b in fs::read_dir(&paths.backups_dir).into_iter().flatten().flatten().map(|d| d.path()) {
        let ours = b.join("backup-manifest.json").is_file() || b.extension().is_some_and(|e| e == "partial");
        if b.is_dir() && ours {
            note(fs::remove_dir_all(&b).map_err(|e| format!("{}: {e}", b.display())));
        }
    }
    note(remove_file(&paths.journal()));
    let _ = fs::remove_file(paths.data_dir.join("runtime_status.json"));
    if failed.is_empty() {
        // Last, so that Installed Apps still offers it after a failure.
        failed.extend(remove_file(&paths.manifest()).err());
        failed.extend(sys::delete_key(&paths.uninstall_key).err());
    }
    for dir in [paths.install_dir.join("tools"), paths.install_dir.clone(), paths.backups_dir.clone()] {
        let _ = fs::remove_dir(dir); // only if empty
    }
    if !failed.is_empty() {
        return Err(Failure::Incomplete(format!("These parts could not be removed: {}", failed.join("; "))));
    }
    Ok(fs::read_dir(&paths.install_dir).into_iter().flatten().flatten().map(|f| f.path()).collect())
}

fn remove_file(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            let own = std::env::current_exe().is_ok_and(|me| same_path(&me, path));
            if own && step_aside(path) { Ok(()) } else { Err(format!("{}: {e}", path.display())) }
        }
        _ => Ok(()),
    }
}

/// Windows does not delete a running program, but lets it be moved. The removal runs in the
/// installed program itself, so that no copy of it has to be started: it moves itself into the
/// folder for temporary files, which Windows cleans up.
fn step_aside(path: &Path) -> bool {
    let aside = std::env::temp_dir().join(format!("stillpoint-removed-{}.tmp", now().0));
    fs::rename(path, &aside).is_ok_and(|()| {
        let _ = fs::remove_file(&aside);
        true
    })
}

/// Removes settings and what Stillpoint noted for itself. Captures and recordings stay.
pub fn forget_settings(paths: &Paths) -> Result<(), String> {
    let mut failed: Vec<String> = Vec::new();
    for name in data::OWN_FILES {
        failed.extend(remove_file(&paths.data_dir.join(name)).err());
    }
    let _ = fs::remove_dir(&paths.data_dir); // only if empty
    if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) }
}

#[cfg(test)]
mod tests;
