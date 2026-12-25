//! Saves an edited recording: the kept parts one after the other, cropped, with the marks drawn
//! into the pictures, and with their sound. Always a new file; the original is only read.
//!
//! Every picture is decoded, changed, and encoded again. Nothing of a hidden or cropped part gets
//! as far as the encoder, and the finished file is checked for it before it gets its name.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use stillpoint_core::recording::{RecordingFormat, RecordingOptions, RecordingQuality, plan};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use crate::check::{self, Cover, Expected};
use crate::encoder::{Encoder, Layout};
use crate::gif::Gif;
use crate::gpu::{Area, ReadBack};
use crate::hear::KeptSound;
use crate::source::{Picture, SAME, Source};
use crate::timeline::{RATE, frame_at};
use crate::{During, Gpu, MediaFoundation, Res, finish};

const SECOND: i64 = 10_000_000;
/// Sound goes into the file in pieces of this many frames, a tenth of a second.
const PIECE: i64 = RATE / 10;
/// Part of the work that is left for the check, if something is hidden.
const CHECKING: f64 = 0.25;
/// The encoder gives a picture back within milliseconds; after this long it has stopped working.
const STUCK: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Mp4,
    /// An animated picture without sound, see [`crate::gif_size`].
    Gif,
}

impl Output {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Gif => "gif",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Export {
    pub output: Output,
    pub from: PathBuf,
    /// Kept parts in order, in 100 ns of the original.
    pub spans: Vec<(i64, i64)>,
    /// Left, top, width, height of the part of the picture to keep; even numbers.
    pub frame: (u32, u32, u32, u32),
    /// Size of the result, 100 for the full one.
    pub percent: u32,
    /// Nothing was changed: the file is copied, which costs no quality. Not for a GIF.
    pub unchanged: bool,
    /// The result becomes `<stem>.mp4` or `.gif` in `dir`, or `<stem>_2` if that exists.
    pub dir: PathBuf,
    pub stem: String,
}

/// The moment for which marks are drawn, in 100 ns of the original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct When {
    pub at: i64,
    /// First and last moment of the picture shown then.
    pub picture: (i64, i64),
}

pub trait Marks {
    /// Returns a picture of the whole recording with the marks of this moment drawn into it.
    fn draw(&mut self, picture: &ID3D11Texture2D, when: When) -> Res<ID3D11Texture2D>;

    /// The first moment after this one at which a mark appears or goes.
    fn next_change(&self, _after: i64) -> Option<i64> {
        None
    }

    /// Whether anything is hidden with a colour at some time.
    fn hides(&self) -> bool {
        false
    }

    /// What is hidden with a colour in the picture drawn last. The same `Rc` as long as it is
    /// the same.
    fn covers(&self) -> Option<Rc<Vec<Cover>>> {
        None
    }
}

/// Why nothing was saved.
#[derive(Debug, Clone, PartialEq)]
pub enum Stopped {
    Cancelled,
    Failed(String),
}

impl From<String> for Stopped {
    fn from(e: String) -> Self {
        Self::Failed(e)
    }
}

impl From<&str> for Stopped {
    fn from(e: &str) -> Self {
        Self::Failed(e.into())
    }
}

/// Deletes the unfinished file unless it became the result.
struct Work(PathBuf);

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// In the format of the decoded pictures: Direct3D silently ignores a copy between BGRX and BGRA.
fn canvas(gpu: &Gpu, (w, h): (u32, u32), like: &Picture) -> Res<ID3D11Texture2D> {
    let mut from = D3D11_TEXTURE2D_DESC::default();
    unsafe { like.texture.GetDesc(&mut from) };
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: from.Format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ..Default::default()
    };
    let mut t = None;
    unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut t)) }.during("picture memory")?;
    t.ok_or_else(|| "no picture memory".into())
}

/// `marks` gets the graphics card the pictures are on. `go_on` hears how much is done, from 0
/// to 1, and stops the work by answering false.
pub fn export<M: Marks>(
    job: &Export,
    marks: impl FnOnce(&Gpu) -> Res<M>,
    go_on: impl FnMut(f64) -> bool,
) -> Result<finish::Finished, Stopped> {
    if job.unchanged && job.output == Output::Mp4 {
        return copy(job, go_on);
    }
    if job.spans.iter().map(|s| s.1 - s.0).sum::<i64>() <= 0 {
        return Err("Nothing of the recording is left.".into());
    }
    let _mf = MediaFoundation::start()?;
    let gpu = Gpu::for_monitor(Default::default())?;
    let source = Source::open(&job.from, &gpu.device)?;
    let marks = marks(&gpu)?;
    match job.output {
        Output::Mp4 => video(job, &gpu, source, marks, go_on),
        Output::Gif => animation(job, &gpu, source, marks, go_on),
    }
}

/// A stretch of the result with one picture and the same marks.
struct Piece<'a> {
    picture: &'a Picture,
    when: When,
    /// In the result.
    from: i64,
    to: i64,
}

/// Goes through the kept parts. `each` gets every piece in order, without gaps: the files store
/// how long a picture lasts, not when it starts. So each one lasts until the next, also where the
/// original has a gap, or everything after it would move.
fn walk<M: Marks>(
    source: &mut Source,
    spans: &[(i64, i64)],
    marks: &mut M,
    mut go_on: impl FnMut(f64) -> bool,
    mut each: impl FnMut(&mut M, Piece) -> Result<(), Stopped>,
) -> Result<(), Stopped> {
    let total: i64 = spans.iter().map(|s| s.1 - s.0).sum();
    let mut start = 0i64;
    for &(from, to) in spans {
        let mut current = Some(source.at(from)?);
        let mut shown = from;
        while let Some(p) = current.take() {
            let following = if p.time + p.duration < to - SAME { source.next()? } else { None };
            let until = following.as_ref().map_or(to, |n| n.time.clamp(shown, to));
            let lasts = (p.time, following.as_ref().map_or(p.time + p.duration, |n| n.time).max(until));
            // The clock of the file is coarser than ours: a sliver is not a picture.
            while until - shown > SAME {
                if !go_on((start + shown - from) as f64 / total as f64) {
                    return Err(Stopped::Cancelled);
                }
                // A mark that comes or goes within the picture divides it.
                let end = marks.next_change(shown + SAME).filter(|c| *c < until - SAME).unwrap_or(until);
                let when = When { at: shown + (end - shown) / 2, picture: lasts };
                each(marks, Piece { picture: &p, when, from: start + shown - from, to: start + end - from })?;
                shown = end;
            }
            current = following.filter(|n| n.time < to);
        }
        start += to - from;
    }
    Ok(())
}

/// Turns what is covered in the original into what must be seen in the result, once for each
/// change.
struct Expecting {
    frame: Area,
    to: Area,
    margin: Option<u32>,
    last: Option<(Rc<Vec<Cover>>, Rc<Expected>)>,
}

impl Expecting {
    fn of(&mut self, covers: Option<Rc<Vec<Cover>>>) -> Option<Rc<Expected>> {
        let covers = covers?;
        if let Some((_, e)) = self.last.as_ref().filter(|(c, _)| Rc::ptr_eq(c, &covers)) {
            return Some(e.clone());
        }
        let e = Rc::new(match self.margin {
            Some(m) => Expected::new(&covers, self.frame, self.to, m, 0),
            None => Expected::encoded(&covers, self.frame, self.to),
        });
        self.last = Some((covers, e.clone()));
        Some(e)
    }
}

fn video<M: Marks>(job: &Export, gpu: &Gpu, mut source: Source, mut marks: M, mut go_on: impl FnMut(f64) -> bool) -> Result<finish::Finished, Stopped> {
    let total: i64 = job.spans.iter().map(|s| s.1 - s.0).sum();
    let (_, _, w, h) = job.frame;
    let options = RecordingOptions {
        quality: RecordingQuality::High,
        format: RecordingFormat::FullSize,
        fps: if source.rate > 31.0 { 60 } else { 30 },
        // The user waits for this file, so a slow encoder is better than none.
        allow_software: true,
        ..Default::default()
    };
    let scaled = |v: u32| (v * job.percent).div_ceil(100);
    let plan = plan((scaled(w), scaled(h)), &options, crate::encoder_support(Default::default())?)?;
    let mut sound = if source.has_sound { Some(KeptSound::open(&job.from, &job.spans)?) } else { None };

    let work = Work(finish::fragment_path(&job.dir, &job.stem));
    let mut encoder = Encoder::new(gpu, &plan, sound.is_some(), &work.0)?;
    let to = plan.placement((w, h));
    encoder.arrange(Layout { texture: source.size, from: job.frame, to })?;
    let canvas = canvas(gpu, source.size, &source.at(job.spans[0].0)?)?;
    let size = source.size;
    let checked = marks.hides();
    let encoding = if checked { 1.0 - CHECKING } else { 1.0 };
    let mut expecting = Expecting { frame: job.frame, to, margin: None, last: None };
    let mut pieces: Vec<(i64, Option<Rc<Expected>>)> = Vec::new();
    let mut heard = 0i64;
    walk(&mut source, &job.spans, &mut marks, |p| go_on(p * encoding), |marks, piece| {
        let marked = draw(gpu, size, piece.picture, &canvas, marks, piece.when)?;
        pieces.push((piece.from, expecting.of(marks.covers())));
        let sample = free_sample(&encoder)?;
        encoder.convert(&marked, &sample)?;
        encoder.write(&sample, piece.from, piece.to - piece.from)?;
        Ok(write_sound(&encoder, &mut sound, &mut heard, frame_at(piece.to))?)
    })?;
    write_sound(&encoder, &mut sound, &mut heard, frame_at(total))?;
    unsafe { encoder.writer.Finalize() }.during("closing the file")?;
    drop(encoder);
    if !go_on(encoding) {
        return Err(Stopped::Cancelled);
    }
    let done = finish::prepare(&work.0, &job.stem, 0)?;
    let ready = Work(done.path.clone());
    if checked {
        check::video(&ready.0, gpu, &pieces, |p| go_on(encoding + p * CHECKING))?;
        if !go_on(1.0) {
            return Err(Stopped::Cancelled);
        }
    }
    Ok(finish::Finished { path: finish::publish(&ready.0, &job.dir, &job.stem, ".mp4")?, ..done })
}

fn animation<M: Marks>(job: &Export, gpu: &Gpu, mut source: Source, mut marks: M, mut go_on: impl FnMut(f64) -> bool) -> Result<finish::Finished, Stopped> {
    let total: i64 = job.spans.iter().map(|s| s.1 - s.0).sum();
    let (left, top, w, h) = job.frame;
    let size = crate::gif::size((w, h), job.percent);
    let canvas = canvas(gpu, source.size, &source.at(job.spans[0].0)?)?;
    let whole = source.size;
    let checked = marks.hides();
    let drawing = if checked { 1.0 - CHECKING } else { 1.0 };
    let mut expecting = Expecting { frame: job.frame, to: (0, 0, size.0, size.1), margin: Some(0), last: None };
    let mut reader = ReadBack::default();
    let work = Work(finish::free_name(&job.dir, &job.stem, ".saving.gif"));
    let mut gif = Gif::create(&work.0, size)?;
    walk(&mut source, &job.spans, &mut marks, |p| go_on(p * drawing), |marks, piece| {
        // Only what is there at a tick of the slower clock is shown, until the next tick.
        let ticks = crate::gif::ticks(piece.to) - crate::gif::ticks(piece.from);
        if ticks == 0 {
            return Ok(());
        }
        let marked = draw(gpu, whole, piece.picture, &canvas, marks, piece.when)?;
        let expected = expecting.of(marks.covers());
        let small = reader.with(gpu, &marked, 0, (left, top, left + w, top + h), |px| crate::gif::shrink(px, (w, h), size))?;
        Ok(gif.add(small, ticks as u32, expected)?)
    })?;
    let frames = gif.finish()?;
    if !go_on(drawing) {
        return Err(Stopped::Cancelled);
    }
    if checked {
        check::gif(&work.0, &frames, |p| go_on(drawing + p * CHECKING))?;
        if !go_on(1.0) {
            return Err(Stopped::Cancelled);
        }
    }
    let path = finish::publish(&work.0, &job.dir, &job.stem, ".gif")?;
    Ok(finish::Finished { path, seconds: total as f64 / SECOND as f64, converted: true, note: None })
}

/// Copies the file in pieces, so that it can be stopped.
fn copy(job: &Export, mut go_on: impl FnMut(f64) -> bool) -> Result<finish::Finished, Stopped> {
    use std::io::{Read, Write};
    let why = |e: std::io::Error| Stopped::Failed(format!("copying the recording: {e}"));
    let mut from = std::fs::File::open(&job.from).map_err(why)?;
    let total = from.metadata().map_err(why)?.len().max(1);
    let work = Work(finish::fragment_path(&job.dir, &job.stem));
    let mut to = std::fs::File::create_new(&work.0).map_err(why)?;
    let (mut piece, mut done) = (vec![0; 4 << 20], 0u64);
    loop {
        if !go_on(done as f64 / total as f64) {
            // The file is deleted only after it is closed.
            drop(to);
            return Err(Stopped::Cancelled);
        }
        let n = from.read(&mut piece).map_err(why)?;
        if n == 0 {
            break;
        }
        to.write_all(&piece[..n]).map_err(why)?;
        done += n as u64;
    }
    to.sync_all().map_err(why)?;
    drop(to);
    let seconds = job.spans.iter().map(|s| s.1 - s.0).sum::<i64>() as f64 / SECOND as f64;
    Ok(finish::Finished { path: finish::publish(&work.0, &job.dir, &job.stem, ".mp4")?, seconds, converted: true, note: None })
}

fn draw(gpu: &Gpu, size: (u32, u32), p: &Picture, canvas: &ID3D11Texture2D, marks: &mut impl Marks, when: When) -> Res<ID3D11Texture2D> {
    let part = D3D11_BOX { left: 0, top: 0, front: 0, right: size.0, bottom: size.1, back: 1 };
    unsafe { gpu.context.CopySubresourceRegion(canvas, 0, 0, 0, 0, &p.texture, p.slice, Some(&part)) };
    marks.draw(canvas, when)
}

/// Unlike while recording, no picture may be lost, so this waits.
fn free_sample(encoder: &Encoder) -> Res<windows::Win32::Media::MediaFoundation::IMFSample> {
    let asked = std::time::Instant::now();
    loop {
        match encoder.free_sample() {
            Some(s) => return Ok(s),
            None if asked.elapsed() > STUCK => return Err("The encoder stopped working.".into()),
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

/// Writes the sound of the result up to frame `due`.
fn write_sound(encoder: &Encoder, sound: &mut Option<KeptSound>, heard: &mut i64, due: i64) -> Res<()> {
    let Some(sound) = sound else { return Ok(()) };
    while *heard < due {
        let n = PIECE.min(due - *heard);
        encoder.write_sound(&sound.take(*heard, n as usize)?, *heard)?;
        *heard += n;
    }
    Ok(())
}

/// Moves a finished file over another one, in one step.
pub fn replace(with: &Path, target: &Path) -> Res<()> {
    std::fs::rename(with, target).map_err(|e| format!("replacing the file: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Hearer;
    use crate::sample::{clicks, number, uneven, write};

    struct Nothing;
    impl Marks for Nothing {
        fn draw(&mut self, t: &ID3D11Texture2D, _: When) -> Res<ID3D11Texture2D> {
            Ok(t.clone())
        }
    }

    const SIZE: (u32, u32) = (640, 360);

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stillpoint-export-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn job(from: &Path, dir: &Path, spans: &[(i64, i64)]) -> Export {
        Export {
            output: Output::Mp4,
            from: from.into(),
            spans: spans.to_vec(),
            frame: (0, 0, SIZE.0, SIZE.1),
            percent: 100,
            unchanged: false,
            dir: dir.into(),
            stem: "result".into(),
        }
    }

    /// Pictures and sound against the original, for several cuts. Uses the encoder of this
    /// computer, but no screen content.
    #[test]
    fn the_kept_parts_keep_their_pictures_and_sound() {
        let _mf = MediaFoundation::start().unwrap();
        let dir = folder("parts");
        let times = uneven(200);
        let Some(from) = write(&dir, "original", SIZE, &times, true).unwrap() else { return };
        let before = std::fs::read(&from).unwrap();
        let end = times[199].0 + times[199].1;
        // In the middle of pictures, inside the long one, and up to the end.
        let spans = [(3 * SECOND / 10, 15 * SECOND / 10), (22 * SECOND / 10, 41 * SECOND / 10), (6 * SECOND + 12_345, end)];
        let mut told = Vec::new();
        let done = export(&job(&from, &dir, &spans), |_| Ok(Nothing), |p| { told.push(p); true }).unwrap();
        assert!(told.windows(2).all(|w| w[0] <= w[1]) && told.first() == Some(&0.0) && told.last() == Some(&1.0));
        assert!(done.converted, "{:?}", done.note);
        assert!(std::fs::read(&from).unwrap() == before, "the original was changed");

        let gpu = Gpu::for_monitor(Default::default()).unwrap();
        let mut s = Source::open(&done.path, &gpu.device).unwrap();
        let total: i64 = spans.iter().map(|s| s.1 - s.0).sum();
        assert!((s.length - total).abs() < SECOND / 25, "{} instead of {total}", s.length);
        let mut start = 0;
        for (from, to) in spans {
            for i in 0..=40 {
                // Close to the edges too, but not closer than the clock of the file.
                let t = (from + (to - from) * i / 40).clamp(from + 3 * SAME, to - 3 * SAME);
                let want = times.iter().rposition(|p| p.0 <= t).unwrap();
                // Beside a change of picture either one is right.
                if times.iter().any(|p| (p.0 - t).abs() <= 2 * SAME) {
                    continue;
                }
                let p = s.at(start + t - from).unwrap();
                assert_eq!(number(&s.pixels(&p).unwrap(), SIZE), want, "at {t} of the original");
            }
            start += to - from;
        }

        // The clicks of the test sound, each where its part went.
        let all = |path: &Path, length: i64| {
            let sound = Hearer::open(path).unwrap().take(0, frame_at(length) as usize).unwrap();
            clicks(&sound)
        };
        let (old, new) = (all(&from, end), all(&done.path, total));
        assert!(old.len() >= 20, "{} clicks in the original", old.len());
        let (mut want, mut start) = (Vec::new(), 0);
        for (from, to) in spans {
            let (a, b) = (frame_at(from), frame_at(to));
            // One at the very edge is faded out.
            want.extend(old.iter().filter(|c| **c > a + 200 && **c < b - 200).map(|c| c - a + start));
            start += b - a;
        }
        let near = |c: &i64, list: &[i64]| list.iter().map(|o| (o - c).abs()).min().unwrap_or(i64::MAX);
        for c in &want {
            assert!(near(c, &new) <= 48, "click at {c} is {} frames away", near(c, &new));
        }
        assert!(new.len() <= want.len() + 4, "{} clicks instead of {}", new.len(), want.len());
        drop(s);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelling_or_failing_leaves_no_file() {
        let _mf = MediaFoundation::start().unwrap();
        let dir = folder("cancel");
        let times = uneven(60);
        let Some(from) = write(&dir, "original", SIZE, &times, false).unwrap() else { return };
        let all = [(0, times[59].0)];
        let names = || std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name()).collect::<Vec<_>>();
        let r = export(&job(&from, &dir, &all), |_| Ok(Nothing), |p| p < 0.5);
        assert_eq!(r.unwrap_err(), Stopped::Cancelled);
        assert_eq!(names(), ["original.mp4"]);
        let same = Export { unchanged: true, ..job(&from, &dir, &all) };
        assert_eq!(export(&same, |_| Ok(Nothing), |_| false).unwrap_err(), Stopped::Cancelled);
        assert_eq!(names(), ["original.mp4"]);
        let copy = export(&same, |_| Ok(Nothing), |_| true).unwrap().path;
        assert!(std::fs::read(&copy).unwrap() == std::fs::read(&from).unwrap());
        std::fs::remove_file(copy).unwrap();

        struct Breaks(u32);
        impl Marks for Breaks {
            fn draw(&mut self, t: &ID3D11Texture2D, _: When) -> Res<ID3D11Texture2D> {
                self.0 += 1;
                if self.0 > 20 { Err("test".into()) } else { Ok(t.clone()) }
            }
        }
        // A mark that cannot be drawn must never be left out silently: it may hide something.
        let r = export(&job(&from, &dir, &all), |_| Ok(Breaks(0)), |_| true);
        assert_eq!(r.unwrap_err(), Stopped::Failed("test".into()));
        assert_eq!(names(), ["original.mp4"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Hides a part, and can be made to fail in one picture.
    struct Hides {
        context: ID3D11DeviceContext,
        size: (u32, u32),
        place: Area,
        colour: [u8; 3],
        /// Fills everything else with this, from another start each time. Noise is the hardest for
        /// the encoder.
        noise: Vec<u8>,
        /// In this picture a word of 20 x 8 pixels stays readable.
        fails_in: Option<usize>,
        drawn: usize,
        covers: Rc<Vec<Cover>>,
    }

    impl Hides {
        fn new(gpu: &Gpu, size: (u32, u32), place: Area, colour: [u8; 3]) -> Self {
            Self { context: gpu.context.clone(), size, place, colour, noise: Vec::new(), fails_in: None, drawn: 0, covers: Rc::new(vec![check::cover(place, colour)]) }
        }

        fn paint(&self, t: &ID3D11Texture2D, (left, top, right, bottom): Area, px: &[u8]) {
            let part = D3D11_BOX { left, top, front: 0, right, bottom, back: 1 };
            unsafe { self.context.UpdateSubresource(t, 0, Some(&part), px.as_ptr() as _, (right - left) * 4, 0) };
        }
    }

    impl Marks for Hides {
        fn draw(&mut self, t: &ID3D11Texture2D, _: When) -> Res<ID3D11Texture2D> {
            let (place, colour) = (self.place, self.colour);
            let plain = |c: [u8; 3], area: Area| [c[0], c[1], c[2], 255].repeat(((area.2 - area.0) * (area.3 - area.1)) as usize);
            if !self.noise.is_empty() {
                self.paint(t, (0, 0, self.size.0, self.size.1), &self.noise[self.drawn * 9973 % 100_000 * 4..]);
            }
            self.paint(t, place, &plain(colour, place));
            if self.fails_in == Some(self.drawn) {
                let (x, y) = (place.0 + 60, place.1 + 40);
                let word = (x, y, x + 20, y + 8);
                self.paint(t, word, &plain(colour.map(|v| v ^ 128), word));
            }
            self.drawn += 1;
            Ok(t.clone())
        }

        fn hides(&self) -> bool {
            true
        }

        fn covers(&self) -> Option<Rc<Vec<Cover>>> {
            Some(self.covers.clone())
        }
    }

    /// One word in one picture of many must stop the saving.
    #[test]
    fn the_check_finds_what_shows_through() {
        let _mf = MediaFoundation::start().unwrap();
        let dir = folder("check");
        let times = uneven(60);
        let Some(from) = write(&dir, "original", SIZE, &times, false).unwrap() else { return };
        let names = || std::fs::read_dir(&dir).unwrap().count();
        let place = (101, 33, 403, 301);
        for output in [Output::Mp4, Output::Gif] {
            let j = Export { output, ..job(&from, &dir, &[(0, 2 * SECOND)]) };
            let run = |fails_in| {
                let mut told = Vec::new();
                let r = export(&j, |gpu| Ok(Hides { fails_in, ..Hides::new(gpu, SIZE, place, [9, 13, 20]) }), |p| { told.push(p); true });
                assert!(told.windows(2).all(|w| w[0] <= w[1]), "{told:?}");
                r
            };
            let done = run(None).unwrap();
            assert_eq!(done.path.extension().unwrap(), output.extension());
            std::fs::remove_file(done.path).unwrap();
            for n in [0, 1, 13] {
                assert_eq!(run(Some(n)).unwrap_err(), check::shows_through(), "{output:?}, picture {n}");
                assert_eq!(names(), 1, "nothing is left behind");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The check must not refuse a good file, whatever is around the hidden part.
    #[test]
    fn the_check_accepts_the_worst_surroundings_in_a_video() {
        in_noise(Output::Mp4);
    }

    #[test]
    fn the_check_accepts_the_worst_surroundings_in_a_gif() {
        in_noise(Output::Gif);
    }

    fn in_noise(output: Output) {
        let _mf = MediaFoundation::start().unwrap();
        let dir = folder(&format!("noise-{}", output.extension()));
        let times = uneven(35);
        let Some(from) = write(&dir, "original", SIZE, &times, false).unwrap() else { return };
        let mut seed = 7u32;
        let noise: Vec<u8> = (0..(640 * 360 + 100_000) * 4)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        for colour in [[9, 13, 20], [255, 255, 255], [40, 30, 230], [230, 60, 20]] {
            for (percent, frame) in [(100, (0, 0, 640, 360)), (50, (0, 0, 640, 360)), (75, (100, 20, 300, 300))] {
                let j = Export { output, percent, frame, ..job(&from, &dir, &[(0, times[34].0)]) };
                let r = export(&j, |gpu| Ok(Hides { noise: noise.clone(), ..Hides::new(gpu, SIZE, (150, 33, 311, 207), colour) }), |_| true);
                assert!(r.is_ok(), "{colour:?}, {percent}%, {output:?}: {r:?}");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Shows a square from `from` to `to`.
    struct Timed(Hides, i64, i64);
    impl Marks for Timed {
        fn draw(&mut self, t: &ID3D11Texture2D, when: When) -> Res<ID3D11Texture2D> {
            assert!(when.picture.0 - SAME <= when.at && when.at <= when.picture.1 + SAME, "{when:?}");
            if (self.1..self.2).contains(&when.at) { self.0.draw(t, when) } else { Ok(t.clone()) }
        }
        fn next_change(&self, after: i64) -> Option<i64> {
            [self.1, self.2].into_iter().find(|t| *t > after)
        }
    }

    #[test]
    fn a_mark_comes_and_goes_within_one_long_picture() {
        let _mf = MediaFoundation::start().unwrap();
        let dir = folder("timed");
        let times: Vec<_> = [10, 40, 5].iter().scan(0, |at, d| { *at += d; Some(((*at - d) * SECOND / 10, d * SECOND / 10)) }).collect();
        let Some(from) = write(&dir, "original", SIZE, &times, false).unwrap() else { return };
        // The first second is cut out, so the result is 1 s ahead.
        let (on, off, start, end) = (21 * SECOND / 10, 33 * SECOND / 10, SECOND, 55 * SECOND / 10);
        let place = (200, 200, 300, 300);
        let marks = |gpu: &Gpu| Ok(Timed(Hides::new(gpu, SIZE, place, [255, 0, 255]), on, off));
        let done = export(&job(&from, &dir, &[(start, end)]), marks, |_| true).unwrap();
        let gpu = Gpu::for_monitor(Default::default()).unwrap();
        let mut s = Source::open(&done.path, &gpu.device).unwrap();
        for i in 0..90 {
            let t = i * SECOND / 20 + 2 * SAME;
            let p = s.at(t).unwrap();
            let px = s.pixels(&p).unwrap();
            let there = px[(250 * 640 + 250) * 4 + 1] < 60 && px[(250 * 640 + 250) * 4] > 200;
            assert_eq!(there, (on..off).contains(&(t + start)), "at {t}");
        }
        // The same as a GIF, picture by picture.
        let j = Export { output: Output::Gif, ..job(&from, &dir, &[(start, end)]) };
        let done = export(&j, marks, |_| true).unwrap();
        let mut o = gif::DecodeOptions::new();
        o.set_color_output(gif::ColorOutput::RGBA);
        let mut d = o.read_info(std::fs::File::open(&done.path).unwrap()).unwrap();
        let mut seen = Vec::new();
        while let Some(f) = d.read_next_frame().unwrap() {
            seen.push((f.delay, (f.left, f.top, f.width, f.height)));
        }
        // 1.1 s and 2.3 s fall on the next tick of 0.08 s; 4 s is a tick.
        let whole = (0, 0, 640, 360);
        assert_eq!(seen[..3], [(112, whole), (120, (200, 200, 100, 100)), (168, (200, 200, 100, 100))], "{seen:?}");
        assert_eq!((seen.len(), seen[3].0), (4, 56));
        drop(s);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn still_parts_are_found() {
        let _mf = MediaFoundation::start().unwrap();
        let dir = folder("still");
        // Movement for 1 s, still for 5 s, movement for 0.5 s, still for 4 s.
        let mut times: Vec<_> = (0..10).map(|n| (n * SECOND / 10, SECOND / 10)).collect();
        times[9].1 = 51 * SECOND / 10;
        times.extend((0..5).map(|n| (6 * SECOND + n * SECOND / 10, SECOND / 10)));
        times[14].1 = 41 * SECOND / 10;
        let Some(from) = write(&dir, "original", SIZE, &times, false).unwrap() else { return };
        let length = 105 * SECOND / 10;
        let look = |from: &Path, busy: Vec<(i64, i64)>| {
            let l = crate::Look { from: from.into(), spans: vec![(0, length)], frame: (0, 0, SIZE.0, SIZE.1), busy };
            crate::find_still(&l, |_| true).unwrap()
        };
        let near = |got: &[(i64, i64)], want: &[(i64, i64)]| {
            assert!(got.len() == want.len() && got.iter().zip(want).all(|(g, w)| (g.0 - w.0 * SECOND / 10).abs() <= 2 * SAME && (g.1 - w.1 * SECOND / 10).abs() <= 2 * SAME), "{got:?}");
        };
        near(&look(&from, vec![]), &[(12, 57), (70, 105)]);
        // A mark is shown from 2 to 3 s.
        near(&look(&from, vec![(2 * SECOND, 3 * SECOND)]), &[(33, 57), (70, 105)]);
        let cancelled = crate::find_still(&crate::Look { from: from.clone(), spans: vec![(0, length)], frame: (0, 0, SIZE.0, SIZE.1), busy: vec![] }, |p| p < 0.3);
        assert_eq!(cancelled.unwrap_err(), Stopped::Cancelled);
        // The same with a tone: somebody may be talking.
        let from = write(&dir, "loud", SIZE, &times, true).unwrap().unwrap();
        near(&look(&from, vec![]), &[]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_crop_and_the_small_size_have_the_right_pictures() {
        let _mf = MediaFoundation::start().unwrap();
        let dir = folder("crop");
        let size = (2560, 1440);
        let times = uneven(30);
        let Some(from) = write(&dir, "original", size, &times, false).unwrap() else { return };
        let gpu = Gpu::for_monitor(Default::default()).unwrap();
        let whole = Export { frame: (0, 0, 2560, 1440), percent: 75, ..job(&from, &dir, &[(0, times[29].0)]) };
        let done = export(&whole, |_| Ok(Nothing), |_| true).unwrap();
        let mut s = Source::open(&done.path, &gpu.device).unwrap();
        assert_eq!(s.size, (1920, 1080));
        let p = s.at(times[21].0 + 100_000).unwrap();
        assert_eq!(number(&s.pixels(&p).unwrap(), s.size), 21);

        // Only the lower half: the first colour ends where it should.
        let part = Export { frame: (320, 720, 1280, 720), percent: 100, ..whole };
        let done = export(&part, |_| Ok(Nothing), |_| true).unwrap();
        assert_eq!(done.path.file_name().unwrap(), "result_2.mp4", "nothing is replaced");
        let mut s = Source::open(&done.path, &gpu.device).unwrap();
        assert_eq!(s.size, (1280, 720));
        let p = s.at(0).unwrap();
        let px = s.pixels(&p).unwrap();
        for (x, colour) in [(8, 0), (312, 0), (328, 1), (952, 1), (968, 2), (1272, 2)] {
            for y in [2, 360, 717] {
                let at = (y * 1280 + x) * 4;
                let off = (0..3).map(|k| px[at + k].abs_diff(crate::sample::COLOURS[colour][k])).max().unwrap();
                assert!(off <= 8, "{x},{y}: {:?}", &px[at..at + 3]);
            }
        }
        drop(s);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Prints how fast a large recording is read and saved. Run it alone, in a release build:
    /// `cargo test --release -p stillpoint-record --lib -- --ignored --nocapture how_fast`.
    #[test]
    #[ignore = "measures"]
    fn how_fast() {
        let _mf = MediaFoundation::start().unwrap();
        let dir = folder("speed");
        for size in [(1920u32, 1080u32), (3840, 2160)] {
            let times: Vec<_> = (0..240).map(|n| (n * SECOND / 60, SECOND / 60)).collect();
            let from = write(&dir, &format!("large{}", size.0), size, &times, true).unwrap().expect("an encoder");
            let gpu = Gpu::for_monitor(Default::default()).unwrap();
            let mut s = Source::open(&from, &gpu.device).unwrap();
            let began = std::time::Instant::now();
            while s.next().unwrap().is_some() {}
            let read = began.elapsed().as_secs_f64();
            let mut slowest = 0f64;
            for i in 0..20 {
                let began = std::time::Instant::now();
                s.at(times[(i * 97 + 50) % 240].0).unwrap();
                slowest = slowest.max(began.elapsed().as_secs_f64());
            }
            let began = std::time::Instant::now();
            let j = Export { frame: (0, 0, size.0, size.1), ..job(&from, &dir, &[(0, 4 * SECOND)]) };
            export(&j, |_| Ok(Nothing), |_| true).unwrap();
            println!("{size:?}: reads {:.0} pictures/s, slowest jump {:.0} ms, saves 4 s in {:.2} s", 240.0 / read, slowest * 1e3, began.elapsed().as_secs_f64());
            let time = |f: &dyn Fn()| {
                let began = std::time::Instant::now();
                f();
                began.elapsed().as_secs_f64()
            };
            let hide = |gpu: &Gpu| Ok(Hides::new(gpu, size, (size.0 / 4, size.1 / 4, size.0 / 2, size.1 / 2), [20, 13, 9]));
            let hidden = time(&|| drop(export(&j, hide, |_| true).unwrap()));
            let gif = time(&|| drop(export(&Export { output: Output::Gif, ..j.clone() }, hide, |_| true).unwrap()));
            let look = crate::Look { from: from.clone(), spans: j.spans.clone(), frame: j.frame, busy: vec![] };
            let still = time(&|| drop(crate::find_still(&look, |_| true).unwrap()));
            println!("    with a hidden area and its check {hidden:.2} s, as a GIF {gif:.2} s, still parts looked for in {still:.2} s");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Saves every MP4 in the folder `STILLPOINT_SAMPLE_FOLDER`, with its middle third cut out, into
    /// `saved` there, and compares lengths. For files of other programs:
    /// `cargo test --release -p stillpoint-record --lib -- --ignored --nocapture foreign_files`.
    #[test]
    #[ignore = "needs files"]
    fn foreign_files() {
        let _mf = MediaFoundation::start().unwrap();
        let dir = PathBuf::from(std::env::var_os("STILLPOINT_SAMPLE_FOLDER").expect("STILLPOINT_SAMPLE_FOLDER"));
        let out = dir.join("saved");
        std::fs::create_dir_all(&out).unwrap();
        let mut bad = 0;
        for from in std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "mp4")) {
            let name = from.file_stem().unwrap().to_string_lossy().into_owned();
            let gpu = Gpu::for_monitor(Default::default()).unwrap();
            let run = || -> Result<String, String> {
                let (size, length, sound) = {
                    let mut s = Source::open(&from, &gpu.device)?;
                    s.at(s.length / 2)?;
                    (s.size, s.length, s.has_sound)
                };
                let spans = [(0, length / 3), (length * 2 / 3, length)];
                let j = Export { frame: (0, 0, size.0 & !1, size.1 & !1), stem: name.clone(), ..job(&from, &out, &spans) };
                let began = std::time::Instant::now();
                let done = export(&j, |_| Ok(Nothing), |_| true).map_err(|e| format!("{e:?}"))?;
                let took = began.elapsed().as_secs_f64();
                let s = Source::open(&done.path, &gpu.device)?;
                let off = (s.length - length + (length * 2 / 3 - length / 3)) as f64 / 1e4;
                if off.abs() > 60.0 || s.has_sound != sound {
                    return Err(format!("{off:.0} ms off, sound {}", s.has_sound));
                }
                Ok(format!("{size:?}, {:.1} s, sound {sound}, {off:.0} ms off, took {took:.1} s", length as f64 / 1e7))
            };
            match run() {
                Ok(t) => println!("ok    {name}: {t}"),
                Err(e) => {
                    bad += 1;
                    println!("FAIL  {name}: {e}");
                }
            }
        }
        assert_eq!(bad, 0);
    }
}
