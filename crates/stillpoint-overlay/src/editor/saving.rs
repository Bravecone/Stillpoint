//! Saving a recording: a thread writes the new file while the editor stays usable. The document
//! is copied at the start, so what is edited meanwhile belongs to the next file.

use super::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};

use stillpoint_annotate::Kept;
use stillpoint_output::write_file_to_clipboard;
use stillpoint_record::{Export, Output, Stopped, export, replace};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

use crate::marks::VideoMarks;

/// The saving has got on, or has ended.
pub(super) const WM_SAVING: u32 = WM_APP + 2;
/// Checking and naming the file comes after the last picture.
const ENCODING: f64 = 97.0;

/// What the file is for.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Goal {
    /// This file, which may exist: Windows has asked then.
    Save(PathBuf),
    /// Beside the original, and on the clipboard.
    Copy,
    /// The opened file itself.
    Replace(PathBuf),
}

/// What waits for the end of the saving.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Then {
    Stay,
    Close,
    /// `EditorState::incoming` takes the place of the recording.
    Load,
}

pub(super) struct Saving {
    goal: Goal,
    percent: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    done: Receiver<Result<(PathBuf, f64), Stopped>>,
    worker: Option<std::thread::JoinHandle<()>>,
    pub then: Then,
    /// Edited since, so the file does not hold everything.
    pub changed: bool,
    /// Something else is open by now.
    pub other: bool,
}

impl Saving {
    pub fn percent(&self) -> u32 {
        self.percent.load(Ordering::Relaxed)
    }
}

impl Drop for Saving {
    /// The thread deletes its unfinished file, so the program waits for it.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn megabytes(path: &Path) -> String {
    let bytes = std::fs::metadata(path).map_or(0, |m| m.len());
    format!("{:.1} MB", (bytes as f64 / 1e6).max(0.1))
}

/// The tests never touch the user's clipboard.
fn to_clipboard(path: &Path) -> Result<(), String> {
    if cfg!(test) { Ok(()) } else { write_file_to_clipboard(path) }
}

/// The film strip and Windows may hold the opened file for a moment after it was closed.
fn replace_patiently(with: &Path, target: &Path) -> Result<(), String> {
    for _ in 0..60 {
        if replace(with, target).is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    replace(with, target)
}

impl EditorState {
    /// Nothing differs from the opened recording, not even the format.
    fn is_untouched(&self) -> bool {
        self.doc.kept().is_some_and(Kept::is_all) && self.doc.frame().is_none() && self.doc.items().is_empty() && self.export_percent == 100 && self.format == ExportFormat::Mp4
    }

    pub(super) fn start_saving(&mut self, goal: Goal) {
        self.finish_text_edit();
        self.pause();
        if self.saving.is_some() {
            return self.say("The last file is still being saved");
        }
        if self.crop_changes() {
            self.apply_crop();
        }
        let Some(from) = self.original_path.clone().filter(|_| self.clip.is_some()) else { return };
        let gif = self.format == ExportFormat::Gif && !matches!(goal, Goal::Replace(_));
        let unchanged = self.is_untouched();
        if unchanged && matches!(goal, Goal::Replace(_)) {
            return self.say("Nothing was changed");
        }
        let target = match &goal {
            Goal::Save(p) | Goal::Replace(p) => p.clone(),
            Goal::Copy => suggest_edited_copy_path(&from.with_extension(if gif { "gif" } else { "mp4" })),
        };
        let v = self.doc.frame().unwrap_or_else(|| {
            let (w, h) = self.image_size_f();
            RectF::normalized(0.0, 0.0, w, h)
        });
        // Video needs even sizes; only a foreign file can have others.
        let even = |v: f32| v as u32 & !1;
        let job = Export {
            output: if gif { Output::Gif } else { Output::Mp4 },
            from,
            spans: self.doc.kept().map(|k| k.spans().iter().map(|s| (s.from, s.to)).collect()).unwrap_or_default(),
            frame: (even(v.left), even(v.top), even(v.width()), even(v.height())),
            percent: self.export_percent,
            unchanged,
            dir: target.parent().unwrap_or(Path::new(".")).to_path_buf(),
            stem: target.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
        };
        let (send, done) = channel();
        let (percent, cancel) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        let (told, stop) = (percent.clone(), cancel.clone());
        let (doc, size) = (self.doc.clone(), self.clip.as_ref().map_or((0, 0), |c| c.size()));
        let window = self.hwnd.0 as isize;
        let tell = move || {
            let _ = unsafe { PostMessageW(Some(HWND(window as *mut c_void)), WM_SAVING, WPARAM(0), LPARAM(0)) };
        };
        let worker = std::thread::Builder::new().name("saving".into()).spawn(move || {
            let work = || {
                let saved = export(&job, |gpu| VideoMarks::new(gpu, size, &doc), |part| {
                    let now = (part * ENCODING) as u32;
                    if told.swap(now, Ordering::Relaxed) != now {
                        tell();
                    }
                    !stop.load(Ordering::Relaxed)
                })?;
                if stop.load(Ordering::Relaxed) {
                    let _ = std::fs::remove_file(&saved.path);
                    return Err(Stopped::Cancelled);
                }
                Ok((saved.path, saved.seconds))
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            let _ = send.send(result.unwrap_or_else(|_| Err("an internal error".into())));
            tell();
        });
        match worker {
            Ok(w) => {
                self.notice = false;
                self.saving = Some(Saving { goal, percent, cancel, done, worker: Some(w), then: Then::Stay, changed: false, other: false });
            }
            Err(e) => self.say(format!("Save failed: {e}")),
        }
    }

    pub(super) fn cancel_saving(&mut self) {
        if let Some(s) = &self.saving {
            s.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Copies the recording as a file, as Explorer does. Edits need a file first.
    pub(super) fn copy_recording(&mut self) {
        self.finish_text_edit();
        let ready = if self.is_untouched() && !self.crop_changes() {
            self.original_path.clone()
        } else {
            self.saved_copy_path.clone().filter(|p| !self.has_edits_to_lose() && p.exists())
        };
        match ready {
            Some(p) => match to_clipboard(&p) {
                Ok(()) => self.say(format!("Copied {} as a file", name(&p))),
                Err(e) => self.say(format!("Clipboard error: {e}")),
            },
            None => self.start_saving(Goal::Copy),
        }
    }

    /// Called for each [`WM_SAVING`].
    pub(super) fn saving_went_on(&mut self) {
        let Some(result) = self.saving.as_ref().and_then(|s| s.done.try_recv().ok()) else { return };
        let Some(mut s) = self.saving.take() else { return };
        if let Some(w) = s.worker.take() {
            let _ = w.join();
        }
        let saved = match result {
            Ok((path, seconds)) => self.put_in_place(&s, path, (seconds * 1e7) as i64),
            Err(Stopped::Cancelled) => {
                self.say("Saving was cancelled. No file was written.");
                false
            }
            Err(Stopped::Failed(e)) => {
                self.say(format!("Save failed: {e}"));
                false
            }
        };
        match s.then {
            Then::Load => {
                if let Some((content, path)) = self.incoming.take().filter(|_| saved && !self.has_edits_to_lose()) {
                    self.load_content(content, path);
                }
            }
            // Asks again if something was edited in the meantime.
            Then::Close if saved => {
                let _ = unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
            _ => {}
        }
    }

    /// Gives the finished file its place. False if the edits are not where they should be.
    fn put_in_place(&mut self, s: &Saving, path: PathBuf, length: i64) -> bool {
        let facts = |p: &Path| format!("{}, {}", clip::clock(length, 1), megabytes(p));
        let at = match &s.goal {
            Goal::Copy => {
                match to_clipboard(&path) {
                    Ok(()) => self.say(format!("Copied as a file and saved as {}: {}", name(&path), facts(&path))),
                    Err(e) => self.say(format!("Saved {}, but not copied: {e}", name(&path))),
                }
                path
            }
            Goal::Save(target) => {
                if path != *target {
                    if let Err(e) = replace(&path, target) {
                        self.say(format!("Saved as {} instead: {e}", name(&path)));
                        return false;
                    }
                }
                self.say(format!("Saved {}: {}", name(target), facts(target)));
                target.clone()
            }
            Goal::Replace(_) if s.changed && !s.other => {
                // Replacing would leave the newer edits without their recording.
                self.say(format!("You went on editing, so the original stays. The saved version is {}", name(&path)));
                return false;
            }
            Goal::Replace(original) => {
                let edits = (!s.other).then(|| (self.doc.clone(), self.clip.take().map_or(0, |c| c.position)));
                let replaced = replace_patiently(&path, original);
                if let Some((doc, position)) = edits {
                    match Clip::open(original, &self.gpu) {
                        Ok(c) => {
                            self.load_content(Content::Recording(Box::new(c)), Some(original.clone()));
                            if replaced.is_err() {
                                self.doc = doc;
                                self.has_unsaved_edits = true;
                                self.fit_to_window();
                                self.seek(position, true);
                            }
                        }
                        Err(e) => {
                            self.say(format!("The recording cannot be opened again: {e}"));
                            return false;
                        }
                    }
                }
                return match replaced {
                    Ok(()) => {
                        self.say(format!("Replaced {}: {}", name(original), facts(original)));
                        true
                    }
                    Err(e) => {
                        self.say(format!("The original could not be replaced, so your edits are in {}: {e}", name(&path)));
                        false
                    }
                };
            }
        };
        if !s.other {
            self.saved_copy_path = Some(at);
            if !s.changed {
                self.has_unsaved_edits = false;
            }
            self.update_window_title();
        }
        true
    }
}
