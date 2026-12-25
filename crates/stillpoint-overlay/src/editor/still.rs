//! "Remove still parts": a thread looks through the recording, and what it finds is cut out in one
//! step of Undo. Nothing is removed by itself, and every part can be brought back.

use super::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};

use stillpoint_annotate::Kept;
use stillpoint_record::{Look, Stopped, find_still};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

/// The search has got on, or has ended.
pub(super) const WM_LOOKING: u32 = WM_APP + 3;

pub(super) struct Looking {
    percent: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    done: Receiver<Result<Vec<(i64, i64)>, Stopped>>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// The document that was looked through.
    serial: u64,
}

impl Looking {
    pub fn percent(&self) -> u32 {
        self.percent.load(Ordering::Relaxed)
    }
}

impl Drop for Looking {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl EditorState {
    pub(super) fn look_for_still(&mut self) {
        self.finish_text_edit();
        self.pause();
        if self.looking.is_some() {
            return;
        }
        let (Some(from), Some(kept)) = (self.original_path.clone().filter(|_| self.clip.is_some()), self.doc.kept()) else { return };
        let (w, h) = self.image_size_f();
        let f = self.doc.frame().unwrap_or(RectF::normalized(0.0, 0.0, w, h));
        // What hides has to be there, but nobody has to have time to read it.
        let shown = self.doc.items().iter().filter(|i| !i.hides()).filter_map(|i| i.shown);
        let look = Look {
            from,
            spans: kept.spans().iter().map(|s| (s.from, s.to)).collect(),
            frame: (f.left as u32, f.top as u32, f.width() as u32, f.height() as u32),
            busy: shown.map(|s| (s.from, s.to)).collect(),
        };
        let (send, done) = channel();
        let (percent, cancel) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        let (told, stop, window) = (percent.clone(), cancel.clone(), self.hwnd.0 as isize);
        let tell = move || {
            let _ = unsafe { PostMessageW(Some(HWND(window as *mut c_void)), WM_LOOKING, WPARAM(0), LPARAM(0)) };
        };
        let worker = std::thread::Builder::new().name("looking".into()).spawn(move || {
            let work = || {
                find_still(&look, |part| {
                    let now = (part * 100.0) as u32;
                    if told.swap(now, Ordering::Relaxed) != now {
                        tell();
                    }
                    !stop.load(Ordering::Relaxed)
                })
            };
            let result = catch_unwind(AssertUnwindSafe(work));
            let _ = send.send(result.unwrap_or_else(|_| Err("an internal error".into())));
            tell();
        });
        match worker {
            Ok(w) => {
                self.notice = false;
                self.looking = Some(Looking { percent, cancel, done, worker: Some(w), serial: self.doc.edit_serial() });
            }
            Err(e) => self.say(format!("The recording cannot be looked through: {e}")),
        }
    }

    /// Called for each [`WM_LOOKING`].
    pub(super) fn looking_went_on(&mut self) {
        let Some(result) = self.looking.as_ref().and_then(|l| l.done.try_recv().ok()) else { return };
        let Some(l) = self.looking.take() else { return };
        match result {
            Ok(_) if l.serial != self.doc.edit_serial() => self.say("You went on editing, so nothing was removed. Try again when you are done."),
            Ok(parts) => {
                let length = |st: &Self| st.doc.kept().map_or(0, Kept::length);
                let before = length(self);
                self.change_kept(|k| parts.iter().fold(false, |any, p| k.cut(p.0, p.1) || any));
                let gone = before - length(self);
                if gone == 0 {
                    return self.say("Nothing to remove: no part without movement or sound lasts 2 seconds");
                }
                let what = if parts.len() == 1 { "1 still part".into() } else { format!("{} still parts", parts.len()) };
                self.say(format!("Removed {what}, {} s in all. Undo brings them back.", clip::seconds(gone)));
            }
            Err(Stopped::Cancelled) => self.say("Stopped. Nothing was removed."),
            Err(Stopped::Failed(e)) => self.say(format!("The recording cannot be looked through: {e}")),
        }
    }
}
