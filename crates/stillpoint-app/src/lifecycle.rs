//! A small local record of when the tray host started and why it ended (`lifecycle.json`).
//!
//! It is written only at a start, at an end, and at an internal error: no timer, no second
//! process, no sign of life. An end is *confirmed* when Stillpoint wrote it itself. A run without
//! an end is found by the next start and marked *inferred*; that entry names no cause.
//!
//! It holds fixed words, numbers, versions, and places in our own source, never paths, titles,
//! file names, or the text of an error. Failing to write it never affects a start or an end.

use std::cell::UnsafeCell;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use stillpoint_core::version;
use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, WriteFile,
};
use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::core::PCWSTR;

const FILE_NAME: &str = "lifecycle.json";
/// Written by the crash handler, which must not allocate; the next start moves it into the record.
const CRASH_FILE_NAME: &str = "lifecycle.crash";
const MAX_RUNS: usize = 20;
const MAX_INTERNAL_ERRORS: usize = 3;
/// A file larger than this was not written by us.
const MAX_FILE_BYTES: u64 = 64 * 1024;
/// Clock corrections move the calculated start of Windows a little.
const BOOT_TOLERANCE_SECS: u64 = 120;

/// Who asked the tray host to close: the argument after `--quit --reason`, and its record.
/// The position is sent with `WM_CLOSE`, so only append.
const QUIT_REASONS: [(&str, &str); 6] = [
    ("", "quit_command"),
    ("update", "quit_for_update"),
    ("restart", "quit_for_restart"),
    ("rollback", "quit_for_rollback"),
    ("uninstall", "quit_for_uninstall"),
    ("deploy", "quit_for_test_build"),
];
const QUIT_MESSAGE_BASE: usize = 0x5350_0000;

/// `WPARAM` for the `WM_CLOSE` that `--quit` sends.
pub fn quit_message(reason: Option<&str>) -> usize {
    let index = QUIT_REASONS.iter().position(|(arg, _)| Some(*arg) == reason).unwrap_or(0);
    QUIT_MESSAGE_BASE + index
}

/// The record for a received `WM_CLOSE`. Without our number, another program sent it.
pub fn close_reason(wparam: usize) -> &'static str {
    wparam
        .checked_sub(QUIT_MESSAGE_BASE)
        .and_then(|i| QUIT_REASONS.get(i))
        .map_or("close_request", |(_, reason)| reason)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Certainty {
    /// Written by Stillpoint when it happened, or by the user's own choice to replace it.
    Confirmed,
    /// Concluded by the next start because nothing was written.
    Inferred,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct End {
    certainty: Certainty,
    reason: String,
    /// When it ended; for an inferred end, when that was noticed.
    at: String,
    /// The step of the start that failed, or the place of a crash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    place: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    /// Only for an inferred end: Windows itself was started in between. An observation, no cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    windows_restarted: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct InternalError {
    at: String,
    place: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Run {
    started: String,
    version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    pid: u32,
    /// Seconds since 1970, and since Windows started: together they show a restart of Windows.
    unix: u64,
    uptime: u64,
    /// What did not work at the start although Stillpoint kept running.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    problems: Vec<String>,
    /// Errors in our own code that did not end the program.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    internal_errors: Vec<InternalError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<End>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    runs: Vec<Run>,
}

struct Now {
    text: String,
    unix: u64,
    uptime: u64,
}

impl Now {
    fn read() -> Self {
        let t = stillpoint_output::current_local_timestamp();
        Self {
            text: format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                t.year, t.month, t.day, t.hour, t.minute, t.second
            ),
            unix: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            uptime: unsafe { GetTickCount64() } / 1000,
        }
    }
}

/// What the crash handler left: process, exception code, place.
struct Crash {
    pid: u32,
    code: String,
    place: String,
}

impl Crash {
    fn parse(raw: &str) -> Option<Self> {
        let mut words = raw.split_whitespace();
        let hex = |w: &str| w.strip_prefix("0x").is_some_and(|h| u64::from_str_radix(h, 16).is_ok());
        let pid = words.next()?.parse().ok()?;
        let code = words.next().filter(|w| hex(w))?.to_string();
        let place = words.next().filter(|w| *w == "elsewhere" || hex(w))?;
        let place = if place == "elsewhere" { "outside stillpoint.exe".into() } else { format!("stillpoint.exe+{place}") };
        Some(Self { pid, code, place })
    }
}

impl Record {
    fn load(path: &Path) -> Self {
        let small = fs::metadata(path).is_ok_and(|m| m.len() <= MAX_FILE_BYTES);
        small
            .then(|| fs::read_to_string(path).ok())
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) {
        let Ok(body) = serde_json::to_string_pretty(self) else { return };
        let tmp = path.with_extension("json.tmp");
        if path.parent().is_some_and(|dir| fs::create_dir_all(dir).is_ok()) && fs::write(&tmp, body).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }

    /// Settles how the last run ended, then adds this one. `replaced` is a process that the user
    /// just chose to replace because it no longer answered.
    fn begin(&mut self, now: &Now, pid: u32, crash: Option<Crash>, replaced: Option<u32>) {
        if let Some(last) = self.runs.last_mut() {
            let crash = crash.filter(|c| c.pid == last.pid);
            let end = |certainty, reason: &str| End {
                certainty,
                reason: reason.into(),
                at: now.text.clone(),
                place: None,
                code: None,
                windows_restarted: None,
            };
            match (&last.end, crash) {
                (None, Some(c)) => {
                    last.end = Some(End { place: Some(c.place), code: Some(c.code), ..end(Certainty::Confirmed, "crash") });
                }
                (Some(_), Some(c)) => {
                    // It crashed while closing; the reason for closing stays.
                    last.internal_errors.truncate(MAX_INTERNAL_ERRORS - 1);
                    last.internal_errors
                        .push(InternalError { at: now.text.clone(), place: format!("crash while closing, {}, {}", c.code, c.place) });
                }
                (None, None) if replaced == Some(last.pid) => {
                    last.end = Some(end(Certainty::Confirmed, "replaced_not_responding"));
                }
                (None, None) => {
                    let boot = |unix: u64, uptime: u64| unix.saturating_sub(uptime);
                    let restarted = boot(now.unix, now.uptime) > boot(last.unix, last.uptime) + BOOT_TOLERANCE_SECS;
                    last.end = Some(End { windows_restarted: Some(restarted), ..end(Certainty::Inferred, "ended_without_a_record") });
                }
                (Some(_), None) => {}
            }
        }
        self.runs.push(Run {
            started: now.text.clone(),
            version: version::DISPLAY_VERSION.into(),
            channel: version::CHANNEL.filter(|c| !c.is_empty()).map(Into::into),
            pid,
            unix: now.unix,
            uptime: now.uptime,
            problems: Vec::new(),
            internal_errors: Vec::new(),
            end: None,
        });
        let surplus = self.runs.len().saturating_sub(MAX_RUNS);
        self.runs.drain(..surplus);
    }
}

struct Active {
    path: PathBuf,
    record: Record,
}

static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

/// Never waits: a second error while the record is being written is not worth a hang.
fn active() -> Option<MutexGuard<'static, Option<Active>>> {
    match ACTIVE.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

fn update(change: impl FnOnce(&mut Run) -> bool) {
    let Some(mut guard) = active() else { return };
    let Some(active) = guard.as_mut() else { return };
    if active.record.runs.last_mut().is_some_and(change) {
        active.record.save(&active.path);
    }
}

/// Records this start. Call it only while holding the single-instance lock.
pub fn begin(data_dir: &Path, replaced: Option<u32>) {
    let path = data_dir.join(FILE_NAME);
    let crash_path = data_dir.join(CRASH_FILE_NAME);
    let small = fs::metadata(&crash_path).is_ok_and(|m| m.len() < 256);
    let crash = small.then(|| fs::read_to_string(&crash_path).ok()).flatten().and_then(|raw| Crash::parse(&raw));
    let mut record = Record::load(&path);
    record.begin(&Now::read(), std::process::id(), crash, replaced);
    record.save(&path);
    let _ = fs::remove_file(&crash_path);
    if let Some(mut guard) = active() {
        *guard = Some(Active { path, record });
    }
    watch_for_errors(&crash_path);
}

/// A part of the start that failed without preventing it.
pub fn problem(what: &'static str) {
    update(|run| {
        let new = !run.problems.iter().any(|p| p == what);
        if new {
            run.problems.push(what.into());
        }
        new
    });
}

/// Passes `result` on. If it failed, records that the start failed at `step`.
pub fn step<T>(step: &'static str, result: Result<T, String>) -> Result<T, String> {
    let code = std::io::Error::last_os_error().raw_os_error().filter(|c| *c != 0);
    if result.is_err() {
        finish_with("start_failed", Some(step.into()), code.map(|c| c.to_string()));
    }
    result
}

/// Records a confirmed end. The latest reason counts.
pub fn finish(reason: &'static str) {
    finish_with(reason, None, None);
}

/// For an end that no reason was given for.
pub fn finish_if_open(reason: &'static str) {
    let open = active().is_some_and(|g| g.as_ref().and_then(|a| a.record.runs.last()).is_some_and(|r| r.end.is_none()));
    if open {
        finish(reason);
    }
}

fn finish_with(reason: &str, place: Option<String>, code: Option<String>) {
    let at = Now::read().text;
    update(|run| {
        run.end = Some(End { certainty: Certainty::Confirmed, reason: reason.into(), at, place, code, windows_restarted: None });
        true
    });
}

/// The record as text, oldest run first.
pub fn describe(data_dir: &Path) -> String {
    let record = Record::load(&data_dir.join(FILE_NAME));
    let mut out = String::new();
    for run in &record.runs {
        let _ = writeln!(out, "{}  started  {}, process {}", run.started, run.version, run.pid);
        for p in &run.problems {
            let _ = writeln!(out, "{:19}  problem  {}", "", p.replace('_', " "));
        }
        for e in &run.internal_errors {
            let _ = writeln!(out, "{}  error    {}", e.at, e.place);
        }
        match &run.end {
            None => {
                let _ = writeln!(out, "{:19}  no end recorded: still running, or ended since", "");
            }
            Some(end) => {
                let detail: Vec<String> = [
                    end.place.clone(),
                    end.code.as_ref().map(|c| format!("code {c}")),
                    end.windows_restarted.filter(|r| *r).map(|_| "Windows was started again in between".into()),
                ]
                .into_iter()
                .flatten()
                .collect();
                let (word, note) = match end.certainty {
                    Certainty::Confirmed => ("ended", ""),
                    Certainty::Inferred => ("noticed", " (inferred; time and cause unknown)"),
                };
                let _ = write!(out, "{}  {word:7}  {}{note}", end.at, end.reason.replace('_', " "));
                let _ = writeln!(out, "{}{}", if detail.is_empty() { "" } else { ": " }, detail.join(", "));
            }
        }
    }
    if out.is_empty() { "No starts recorded yet.\n".into() } else { out }
}

/// A source position without the folders of the computer that built it.
fn source_place(file: &str, line: u32) -> String {
    let file = file.replace('\\', "/");
    let short = file.rfind("crates/stillpoint-").map_or_else(|| file.rsplit('/').next().unwrap_or(""), |i| &file[i + 7..]);
    format!("{short}:{line}")
}

struct CrashInfo {
    path: Vec<u16>,
    image: std::ops::Range<usize>,
}

static CRASH_INFO: OnceLock<CrashInfo> = OnceLock::new();

fn watch_for_errors(crash_path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    let base = unsafe { GetModuleHandleW(None) }.map_or(0, |m| m.0 as usize);
    // SizeOfImage: e_lfanew at 0x3C, then 0x50 into the 64-bit PE header.
    let size = if base == 0 {
        0
    } else {
        unsafe {
            let header = base + *((base + 0x3C) as *const u32) as usize;
            *((header + 0x50) as *const u32) as usize
        }
    };
    let path = crash_path.as_os_str().encode_wide().chain([0]).collect();
    if CRASH_INFO.set(CrashInfo { path, image: base..base + size }).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(l) = info.location() {
            let error = InternalError { at: Now::read().text, place: source_place(l.file(), l.line()) };
            update(|run| {
                let room = run.internal_errors.len() < MAX_INTERNAL_ERRORS;
                if room {
                    run.internal_errors.push(error);
                }
                room
            });
        }
        previous(info);
    }));
    unsafe { SetUnhandledExceptionFilter(Some(on_crash)) };
}

/// Text in a fixed buffer: a crashing process must not allocate.
struct FixedText {
    bytes: [u8; 96],
    len: usize,
}

impl std::fmt::Write for FixedText {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let end = self.len + s.len();
        self.bytes.get_mut(self.len..end).ok_or(std::fmt::Error)?.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Leaves a note for the next start and lets Windows handle the crash as usual.
unsafe extern "system" fn on_crash(info: *const EXCEPTION_POINTERS) -> i32 {
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    struct Text(UnsafeCell<FixedText>);
    // SAFETY: Windows runs the filter for one crash; a second would only spoil the note.
    unsafe impl Sync for Text {}
    static TEXT: Text = Text(UnsafeCell::new(FixedText { bytes: [0; 96], len: 0 }));

    let Some(crash) = CRASH_INFO.get() else { return EXCEPTION_CONTINUE_SEARCH };
    unsafe {
        let Some(record) = info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        let text = &mut *TEXT.0.get();
        text.len = 0;
        let address = record.ExceptionAddress as usize;
        let _ = write!(text, "{} {:#010x} ", std::process::id(), record.ExceptionCode.0 as u32);
        let _ = if crash.image.contains(&address) {
            write!(text, "{:#x}", address - crash.image.start)
        } else {
            text.write_str("elsewhere")
        };
        if let Ok(file) = CreateFileW(
            PCWSTR(crash.path.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ,
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) {
            let _ = WriteFile(file, Some(&text.bytes[..text.len]), None, None);
            let _ = CloseHandle(file);
        }
    }
    EXCEPTION_CONTINUE_SEARCH
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(unix: u64, uptime: u64) -> Now {
        Now { text: format!("t{unix}"), unix, uptime }
    }

    fn last_end(r: &Record) -> &End {
        r.runs[r.runs.len() - 2].end.as_ref().unwrap()
    }

    #[test]
    fn a_missing_end_is_inferred_and_names_no_cause() {
        let mut r = Record::default();
        r.begin(&now(10_000, 60), 1, None, None);
        r.begin(&now(20_000, 10_060), 2, None, None);
        let end = last_end(&r);
        assert_eq!((end.certainty, end.reason.as_str()), (Certainty::Inferred, "ended_without_a_record"));
        assert_eq!(end.windows_restarted, Some(false));
        // Windows was started 60 s before this start, long after the last one.
        r.begin(&now(30_000, 60), 3, None, None);
        assert_eq!(last_end(&r).windows_restarted, Some(true));
    }

    #[test]
    fn a_confirmed_end_is_kept() {
        let mut r = Record::default();
        r.begin(&now(1, 1), 1, None, None);
        let end = End { certainty: Certainty::Confirmed, reason: "exit_menu".into(), at: "x".into(), place: None, code: None, windows_restarted: None };
        r.runs[0].end = Some(end.clone());
        r.begin(&now(2, 2), 2, None, None);
        assert_eq!(last_end(&r), &end);
        r.runs[1].end = Some(end.clone());
        r.begin(&now(3, 3), 3, Crash::parse("2 0xc0000005 elsewhere"), None);
        assert_eq!(last_end(&r), &end);
        assert!(r.runs[1].internal_errors[0].place.contains("while closing"));
    }

    #[test]
    fn crashes_and_replacements_belong_to_their_own_process() {
        let mut r = Record::default();
        r.begin(&now(1, 1), 1, None, None);
        r.begin(&now(2, 2), 2, Crash::parse("1 0xc0000005 0x1a2b"), None);
        let end = last_end(&r);
        assert_eq!((end.certainty, end.reason.as_str()), (Certainty::Confirmed, "crash"));
        assert_eq!((end.code.as_deref(), end.place.as_deref()), (Some("0xc0000005"), Some("stillpoint.exe+0x1a2b")));
        r.begin(&now(3, 3), 3, Crash::parse("99 0xc0000005 elsewhere"), Some(98));
        assert_eq!(last_end(&r).certainty, Certainty::Inferred);
        r.begin(&now(4, 4), 4, None, Some(3));
        assert_eq!(last_end(&r).reason, "replaced_not_responding");
        assert!(Crash::parse("1 C:\\Users\\someone secret").is_none());
    }

    #[test]
    fn the_record_stays_small_and_survives_a_damaged_file() {
        let dir = std::env::temp_dir().join(format!("stillpoint-lifecycle-{}", std::process::id()));
        let path = dir.join(FILE_NAME);
        let mut r = Record::default();
        for i in 0..50 {
            r.begin(&now(i, i), i as u32, None, None);
        }
        assert_eq!((r.runs.len(), r.runs[0].pid), (MAX_RUNS, 30));
        r.save(&path);
        assert_eq!(Record::load(&path), r);
        assert!(fs::metadata(&path).unwrap().len() < MAX_FILE_BYTES);
        fs::write(&path, "{ damaged").unwrap();
        assert_eq!(Record::load(&path), Record::default());
        fs::write(&path, vec![b' '; MAX_FILE_BYTES as usize + 1]).unwrap();
        assert_eq!(Record::load(&path), Record::default());
        fs::remove_dir_all(&dir).unwrap();
        // A record that cannot be written is no error.
        r.save(Path::new("Z:\\does\\not\\exist\\lifecycle.json"));
    }

    #[test]
    fn close_requests_are_told_apart() {
        assert_eq!(close_reason(quit_message(None)), "quit_command");
        assert_eq!(close_reason(quit_message(Some("nonsense"))), "quit_command");
        assert_eq!(close_reason(quit_message(Some("update"))), "quit_for_update");
        assert_eq!(close_reason(0), "close_request");
        assert_eq!(close_reason(QUIT_MESSAGE_BASE + QUIT_REASONS.len()), "close_request");
    }

    #[test]
    fn places_contain_no_folders_of_the_computer() {
        assert_eq!(source_place("stillpoint\\crates\\stillpoint-app\\src\\tray.rs", 7), "stillpoint-app/src/tray.rs:7");
        assert_eq!(source_place("C:\\Users\\someone\\x\\lib.rs", 7), "lib.rs:7");
    }
}
