//! An open recording: the picture shown, playing, the film strip, and what the time strip does.
//!
//! Times are in 100 ns from the start of the file ("source"); the clock shows the time in the
//! result, without the parts that are cut out. Nothing here changes the file.

use super::*;

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use stillpoint_annotate::{Kept, Moment};
use stillpoint_record::{Gpu, Heard, MediaFoundation, Picture, Source, Voice, now};
use viewfinder::{Shown as ShownMark, Time};
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_SHADER_RESOURCE, D3D11_USAGE_DEFAULT};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

pub(super) const SECOND: i64 = 10_000_000;
/// A small picture for the film strip is ready.
pub(super) const WM_FILM: u32 = WM_APP + 1;
/// The pointer rests while dragging through time: show exactly this moment.
pub(super) const REST_TIMER: usize = 3;
/// Exact pictures this quick are shown at every step of a drag, not only when it rests.
const QUICK: Duration = Duration::from_millis(25);
/// Dragging less than this on the film strip is a click.
const CLICK: i32 = 5;

/// Whether this file is opened as a recording.
pub(super) fn is_recording(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
}

/// `0:03.27`, or without the last digits.
pub(super) fn clock(time: i64, digits: usize) -> String {
    let unit = 10i64.pow(7 - digits as u32);
    let t = (time.max(0) + unit / 2) / unit;
    let per_second = 10i64.pow(digits as u32);
    let (s, rest) = (t / per_second, t % per_second);
    let start = format!("{}:{:02}", s / 60, s % 60);
    if digits == 0 { start } else { format!("{start}.{rest:0digits$}") }
}

/// Length of a part, short enough for a small button.
pub(super) fn seconds(length: i64) -> String {
    format!("{:.1}", length as f64 / SECOND as f64)
}

/// The picture on the canvas, copied out of the decoder's own memory.
struct Shown {
    picture: Picture,
    texture: ID3D11Texture2D,
    bitmap: ID2D1Bitmap1,
}

/// Small pictures along the time, made by a thread of their own.
#[derive(Default)]
struct Film {
    pictures: Vec<Option<ID2D1Bitmap1>>,
    /// Number and height the pictures were asked for.
    wanted: (usize, u32),
    coming: Option<(Receiver<(usize, BgraImage)>, Vec<Option<ID2D1Bitmap1>>)>,
}

/// Since when, and from which time of the result.
struct Play {
    since: i64,
    from: i64,
    /// Set as long as there is sound: then the pictures follow it.
    voice: Option<Voice>,
    /// Time of the result shown last.
    shown: i64,
}

/// A sound device that has not started after this long does not hold up the pictures.
const SILENT_AFTER: i64 = 2 * SECOND;

impl Play {
    /// Time of the result that is due at `at`, a time of [`now`].
    fn due(&mut self, at: i64) -> i64 {
        let by_clock = |p: &Self| p.from + (at - p.since).max(0);
        let due = match self.voice.as_ref().map(|v| v.heard(at)) {
            None => by_clock(self),
            Some(Heard::At(t)) => t,
            Some(Heard::NotYet) if at - self.since < SILENT_AFTER => self.from,
            Some(_) => {
                // Without sound it goes on from here.
                (self.voice, self.since, self.from) = (None, at, self.shown);
                self.from
            }
        };
        self.shown = due.max(self.shown);
        self.shown
    }
}

pub(super) struct Clip {
    source: Source,
    path: PathBuf,
    shown: Option<Shown>,
    pub position: i64,
    playing: Option<Play>,
    /// A stretch chosen on the film strip.
    pub range: Option<(i64, i64)>,
    /// While an end is being pulled: what would be kept.
    trimming: Option<Kept>,
    /// Only the key frame before the position is shown yet.
    rough: bool,
    exact_took: Duration,
    film: Film,
    // Last: Media Foundation must outlive the source.
    _mf: MediaFoundation,
}

/// What a drag on the time strip does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum TimeDrag {
    Seek,
    Select { from_x: i32, from: i64 },
    Start,
    End,
    /// The bar of a mark, by its middle or one of its ends. `was` is its time before.
    Mark { part: BarPart, from_x: i32, was: Span, changed: bool },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum BarPart {
    All,
    From,
    To,
}

/// Shorter than this nobody sees a mark.
const SHORTEST_MARK: i64 = SECOND / 10;
/// How long a new mark is there.
const NEW_MARK: i64 = 3 * SECOND;

fn small(px: &[u8], (w, h): (u32, u32), (tw, th): (u32, u32)) -> BgraImage {
    const N: u32 = 4; // Samples in each direction; enough for a strip 45 high.
    let mut bgra = Vec::with_capacity((tw * th * 4) as usize);
    for y in 0..th {
        for x in 0..tw {
            let mut sum = [0u32; 3];
            for i in 0..N * N {
                let sx = ((x * N + i % N) as u64 * w as u64 / (tw * N) as u64) as usize;
                let sy = ((y * N + i / N) as u64 * h as u64 / (th * N) as u64) as usize;
                let at = (sy * w as usize + sx) * 4;
                (0..3).for_each(|c| sum[c] += px[at + c] as u32);
            }
            bgra.extend(sum.map(|s| (s / (N * N)) as u8));
            bgra.push(255);
        }
    }
    BgraImage { width: tw, height: th, bgra }
}

/// Reads `count` pictures from the middle of equal parts. Ends early when nobody waits any more.
fn make_film(path: &Path, count: usize, height: u32, mut each: impl FnMut(usize, BgraImage) -> bool) -> Result<(), String> {
    let _mf = MediaFoundation::start()?;
    let gpu = Gpu::for_monitor(Default::default())?;
    let mut s = Source::open(path, &gpu.device)?;
    let (w, h) = s.size;
    let width = (height as u64 * w as u64 / h.max(1) as u64).clamp(1, 4096) as u32;
    for i in 0..count {
        let p = s.at(s.length * (2 * i as i64 + 1) / (2 * count as i64))?;
        if !each(i, small(&s.pixels(&p)?, (w, h), (width, height))) {
            break;
        }
    }
    Ok(())
}

impl Clip {
    pub fn open(path: &Path, gpu: &EditorGpu) -> Result<Self, String> {
        let mf = MediaFoundation::start()?;
        let source = Source::open(path, &gpu.d3d_device)?;
        let mut clip = Self {
            source,
            path: path.to_path_buf(),
            shown: None,
            position: 0,
            playing: None,
            range: None,
            trimming: None,
            rough: false,
            exact_took: Duration::ZERO,
            film: Film::default(),
            _mf: mf,
        };
        clip.show(gpu, 0, true)?;
        Ok(clip)
    }

    pub fn size(&self) -> (u32, u32) {
        self.source.size
    }

    pub fn length(&self) -> i64 {
        self.source.length
    }

    pub fn bitmap(&self) -> Option<&ID2D1Bitmap1> {
        self.shown.as_ref().map(|s| &s.bitmap)
    }

    pub fn is_playing(&self) -> bool {
        self.playing.is_some()
    }

    /// For the document: which marks are there now.
    pub fn moment(&self) -> Option<Moment> {
        let p = &self.shown.as_ref()?.picture;
        Some(Moment { at: self.position, picture: Span { from: p.time, to: p.time + p.duration } })
    }

    /// What is kept, also while an end is being pulled.
    pub fn kept<'a>(&'a self, doc: &'a AnnotationDocument) -> Option<&'a Kept> {
        self.trimming.as_ref().or(doc.kept())
    }

    /// The picture on the canvas for copying. Exact, even if a drag showed only a key frame.
    pub fn still(&self) -> Result<BgraImage, String> {
        let shown = self.shown.as_ref().ok_or("no picture")?;
        let (width, height) = self.source.size;
        Ok(BgraImage { width, height, bgra: self.source.pixels(&shown.picture)? })
    }

    /// Moves to `time`. Without `exact`, a slow recording first shows the key frame before it.
    fn show(&mut self, gpu: &EditorGpu, time: i64, exact: bool) -> Result<(), String> {
        self.position = time.clamp(0, (self.source.length - 1).max(0));
        let began = Instant::now();
        let exact = exact || self.exact_took < QUICK;
        let picture = if exact { self.source.at(self.position)? } else { self.source.near(self.position)? };
        self.rough = !exact;
        if exact {
            self.exact_took = began.elapsed();
        }
        if self.shown.as_ref().is_none_or(|s| s.picture.time != picture.time) {
            self.put(gpu, picture)?;
        }
        Ok(())
    }

    fn put(&mut self, gpu: &EditorGpu, picture: Picture) -> Result<(), String> {
        let shown = match self.shown.take() {
            Some(s) => Shown { picture, ..s },
            None => unsafe {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                picture.texture.GetDesc(&mut desc);
                desc = D3D11_TEXTURE2D_DESC {
                    Width: self.source.size.0,
                    Height: self.source.size.1,
                    MipLevels: 1,
                    ArraySize: 1,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                    ..desc
                };
                let mut texture = None;
                gpu.d3d_device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(|e| format!("picture memory: {e}"))?;
                let texture: ID3D11Texture2D = texture.ok_or("no picture memory")?;
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: desc.Format, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    ..Default::default()
                };
                let surface: IDXGISurface = texture.cast().map_err(|e| format!("picture memory: {e}"))?;
                let bitmap = gpu.ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props)).map_err(|e| format!("showing the picture: {e}"))?;
                Shown { picture, texture, bitmap }
            },
        };
        let part = windows::Win32::Graphics::Direct3D11::D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: self.source.size.0,
            bottom: self.source.size.1,
            back: 1,
        };
        unsafe {
            gpu.d3d_context.CopySubresourceRegion(&shown.texture, 0, 0, 0, 0, &shown.picture.texture, shown.picture.slice, Some(&part));
        }
        self.shown = Some(shown);
        Ok(())
    }

    /// Asks for the film strip in this size, unless it is there or on its way.
    pub fn want_film(&mut self, hwnd: HWND, count: usize, height: u32) {
        if self.film.wanted == (count, height) {
            return;
        }
        self.film.wanted = (count, height);
        let (send, receive) = channel();
        self.film.coming = Some((receive, vec![None; count]));
        let (path, window) = (self.path.clone(), hwnd.0 as isize);
        // Without the strip the editor still works, so a failure only leaves it empty.
        let _ = std::thread::Builder::new().name("film".into()).spawn(move || {
            make_film(&path, count, height, |i, picture| {
                let wanted = send.send((i, picture)).is_ok();
                let _ = unsafe { PostMessageW(Some(HWND(window as *mut c_void)), WM_FILM, WPARAM(0), LPARAM(0)) };
                wanted
            })
        });
    }

    /// Takes the pictures that are ready. The old strip stays until the new one is complete.
    pub fn take_film(&mut self, gpu: &EditorGpu) {
        let Some((coming, pictures)) = &mut self.film.coming else { return };
        while let Ok((i, picture)) = coming.try_recv() {
            pictures[i] = gpu.bitmap_of(&picture);
        }
        let complete = pictures.iter().all(Option::is_some);
        if complete || self.film.pictures.is_empty() || self.film.pictures.iter().any(Option::is_none) {
            self.film.pictures = pictures.clone();
        }
        if complete {
            self.film.coming = None;
        }
    }

    pub fn film(&self) -> &[Option<ID2D1Bitmap1>] {
        &self.film.pictures
    }
}

impl EditorState {
    /// For the layout.
    pub(super) fn time(&self) -> Option<Time> {
        let c = self.clip.as_ref()?;
        let mark = |i: &AnnotationItem| {
            let s = i.shown.unwrap_or(Span { from: 0, to: c.length() });
            ShownMark { id: i.id, color: i.color, hides: i.hides(), selected: self.doc.selected_id() == Some(i.id), from: s.from, to: s.to }
        };
        let marks = self.doc.items().iter().map(mark).collect();
        Some(Time { length: c.length(), kept: c.kept(&self.doc)?.spans().to_vec(), range: c.range, playing: c.is_playing(), marks })
    }

    /// Position in the result, and the length of the result.
    pub(super) fn result_time(&self) -> Option<(i64, i64)> {
        let c = self.clip.as_ref()?;
        let kept = c.kept(&self.doc)?;
        // Inside a removed part the clock stands where the result goes on.
        let next = kept.next(c.position).and_then(|t| kept.to_result(t));
        Some((next.unwrap_or(kept.length()), kept.length()))
    }

    /// Runs `f` with the clip and the graphics card; a problem is shown as a message.
    fn with_clip(&mut self, f: impl FnOnce(&mut Clip, &EditorGpu, &AnnotationDocument) -> Result<(), String>) {
        let Some(c) = &mut self.clip else { return };
        let done = f(c, &self.gpu, &self.doc);
        if done.is_err() {
            c.playing = None;
        }
        self.doc.look_at(c.moment());
        if let Err(e) = done {
            self.say(format!("The recording cannot be shown here: {e}"));
        }
    }

    pub(super) fn is_playing(&self) -> bool {
        self.clip.as_ref().is_some_and(|c| c.is_playing())
    }

    pub(super) fn pause(&mut self) {
        if let Some(c) = &mut self.clip {
            c.playing = None;
        }
    }

    pub(super) fn toggle_play(&mut self) {
        if self.is_playing() {
            return self.pause();
        }
        self.finish_text_edit();
        self.with_clip(|c, gpu, doc| {
            let Some(kept) = c.kept(doc) else { return Ok(()) };
            // At the end it starts again.
            let from = kept.next(c.position).and_then(|t| kept.to_result(t)).filter(|t| kept.length() - t > SECOND / 20).unwrap_or(0);
            let to = kept.to_source(from);
            let spans: Vec<_> = kept.spans().iter().map(|s| (s.from, s.to)).collect();
            c.range = None;
            c.show(gpu, to, true)?;
            let voice = c.source.has_sound.then(|| Voice::start(&c.path, &spans, from));
            c.playing = Some(Play { since: now(), from, voice, shown: from });
            Ok(())
        });
    }

    /// Shows what is due at `at`, a time of [`now`]. Called again and again while it plays.
    pub(super) fn play_on(&mut self, at: i64) {
        self.with_clip(|c, gpu, doc| {
            let Some(due) = c.playing.as_mut().map(|p| p.due(at)) else { return Ok(()) };
            let Some(kept) = c.kept(doc) else { return Ok(()) };
            let to = kept.to_source(due);
            if due >= kept.length() {
                c.playing = None;
            }
            c.show(gpu, to, true)
        });
    }

    /// Goes to a moment of the recording and stays there.
    pub(super) fn seek(&mut self, time: i64, exact: bool) {
        self.pause();
        self.with_clip(|c, gpu, _| c.show(gpu, time, exact));
        if self.clip.as_ref().is_some_and(|c| c.rough) {
            unsafe { SetTimer(Some(self.hwnd), REST_TIMER, 60, None) };
        }
    }

    /// Shows exactly the current moment, if a drag showed only a picture nearby.
    pub(super) fn sharpen(&mut self) {
        self.with_clip(|c, gpu, _| if c.rough { c.show(gpu, c.position, true) } else { Ok(()) });
    }

    /// One picture forward or back.
    pub(super) fn step_picture(&mut self, forward: bool) {
        let Some(p) = self.clip.as_ref().and_then(|c| c.shown.as_ref()).map(|s| (s.picture.time, s.picture.duration)) else {
            return;
        };
        self.seek(if forward { p.0 + p.1 + 1000 } else { p.0 - 10_000 }, true);
    }

    pub(super) fn step_time(&mut self, by: i64) {
        if let Some(c) = &self.clip {
            self.seek(c.position + by, true);
        }
    }

    pub(super) fn go_to_end(&mut self, end: bool) {
        if let Some((a, b)) = self.clip.as_ref().and_then(|c| c.kept(&self.doc)).map(Kept::ends) {
            self.seek(if end { b - 1 } else { a }, true);
        }
    }

    /// A press on the time strip. False if it was not on it.
    pub(super) fn time_press(&mut self, p: Point) -> bool {
        let (Some(strip), Some(drag)) = (self.layout.strip, self.time_hit(p)) else {
            return false;
        };
        self.finish_text_edit();
        match self.bar_at(p) {
            Some(id) => self.choose_mark(id),
            // The scale moves only through time, so that a chosen mark can be given another one.
            None if drag != TimeDrag::Seek => self.doc.select(None),
            None => {}
        }
        if let Some(c) = &mut self.clip {
            c.range = None;
        }
        unsafe { SetCapture(self.hwnd) };
        self.drag = CanvasDrag::Time(drag);
        match drag {
            TimeDrag::Start | TimeDrag::End | TimeDrag::Mark { .. } => self.pause(),
            _ => self.seek(strip.time_at(p.x), false),
        }
        true
    }

    /// What a press at `p` would do on the time strip.
    pub(super) fn time_hit(&self, p: Point) -> Option<TimeDrag> {
        let strip = self.layout.strip?;
        if strip.ruler.contains(p.x, p.y) {
            return Some(TimeDrag::Seek);
        }
        if p.y < strip.film.top || p.y >= strip.film.bottom {
            let bar = self.layout.bars.iter().rev().find(|b| Some(b.mark.id) == self.bar_at(p))?;
            let (m, r) = (bar.mark, bar.rect);
            // A short bar is only moved; its ends could not be told apart.
            let end = if r.width() as f32 >= 20.0 * self.scale { (6.0 * self.scale) as i32 } else { 0 };
            let part = if p.x < r.left + end { BarPart::From } else if p.x >= r.right - end { BarPart::To } else { BarPart::All };
            return Some(TimeDrag::Mark { part, from_x: p.x, was: Span { from: m.from, to: m.to }, changed: false });
        }
        // The ends win over the film; between two close ones, the nearer.
        let slack = (3.0 * self.scale) as i32;
        let beyond = |r: Rect| (r.left - p.x).max(p.x - r.right + 1).max(0);
        let (a, b) = (beyond(strip.grips.0), beyond(strip.grips.1));
        if a.min(b) <= slack {
            return Some(if a <= b { TimeDrag::Start } else { TimeDrag::End });
        }
        strip.film.contains(p.x, p.y).then(|| TimeDrag::Select { from_x: p.x, from: strip.time_at(p.x) })
    }

    /// The mark whose bar is at `p`, or so close that it is meant.
    fn bar_at(&self, p: Point) -> Option<u64> {
        let near = (1.5 * self.scale) as i32;
        let hit = |r: Rect| Rect::new(r.left - near, r.top - near, r.right + near, r.bottom + near).contains(p.x, p.y);
        let mut bars = self.layout.bars.iter().rev();
        bars.clone().find(|b| b.rect.contains(p.x, p.y)).or_else(|| bars.find(|b| hit(b.rect))).map(|b| b.mark.id)
    }

    /// Selects a mark and goes to where it is there.
    pub(super) fn choose_mark(&mut self, id: u64) {
        if self.active_tool == ToolKind::Crop {
            self.leave_crop(ToolKind::Select);
        }
        self.active_tool = ToolKind::Select;
        self.doc.select(Some(id));
        self.show_selected_mark();
    }

    /// Goes to the start of the selected mark if it is not there now.
    pub(super) fn show_selected_mark(&mut self) {
        let away = self.doc.selected_item().filter(|i| !self.doc.is_there(i)).and_then(|i| i.shown);
        if let Some(s) = away {
            self.seek(s.from, true);
        }
    }

    /// A time that begins where the recording stands and lasts this long in the result.
    fn time_from_here(&self, length: i64) -> Option<Span> {
        let (c, kept) = (self.clip.as_ref()?, self.doc.kept()?);
        Some(Span { from: c.position, to: kept.after(c.position, length) })
    }

    /// A mark just drawn on a recording is there for a while; one that hides, always: a secret that
    /// shows again unnoticed is worse than one hidden for too long.
    pub(super) fn give_time_to_new_mark(&mut self) {
        if self.doc.selected_item().is_none_or(|i| i.hides()) {
            return;
        }
        let Some(mut s) = self.time_from_here(NEW_MARK) else { return };
        if let Some(k) = self.doc.kept().filter(|k| k.within(s) < SECOND / 2) {
            // At the very end it begins a little earlier, or nobody would see it.
            s = Span { from: s.from.min(k.to_source(k.length() - SECOND / 2)), to: k.ends().1.max(s.to) };
        }
        self.doc.set_selected_shown(Some(s), false);
    }

    pub(super) fn show_selected(&mut self, how: ShownFor) {
        self.pause();
        let shown = match how {
            ShownFor::Always => None,
            ShownFor::ThreeSeconds => self.time_from_here(NEW_MARK),
            ShownFor::Rest => self.time_from_here(i64::MAX / 4),
        };
        if self.doc.set_selected_shown(shown, true) {
            self.mark_edited();
        }
    }

    pub(super) fn time_drag(&mut self, drag: TimeDrag, p: Point) {
        let Some(strip) = self.layout.strip else { return };
        let to = strip.time_at(p.x);
        match drag {
            TimeDrag::Seek => self.seek(to, false),
            TimeDrag::Select { from_x, from } => {
                if let Some(c) = &mut self.clip {
                    c.range = ((p.x - from_x).abs() > CLICK).then(|| (from.min(to), from.max(to)));
                }
                self.seek(to, false);
            }
            TimeDrag::Mark { part, from_x, was, changed } => {
                if !changed && (p.x - from_x).abs() <= 2 {
                    return;
                }
                let by = to - strip.time_at(from_x);
                let (a, b, least) = (was.from, was.to, SHORTEST_MARK.min(was.length()));
                let next = match part {
                    BarPart::All => {
                        let by = by.clamp(-a, (strip.length - b).max(-a));
                        Span { from: a + by, to: b + by }
                    }
                    BarPart::From => Span { from: (a + by).clamp(0, b - least), to: b },
                    BarPart::To => Span { from: a, to: (b + by).clamp(a + least, strip.length) },
                };
                if self.doc.set_selected_shown(Some(next), !changed) {
                    self.drag = CanvasDrag::Time(TimeDrag::Mark { part, from_x, was, changed: true });
                    self.mark_edited();
                    self.seek(if part == BarPart::To { next.to - 1 } else { next.from }, false);
                }
            }
            TimeDrag::Start | TimeDrag::End => {
                if let (Some(c), Some(kept)) = (&mut self.clip, self.doc.kept()) {
                    let ((a, b), mut next) = (kept.ends(), kept.clone());
                    if drag == TimeDrag::Start { next.set_ends(to, b) } else { next.set_ends(a, to) };
                    let (a, b) = next.ends();
                    c.trimming = Some(next);
                    self.seek(if drag == TimeDrag::Start { a } else { b - 1 }, false);
                }
            }
        }
    }

    pub(super) fn finish_time_drag(&mut self, drag: TimeDrag) {
        self.sharpen();
        let Some(c) = &mut self.clip else { return };
        if let Some(next) = c.trimming.take() {
            self.change_kept(|k| *k != next && { *k = next; true });
        } else if matches!(drag, TimeDrag::Select { .. }) && c.range.is_some() {
            self.menu = Menu::Range;
        }
    }

    /// Esc in the middle of a drag: nothing has happened.
    pub(super) fn abandon_time_drag(&mut self) {
        if let Some(c) = &mut self.clip {
            (c.trimming, c.range) = (None, None);
        }
        if matches!(self.drag, CanvasDrag::Time(TimeDrag::Mark { changed: true, .. })) && self.doc.undo() {
            self.doc.clear_redo();
        }
        self.sharpen();
    }

    pub(super) fn change_kept(&mut self, change: impl FnOnce(&mut Kept) -> bool) {
        if self.doc.change_kept(change) {
            self.mark_edited();
        }
    }

    /// Cuts the chosen stretch out, or everything else.
    pub(super) fn cut_range(&mut self, keep_it: bool) {
        self.pause();
        let Some((from, to)) = self.clip.as_mut().and_then(|c| c.range.take()) else {
            return;
        };
        let all_gone = std::cell::Cell::new(false);
        self.change_kept(|k| {
            let changed = if keep_it { k.trim(from, to) } else { k.cut(from, to) };
            all_gone.set(!changed && !keep_it && k.spans().iter().all(|s| s.from >= from && s.to <= to));
            changed
        });
        if all_gone.get() {
            self.say("Something has to stay of the recording");
        }
    }

    /// Takes the removed part that begins at `from` back in.
    pub(super) fn bring_back(&mut self, from: i64) {
        self.pause();
        self.change_kept(|k| {
            let next = k.spans().iter().map(|s| s.from).find(|f| *f > from).unwrap_or(k.source_length());
            k.restore(from, next)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stillpoint_record::sample;

    const SIZE: (u32, u32) = (640, 360);

    fn at(st: &EditorState, place: impl Fn(&viewfinder::Strip) -> (i32, i32)) -> LPARAM {
        let (x, y) = place(&st.layout.strip.expect("a time strip"));
        LPARAM(((y as isize) << 16) | (x as isize & 0xFFFF))
    }

    /// A real window on a private desktop and a real file: everything through window messages.
    /// The device is only pretended here; what is heard decides what is shown.
    #[test]
    fn pictures_follow_the_sound_and_go_on_without_it() {
        let mut p = Play { since: 100, from: 5 * SECOND, voice: None, shown: 5 * SECOND };
        assert_eq!(p.due(100 + SECOND), 6 * SECOND);
        assert_eq!(p.due(100), 6 * SECOND, "never back");
        // A file that cannot be read, as when the sound output is missing.
        p.voice = Some(Voice::start(Path::new("missing.mp4"), &[(0, SECOND)], 0));
        for _ in 0..500 {
            if p.voice.as_ref().is_some_and(|v| v.heard(0) == Heard::Failed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let at = 50 * SECOND;
        assert_eq!((p.due(at), p.due(at + SECOND)), (6 * SECOND, 7 * SECOND), "no jump");
        assert!(p.voice.is_none());

        let _mf = MediaFoundation::start().unwrap();
        let dir = std::env::temp_dir().join(format!("stillpoint-heard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        if let Some(path) = sample::write(&dir, "sound", SIZE, &sample::uneven(60), true).unwrap() {
            let began = now();
            let mut p = Play { since: began, from: SECOND, voice: Some(Voice::start(&path, &[(0, 2 * SECOND)], SECOND)), shown: SECOND };
            while p.due(now()) < SECOND + SECOND / 2 {
                assert!(p.voice.is_some() && now() - began < 10 * SECOND);
                std::thread::sleep(Duration::from_millis(2));
            }
            drop(p);
            std::thread::sleep(Duration::from_millis(100));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_recording_opens_plays_and_is_cut() {
        on_private_desktop(recording_workflow).unwrap();
    }

    fn recording_workflow() {
        let dir = std::env::temp_dir().join(format!("stillpoint-clip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let times = sample::uneven(200);
        let end = times[199].0 + times[199].1;
        let Some(path) = sample::write(&dir, "sample", SIZE, &times, false).unwrap() else {
            return;
        };
        let before = std::fs::read(&path).unwrap();
        let opts = EditorLaunchOptions { source_path: Some(path.clone()), dark_theme: Some(true), ..Default::default() };
        let (hwnd, state) = create_editor_state(opts, false).unwrap();
        let raw = Box::into_raw(state);
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize) };
        // Read again after every message: the window changes it.
        let st = || unsafe { &mut *raw };
        let send = |msg, w: usize, l: LPARAM| unsafe { SendMessageW(hwnd, msg, Some(WPARAM(w)), Some(l)) };
        let shown = || sample::number(&st().clip.as_ref().unwrap().still().unwrap().bgra, SIZE);
        let key = |vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| send(WM_KEYDOWN, vk.0 as usize, LPARAM(0));
        let drag = |from: LPARAM, to: LPARAM| {
            send(WM_LBUTTONDOWN, 0, from);
            send(WM_MOUSEMOVE, 0, to);
            send(WM_LBUTTONUP, 0, to);
        };
        let spans = || st().doc.kept().unwrap().spans().to_vec();
        let picture = |name: &str| {
            st().render_frame(false);
            check_controls(&st().layout, st().gpu.width, st().gpu.height).unwrap_or_else(|e| panic!("{name}: {e}"));
            selftest::dump_backbuffer_if_requested(st(), name).unwrap();
        };
        use selftest::check_controls;

        assert!(st().clip.is_some(), "{}", st().status_text);
        assert_eq!((st().image_dims(), shown(), st().has_edits_to_lose()), (SIZE, 0, false));
        // The film arrives by messages from its thread.
        let film = |st: &EditorState| st.clip.as_ref().unwrap().film().iter().filter(|p| p.is_some()).count();
        let mut msg = MSG::default();
        for _ in 0..500 {
            while unsafe { PeekMessageW(&mut msg, Some(hwnd), WM_FILM, WM_FILM, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            }
            if film(st()) > 0 && film(st()) == st().clip.as_ref().unwrap().film().len() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(film(st()) >= 4, "the film has {} pictures", film(st()));
        picture("clip_open");

        // The scale moves through time, exactly.
        for n in [100usize, 7, 160] {
            let to = at(st(), |s| (s.x_of(times[n].0 + times[n].1 / 2), s.ruler.top + 2));
            let want = st().layout.strip.unwrap().time_at(loword(to));
            send(WM_LBUTTONDOWN, 0, to);
            send(WM_LBUTTONUP, 0, to);
            assert_eq!(shown(), times.iter().rposition(|t| t.0 <= want + 5000).unwrap(), "moved to {want}");
        }
        // Arrow keys go picture by picture, also over the long one.
        st().seek(times[38].0, true);
        for n in [39, 40, 41] {
            key(VK_RIGHT);
            assert_eq!(shown(), n);
        }
        for n in [40, 39, 38] {
            key(VK_LEFT);
            assert_eq!(shown(), n);
        }
        assert!(!st().doc.can_undo(), "looking changes nothing");

        // Choosing a stretch, then cutting it out.
        let film_y = |s: &viewfinder::Strip| (s.film.top + s.film.bottom) / 2;
        let place = |t: i64| at(st(), |s| (s.x_of(t), film_y(s)));
        drag(place(2 * SECOND), place(3 * SECOND));
        assert_eq!(st().menu, Menu::Range);
        picture("clip_range");
        let cut = st().layout.controls.iter().find(|c| c.action == Some(EditorAction::CutOut)).unwrap().rect;
        send(WM_LBUTTONDOWN, 0, LPARAM((((cut.top + 9) as isize) << 16) | (cut.left + 9) as isize));
        send(WM_LBUTTONUP, 0, LPARAM(0));
        let near = |a: i64, b: i64| (a - b).abs() < SECOND / 25;
        let s = spans();
        assert!(s.len() == 2 && near(s[0].to, 2 * SECOND) && near(s[1].from, 3 * SECOND), "{s:?}");
        assert!(st().has_edits_to_lose() && st().menu == Menu::None);

        // Pulling the start, with Undo as one step.
        let grip = at(st(), |s| (s.grips.0.left + 3, film_y(s)));
        send(WM_LBUTTONDOWN, 0, grip);
        for t in [SECOND / 2, SECOND, SECOND * 3 / 2, SECOND] {
            send(WM_MOUSEMOVE, 0, place(t));
        }
        assert_eq!(spans()[0].from, 0, "nothing is decided before letting go");
        send(WM_LBUTTONUP, 0, place(SECOND));
        assert!(near(spans()[0].from, SECOND) && spans().len() == 2);
        picture("clip_cut");
        let kept = st().doc.kept().unwrap().clone();
        assert!(near(kept.length(), end - 2 * SECOND));

        // Playing leaves out what is cut out and stops at the end.
        st().go_to_end(false);
        st().toggle_play();
        assert!(st().is_playing());
        let since = st().clip.as_ref().unwrap().playing.as_ref().unwrap().since;
        for step in 0..100i64 {
            let due = step * SECOND / 13;
            st().play_on(since + due);
            if due >= kept.length() {
                break;
            }
            let want = kept.to_source(due);
            assert_eq!(st().clip.as_ref().unwrap().position, want);
            assert_eq!(shown(), times.iter().rposition(|t| t.0 <= want + 5000).unwrap(), "playing at {due}");
        }
        assert!(!st().is_playing() && shown() == 199, "stops with the last picture");

        // Bringing back, and one history for everything.
        let gap = st().layout.controls.iter().find(|c| matches!(c.action, Some(EditorAction::BringBack(_)))).unwrap().clone();
        send(WM_LBUTTONDOWN, 0, LPARAM((((gap.rect.top + 9) as isize) << 16) | (gap.rect.left + 2) as isize));
        send(WM_LBUTTONUP, 0, LPARAM(0));
        assert!(spans().len() == 1 && near(spans()[0].from, SECOND), "{:?}", spans());
        st().handle_action(EditorAction::SelectTool(ToolKind::Crop));
        st().pending_crop = Some(RectF::normalized(101.0, 51.0, 420.0, 300.0));
        key(VK_RETURN);
        assert_eq!((st().image_dims(), st().doc.frame().map(|f| (f.left, f.top))), ((320, 250), Some((100.0, 50.0))), "even sizes");
        let copy = st().export_image().unwrap();
        assert_eq!((copy.width, copy.height), (320, 250));
        picture("clip_cropped");
        // A mark lies where it was drawn, although the canvas shows only a part.
        let (ox, oy) = st().image_origin();
        let z = st().zoom;
        let on = |x: f32, y: f32| LPARAM((((oy + y * z) as isize) << 16) | (ox + x * z) as isize);
        st().handle_action(EditorAction::SelectTool(ToolKind::Rect));
        drag(on(150.0, 100.0), on(250.0, 200.0));
        let b = st().doc.items()[0].clone();
        let AnnotationShape::Rect { rect, .. } = b.shape else { panic!("{b:?}") };
        assert!((rect.left - 150.0).abs() < 2.0 && (rect.bottom - 200.0).abs() < 2.0, "{rect:?}");
        for _ in 0..5 {
            assert!(st().can_undo());
            st().undo();
        }
        assert!(st().doc.kept().unwrap().is_all() && st().doc.items().is_empty() && !st().can_undo());
        assert_eq!(st().image_dims(), SIZE);

        // Saving, with the thread's messages delivered as in the program.
        let wait = || {
            let began = Instant::now();
            while st().saving.is_some() {
                assert!(began.elapsed() < Duration::from_secs(60), "saving takes too long");
                while unsafe { PeekMessageW(&mut MSG::default(), Some(hwnd), saving::WM_SAVING, saving::WM_SAVING, PM_REMOVE) }.as_bool() {
                    send(saving::WM_SAVING, 0, LPARAM(0));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let files = || {
            let mut v: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
            v.sort();
            v
        };
        let gpu = Gpu::for_monitor(Default::default()).unwrap();
        // Size, length, and the number of the picture at a time.
        let look = |name: &str, at: i64| {
            let mut s = Source::open(&dir.join(name), &gpu.device).unwrap();
            let p = s.at(at).unwrap();
            (s.size, s.length, sample::number(&s.pixels(&p).unwrap(), s.size))
        };

        // Untouched, a copy is the same file, and Copy needs none.
        st().copy_recording();
        assert!(st().saving.is_none() && files() == ["sample.mp4"], "{}", st().status_text);
        st().save_flattened_to(&dir.join("same.mp4"), false);
        wait();
        assert!(std::fs::read(dir.join("same.mp4")).unwrap() == before, "{}", st().status_text);
        std::fs::remove_file(dir.join("same.mp4")).unwrap();

        // With a cut, a mark, and half the size, over a file that exists.
        st().change_kept(|k| k.cut(SECOND, 2 * SECOND));
        st().handle_action(EditorAction::SelectTool(ToolKind::Rect));
        drag(on(150.0, 200.0), on(250.0, 300.0));
        st().handle_action(EditorAction::SetExportSize(50));
        st().menu = Menu::Output;
        picture("clip_menu");
        st().menu = Menu::None;
        std::fs::write(dir.join("half.mp4"), b"old").unwrap();
        st().save_flattened_to(&dir.join("half.mp4"), false);
        picture("clip_saving");
        assert!(st().layout.controls.iter().any(|c| c.action == Some(EditorAction::CancelSaving)));
        wait();
        assert_eq!(files(), ["half.mp4", "sample.mp4"], "{}", st().status_text);
        let (size, length, n) = look("half.mp4", 3 * SECOND);
        assert!(size == (320, 180) && near(length, end - SECOND), "{size:?} {length}");
        assert_eq!(n, times.iter().rposition(|t| t.0 <= 4 * SECOND).unwrap());
        assert!(!st().has_edits_to_lose(), "saved");
        picture("clip_saved");
        // Copy uses the file that is there.
        st().copy_recording();
        assert!(st().saving.is_none() && files().len() == 2);

        // Cancelled at once, and closing the window in the middle: nothing is left behind.
        st().handle_action(EditorAction::SetExportSize(100));
        st().change_kept(|k| k.cut(5 * SECOND, 6 * SECOND));
        st().copy_recording();
        st().cancel_saving();
        wait();
        assert!(files().len() == 2 && st().has_edits_to_lose(), "{:?}", files());
        // Closing waits for a saving, and does not ask.
        st().copy_recording();
        send(WM_CLOSE, 0, LPARAM(0));
        assert!(st().pending_dialog.is_none() && st().saving.as_ref().is_some_and(|s| s.then == Then::Close));
        st().saving.as_mut().unwrap().then = Then::Stay;
        // Edited in the meantime: still something to lose afterwards.
        st().change_kept(|k| k.cut(7 * SECOND, 8 * SECOND));
        wait();
        assert_eq!(files(), ["half.mp4", "sample-edited.mp4", "sample.mp4"]);
        assert!(st().has_edits_to_lose());
        assert!(near(look("sample-edited.mp4", 0).1, end - 2 * SECOND));
        assert!(std::fs::read(&path).unwrap() == before, "the recording was changed");

        // Replacing the original, the only step that changes it.
        st().save_flattened_to(&path, true);
        wait();
        assert_eq!(files(), ["half.mp4", "sample-edited.mp4", "sample.mp4"], "{}", st().status_text);
        assert!(near(look("sample.mp4", 0).1, end - 3 * SECOND), "{}", st().status_text);
        let c = st().clip.as_ref().unwrap();
        assert!(near(c.length(), end - 3 * SECOND) && !st().has_edits_to_lose() && st().doc.items().is_empty());
        picture("clip_replaced");

        // A window that goes away in the middle of a saving leaves no unfinished file.
        st().change_kept(|k| k.cut(SECOND, 2 * SECOND));
        st().copy_recording();
        drop(st().saving.take());
        assert_eq!(files().len(), 3, "{:?}", files());
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(raw));
        }
        // The thread of the film may still have the file open for a moment.
        drop(gpu);
        for _ in 0..100 {
            if std::fs::remove_dir_all(&dir).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn marks_have_a_time_and_still_parts_go() {
        on_private_desktop(time_workflow).unwrap();
    }

    fn time_workflow() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;
        let dir = std::env::temp_dir().join(format!("stillpoint-time-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Movement for 2 s, still for 5 s, movement for 1 s, and the last picture for 2 s.
        let mut times: Vec<_> = (0..20).map(|n| (n * SECOND / 10, SECOND / 10)).collect();
        times[19].1 = 51 * SECOND / 10;
        times.extend((0..10).map(|n| (7 * SECOND + n * SECOND / 10, SECOND / 10)));
        times[29].1 = 21 * SECOND / 10;
        let Some(path) = sample::write(&dir, "sample", SIZE, &times, false).unwrap() else { return };
        let before = std::fs::read(&path).unwrap();
        let opts = EditorLaunchOptions { source_path: Some(path.clone()), dark_theme: Some(true), ..Default::default() };
        let (hwnd, state) = create_editor_state(opts, false).unwrap();
        let raw = Box::into_raw(state);
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize) };
        let st = || unsafe { &mut *raw };
        let send = |msg, w: usize, l: LPARAM| unsafe { SendMessageW(hwnd, msg, Some(WPARAM(w)), Some(l)) };
        let key = |vk: VIRTUAL_KEY| send(WM_KEYDOWN, vk.0 as usize, LPARAM(0));
        let point = |x: f32, y: f32| LPARAM(((y as isize) << 16) | (x as isize & 0xFFFF));
        let on = |x: f32, y: f32| {
            let ((ox, oy), z) = (st().image_origin(), st().zoom);
            point(ox + x * z, oy + y * z)
        };
        let drag = |from: LPARAM, to: LPARAM| {
            send(WM_LBUTTONDOWN, 0, from);
            send(WM_MOUSEMOVE, 0, to);
            send(WM_LBUTTONUP, 0, to);
        };
        let picture = |name: &str| {
            st().render_frame(false);
            selftest::check_controls(&st().layout, st().gpu.width, st().gpu.height).unwrap_or_else(|e| panic!("{name}: {e}"));
            selftest::dump_backbuffer_if_requested(st(), name).unwrap();
        };
        let near = |a: i64, b: i64| (a - b).abs() < SECOND / 20;
        let there = || st().doc.visible().map(|i| i.id).collect::<Vec<_>>();
        let item = |id: u64| st().doc.items().iter().find(|i| i.id == id).unwrap().shown;

        // Drawn at 1 s: there from now on, for 3 s.
        st().seek(SECOND, true);
        st().handle_action(EditorAction::SelectTool(ToolKind::Rect));
        drag(on(100.0, 100.0), on(300.0, 250.0));
        let mark = st().doc.selected_id().unwrap();
        assert_eq!(item(mark), Some(Span { from: SECOND, to: 4 * SECOND }));
        // What hides is always there.
        st().handle_action(EditorAction::SelectTool(ToolKind::Redact));
        drag(on(400.0, 50.0), on(600.0, 150.0));
        let hide = st().doc.selected_id().unwrap();
        assert!(item(hide).is_none() && there() == [mark, hide]);
        st().handle_action(EditorAction::SelectTool(ToolKind::Select));
        for (at, want) in [(SECOND / 2, vec![hide]), (SECOND, vec![mark, hide]), (39 * SECOND / 10, vec![mark, hide]), (4 * SECOND, vec![hide])] {
            st().seek(at, true);
            assert_eq!(there(), want, "at {at}");
            // Only what is there can be hit, and only that is copied.
            assert_eq!(st().doc.hit_test_topmost(PointF::new(100.0, 175.0), 4.0).is_some(), want.len() == 2);
            let copy = st().export_image().unwrap().bgra;
            let px = &copy[(175 * 640 + 100) * 4..][..3];
            let red = px[2] > 150 && px[0] < 130 && px[1] < 130;
            assert_eq!(red, want.len() == 2, "at {at}: {px:?}");
            assert_eq!(copy[(100 * 640 + 500) * 4..][..3], [20, 13, 9], "hidden at {at}");
        }
        picture("time_away");

        // A press on its bar chooses it and goes there; a pull moves it, as one step of Undo.
        let bar = |id: u64| st().layout.bars.iter().find(|b| b.mark.id == id).unwrap().rect;
        let place = |id: u64, along: f32| {
            let r = bar(id);
            point(r.left as f32 + r.width() as f32 * along, (r.top + r.bottom) as f32 / 2.0)
        };
        let later = |l: LPARAM, by: i64| {
            let s = st().layout.strip.unwrap();
            LPARAM(l.0 + (s.x_of(by) - s.film.left) as isize)
        };
        let p = place(mark, 0.5);
        send(WM_LBUTTONDOWN, 0, p);
        send(WM_LBUTTONUP, 0, p);
        assert_eq!((st().doc.selected_id(), st().clip.as_ref().unwrap().position), (Some(mark), SECOND));
        assert!(there().contains(&mark) && item(mark) == Some(Span { from: SECOND, to: 4 * SECOND }));
        picture("time_chosen");
        drag(p, later(p, 2 * SECOND));
        let moved = item(mark).unwrap();
        assert!(near(moved.from, 3 * SECOND) && moved.length() == 3 * SECOND, "{moved:?}");
        assert!(there().contains(&mark), "the picture follows");
        // Its ends.
        picture("time_moved");
        let p = point(bar(mark).right as f32 - 2.0, bar(mark).top as f32 + 3.0);
        drag(p, later(p, 2 * SECOND));
        let longer = item(mark).unwrap();
        assert!(longer.from == moved.from && near(longer.to, 8 * SECOND), "{longer:?}");
        st().render_frame(false);
        let p = point(bar(mark).left as f32 + 2.0, bar(mark).top as f32 + 3.0);
        drag(p, later(p, 9 * SECOND));
        assert_eq!(item(mark).unwrap().length(), SECOND / 10, "never too short to see");
        st().undo();
        assert_eq!(item(mark), Some(longer));
        // Esc in the middle leaves everything as it was, also Undo.
        st().render_frame(false);
        let p = place(mark, 0.5);
        send(WM_LBUTTONDOWN, 0, p);
        send(WM_MOUSEMOVE, 0, later(p, SECOND));
        assert_ne!(item(mark), Some(longer));
        key(VK_ESCAPE);
        assert!(item(mark) == Some(longer) && matches!(st().drag, CanvasDrag::None) && !st().doc.can_redo());
        st().undo();
        assert_eq!(item(mark), Some(moved));
        // One that hides has a bar as well, and can be given a time.
        st().render_frame(false);
        let p = point(bar(hide).left as f32 + 2.0, bar(hide).top as f32 + 3.0);
        drag(p, later(p, 5 * SECOND));
        assert!(near(item(hide).unwrap().from, 5 * SECOND));
        // At 5 s one picture is shown from 1.9 s to 7 s: hidden in all of it.
        st().seek(2 * SECOND, true);
        assert!(there().contains(&hide));
        st().seek(SECOND, true);
        assert!(!there().contains(&hide));
        st().undo();

        // Shown, in the properties.
        st().doc.select(Some(mark));
        st().seek(2 * SECOND, true);
        st().handle_action(EditorAction::ToggleMenu(Menu::Shown));
        picture("time_menu");
        assert!(st().layout.menu.is_some());
        for (how, want) in [
            (ShownFor::Rest, Some(Span { from: 2 * SECOND, to: st().clip.as_ref().unwrap().length() })),
            (ShownFor::ThreeSeconds, Some(Span { from: 2 * SECOND, to: 5 * SECOND })),
            (ShownFor::Always, None),
        ] {
            st().handle_action(EditorAction::SetShown(how));
            assert_eq!((item(mark), st().menu), (want, Menu::None));
        }
        st().undo();
        // Three seconds of the result: what is cut out does not count.
        st().change_kept(|k| k.cut(3 * SECOND, 5 * SECOND));
        st().handle_action(EditorAction::SetShown(ShownFor::ThreeSeconds));
        assert_eq!(item(mark), Some(Span { from: 2 * SECOND, to: 7 * SECOND }));
        assert!(matches!(st().props(), Props::Mark { shown: Some(Some(l)), .. } if l == 3 * SECOND));
        for _ in 0..4 {
            st().undo();
        }
        assert_eq!(item(mark), Some(moved));
        // At the end it begins earlier.
        st().seek(i64::MAX / 2, true);
        st().handle_action(EditorAction::SelectTool(ToolKind::Step));
        let p = on(50.0, 300.0);
        send(WM_LBUTTONDOWN, 0, p);
        send(WM_LBUTTONUP, 0, p);
        let step = st().doc.selected_id().unwrap();
        assert!(item(step).unwrap().length() == SECOND / 2 && there().contains(&step), "{:?}", item(step));
        // Tab goes to marks that are not there.
        st().seek(0, true);
        key(VK_TAB);
        let chosen = st().doc.selected_id().unwrap();
        key(VK_TAB);
        assert!(there().contains(&chosen) || there().contains(&st().doc.selected_id().unwrap()));
        assert!(there().contains(&st().doc.selected_id().unwrap()));

        // A GIF, with all of that in it.
        let wait = || {
            let began = Instant::now();
            while st().saving.is_some() || st().looking.is_some() {
                assert!(began.elapsed() < Duration::from_secs(60), "it takes too long");
                for m in [saving::WM_SAVING, still::WM_LOOKING] {
                    while unsafe { PeekMessageW(&mut MSG::default(), Some(hwnd), m, m, PM_REMOVE) }.as_bool() {
                        send(m, 0, LPARAM(0));
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        st().handle_action(EditorAction::SetFormat(ExportFormat::Gif));
        st().handle_action(EditorAction::SetExportSize(50));
        assert_eq!(st().export_dims(), (320, 180));
        st().menu = Menu::Output;
        picture("time_gif");
        assert!(st().layout.controls.iter().any(|c| c.action == Some(EditorAction::OverwriteOriginal) && c.disabled));
        st().menu = Menu::None;
        assert_eq!(st().prepare_save_as_dialog().unwrap().1, "sample-edited.gif");
        st().save_flattened_to(&dir.join("small.gif"), false);
        wait();
        let gif = std::fs::read(dir.join("small.gif")).unwrap_or_else(|_| panic!("{}", st().status_text));
        assert_eq!((&gif[..6], &gif[6..10]), (&b"GIF89a"[..], &[64, 1, 180, 0][..]));
        assert!(!st().has_edits_to_lose());
        // Copy takes the saved file as long as it is up to date, otherwise it makes one.
        st().copy_recording();
        assert!(st().saving.is_none() && st().status_text.contains("small.gif"));
        st().handle_action(EditorAction::SetExportSize(75));
        st().copy_recording();
        wait();
        assert!(dir.join("sample-edited.gif").exists(), "{}", st().status_text);
        // Another name than the format says: never a GIF called MP4, and never over a file that
        // nobody was asked about.
        st().save_flattened_to(&dir.join("sample.mp4"), false);
        wait();
        assert!(dir.join("sample.mp4.gif").exists() && std::fs::read(&path).unwrap() == before);
        st().save_flattened_to(&dir.join("sample.mp4"), false);
        assert!(st().saving.is_none() && st().status_text.contains("exists already"));
        st().handle_action(EditorAction::SetFormat(ExportFormat::Mp4));
        st().handle_action(EditorAction::SetExportSize(100));

        // Still parts: not where the mark is shown, from 3 to 6 s.
        let spans = || st().doc.kept().unwrap().spans().to_vec();
        assert!(spans().len() == 1 && item(mark) == Some(moved));
        st().handle_action(EditorAction::RemoveStill);
        picture("time_looking");
        assert!(st().layout.controls.iter().any(|c| c.action == Some(EditorAction::CancelLooking)));
        wait();
        assert!(spans().len() == 1, "no pause is long enough beside the mark: {}", st().status_text);
        st().doc.select(Some(mark));
        st().handle_action(EditorAction::DeleteSelected);
        st().doc.select(Some(step));
        st().handle_action(EditorAction::DeleteSelected);
        st().handle_action(EditorAction::RemoveStill);
        wait();
        let s = spans();
        assert!(s.len() == 2 && near(s[0].to, 22 * SECOND / 10) && near(s[1].from, 67 * SECOND / 10), "{s:?}: {}", st().status_text);
        assert!(near(s[1].to, 85 * SECOND / 10), "{s:?}: the end of the last picture");
        picture("time_removed");
        st().undo();
        assert!(spans().len() == 1 && spans()[0].from == 0, "one step");
        // Edited meanwhile, or stopped: nothing is removed.
        st().handle_action(EditorAction::RemoveStill);
        st().change_kept(|k| k.cut(0, SECOND));
        wait();
        assert!(spans().len() == 1 && st().status_text.contains("went on editing"), "{}", st().status_text);
        st().handle_action(EditorAction::RemoveStill);
        st().handle_action(EditorAction::CancelLooking);
        assert!(st().looking.is_none() && spans().len() == 1);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(raw));
        }
        for _ in 0..100 {
            if std::fs::remove_dir_all(&dir).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn loword(l: LPARAM) -> i32 {
        input::loword_i32(l)
    }

    #[test]
    fn the_clock_reads_like_a_clock() {
        let c = |s: f64, d| clock((s * SECOND as f64) as i64, d);
        assert_eq!([c(0.0, 2), c(3.27, 2), c(59.999, 1), c(61.0, 0), c(3600.0, 0), c(-1.0, 1)], ["0:00.00", "0:03.27", "1:00.0", "1:01", "60:00", "0:00.0"]);
    }

    #[test]
    fn small_pictures_keep_their_places() {
        // Left half white, right half black.
        let px: Vec<u8> = (0..64 * 32).flat_map(|i| if i % 64 < 32 { [255u8; 4] } else { [0, 0, 0, 255] }).collect();
        let s = small(&px, (64, 32), (16, 8));
        assert_eq!((s.width, s.height, s.bgra.len()), (16, 8, 16 * 8 * 4));
        assert_eq!((s.bgra[7 * 4], s.bgra[8 * 4]), (255, 0));
    }
}
