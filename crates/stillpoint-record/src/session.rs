//! The recording loop: one picture per tick from the newest captured frame.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use stillpoint_core::recording::{SoundFacts, FrameCounts, RecordingOptions, RecordingPlan, RecordingTarget, StopReason, plan};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::Media::MediaFoundation::IMFSample;
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetVolumeInformationW, GetVolumePathNameW};
use windows::Win32::System::Threading::*;
use windows::core::HSTRING;

use crate::capture::{Capture, Source};
use crate::encoder::{Encoder, Layout};
use crate::gpu::{Gpu, encoder_support, monitor_for, refresh_time};
use crate::late::LateFrames;
use crate::sound::{Levels, MICROPHONE_WITHIN, Sound};
use crate::{During, MediaFoundation, Res, now};

/// Told from other threads what the user wants.
#[derive(Default)]
pub struct Control {
    paused: AtomicBool,
    /// 0 = go on, 1 = stop and keep, 2 = stop and delete.
    end: AtomicU8,
    levels: Arc<Levels>,
}

impl Control {
    /// How loud the recorded sources are right now.
    pub fn levels(&self) -> &Levels {
        &self.levels
    }
    pub fn pause(&self, on: bool) {
        self.paused.store(on, Ordering::SeqCst);
    }
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }
    pub fn stop(&self) {
        let _ = self.end.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst);
    }
    pub fn discard(&self) {
        self.end.store(2, Ordering::SeqCst);
    }
    pub fn is_ending(&self) -> bool {
        self.end.load(Ordering::SeqCst) != 0
    }
    pub fn is_discarded(&self) -> bool {
        self.end.load(Ordering::SeqCst) == 2
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// 0 = none.
    pub max_seconds: u64,
    pub reserve_mb: u64,
    /// Largest file the drive allows, if it has a limit.
    pub max_file_mb: Option<u64>,
}

/// What happened, once a recording had started.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub reason: StopReason,
    /// Set when something failed; the file then ends without its closing part.
    pub error: Option<String>,
    pub seconds: f64,
    pub frames: FrameCounts,
    /// Something that is missing in the file although it was asked for.
    pub note: Option<String>,
    pub sound: Vec<SoundFacts>,
}

pub fn disk_free_mb(dir: &Path) -> Option<u64> {
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir), Some(&mut free), None, None) }.ok()?;
    Some(free >> 20)
}

/// FAT32 drives, common on USB sticks, hold files up to 4 GB.
pub fn file_limit_mb(dir: &Path) -> Option<u64> {
    let (mut root, mut kind) = ([0u16; 261], [0u16; 32]);
    unsafe {
        GetVolumePathNameW(&HSTRING::from(dir), &mut root).ok()?;
        GetVolumeInformationW(windows::core::PCWSTR(root.as_ptr()), None, None, None, None, Some(&mut kind)).ok()?;
    }
    String::from_utf16_lossy(&kind).starts_with("FAT").then_some(4000)
}

/// Watches the drive from a thread of its own. Windows usually answers within 0.1 ms, but on a
/// busy drive it can take seconds, and the recording must not wait for that.
struct DriveWatch {
    reason: Arc<AtomicU8>,
    thread: std::thread::Thread,
}

impl DriveWatch {
    const FULL: u8 = 1;
    const FILE_LIMIT: u8 = 2;
    const ENDED: u8 = 3;

    fn start(path: &Path, limits: Limits) -> Res<Self> {
        let reason = Arc::new(AtomicU8::new(0));
        let (seen, path) = (reason.clone(), path.to_path_buf());
        let watch = move || {
            while seen.load(Ordering::SeqCst) == 0 {
                let size = std::fs::metadata(&path).map_or(0, |m| m.len() >> 20);
                let found = if disk_free_mb(path.parent().unwrap_or(Path::new("."))).is_some_and(|free| free < limits.reserve_mb) {
                    Self::FULL
                } else if limits.max_file_mb.is_some_and(|max| size + 50 > max) {
                    Self::FILE_LIMIT
                } else {
                    std::thread::park_timeout(Duration::from_millis(500));
                    continue;
                };
                let _ = seen.compare_exchange(0, found, Ordering::SeqCst, Ordering::SeqCst);
            }
        };
        let thread = std::thread::Builder::new().name("drive".into()).spawn(watch).map_err(|e| format!("watching the drive: {e}"))?;
        Ok(Self { reason, thread: thread.thread().clone() })
    }

    fn ending(&self) -> Option<StopReason> {
        match self.reason.load(Ordering::SeqCst) {
            Self::FULL => Some(StopReason::DiskFull),
            Self::FILE_LIMIT => Some(StopReason::FileLimit),
            _ => None,
        }
    }
}

impl Drop for DriveWatch {
    /// Does not wait for the thread, which may itself be waiting for the drive.
    fn drop(&mut self) {
        self.reason.store(Self::ENDED, Ordering::SeqCst);
        self.thread.unpark();
    }
}

struct Timer(HANDLE);

impl Timer {
    fn new() -> Res<Self> {
        unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }
            .map(Self)
            .during("creating a timer")
    }
    fn wait_until(&self, at: i64) {
        let due = now() - at; // negative: relative time in the future
        if due < 0 {
            unsafe {
                let _ = SetWaitableTimer(self.0, &due, 0, None, None, false);
                WaitForSingleObject(self.0, 1000);
            }
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// An unchanged picture is written this often, instead of 30 or 60 times a second.
const STILL_INTERVAL: i64 = 1_000_000;
/// A longer hole than this, for example after sleep, is left out of the recording.
const GAP: i64 = 20_000_000;
/// A picture is recorded about this long after a program drew it: Windows first puts the screen
/// together, and then the picture waits for the next tick. Measured: 19 to 52 ms, half of them
/// below 33 ms. The sound is delayed as well, because sound ahead of the picture disturbs most.
const PICTURE_DELAY: i64 = 250_000;
const FIRST_FRAME_WITHIN: i64 = 40_000_000;

/// Everything slow that does not depend on the selection, done while the user selects.
pub struct Prepared {
    gpu: Gpu,
    monitor: HMONITOR,
    _mf: MediaFoundation,
}

impl Prepared {
    pub fn new(monitor: HMONITOR) -> Res<Self> {
        let _mf = MediaFoundation::start()?;
        Ok(Self { gpu: Gpu::for_monitor(monitor)?, monitor, _mf })
    }

    pub fn video_memory_mb(&self) -> Option<(u64, u64)> {
        self.gpu.video_memory_mb()
    }

    /// Records until told to stop. `started` is called once frames are being written,
    /// `warn` when the user should know something. An error means that nothing was recorded.
    pub fn record(
        &mut self,
        target: &RecordingTarget,
        options: &RecordingOptions,
        path: &Path,
        limits: Limits,
        control: &Control,
        started: &mut dyn FnMut(&RecordingPlan, &str),
        warn: &mut dyn FnMut(String),
    ) -> Res<Outcome> {
        if let Some((monitor, _)) = monitor_for(target.bounds()).filter(|(m, _)| *m != self.monitor) {
            self.gpu = Gpu::for_monitor(monitor)?;
            self.monitor = monitor;
        }
        let source = Source::open(target)?;
        let plan = plan(source.picture(), options, encoder_support(self.monitor)?)?;
        if let Some((free, _)) = self.gpu.video_memory_mb().filter(|(free, _)| *free < plan.video_memory_mb()) {
            warn(format!("Only {free} MB of graphics memory are free. The recording may stutter."));
        }
        // Opened early, so that the first moment of the video has its sound.
        let mut sound = Sound::start(options, &control.levels)?;
        let mut encoder = Encoder::new(&self.gpu, &plan, sound.is_some(), path)?;
        let refresh = refresh_time(self.monitor);
        let capture = Capture::start(&self.gpu, &source, plan.fps, options.show_pointer, move |a| LateFrames::new(refresh).is_late(a))?;
        let asked = now();
        while capture.newest().is_none() {
            if control.is_ending() || now() - asked > FIRST_FRAME_WITHIN || capture.closed.load(Ordering::SeqCst) {
                return Err("Windows delivered no picture. The window may be minimized or protected.".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // "Recording" is shown only when the first words will be heard as well.
        while sound.as_ref().is_some_and(Sound::is_opening) && now() - asked < MICROPHONE_WITHIN && !control.is_ending() {
            std::thread::sleep(Duration::from_millis(1));
        }
        started(&plan, &encoder.name);
        // Slightly ahead of ordinary work, so that a busy processor does not cost frames.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };

        let mut out = Outcome { reason: StopReason::User, error: None, seconds: 0.0, frames: FrameCounts::default(), note: None, sound: Vec::new() };
        let result = self.run(&mut encoder, &capture, &source, &plan, path, limits, control, sound.as_mut(), warn, &mut out);
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL) };
        drop(capture);
        let result = result.and_then(|reason| {
            if let Some(s) = &mut sound {
                s.finish(&mut |frames, first| encoder.write_sound(frames, first))?;
                out.note = s.missing();
                out.sound = s.facts();
            }
            Ok(reason)
        });
        let result = match result {
            Ok(reason) => unsafe { encoder.writer.Finalize() }.during("closing the file").map(|()| reason),
            Err(e) => Err(e),
        };
        match result {
            Ok(reason) => out.reason = reason,
            Err(e) => {
                out.reason = StopReason::Failure;
                out.error = Some(self.gpu.lost().map_or(e, |l| format!("The graphics driver was reset ({l}).")));
            }
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        encoder: &mut Encoder,
        capture: &Capture,
        source: &Source,
        plan: &RecordingPlan,
        path: &Path,
        limits: Limits,
        control: &Control,
        mut sound: Option<&mut Sound>,
        warn: &mut dyn FnMut(String),
        out: &mut Outcome,
    ) -> Res<StopReason> {
        let timer = Timer::new()?;
        let tick = 10_000_000 / plan.fps as i64;
        let start = now();
        let drive = DriveWatch::start(path, limits)?;
        let (mut n, mut paused) = (0i64, 0i64);
        let (mut last_shown, mut last_pts) = (0i64, i64::MIN / 2);
        // When the picture changed last, and the time before that.
        let mut changes = [i64::MIN / 2; 2];
        let (mut recent_lost, mut warned, mut moving) = (0u32, false, false);
        let mut late_frames = LateFrames::new(refresh_time(self.monitor));
        let mut next_check = start;
        // A frame is written when the next one is known, because only then is its duration known.
        let mut held: Option<(IMFSample, i64)> = None;
        let close = |encoder: &Encoder, held: Option<(IMFSample, i64)>, end: i64| match held {
            Some((s, pts)) => encoder.write(&s, pts, (end - pts).max(tick)),
            None => Ok(()),
        };
        loop {
            timer.wait_until(start + n * tick);
            let late = now() - (start + n * tick);
            if late > GAP {
                // The computer slept or stood still: leave the hole out.
                let ticks = late / tick;
                n += ticks;
                paused += ticks * tick;
                if !control.is_paused() {
                    out.frames.missing_seconds += (ticks * tick) as f64 / 1e7;
                }
                late_frames.held_up(now());
            }
            let ending = if control.is_ending() {
                Some(StopReason::User)
            } else if capture.closed.load(Ordering::SeqCst) || !source.exists() {
                Some(if source.crop.is_some() { StopReason::DisplayChanged } else { StopReason::WindowClosed })
            } else if now() >= next_check {
                next_check = now() + 5_000_000;
                if let Some(e) = self.gpu.lost() {
                    return Err(e);
                }
                drive.ending()
            } else {
                None
            };
            if control.is_paused() && ending.is_none() {
                n += 1;
                paused += tick;
                late_frames.held_up(now());
                continue;
            }
            let pts = n * tick - paused;
            n += 1;
            out.seconds = (pts + tick) as f64 / 1e7;
            if let Some(s) = &mut sound {
                s.keep(pts, tick, start + paused - PICTURE_DELAY);
                s.write(&mut |frames, first| encoder.write_sound(frames, first))?;
                s.messages().into_iter().for_each(&mut *warn);
            }
            let ending = ending.or_else(|| {
                (limits.max_seconds > 0 && out.seconds >= limits.max_seconds as f64).then_some(StopReason::TimeLimit)
            });

            // Held up for more than a frame: what was on the screen at this moment is gone. That
            // matters only if the picture was moving: two changes shortly after each other.
            let held_up = (tick + 1..=GAP).contains(&late);
            if !held_up {
                moving = pts - changes[1] <= 6 * tick;
            }
            let asked = now();
            let shown = capture.newest().unwrap_or(0);
            out.frames.missed_by_recorder += (shown == last_shown && held_up && moving) as u64;
            if held_up {
                late_frames.held_up(asked);
            } else if shown == last_shown {
                late_frames.nothing_new(asked);
            }
            late_frames.arrived(capture.take_late().into_iter());
            out.frames.late_from_windows_estimate = late_frames.count;
            // Catching up takes no time, so refreshing a still picture then would only fill the encoder.
            if shown == last_shown && (held_up || pts - last_pts < STILL_INTERVAL) && ending.is_none() {
                continue;
            }
            let Some(sample) = encoder.free_sample() else {
                if let Some(e) = self.gpu.lost() {
                    return Err(e);
                }
                if let Some(reason) = ending {
                    close(encoder, held, pts + tick)?;
                    return Ok(reason);
                }
                out.frames.missed_by_encoder += 1;
                recent_lost += 1;
                if recent_lost > plan.fps / 2 && !warned {
                    warned = true;
                    warn("The computer is too busy: frames are being lost.".into());
                }
                continue;
            };
            let changed = capture.with_latest(|tex, content, shown| {
                let mut desc = Default::default();
                unsafe { tex.GetDesc(&mut desc) };
                let texture = (desc.Width, desc.Height);
                let from = match source.crop {
                    Some(c) if content == source.size => c,
                    // A region on a screen with a new size is no longer the chosen region.
                    Some(_) => return Ok(None),
                    None => (0, 0, content.0.min(texture.0), content.1.min(texture.1)),
                };
                encoder.arrange(Layout { texture, from, to: plan.placement((from.2, from.3)) })?;
                encoder.convert(tex, &sample)?;
                Ok(Some(shown))
            })?;
            match changed.flatten() {
                Some(shown) => {
                    if shown != last_shown {
                        changes = [pts, changes[0]];
                    } else {
                        out.frames.repeated += 1;
                    }
                    last_shown = shown;
                }
                None => {
                    close(encoder, held, pts)?;
                    return Ok(StopReason::DisplayChanged);
                }
            }
            close(encoder, held.replace((sample, pts)), pts)?;
            last_pts = pts;
            out.frames.written += 1;
            if out.frames.written % plan.fps as u64 == 0 {
                recent_lost = 0;
            }
            if let Some(reason) = ending {
                close(encoder, held, pts + tick)?;
                return Ok(reason);
            }
        }
    }
}
