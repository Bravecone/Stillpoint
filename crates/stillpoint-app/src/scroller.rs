//! The process of one scrolling capture (`stillpoint.exe --scroller`), then it exits.
//!
//! The job arrives as a JSON line on standard input, the outcome leaves on standard output. When
//! the input closes, the tray host is gone, and nothing remains of an unfinished capture.

use std::io::{BufRead, Write};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use stillpoint_core::protocol::{Preview, WorkerResponse};
use stillpoint_core::recording::RecordingTarget;
use stillpoint_core::scrolling::{ScrollCommand, ScrollEvent, ScrollJob};
use stillpoint_core::{FilenameContext, Rect, pattern_uses_process_name, pattern_uses_window_title};
use stillpoint_output::{BgraImage, copy_with_png, current_local_timestamp, save_png_pattern_collision_safe, write_bytes_atomic_clean};
use stillpoint_record::WindowPart;
use stillpoint_scroll::run::{Auto, Check, End, Hand, Page, Trouble, Verdict, Wish};
use stillpoint_scroll::spool::Spool;
use stillpoint_scroll::stitch::{Added, Sink, Stitcher};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, TerminateProcess};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::boundary::{Boundary, Phase};
use crate::scroll_drive::{LivePage, Watch, takes_messages};
use crate::scroller_ui::{Button, ScrollBar, Stage, View};

/// The job is here.
const MSG_JOB: u32 = WM_APP + 1;
/// Something to show has changed.
const MSG_CHANGED: u32 = WM_APP + 2;
/// The outcome is reported; nothing more is shown.
const MSG_DONE: u32 = WM_APP + 3;
const WTS_SESSION_LOCK: usize = 7;

pub const HAND_HINT: &str = "Scroll down slowly to the end, then press Finish.";
const LOST: &str = "This part does not fit. Scroll back a little, then go on more slowly.";
const CHANGED: &str = "The page changed while it was scrolled. Look the picture over before you use it.";
const MIXED: &str = "Something here does not scroll. Cancel, and mark only the part that scrolls.";
const MIXED_NOTE: &str = "Something that does not scroll is mixed into it. Mark only the part that scrolls.";
const NOTHING_MOVED: &str = "Nothing scrolled. Switch to Manual, or finish with this part.";

const TROUBLES: [(Trouble, &str); 8] = [
    (Trouble::NoFit, "The next part does not fit. Try again, or switch to Manual."),
    (Trouble::Elsewhere, "Scroll back to the last captured part, then try again."),
    (Trouble::NotShown, "Something else scrolls here, not the marked area."),
    (Trouble::AllAlike, "All rows look the same, so the parts cannot be joined safely."),
    (Trouble::TooLow, "The marked area is too low for the steps of this program."),
    (Trouble::TopNotReached, "The top was not reached. Try again to start from here."),
    (Trouble::Mixed, MIXED),
    (Trouble::Stuck, "The content stopped before its end. Try again, or switch to Manual."),
];

/// Every line the bar can show, for the test of its width.
#[cfg(test)]
pub fn messages() -> impl Iterator<Item = &'static str> {
    TROUBLES.iter().map(|t| t.1).chain([LOST, NOTHING_MOVED])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    Finish,
    Cancel,
    /// Between automatic and by hand
    Switch,
}

struct State {
    view: View,
    ask: Option<Ask>,
}

/// What the window and the capturing thread have in common.
pub struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    ui_thread: u32,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn view(&self) -> View {
        self.lock().view.clone()
    }

    fn change(&self, f: impl FnOnce(&mut State)) {
        let mut s = self.lock();
        let before = s.view.clone();
        f(&mut s);
        let differs = s.view != before;
        drop(s);
        self.changed.notify_all();
        if differs {
            self.post(MSG_CHANGED);
        }
    }

    fn post(&self, msg: u32) {
        let _ = unsafe { PostThreadMessageW(self.ui_thread, msg, WPARAM(0), LPARAM(0)) };
    }

    fn press(&self, b: Button) {
        self.change(|s| {
            let v = &mut s.view;
            match (b, v.stage) {
                (_, Stage::Finishing) => {}
                (Button::Automatic | Button::Manual, Stage::Setup) => v.hand = b == Button::Manual,
                (Button::FromTop, Stage::Setup) => v.from_top = !v.from_top,
                (Button::Start, Stage::Setup) => {
                    v.stage = Stage::Running;
                    v.message = None;
                }
                (Button::Pause, Stage::Running) => v.stage = Stage::Paused,
                (Button::Pause, Stage::Paused | Stage::Trouble) => {
                    (v.stage, v.message, v.warning) = (Stage::Running, None, false);
                }
                (Button::Switch, Stage::Paused | Stage::Trouble) => s.ask = Some(Ask::Switch),
                (Button::Finish, Stage::Running | Stage::Paused | Stage::Trouble) => s.ask = Some(Ask::Finish),
                (Button::Close | Button::Cancel, _) => s.ask = Some(Ask::Cancel),
                _ => {}
            }
        });
    }

    /// The shortcut: begins, and later finishes.
    fn advance(&self) {
        let stage = self.lock().view.stage;
        self.press(if stage == Stage::Setup { Button::Start } else { Button::Finish });
    }

    fn pause(&self) {
        if self.lock().view.stage == Stage::Running {
            self.press(Button::Pause);
        }
    }

    pub fn wish(&self) -> Wish {
        let s = self.lock();
        match (s.ask, s.view.stage) {
            (Some(_), _) => Wish::Stop,
            (None, Stage::Paused) => Wish::Pause,
            _ => Wish::GoOn,
        }
    }

    fn finishing(&self) -> bool {
        self.lock().ask == Some(Ask::Finish)
    }

    /// Waits, but not when something was asked for.
    pub fn wait(&self, time: Duration) {
        let end = Instant::now() + time;
        let mut s = self.lock();
        while s.ask.is_none() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            s = self.changed.wait_timeout(s, left).unwrap().0;
        }
    }

    /// Waits until the user has decided how to go on; `None` means as before.
    fn decision(&self, waiting: Stage) -> Option<Ask> {
        let mut s = self.lock();
        while s.ask.is_none() && s.view.stage == waiting {
            s = self.changed.wait(s).unwrap();
        }
        s.ask.take()
    }

    pub fn progress(&self, rows: usize, segments: usize) {
        self.change(|s| (s.view.rows, s.view.segments) = (rows, segments));
    }

    fn say(&self, message: Option<&str>, warning: bool) {
        self.change(|s| (s.view.message, s.view.warning) = (message.map(Into::into), warning));
    }

    fn trouble(&self, message: &str) {
        self.change(|s| {
            // Somebody may have decided a moment ago.
            if s.ask.is_none() {
                (s.view.stage, s.view.message, s.view.warning) = (Stage::Trouble, Some(message.into()), true);
            }
        });
    }
}

/// Writes the picture, and keeps its beginning for a small preview: of the whole, only a line
/// would be left.
struct Out {
    spool: Spool,
    head: Vec<u8>,
    most: usize,
}

impl Sink for Out {
    fn row(&mut self, bgra: &[u8]) -> Result<(), String> {
        if self.head.len() < self.most {
            self.head.extend_from_slice(bgra);
        }
        self.spool.row(bgra)
    }
}

/// The position can lag behind the picture.
const REST: Duration = Duration::from_millis(700);

/// Follows somebody who scrolls by hand. Whenever both rest, the picture is compared with the
/// position that the program tells; `changed` is set if they do not agree.
fn by_hand(page: &mut LivePage, early: Option<Watch>, out: &mut Stitcher<Out>, max_rows: usize, shared: &Shared, changed: &mut bool) -> Result<End, String> {
    let mut hand = Hand::default();
    let watch = page.watch_on(early)?;
    let (mut check, mut told) = (Check::default(), false);
    let (mut place, mut since) = (out.top(), Instant::now());
    shared.say(Some(HAND_HINT), false);
    loop {
        match page.wish() {
            Wish::Stop => {
                // The last part has not been compared yet.
                while shared.finishing() && watch.tells() && since.elapsed() < REST * 3 {
                    if let Some(row) = watch.at_rest(REST) {
                        *changed |= check.compare(out.top(), row) == Verdict::Changed;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                return Ok(End::Asked);
            }
            Wish::Pause => {
                page.nap(50);
                since = Instant::now();
                continue;
            }
            Wish::GoOn => {}
        }
        if out.top() != place {
            (place, since) = (out.top(), Instant::now());
        }
        if let Some(row) = Some(()).filter(|_| out.last().is_some() && since.elapsed() >= REST).and_then(|_| watch.at_rest(REST)) {
            match check.compare(place, row) {
                Verdict::LeftBehind => shared.say(Some(LOST), true),
                Verdict::Changed => *changed = true,
                _ => {}
            }
        }
        // The program says what scrolls a moment after the first picture.
        if out.pane().is_none() && let Some(p) = watch.pane().filter(|_| out.joined.is_empty() && !told) {
            told = true;
            if out.set_pane(p)? {
                hand = Hand::default();
            }
        }
        if out.is_mixed() {
            return Ok(End::Stopped(Trouble::Mixed));
        }
        let f = out.frame(page.picture()?)?;
        if out.height() + f.image.h * 4 / 5 > max_rows && out.last().is_some() {
            return Ok(End::Limit);
        }
        match hand.picture(out, f)? {
            Some(Added::Rows(_) | Added::Known) => {
                shared.say(Some(HAND_HINT), false);
                page.progress(out.height(), out.segments);
            }
            Some(Added::Lost | Added::Still(_)) if watch.at_rest(REST).is_some_and(|row| check.same_place(out.top(), row)) && hand.refresh(out) => {
                shared.say(Some(HAND_HINT), false);
            }
            Some(Added::Ambiguous(..) | Added::Lost) => shared.say(Some(LOST), true),
            Some(Added::Still(_)) | None => {}
        }
        page.nap(12);
    }
}

struct Done {
    path: PathBuf,
    rows: u32,
    preview: Option<Preview>,
    note: Option<String>,
}

/// `None` if it was cancelled.
fn capture(job: &ScrollJob, page: &mut LivePage, shared: &Shared) -> Result<Option<Done>, String> {
    // Asked already now, so that the answer is there when somebody begins to scroll by hand.
    let mut early = page.watch().ok();
    if shared.decision(Stage::Setup) == Some(Ask::Cancel) {
        return Ok(None);
    }
    send(&ScrollEvent::Started);
    let width = shared.view().width as usize;
    let max_rows = stillpoint_scroll::most_rows(width);
    let folder = Path::new(&job.folder);
    std::fs::create_dir_all(folder).map_err(|e| format!("temporary folder: {e}"))?;
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let path = folder.join(format!("scroll_{}_{time}.png", std::process::id()));
    let mut out = Stitcher::new(Out { spool: Spool::new(&path, width)?, head: Vec::new(), most: width * 4 * (width * 47 / 84).max(1) });
    let mut to_top = shared.view().from_top;
    let (mut note, mut changed, mut notch) = (None, false, 0.0f64);
    loop {
        let mut pending = 0;
        let end = if shared.view().hand {
            by_hand(page, early.take(), &mut out, max_rows, shared, &mut changed)
        } else {
            early = None;
            page.find_position().and_then(|()| {
                let mut auto = Auto::new(page, &mut out, max_rows);
                let first = if std::mem::take(&mut to_top) { auto.to_top()? } else { None };
                let end = first.map_or_else(|| auto.run(), Ok);
                changed |= auto.notes.changed;
                notch = notch.max(auto.notes.per_notch);
                pending = auto.notes.pending;
                end
            })
        };
        // What was turned last may not be in the picture yet.
        page.below = pending + if notch > 0.0 { (out.top() as f64 / notch).round() as i32 } else { 0 };
        shared.progress(out.height(), out.segments);
        match end {
            Ok(End::Reached) if out.segments > 1 => break,
            Ok(End::Reached) => shared.trouble(NOTHING_MOVED),
            Ok(End::Limit) => {
                note = Some("It ends at the largest possible height.".into());
                break;
            }
            Ok(End::Asked) => {}
            Ok(End::Stopped(t)) => shared.trouble(TROUBLES.iter().find(|m| m.0 == t).map_or(NOTHING_MOVED, |m| m.1)),
            Err(e) if out.last().is_none() => return Err(e),
            Err(e) => shared.trouble(&e),
        }
        match shared.decision(Stage::Trouble) {
            Some(Ask::Cancel) => return Ok(None),
            Some(Ask::Finish) if out.last().is_none() => return Ok(None),
            Some(Ask::Finish) => break,
            Some(Ask::Switch) => shared.change(|s| {
                s.view.hand = !s.view.hand;
                (s.view.stage, s.view.message, s.view.warning) = (Stage::Running, None, false);
            }),
            None => {}
        }
    }
    shared.change(|s| (s.view.stage, s.view.message, s.view.warning) = (Stage::Finishing, None, false));
    let (sink, _, mixed) = out.finish()?;
    let rows = sink.spool.finish()?;
    let head = sink.head;
    let preview = Preview::build(width as u32, (head.len() / width / 4) as u32, |x, y| {
        let at = (y as usize * width + x as usize) * 4;
        [head[at], head[at + 1], head[at + 2]]
    });
    let note = mixed.then(|| MIXED_NOTE.into()).or(note).or(changed.then(|| CHANGED.into()));
    Ok(Some(Done { path, rows, preview, note }))
}

/// Copies and saves it like every other capture. The editor opens it in any case.
fn deliver(job: &ScrollJob, area: Rect, done: Done) -> Result<ScrollEvent, String> {
    let (width, height) = (area.width() as u32, done.rows);
    let png = std::fs::read(&done.path).map_err(|e| format!("temporary file: {e}"))?;
    let clipboard = job.clipboard_enabled.then(|| BgraImage::load_from_file(&done.path).and_then(|i| copy_with_png(&i, &png)));
    let saved = job.auto_save_dir.as_deref().filter(|d| !d.trim().is_empty()).map(|dir| {
        let pattern = &job.filename_pattern;
        let (title, process) = (pattern_uses_window_title(pattern), pattern_uses_process_name(pattern));
        // Names are asked for only if the user's pattern contains them.
        let mut meta = Default::default();
        if title || process {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(HWND(job.window as _), Some(&mut pid)) };
            meta = stillpoint_windows::query_window_naming_metadata(job.window, pid, title, process);
        }
        let ctx = FilenameContext {
            prefix: &job.filename_prefix,
            timestamp: current_local_timestamp(),
            width,
            height,
            mode: "scrolling",
            window_title: meta.window_title.as_deref(),
            process_name: meta.process_name.as_deref(),
            counter: None,
        };
        save_png_pattern_collision_safe(Path::new(dir), pattern, &ctx, &png)
    });
    let is_saved = matches!(saved, Some(Ok(_)));
    let cached = !is_saved && write_bytes_atomic_clean(Path::new(&job.cache), &png).is_ok();
    let (saved_path, save_error) = match saved {
        Some(Ok(p)) => (Some(p.display().to_string()), None),
        Some(Err(e)) => (None, Some(e)),
        None => (None, None),
    };
    let result = WorkerResponse::Captured {
        rect: area,
        width,
        height,
        // The tray host knows it by this name.
        backend: "scrolling".into(),
        was_window_pick: false,
        annotate_mode: false,
        window_snap_ms: 0.0,
        freeze_ms: 0.0,
        overlay_setup_ms: 0.0,
        commit_to_output_ms: 0.0,
        png_bytes_len: png.len(),
        saved_path,
        clipboard_ok: matches!(clipboard, Some(Ok(()))),
        clipboard_error: clipboard.and_then(Result::err),
        save_error,
        annotation_count: 0,
        open_editor_path: Some(done.path.display().to_string()),
        last_capture_cache_path: cached.then(|| job.cache.clone()),
        preview: done.preview,
    };
    Ok(ScrollEvent::Captured { result: Box::new(result), note: done.note })
}

fn send(event: &ScrollEvent) {
    if let Ok(line) = serde_json::to_string(event) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}").and_then(|()| out.flush());
    }
}

fn work(job: &ScrollJob, shared: &Arc<Shared>) {
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let page = WindowPart::open(job.window, job.area).and_then(|part| {
        let area = part.area().ok_or("The window cannot be seen any more.")?;
        shared.change(|s| s.view.width = area.width() as u32);
        Ok((area, LivePage::open(job.window, part, shared.clone())))
    });
    let (area, mut page) = match page {
        Ok(p) => p,
        Err(message) => return send(&ScrollEvent::Failed { message }),
    };
    let event = match capture(job, &mut page, shared) {
        Ok(None) => Ok(ScrollEvent::Cancelled),
        Ok(Some(done)) => {
            let path = done.path.clone();
            deliver(job, area, done).inspect_err(|_| drop(std::fs::remove_file(path)))
        }
        Err(e) => Err(e),
    };
    // The last click was in this program, so it may pass on the right to come to the front.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    send(&event.unwrap_or_else(|message| ScrollEvent::Failed { message }));
    shared.post(MSG_DONE);
    page.restore();
}

fn window_rect(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r) }.ok().map(|()| r)
}

pub fn run() -> i32 {
    unsafe {
        // Creates this thread's message queue before other threads post to it.
        let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE);
    }
    let shared = Arc::new(Shared {
        state: Mutex::new(State { view: View::new(0, false), ask: None }),
        changed: Condvar::new(),
        ui_thread: unsafe { GetCurrentThreadId() },
    });
    let job: Arc<Mutex<Option<ScrollJob>>> = Arc::default();
    std::thread::spawn({
        let (shared, job) = (shared.clone(), job.clone());
        move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                match serde_json::from_str::<ScrollCommand>(&line) {
                    Ok(ScrollCommand::Start { job: j }) => {
                        if job.lock().unwrap().replace(*j).is_none() {
                            shared.post(MSG_JOB);
                        }
                    }
                    Ok(ScrollCommand::Advance) => shared.advance(),
                    Err(e) => eprintln!("unknown command: {e}"),
                }
            }
            if job.lock().unwrap().is_none() {
                end_process(0);
            }
            shared.press(Button::Cancel);
        }
    });

    let mut bar: Option<Box<ScrollBar>> = None;
    let mut frame: Option<Box<Boundary>> = None;
    // The window, where it was, and the marked area then.
    let mut marked: Option<(HWND, RECT, Rect, bool)> = None;
    let timer = unsafe { SetTimer(None, 0, 250, None) };
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        match msg.message {
            MSG_JOB if msg.hwnd.is_invalid() => {
                let Some(j) = job.lock().unwrap().clone() else { continue };
                let window = HWND(j.window as _);
                let dark = j.dark_theme.unwrap_or_else(stillpoint_windows::is_system_dark_mode);
                shared.change(|s| s.view = View::new(j.area.width() as u32, !takes_messages(window)));
                marked = window_rect(window).map(|r| (window, r, j.area, dark));
                frame = Boundary::new(RecordingTarget::Region { bounds: j.area }, dark).ok();
                match open_bar(j.area, dark, &shared) {
                    Ok(b) => bar = Some(b),
                    // Without controls it could not be ended.
                    Err(message) => {
                        send(&ScrollEvent::Failed { message });
                        end_process(1);
                    }
                }
                let shared = shared.clone();
                std::thread::spawn(move || {
                    let ok = std::panic::catch_unwind(AssertUnwindSafe(|| work(&j, &shared))).is_ok();
                    end_process(if ok { 0 } else { 4 });
                });
                continue;
            }
            MSG_CHANGED if msg.hwnd.is_invalid() => {
                let view = shared.view();
                if let Some(f) = &frame {
                    f.set(match view.stage {
                        Stage::Finishing => Phase::Off,
                        Stage::Paused | Stage::Trouble => Phase::Paused,
                        _ if view.warning => Phase::Paused,
                        _ => Phase::Preparing,
                    });
                }
                if let Some(b) = bar.as_mut() {
                    b.update(view);
                }
                continue;
            }
            MSG_DONE if msg.hwnd.is_invalid() => {
                (bar, frame, marked) = (None, None, None);
                continue;
            }
            WM_TIMER if msg.hwnd.is_invalid() && msg.wParam.0 == timer => {
                // The frame goes with the window.
                if let Some((window, was, area, dark)) = marked
                    && let Some(now) = window_rect(window).filter(|n| (n.left, n.top) != (was.left, was.top))
                    && !unsafe { IsIconic(window) }.as_bool()
                {
                    let (dx, dy) = (now.left - was.left, now.top - was.top);
                    let area = Rect::new(area.left + dx, area.top + dy, area.right + dx, area.bottom + dy);
                    marked = Some((window, now, area, dark));
                    frame = Boundary::new(RecordingTarget::Region { bounds: area }, dark).ok();
                    shared.post(MSG_CHANGED);
                }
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

fn open_bar(area: Rect, dark: bool, shared: &Arc<Shared>) -> Result<Box<ScrollBar>, String> {
    let (press, system) = (shared.clone(), shared.clone());
    let bar = ScrollBar::new(
        area,
        dark,
        shared.view(),
        Box::new(move |b| press.press(b)),
        // Windows stops drawing then, and a picture that does not change looks like the end.
        Box::new(move |msg, wp| match msg {
            WM_POWERBROADCAST if wp.0 as u32 == PBT_APMSUSPEND => system.pause(),
            WM_WTSSESSION_CHANGE if wp.0 == WTS_SESSION_LOCK => system.pause(),
            _ => {}
        }),
    )?;
    let _ = unsafe { WTSRegisterSessionNotification(bar.hwnd, NOTIFY_FOR_THIS_SESSION) };
    Ok(bar)
}

/// Without the clean-up code of the graphics driver, which could hang. Everything is saved or
/// deleted by then.
fn end_process(code: u32) {
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), code) };
}
