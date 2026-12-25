//! The recorder process (`stillpoint.exe --recorder`): one recording, then it exits.
//!
//! Commands arrive as JSON lines on standard input, events leave on standard output. When
//! the input closes, the tray host is gone: the recording is then stopped and finished, not
//! lost. The process is never restarted automatically.

use std::io::{BufRead, Write};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use stillpoint_core::Rect;
use stillpoint_core::recording::*;
use stillpoint_record::finish::{finish, fragment_path};
use stillpoint_record::{SoundSource, Control, Limits, MediaFoundation, Outcome, Prepared, disk_free_mb, file_limit_mb, first_picture, monitor_for, now};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, TerminateProcess};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::boundary::{Boundary, Phase};
use crate::recorder_ui::{Action, BarState, ControlBar};

const MSG_STARTED: u32 = WM_APP + 1;
/// The job is here, and the recording is about to start.
const MSG_PREPARING: u32 = WM_APP + 2;
/// Paused, resumed, or ending.
const MSG_CHANGED: u32 = WM_APP + 3;
/// The file is saved; nothing more is shown.
const MSG_SAVED: u32 = WM_APP + 4;
const WTS_SESSION_LOCK: usize = 7;
/// Ending a recording takes milliseconds. After this long the driver hangs, and the tray host
/// recovers the file once this process is gone.
const HANG: Duration = Duration::from_secs(30);

/// The preview takes a fraction of a second.
const PREVIEW_LIMIT: Duration = Duration::from_secs(3);

fn send(event: &RecorderEvent) {
    if let Ok(line) = serde_json::to_string(event) {
        let mut out = std::io::stdout().lock();
        // Nobody listens after the tray host has gone; the recording goes on to its end.
        let _ = writeln!(out, "{line}").and_then(|()| out.flush());
    }
}

/// Recording clock for the control bar, shared with the engine thread.
#[derive(Default)]
struct Clock {
    started: AtomicI64,
    /// Total length of finished pauses, and the start of the current one (0 = none).
    paused: AtomicI64,
    pause_began: AtomicI64,
}

impl Clock {
    fn seconds(&self) -> f64 {
        let begin = self.started.load(Ordering::SeqCst);
        if begin == 0 {
            return 0.0;
        }
        let end = match self.pause_began.load(Ordering::SeqCst) {
            0 => now(),
            p => p,
        };
        (end - begin - self.paused.load(Ordering::SeqCst)) as f64 / 1e7
    }
}

struct Shared {
    control: Control,
    clock: Clock,
    warning: AtomicBool,
    finishing: AtomicBool,
    ui_thread: u32,
}

impl Shared {
    fn post(&self, msg: u32) {
        let _ = unsafe { PostThreadMessageW(self.ui_thread, msg, WPARAM(0), LPARAM(0)) };
    }

    fn pause(&self, on: bool, reason: Option<&str>) {
        let c = &self.clock;
        if self.control.is_ending() || self.control.is_paused() == on || c.started.load(Ordering::SeqCst) == 0 {
            return;
        }
        self.control.pause(on);
        if on {
            c.pause_began.store(now(), Ordering::SeqCst);
            send(&RecorderEvent::Paused { reason: reason.map(Into::into) });
        } else {
            let began = c.pause_began.swap(0, Ordering::SeqCst);
            c.paused.fetch_add(now() - began, Ordering::SeqCst);
            send(&RecorderEvent::Resumed);
        }
        self.post(MSG_CHANGED);
    }

    fn stop(&self) {
        self.control.stop();
        self.post(MSG_CHANGED);
    }

    fn discard(&self) {
        self.control.discard();
        self.post(MSG_CHANGED);
    }

    fn state(&self) -> BarState {
        if self.finishing.load(Ordering::SeqCst) || self.control.is_ending() {
            BarState::Finishing
        } else if self.control.is_paused() {
            BarState::Paused
        } else {
            BarState::Recording
        }
    }
}

fn write_journal(path: &Path, fragment: &Path, stem: &str) -> Result<(), String> {
    let j = RecordingJournal { pid: std::process::id(), fragment: fragment.display().to_string(), stem: stem.into() };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, serde_json::to_string(&j).map_err(|e| e.to_string())?).map_err(|e| format!("recovery note: {e}"))
}

/// Overwritten by every recording. A recording is not worth less without it, so errors are ignored.
fn write_diagnostics(journal: &Path, plan: RecordingPlan, encoder: String, outcome: &Outcome) {
    let d = RecordingDiagnostics {
        version: stillpoint_core::version::FULL_VERSION.into(),
        encoder,
        plan,
        ended_by: outcome.reason,
        seconds: outcome.seconds,
        frames: outcome.frames.clone(),
        sound: outcome.sound.clone(),
    };
    if let Ok(text) = serde_json::to_string_pretty(&d) {
        let _ = std::fs::write(journal.with_file_name("last_recording.json"), text);
    }
}

fn finished(fragment: &Path, stem: &str, reserve_mb: u64, reason: StopReason, frames: FrameCounts, more: Option<String>) -> Result<FinishedRecording, String> {
    let f = finish(fragment, stem, reserve_mb)?;
    let notes: Vec<_> = [more, f.note].into_iter().flatten().collect();
    Ok(FinishedRecording {
        bytes: std::fs::metadata(&f.path).map_or(0, |m| m.len()),
        path: f.path.display().to_string(),
        seconds: f.seconds,
        reason,
        frames,
        note: (!notes.is_empty()).then(|| notes.join(" ")),
    })
}

fn record(prepared: &mut Prepared, job: &RecordingJob, shared: &Shared) -> Result<RecorderEvent, String> {
    let dir = Path::new(&job.directory);
    std::fs::create_dir_all(dir).map_err(|e| format!("The save folder cannot be used: {e}"))?;
    let needed = job.reserve_mb + 200;
    if let Some(free) = disk_free_mb(dir).filter(|free| *free < needed) {
        return Err(format!("Only {free} MB are free on the drive for recordings. At least {needed} MB are needed."));
    }
    let limits = Limits { max_seconds: job.max_minutes as u64 * 60, reserve_mb: job.reserve_mb, max_file_mb: file_limit_mb(dir) };
    let fragment = fragment_path(dir, &job.stem);
    let journal = Path::new(&job.journal);
    write_journal(journal, &fragment, &job.stem)?;
    let mut diagnostics = None;
    let result = prepared.record(
        &job.target,
        &job.options,
        &fragment,
        limits,
        &shared.control,
        &mut |plan, encoder| {
            shared.clock.started.store(now(), Ordering::SeqCst);
            diagnostics = Some((plan.clone(), encoder.to_string()));
            send(&RecorderEvent::Started { plan: plan.clone(), encoder: encoder.into() });
            shared.post(MSG_STARTED);
        },
        &mut |message| {
            shared.warning.store(true, Ordering::SeqCst);
            send(&RecorderEvent::Warning { message });
        },
    );
    shared.finishing.store(true, Ordering::SeqCst);
    shared.post(MSG_CHANGED);
    let forget = |event| {
        let _ = std::fs::remove_file(journal);
        Ok(event)
    };
    let outcome = match result {
        Ok(o) => o,
        Err(message) => {
            let _ = std::fs::remove_file(&fragment);
            let _ = std::fs::remove_file(journal);
            return if shared.control.is_discarded() { Ok(RecorderEvent::Discarded) } else { Err(message) };
        }
    };
    if shared.control.is_discarded() {
        let _ = std::fs::remove_file(&fragment);
        return forget(RecorderEvent::Discarded);
    }
    send(&RecorderEvent::Finishing);
    if let Some((plan, encoder)) = diagnostics {
        write_diagnostics(journal, plan, encoder, &outcome);
    }
    let left_out = (outcome.frames.missing_seconds > 0.0)
        .then(|| format!("The computer stood still: {:.0} seconds are missing.", outcome.frames.missing_seconds.ceil()));
    let more = [outcome.error, left_out, outcome.note].into_iter().flatten().reduce(|a, b| format!("{a} {b}"));
    let file = finished(&fragment, &job.stem, job.reserve_mb, outcome.reason, outcome.frames, more)
        // The journal goes too: a file that cannot be read now cannot be read later either.
        .map_err(|e| {
            let _ = std::fs::remove_file(journal);
            format!("{e} The unfinished file was kept: {}", fragment.display())
        })?;
    forget(RecorderEvent::Finished { file })
}

fn recover(journal: &Path) -> Result<RecorderEvent, String> {
    let _mf = MediaFoundation::start()?;
    let raw = std::fs::read_to_string(journal).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(journal);
    let j: RecordingJournal = serde_json::from_str(&raw).map_err(|e| format!("recovery note: {e}"))?;
    let fragment = PathBuf::from(&j.fragment);
    if std::fs::metadata(&fragment).map_or(0, |m| m.len()) == 0 {
        let _ = std::fs::remove_file(&fragment);
        return Ok(RecorderEvent::Discarded);
    }
    finished(&fragment, &j.stem, 200, StopReason::Recovered, FrameCounts::default(), None)
        .map(|file| RecorderEvent::Finished { file })
        .map_err(|e| format!("An interrupted recording could not be recovered: {e} The file was kept: {}", fragment.display()))
}

/// Reports the outcome, and then a small picture of the recording. The file is safe by then: if
/// the decoder hangs, this process simply ends without the picture.
fn report(event: &RecorderEvent, shared: &Shared) {
    send(event);
    if let RecorderEvent::Finished { file } = event {
        shared.post(MSG_SAVED);
        std::thread::spawn(|| {
            std::thread::sleep(PREVIEW_LIMIT);
            end_process(0);
        });
        match first_picture(Path::new(&file.path)) {
            Ok(preview) => send(&RecorderEvent::Preview { preview }),
            Err(e) => eprintln!("no preview: {e}"),
        }
    }
}

/// Ends this process without the usual exit, which would first run the clean-up code of the
/// graphics driver and could hang there. Call it only when the file is saved and reported, or
/// when the recovery note is still there, so that the tray host recovers the file.
/// On a busy computer, Windows itself can need seconds more to clear the process away.
fn end_process(code: u32) {
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), code) };
}

pub fn run() -> i32 {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
        // Creates this thread's message queue before other threads post to it.
        let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
    }
    let shared = Arc::new(Shared {
        control: Control::default(),
        clock: Clock::default(),
        warning: AtomicBool::new(false),
        finishing: AtomicBool::new(false),
        ui_thread: unsafe { GetCurrentThreadId() },
    });
    // What is recorded, whether it gets a frame, the theme, and what is heard.
    type Shown = (RecordingTarget, bool, Option<bool>, Vec<SoundSource>);
    let shown: Arc<Mutex<Option<Shown>>> = Arc::default();
    let (jobs, queue) = mpsc::channel::<Box<RecordingJob>>();

    std::thread::spawn({
        let (shared, shown) = (shared.clone(), shown.clone());
        let work = move || {
            let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
            // The slow part happens while the user is still selecting.
            let primary = monitor_for(Rect::new(0, 0, 1, 1)).map(|(m, _)| m);
            let mut prepared = primary.ok_or_else(|| "no screen".to_string()).and_then(Prepared::new);
            send(&RecorderEvent::Ready { pid: std::process::id() });
            if let Ok(job) = queue.recv() {
                let heard = [(job.options.system_sound, SoundSource::System), (job.options.microphone, SoundSource::Microphone)];
                let heard = heard.into_iter().filter_map(|(on, s)| on.then_some(s)).collect();
                *shown.lock().unwrap() = Some((job.target, job.show_frame, job.dark_theme, heard));
                shared.post(MSG_PREPARING);
                let result = prepared.as_mut().map_err(|e| e.clone()).and_then(|p| record(p, &job, &shared));
                report(&result.unwrap_or_else(|message| RecorderEvent::Failed { message }), &shared);
            }
            std::mem::forget(prepared);
        };
        // After an internal error nothing was reported, so the tray host recovers the file.
        move || end_process(if std::panic::catch_unwind(AssertUnwindSafe(work)).is_ok() { 0 } else { 4 })
    });

    std::thread::spawn({
        let shared = shared.clone();
        move || {
            let mut jobs = Some(jobs);
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                match serde_json::from_str::<RecorderCommand>(&line) {
                    Ok(RecorderCommand::Start { job }) => {
                        if let Some(j) = jobs.take() {
                            let _ = j.send(job);
                        }
                    }
                    Ok(RecorderCommand::Pause) => shared.pause(true, None),
                    Ok(RecorderCommand::Resume) => shared.pause(false, None),
                    Ok(RecorderCommand::Stop) => shared.stop(),
                    Ok(RecorderCommand::Discard) => shared.discard(),
                    Ok(RecorderCommand::Recover { journal }) => {
                        let result = recover(Path::new(&journal));
                        report(&result.unwrap_or_else(|message| RecorderEvent::Failed { message }), &shared);
                        break;
                    }
                    Ok(RecorderCommand::Quit) => break,
                    Err(e) => eprintln!("unknown command: {e}"),
                }
            }
            shared.stop();
        }
    });

    let mut bar: Option<Box<ControlBar>> = None;
    let mut frame: Option<Box<Boundary>> = None;
    let mut started = false;
    let mut ending_since: Option<Instant> = None;
    let timer = unsafe { SetTimer(None, 0, 250, None) };
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        match msg.message {
            // The selection has just closed; its frame stays without a visible gap.
            MSG_PREPARING if msg.hwnd.is_invalid() => {
                let dark = |theme: Option<bool>| theme.unwrap_or_else(stillpoint_windows::is_system_dark_mode);
                frame = shown.lock().unwrap().clone().filter(|s| s.1).and_then(|(t, _, theme, _)| {
                    Boundary::new(t, dark(theme)).map_err(|message| send(&RecorderEvent::Warning { message })).ok()
                });
                continue;
            }
            MSG_SAVED if msg.hwnd.is_invalid() => {
                (bar, frame) = (None, None);
                continue;
            }
            MSG_STARTED | MSG_CHANGED if msg.hwnd.is_invalid() => {
                if msg.message == MSG_STARTED {
                    started = true;
                    bar = shown.lock().unwrap().clone().and_then(|(t, _, _, heard)| open_bar(&t, &heard, &shared));
                }
                show(&shared, started, bar.as_deref_mut(), frame.as_deref());
                continue;
            }
            WM_TIMER if msg.hwnd.is_invalid() && msg.wParam.0 == timer => {
                let stuck = shared.control.is_ending() && !shared.finishing.load(Ordering::SeqCst);
                ending_since = stuck.then(|| ending_since.unwrap_or_else(Instant::now));
                if ending_since.is_some_and(|t| t.elapsed() > HANG) {
                    end_process(3);
                }
                show(&shared, started, bar.as_deref_mut(), frame.as_deref());
                continue;
            }
            _ => {}
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    0
}

/// Brings the bar and the frame up to date.
fn show(shared: &Shared, started: bool, bar: Option<&mut ControlBar>, frame: Option<&Boundary>) {
    let state = shared.state();
    if let Some(b) = bar {
        b.update(state, shared.clock.seconds(), shared.warning.load(Ordering::SeqCst), |s| shared.control.levels().take(s));
    }
    if let Some(f) = frame {
        f.set(match state {
            BarState::Finishing => Phase::Off,
            _ if !started => Phase::Preparing,
            BarState::Paused => Phase::Paused,
            BarState::Recording => Phase::Recording,
        });
    }
}

fn open_bar(target: &RecordingTarget, heard: &[SoundSource], shared: &Arc<Shared>) -> Option<Box<ControlBar>> {
    let (act, sys) = (shared.clone(), shared.clone());
    let bar = ControlBar::new(
        target,
        heard,
        Box::new(move |a| match a {
            Action::PauseOrResume => act.pause(!act.control.is_paused(), None),
            Action::Stop => act.stop(),
            Action::Discard => act.discard(),
        }),
        // The screen shows nothing useful while locked or asleep. The user continues by hand.
        Box::new(move |msg, wp, _| match msg {
            WM_POWERBROADCAST if wp.0 as u32 == PBT_APMSUSPEND => sys.pause(true, Some("The computer went to sleep")),
            WM_WTSSESSION_CHANGE if wp.0 == WTS_SESSION_LOCK => sys.pause(true, Some("The screen was locked")),
            _ => {}
        }),
    );
    match bar {
        Ok(b) => {
            let _ = unsafe { WTSRegisterSessionNotification(HWND(b.hwnd.0), NOTIFY_FOR_THIS_SESSION) };
            if !b.is_shown() {
                send(&RecorderEvent::Warning {
                    message: "The controls are hidden, because Windows would record them. Use the shortcut or the tray icon to stop.".into(),
                });
            }
            Some(b)
        }
        Err(message) => {
            send(&RecorderEvent::Warning { message });
            None
        }
    }
}
