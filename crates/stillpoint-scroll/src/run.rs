//! Scrolls and collects pictures until the end is reached or something does not fit.

use crate::stitch::{Added, Frame, Image, Motion, Pane, Sink, Stitcher, motion, torn};

/// Where a scrollable area is, as the program that owns it says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    /// 0 to 100
    pub percent: f64,
    /// So many rows can be scrolled in all.
    pub range: f64,
}

impl Position {
    /// Rows above the visible part.
    pub fn row(&self) -> f64 {
        self.percent / 100.0 * self.range
    }

    fn at_end(&self) -> bool {
        self.percent > 99.99
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wish {
    GoOn,
    Pause,
    /// Finish, cancel, or go on by hand.
    Stop,
}

/// The area that is scrolled, and the time. Everything that waits goes through [`Page::nap`].
pub trait Page {
    fn picture(&mut self) -> Result<Image, String>;
    /// Turns the mouse wheel, down if positive.
    fn turn(&mut self, notches: i32) -> Result<(), String>;
    /// `None` if the program does not say it.
    fn position(&mut self) -> Option<Position>;
    fn go(&mut self, percent: f64) -> Result<(), String>;
    /// The part of the area that scrolls, if the program says it and it is not all of it.
    fn pane(&mut self) -> Option<Pane> {
        None
    }
    /// Milliseconds since any moment.
    fn clock(&self) -> u64;
    fn nap(&mut self, ms: u64);
    fn wish(&mut self) -> Wish;
    /// Called after every joined picture.
    fn progress(&mut self, rows: usize, segments: usize);
}

/// Why it did not go on. The picture up to there is right, except with [`Trouble::Mixed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    /// The pictures have nothing in common, or not enough to be sure.
    NoFit,
    /// Going on where something is there already, but the area shows another place.
    Elsewhere,
    /// The marked area is not the one that scrolls.
    NotShown,
    /// Every row looks like the next one.
    AllAlike,
    /// One turn of the wheel moves the content by nearly the whole area.
    TooLow,
    TopNotReached,
    /// Nothing moves any more, but the program says that there is more to come.
    Stuck,
    /// Something that stays in place could not be told from the content, and is in the picture more
    /// than once. This is the only case in which the picture made so far is not right.
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Reached,
    Limit,
    /// By [`Wish::Stop`]
    Asked,
    Stopped(Trouble),
}

enum Halt {
    Asked,
    Failed(String),
}

impl From<String> for Halt {
    fn from(e: String) -> Self {
        Self::Failed(e)
    }
}

type Res<T> = Result<T, Halt>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing to compare with, or it counts something else than rows.
    Unknown,
    Fits,
    /// The program scrolled, but the picture did not follow.
    LeftBehind,
    /// Both moved, but not by the same distance: something appeared or went away meanwhile, and
    /// the pictures alone did not show it.
    Changed,
}

/// Compares the picture with the scroll position that the program tells, both at rest.
#[derive(Debug, Default)]
pub struct Check {
    /// Where both agreed last: row of the whole picture, and the position
    anchor: Option<(i64, f64)>,
    /// They agreed over a distance.
    exact: bool,
}

impl Check {
    /// Whether this is the place of the last joined picture. Only after both agreed over a distance.
    pub fn same_place(&self, top: i64, row: f64) -> bool {
        self.exact && self.anchor.is_some_and(|(top0, row0)| ((row - row0) - (top - top0) as f64).abs() <= 1.0)
    }

    pub fn compare(&mut self, top: i64, row: f64) -> Verdict {
        let Some((top0, row0)) = self.anchor else {
            self.anchor = Some((top, row));
            return Verdict::Unknown;
        };
        let (moved, by_row) = (top - top0, row - row0);
        let fits = (by_row - moved as f64).abs() <= 2.0;
        if !fits && moved == 0 {
            return Verdict::LeftBehind;
        }
        self.anchor = Some((top, row));
        if fits {
            self.exact |= moved != 0;
            Verdict::Fits
        } else if self.exact {
            Verdict::Changed
        } else {
            Verdict::Unknown
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Notes {
    /// The page changed its height while it was scrolled.
    pub changed: bool,
    pub pictures: usize,
    pub steps: usize,
    pub retries: usize,
    /// Times the pictures could not decide and the position was asked
    pub asked: usize,
    /// Empty stretches that were joined by the position
    pub by_position: usize,
    /// Rows that one notch of the wheel moves, 0 as long as it is not known
    pub per_notch: f64,
    /// Notches turned since the last picture that was used
    pub pending: i32,
}

pub struct Auto<'a, S: Sink, P: Page> {
    pub page: &'a mut P,
    pub out: &'a mut Stitcher<S>,
    pub max_rows: usize,
    pub notes: Notes,
    /// There was a pause, and the user may have scrolled.
    paused: bool,
}

/// The share of the area that one step moves, so that half of the picture is known already.
const STEP: f64 = 0.55;
/// The most notches of the wheel for one step.
const MOST: i32 = 20;

impl<'a, S: Sink, P: Page> Auto<'a, S, P> {
    pub fn new(page: &'a mut P, out: &'a mut Stitcher<S>, max_rows: usize) -> Self {
        Self { page, out, max_rows, notes: Notes::default(), paused: false }
    }

    fn nap(&mut self, ms: u64) -> Res<()> {
        self.page.nap(ms);
        loop {
            match self.page.wish() {
                Wish::GoOn => return Ok(()),
                Wish::Stop => return Err(Halt::Asked),
                Wish::Pause => {
                    self.paused = true;
                    self.page.nap(50);
                }
            }
        }
    }

    fn frame(&mut self) -> Res<Frame> {
        self.notes.pictures += 1;
        let i = self.page.picture()?;
        Ok(self.out.frame(i)?)
    }

    /// Waits until the content rests: three equal pictures, 40 ms apart. After a turn of the wheel
    /// nothing may happen for a while, so an unchanged picture counts only after `patience`.
    fn settled(&mut self, patience: u64) -> Res<Frame> {
        let begin = self.page.clock();
        let (mut now, mut equal) = (self.frame()?, 0);
        loop {
            self.nap(40)?;
            let next = self.frame()?;
            equal = if next.same_as(&now) { equal + 1 } else { 0 };
            now = next;
            let unchanged = self.out.last().is_some_and(|l| l.same_as(&now));
            let ms = self.page.clock() - begin;
            // Something that never rests is taken as it is.
            if equal >= 2 && (!unchanged || ms >= patience) || ms > 1200 {
                return Ok(now);
            }
        }
    }

    /// The area's own end, whatever the wheel would move behind it.
    fn at_end(&mut self) -> bool {
        self.page.position().is_some_and(|p| p.at_end())
    }

    fn turn(&mut self, notches: i32) -> Res<()> {
        if notches != 0 {
            self.page.turn(notches)?;
            self.notes.steps += 1;
            self.notes.pending += notches;
        }
        Ok(())
    }

    /// The position can lag behind the picture: only an answer that stays the same for a while.
    fn position(&mut self) -> Res<Option<Position>> {
        const REST: u64 = 600;
        let begin = self.page.clock();
        let Some(mut last) = self.page.position() else { return Ok(None) };
        let mut since = begin;
        while self.page.clock() - since < REST && self.page.clock() - begin < 5000 {
            self.nap(50)?;
            let Some(now) = self.page.position() else { return Ok(None) };
            if now != last {
                (last, since) = (now, self.page.clock());
            }
        }
        Ok(Some(last))
    }

    fn top(&mut self) -> Res<bool> {
        if self.page.position().is_some() {
            self.page.go(0.0)?;
            self.settled(200)?;
            return Ok(true);
        }
        let mut before = self.frame()?;
        for _ in 0..400 {
            self.turn(-10)?;
            let now = self.settled(400)?;
            if now.same_as(&before) {
                return Ok(true);
            }
            before = now;
        }
        Ok(false)
    }

    fn end(result: Res<End>) -> Result<End, String> {
        match result {
            Ok(e) => Ok(e),
            Err(Halt::Asked) => Ok(End::Asked),
            Err(Halt::Failed(e)) => Err(e),
        }
    }

    /// To the first row. `None` if it is there.
    pub fn to_top(&mut self) -> Result<Option<End>, String> {
        let r = self.top().map(|there| if there { End::Reached } else { End::Stopped(Trouble::TopNotReached) });
        Self::end(r).map(|e| Some(e).filter(|e| *e != End::Reached))
    }

    /// Down to the end, or on from where the picture ends so far.
    pub fn run(&mut self) -> Result<End, String> {
        let r = self.down();
        Self::end(r)
    }

    /// The pictures decide. Only if they cannot, the scroll position is asked, and then it has to
    /// have come to rest, because it can be late.
    fn down(&mut self) -> Res<End> {
        if let Some(p) = self.page.pane() {
            self.out.set_pane(p)?;
        }
        let first = self.settled(0)?;
        let mut h = first.image.h as f64;
        let known = self.out.last().is_none_or(|l| l.same_as(&first)) || {
            // Something is there already: the area has to show a part of it, or what follows it.
            matches!(motion(self.out.last().expect("a picture"), &first, None), Motion::Moved(_))
        };
        if !known {
            return Ok(End::Stopped(Trouble::Elsewhere));
        }
        self.out.add(first, None)?;
        self.page.progress(self.out.height(), self.out.segments);
        let begun = self.out.segments;
        // Where the whole picture and the scroll position agree: its row, and the position.
        let mut anchor = self.position()?.map(|p| (self.out.top(), p.row()));
        // What scrolls lies inside the area whose position is known.
        let mut inside = false;
        // Some controls count lines and not pixels. Such a position only tells where the end is.
        let mut exact = false;
        let (mut notches, mut turned, mut per_notch) = (1, 1, 0.0f64);
        let (mut still, mut trouble, mut late) = (0, 0, 0);
        // After trouble no more notches at once than what worked, until it goes well for a while.
        let (mut most, mut well) = (MOST, 0);
        self.paused = false;
        self.turn(1)?;
        loop {
            // The next step must not go beyond it.
            if self.out.height() + (h * 0.8) as usize > self.max_rows {
                return Ok(End::Limit);
            }
            let f = self.settled(400)?;
            if inside && self.position()?.zip(anchor).is_some_and(|(now, (_, before))| (now.row() - before).abs() >= 1.0) {
                // At its end the wheel moves what is around it.
                return Ok(End::Reached);
            }
            // After a pause, the area may show anything.
            let by_wheel = !std::mem::take(&mut self.paused);
            let top = self.out.top();
            let mut added = self.out.add(f, None)?;
            // Without a pane that turned out to be wrong, the pictures are larger.
            h = self.out.last().map_or(h, |l| l.image.h as f64);
            if self.out.is_mixed() {
                return Ok(End::Stopped(Trouble::Mixed));
            }
            let wheel = (per_notch * turned as f64).round() as i32;
            if !matches!(added, Added::Rows(_) | Added::Known) {
                let position = if inside { None } else { self.position()?.map(|p| p.row()) };
                // From the last picture to this one.
                let by_row = position.zip(anchor).map(|(p, (top, row))| ((p - row) - (self.out.top() - top) as f64).round() as i32);
                // At the last good place, but it looks different: something arrived late. Compared with
                // the old picture, nothing would fit any more.
                let here = by_row.is_some_and(|d| d.abs() <= 1) && (exact || self.notes.pending == 0);
                if here && matches!(added, Added::Still(_) | Added::Lost) && let Some(f) = self.out.refused.take() {
                    if self.out.refresh(f.clone()) {
                        added = Added::Still(0.0);
                    } else {
                        self.out.refused = Some(f);
                    }
                }
                if let Some(d) = by_row.filter(|d| *d != 0 && !(matches!(added, Added::Still(_)) && self.at_end() && !self.out.repeats(*d))) {
                    if anchor.is_some_and(|(top, _)| self.out.top() > top) && position == anchor.map(|a| a.1) {
                        // The content moved all the time, but this position never did.
                        inside = true;
                    } else if matches!(added, Added::Still(_)) && (d.abs() > 2 || !exact) && late < 2 {
                        // Its position is further, its picture is not: usually it is only drawn
                        // late. Another turn now could go too far.
                        late += 1;
                        self.paused |= !by_wheel;
                        self.nap(200)?;
                        continue;
                    } else if exact {
                        self.notes.asked += 1;
                        // Taken out only where it is used: an empty stretch needs it afterwards.
                        if !matches!(added, Added::Still(_)) && let Some(f) = self.out.refused.take() {
                            added = self.out.add(f, Some((d, 2)))?;
                        }
                        if !matches!(added, Added::Rows(_) | Added::Known) && let Some(f) = self.out.refused.take() {
                            if self.out.add_by_position(f, d)? {
                                self.notes.by_position += 1;
                                added = Added::Known;
                            } else if matches!(added, Added::Still(_)) && d.abs() > 2 {
                                late += 1;
                                if late > 5 {
                                    return Ok(End::Stopped(Trouble::NotShown));
                                }
                                self.paused |= !by_wheel;
                                self.nap(200)?;
                                continue;
                            }
                        }
                    }
                } else if exact && matches!(added, Added::Ambiguous(..) | Added::Lost) && by_row == Some(0) {
                    added = Added::Still(0.0);
                } else if matches!(added, Added::Ambiguous(..)) && by_row.is_none() && wheel > 0 && by_wheel {
                    // Without a position, the usual distance of the wheel can decide.
                    if let Some(f) = self.out.refused.take() {
                        added = self.out.add(f, Some((wheel, wheel / 10 + 3)))?;
                    }
                }
                // Before the first movement, the distance of the wheel is not known.
                let alike = |s: &Stitcher<S>| if wheel > 0 { s.repeats(wheel) } else { (1..h as i32 / 2).any(|d| s.repeats(d)) };
                if matches!(added, Added::Still(_)) && by_row.is_none() && turned > 0 && alike(self.out) {
                    return Ok(End::Stopped(Trouble::AllAlike));
                }
            }
            if !matches!(added, Added::Ambiguous(..) | Added::Lost) {
                self.notes.pending = 0;
            }
            match added {
                Added::Rows(_) | Added::Known => {
                    if trouble > 0 {
                        (most, well) = (turned.clamp(1, most), 0);
                    } else if most < MOST {
                        well += 1;
                        if well >= 3 {
                            (most, well) = (most * 2, 0);
                        }
                    }
                    (still, trouble, late) = (0, 0, 0);
                    self.page.progress(self.out.height(), self.out.segments);
                    let moved = (self.out.top() - top) as f64;
                    if turned > 0 && moved > 0.0 && by_wheel {
                        per_notch = per_notch.max(moved / turned as f64);
                        self.notes.per_notch = per_notch;
                        notches = ((h * STEP / per_notch) as i32).clamp(1, MOST);
                    }
                    if per_notch > h * 0.8 {
                        return Ok(End::Stopped(Trouble::TooLow));
                    }
                    // Whose position is it? Asked once, early.
                    if !inside && !exact && self.out.segments == begun + 2 {
                        let now = self.position()?.map(|p| p.row());
                        inside = now.is_some() && now == anchor.map(|a| a.1);
                        exact = now.zip(anchor).is_some_and(|(p, (top, row))| ((p - row) - (self.out.top() - top) as f64).abs() <= 2.0);
                        anchor = now.map(|r| (self.out.top(), r));
                    }
                }
                Added::Still(_) => {
                    still += 1;
                    // More may still be loading at the end.
                    self.nap([200, 500, 0][(still - 1).min(2)])?;
                    if still >= 3 {
                        // Windows may have stopped drawing it, for example because it is covered.
                        let left = self.position()?.filter(|_| !inside).map_or(0.0, |p| p.range - p.row());
                        if left > h / 10.0 {
                            return Ok(End::Stopped(Trouble::Stuck));
                        }
                        if let (true, false, Some((top, row)), Some(p)) = (exact, inside, anchor, self.position()?) {
                            self.notes.changed = ((p.row() - row) - (self.out.top() - top) as f64).abs() > 2.0;
                        }
                        return Ok(End::Reached);
                    }
                }
                Added::Ambiguous(..) | Added::Lost => {
                    trouble += 1;
                    self.notes.retries += 1;
                    // Something moved. Standing still at the last good place later is no end.
                    still = 0;
                    match trouble {
                        // Still loading, or an animation in a bad moment.
                        1 => self.nap(300)?,
                        // Closer to what is already there.
                        2 | 3 if self.notes.pending > 1 => {
                            let back = (turned.max(1) / 2).max(1);
                            self.turn(-back)?;
                            turned = (turned - back).max(0);
                        }
                        // Straight back to the last good place, also if somebody scrolled during a
                        // pause, and from there in the smallest steps.
                        2..=4 => {
                            trouble = 4;
                            let place = if exact { self.position()?.filter(|p| p.range > 0.0).zip(anchor) } else { None };
                            if let Some((p, (top, row))) = place {
                                self.page.go((row + (self.out.top() - top) as f64) / p.range * 100.0)?;
                                self.notes.pending = 0;
                            } else {
                                self.turn(-self.notes.pending)?;
                            }
                            (turned, most, well) = (0, 1, 0);
                        }
                        // The smallest step does not fit either: it may still be loading.
                        5 | 6 => self.nap(700)?,
                        _ => return Ok(End::Stopped(Trouble::NoFit)),
                    }
                    continue;
                }
            }
            // Beyond the end the wheel would scroll what is around the area.
            turned = if !inside && self.at_end() { 0 } else { notches.min(most) };
            self.turn(turned)?;
        }
    }
}

/// For scrolling by hand: gets every picture, and prefers the ones at rest.
///
/// A picture taken while something moves can be torn: a part of the window is already further than
/// the rest. So one of those is used only between two others that both agree with all of it, and
/// that have a band of it in common. Wherever it is torn, one of the two contradicts.
#[derive(Default)]
pub struct Hand {
    before: Option<Frame>,
    /// So many pictures were equal to the one before.
    rests: usize,
    /// Taken in motion, and its distance from the last joined one: waits for the next to agree.
    held: Option<(Frame, i32)>,
    /// The last joined picture was taken in motion.
    moving: bool,
}

/// After so many equal pictures, parts that moved by different distances are meant to be like that,
/// such as a heading that pushes away the one before it.
const RESTS: usize = 4;

/// The distance, if all of `b` moved by it.
fn whole(a: &Frame, b: &Frame) -> Option<i32> {
    match motion(a, b, None) {
        Motion::Moved(d) if !torn(a, b, d) => Some(d),
        _ => None,
    }
}

impl Hand {
    /// The latest picture did not fit. If the caller knows that it shows the last good place, at
    /// rest, something in the page has arrived since: goes on from how it looks now.
    pub fn refresh<S: Sink>(&mut self, out: &mut Stitcher<S>) -> bool {
        let Some(f) = self.before.clone().filter(|_| self.rests > 0) else { return false };
        let done = out.refresh(f);
        if done {
            *self = Self::default();
        }
        done
    }

    /// `None`: seen, but not needed yet.
    pub fn picture<S: Sink>(&mut self, out: &mut Stitcher<S>, f: Frame) -> Result<Option<Added>, String> {
        let Some(last) = out.last() else {
            self.moving = false;
            return out.add(f, None).map(Some);
        };
        if last.same_as(&f) {
            // Back at the last good place: whatever did not fit is forgotten.
            *self = Self { moving: self.moving, ..Self::default() };
            return Ok(Some(Added::Known));
        }
        self.rests = if self.before.as_ref().is_some_and(|b| b.same_as(&f)) { self.rests + 1 } else { 0 };
        let (h, rests) = (f.image.h as i32, self.rests > 0);
        let straight = motion(last, &f, None);
        let fits = match straight {
            Motion::Moved(d) => Some(d).filter(|d| !torn(last, &f, *d) || self.rests >= RESTS && !self.moving),
            _ => None,
        };
        if let (true, Some(d)) = (rests, fits) {
            (self.held, self.moving) = (None, false);
            self.before = Some(f.clone());
            return out.add_at(f, d, false).map(Some);
        }
        if fits.is_some_and(|d| d.abs() * 5 <= h * 2) {
            // Near enough to be the one in the middle later.
            self.before = Some(f.clone());
            self.held = fits.map(|d| (f, d));
            return Ok(None);
        }
        // Further away: does it agree with the one in the middle?
        let next = self.held.as_ref().and_then(|(m, d)| {
            let on = whole(m, &f)?;
            let sum = d + on;
            let same_way = d.signum() == on.signum() && sum.abs() * 5 <= h * 4;
            (same_way && fits.is_none_or(|d| d == sum)).then_some(on)
        });
        if let Some(on) = next {
            let (m, d) = self.held.take().expect("a picture");
            let added = out.add_at(m, d, true)?;
            if !matches!(added, Added::Rows(_) | Added::Known) {
                return Ok(Some(added));
            }
            self.moving = true;
            self.before = Some(f.clone());
            if rests {
                self.moving = false;
                return out.add_at(f, on, false).map(Some);
            }
            self.held = Some((f, on));
            return Ok(Some(added));
        }
        if let Some(d) = fits.filter(|_| self.held.is_none()) {
            self.held = Some((f.clone(), d));
        }
        self.before = Some(f);
        // It can still come to rest, or go back, as long as it is not too far.
        Ok(match straight {
            Motion::Moved(_) => None,
            Motion::Still(c) => Some(Added::Still(c)),
            Motion::Ambiguous(a, b) => Some(Added::Ambiguous(a, b)),
            Motion::Lost => Some(Added::Lost),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stitch::tests::{PANE, TOLD, WIDE, bar, differs, panes, panes_whole, gallery, glass, glass_ground, list, page, paint, random, table};

    const HIGH: usize = 400;

    /// An invented program: scrolls smoothly, tells its position late, and has a clock of its own.
    struct Sim {
        content: Image,
        /// What can be reached at the moment; more is loaded later.
        loaded: usize,
        header: usize,
        /// Height of a header that shines through
        glass: usize,
        /// Between these rows, that header has nothing on it.
        plain: (usize, usize),
        /// Between these rows, every picture is another one.
        noise: (usize, usize),
        /// Pictures in the page arrive so long after they came into view; 0 is at once.
        arrive: u64,
        /// When each of them came into view
        in_view: Vec<Option<u64>>,
        from: f64,
        to: f64,
        since: u64,
        now: u64,
        notch: f64,
        tells: bool,
        rows: Vec<usize>,
        /// During this time its window is not drawn.
        undrawn: (u64, u64),
        drawn: usize,
        /// Called with the time before every picture
        meanwhile: Box<dyn FnMut(&mut Sim)>,
        wish: Wish,
    }

    impl Sim {
        fn new(content: Image) -> Self {
            let loaded = content.h;
            Self { content, loaded, header: 0, glass: 0, plain: (0, 0), noise: (0, 0), arrive: 0, in_view: vec![None; 200], from: 0.0, to: 0.0, since: 0, now: 0, notch: 100.0, tells: true, rows: vec![], undrawn: (0, 0), drawn: 0, meanwhile: Box::new(|_| {}), wish: Wish::GoOn }
        }

        fn at(&self, now: u64) -> usize {
            // 120 ms for every movement
            let part = (now.saturating_sub(self.since) as f64 / 120.0).min(1.0);
            (self.from + (self.to - self.from) * part).round() as usize
        }

        fn jump(&mut self, to: f64) {
            self.from = self.at(self.now) as f64;
            self.to = to.clamp(0.0, (self.loaded - HIGH) as f64);
            self.since = self.now;
        }

        fn whole(&self) -> Image {
            let mut i = self.content.clone();
            bar(&mut i, 0, 0, self.content.w, self.header);
            if self.glass > 0 {
                glass(&mut i, self.glass);
            }
            i
        }
    }

    impl Page for Sim {
        fn picture(&mut self) -> Result<Image, String> {
            let mut m = std::mem::replace(&mut self.meanwhile, Box::new(|_| {}));
            m(self);
            self.meanwhile = m;
            self.now += 5;
            if !(self.undrawn.0..self.undrawn.1).contains(&self.now) {
                self.drawn = self.at(self.now);
            }
            let mut v = self.content.crop(0, self.drawn, self.content.w, HIGH);
            // One of 200 rows in every 300
            for k in (self.drawn / 300..(self.drawn + HIGH).div_ceil(300)).filter(|_| self.arrive > 0) {
                let (from, to) = ((k * 300 + 80).max(self.drawn), (k * 300 + 260).min(self.drawn + HIGH));
                if from < to && self.now < *self.in_view[k].get_or_insert(self.now) + self.arrive {
                    paint(&mut v, 20, from - self.drawn, self.content.w - 40, to - from, |_, _| [22, 18, 16]);
                }
            }
            bar(&mut v, 0, 0, self.content.w, self.header);
            if self.glass > 0 {
                glass(&mut v, self.glass);
            }
            if (self.plain.0..self.plain.1).contains(&self.drawn) {
                glass_ground(&mut v, 24);
            }
            if (self.noise.0..self.noise.1).contains(&self.drawn) {
                let mut seed = self.now + 1;
                v.px.chunks_exact_mut(4).for_each(|p| p[0] = random(&mut seed) as u8);
            }
            Ok(v)
        }
        fn turn(&mut self, notches: i32) -> Result<(), String> {
            self.jump(self.to + notches as f64 * self.notch);
            Ok(())
        }
        fn position(&mut self) -> Option<Position> {
            let range = (self.loaded - HIGH) as f64;
            self.tells.then(|| Position { percent: self.at(self.now.saturating_sub(300)) as f64 / range * 100.0, range })
        }
        fn go(&mut self, percent: f64) -> Result<(), String> {
            self.jump(percent / 100.0 * (self.loaded - HIGH) as f64);
            Ok(())
        }
        fn clock(&self) -> u64 {
            self.now
        }
        fn nap(&mut self, ms: u64) {
            self.now += ms;
        }
        fn wish(&mut self) -> Wish {
            self.wish
        }
        fn progress(&mut self, rows: usize, _: usize) {
            self.rows.push(rows);
        }
    }

    fn finish(out: Stitcher<Vec<u8>>, w: usize) -> Image {
        let (px, h, mixed) = out.finish().unwrap();
        assert!(!mixed);
        Image { w, h, px }
    }

    fn capture(s: &mut Sim, top: bool, max: usize) -> (End, Image) {
        let (e, got, _) = capture_with_notes(s, top, max);
        (e, got)
    }

    fn capture_with_notes(s: &mut Sim, top: bool, max: usize) -> (End, Image, bool) {
        let mut out = Stitcher::new(Vec::new());
        let mut a = Auto::new(s, &mut out, max);
        let e = if top { a.to_top().unwrap() } else { None };
        let e = e.unwrap_or_else(|| a.run().unwrap());
        let changed = a.notes.changed;
        (e, finish(out, s.content.w), changed)
    }

    #[test]
    fn the_whole_page_with_and_without_a_position() {
        for tells in [true, false] {
            let mut s = Sim::new(page(500, 5000, 3));
            (s.tells, s.header) = (tells, 50);
            let (e, got) = capture(&mut s, false, 60_000);
            assert_eq!((e, differs(&got, &s.whole())), (End::Reached, None));
            assert!(s.rows.is_sorted() && s.rows.last() == Some(&5000), "{:?}", s.rows);
            // From the middle to the top first.
            s.jump(2300.0);
            s.now += 500;
            let (e, got) = capture(&mut s, true, 60_000);
            assert_eq!((e, differs(&got, &s.whole())), (End::Reached, None));
            // Without that, from where it is.
            s.jump(2300.0);
            s.now += 500;
            s.header = 0;
            let (e, got) = capture(&mut s, false, 60_000);
            assert_eq!((e, differs(&got, &s.content.crop(0, 2300, 500, 2700))), (End::Reached, None));
        }
    }

    #[test]
    fn a_window_that_is_drawn_late_is_waited_for() {
        for from in (1000..6000).step_by(230) {
            for long in [700, 1500, 2500, 30_000] {
                let mut s = Sim::new(page(500, 5000, 3));
                s.header = 40;
                s.undrawn = (from, from + long);
                let (e, got, changed) = capture_with_notes(&mut s, false, 60_000);
                if long == 30_000 && got.h < 5000 {
                    // Too long: it says so, and what is there is right.
                    assert!(matches!(e, End::Stopped(_)) || changed, "{from} {e:?} {} {:?} at {} {:?}", got.h, s.rows, s.now, s.to);
                    assert_eq!(differs(&got, &s.whole().crop(0, 0, 500, got.h)), None, "{from}");
                } else {
                    assert_eq!((e, got.h, differs(&got, &s.whole())), (End::Reached, 5000, None), "{from} {long}");
                }
            }
        }
    }

    /// The same kind of page as the first real one that failed: a gallery of pictures under a tall
    /// header that shines through.
    #[test]
    fn a_gallery_under_a_header_that_shines_through_is_complete() {
        for (tells, high) in [(true, 58), (true, 90), (false, 58)] {
            let mut s = Sim::new(gallery(700, 5000, 8));
            (s.tells, s.glass) = (tells, high);
            let (e, got) = capture(&mut s, false, 60_000);
            assert_eq!((e, got.h, differs(&got, &s.whole())), (End::Reached, 5000, None), "{tells} {high}");
        }
    }

    /// The last good picture can be older than the pictures in it. Then nothing fits to it any more,
    /// however small the step, until it is taken again.
    #[test]
    fn pictures_that_arrive_late_do_not_stop_it() {
        for arrive in [100, 200, 300, 400, 900, 1500] {
            for high in [0, 58] {
                let mut s = Sim::new(gallery(700, 5000, 21));
                (s.arrive, s.glass) = (arrive, high);
                let (e, got) = capture(&mut s, false, 60_000);
                let whole = s.whole();
                if arrive <= 400 {
                    assert_eq!((e, got.h, differs(&got, &whole)), (End::Reached, 5000, None), "{arrive} {high}, {} ms", s.now);
                    continue;
                }
                // Too late: some have left the area before they arrive. Their places stay empty,
                // but everything else is where it belongs.
                assert_eq!((e, got.h), (End::Reached, 5000), "{arrive} {high}");
                let bad: Vec<usize> = (0..5000).filter(|y| got.row(*y) != whole.row(*y)).filter(|y| !(80..260).contains(&(y % 300)) || got.row(*y)[200 * 4..500 * 4].chunks_exact(4).any(|p| p != [22, 18, 16, 255])).collect();
                assert!(bad.is_empty(), "{arrive} {high}: {bad:?}");
            }
        }
    }

    /// In one stretch there is a header that shines through and has nothing on it. Nothing proves
    /// that it is one, so wide steps are refused. Small ones have enough in common, and afterwards
    /// it goes on in wide ones.
    #[test]
    fn it_goes_on_in_small_steps_where_wide_ones_fail() {
        for tells in [true, false] {
            let mut s = Sim::new(gallery(700, 9000, 12));
            (s.tells, s.plain, s.notch) = (tells, (2000, 4500), 50.0);
            let mut out = Stitcher::new(Vec::new());
            let mut a = Auto::new(&mut s, &mut out, 60_000);
            let e = a.run().unwrap();
            let (retries, steps) = (a.notes.retries, a.notes.steps);
            let joined = out.joined.clone();
            assert_eq!((e, differs(&finish(out, 700), &s.content)), (End::Reached, None), "{tells} {joined:?}");
            assert!((1..40).contains(&retries) && steps < 130, "{retries} {steps}");
            assert!(joined.iter().rev().take(6).any(|d| *d == 200), "wide again: {joined:?}");
        }
    }

    /// If not even the smallest step fits, it says so after a while, and what is there is right.
    #[test]
    fn it_gives_up_after_a_limited_number_of_tries() {
        for tells in [true, false] {
            let mut s = Sim::new(page(500, 6000, 3));
            s.tells = tells;
            s.noise = (2000, 6000);
            let mut out = Stitcher::new(Vec::new());
            let mut a = Auto::new(&mut s, &mut out, 60_000);
            let e = a.run().unwrap();
            let (pictures, now) = (a.notes.pictures, s.now);
            let got = finish(out, 500);
            assert_eq!(e, End::Stopped(Trouble::NoFit), "{tells}");
            assert!(got.h >= 2000 && now < 60_000 && pictures < 1000, "{} rows, {now} ms, {pictures} pictures", got.h);
            assert_eq!(differs(&got, &s.content.crop(0, 0, 500, got.h)), None, "{tells}");
        }
    }

    #[test]
    fn an_empty_stretch_is_crossed_by_the_position() {
        for (from, high) in [(1500, 1000), (700, 2500), (420, 900)] {
            let mut p = page(500, 6000, 17);
            paint(&mut p, 0, from, 500, high, |_, _| [255; 3]);
            let mut s = Sim::new(p);
            s.header = 40;
            let (e, got) = capture(&mut s, false, 60_000);
            assert_eq!((e, got.h, differs(&got, &s.whole())), (End::Reached, 6000, None), "{from} {high}");
        }
    }

    #[test]
    fn what_loads_late_at_the_end_is_there_too() {
        let mut s = Sim::new(page(500, 5000, 13));
        s.loaded = 2000;
        s.meanwhile = Box::new(|s| {
            // More comes 500 ms after the end was reached.
            if s.loaded < s.content.h && s.at(s.now) == s.loaded - HIGH && s.now > s.since + 620 {
                s.loaded = (s.loaded + 1500).min(s.content.h);
            }
        });
        let (e, got) = capture(&mut s, false, 60_000);
        assert_eq!((e, differs(&got, &s.content)), (End::Reached, None));
    }

    #[test]
    fn it_ends_before_the_limit_with_a_right_picture() {
        let mut s = Sim::new(page(500, 9000, 5));
        let (e, got) = capture(&mut s, false, 4000);
        assert_eq!(e, End::Limit);
        assert!((3500..=4000).contains(&got.h), "{}", got.h);
        assert_eq!(differs(&got, &s.content.crop(0, 0, 500, got.h)), None);
        assert_eq!((crate::most_rows(1000), crate::most_rows(4000)), (60_000, 30_000));
    }

    /// Pauses at 3 s, scrolls elsewhere meanwhile, and goes on at 5 s.
    fn pause_and_scroll(to: f64) -> Box<dyn FnMut(&mut Sim)> {
        Box::new(move |s| {
            if s.now > 3000 && s.now < 5000 {
                s.now = 5000;
                s.jump(to);
                s.now += 400;
                s.wish = Wish::Pause;
            }
        })
    }

    #[test]
    fn scrolling_during_a_pause_does_no_harm() {
        struct Resumes(Sim, usize);
        impl Page for Resumes {
            fn picture(&mut self) -> Result<Image, String> { self.0.picture() }
            fn turn(&mut self, n: i32) -> Result<(), String> { self.0.turn(n) }
            fn position(&mut self) -> Option<Position> { self.0.position() }
            fn go(&mut self, p: f64) -> Result<(), String> { self.0.go(p) }
            fn clock(&self) -> u64 { self.0.clock() }
            fn nap(&mut self, ms: u64) { self.0.nap(ms) }
            fn wish(&mut self) -> Wish {
                if self.0.wish == Wish::Pause {
                    self.1 += 1;
                    if self.1 > 20 {
                        self.0.wish = Wish::GoOn;
                    }
                }
                self.0.wish
            }
            fn progress(&mut self, _: usize, _: usize) {}
        }
        for (tells, to) in [(true, 5400.0), (true, 0.0), (true, 1500.0), (false, 5400.0), (false, 0.0)] {
            let mut s = Sim::new(page(500, 6000, 23));
            (s.tells, s.meanwhile) = (tells, pause_and_scroll(to));
            let mut s = Resumes(s, 0);
            let mut out = Stitcher::new(Vec::new());
            let e = Auto::new(&mut s, &mut out, 60_000).run().unwrap();
            assert!(s.1 > 20, "there was a pause");
            let got = finish(out, 500);
            assert_eq!(differs(&got, &s.0.content.crop(0, 0, 500, got.h)), None, "{tells} {to}");
            if tells {
                assert_eq!((e, got.h), (End::Reached, 6000), "{to}");
            } else {
                assert_eq!(e, End::Stopped(Trouble::NoFit), "{to}");
            }
        }
    }

    #[test]
    fn it_can_stop_go_on_by_hand_and_go_on_by_itself() {
        let mut s = Sim::new(page(500, 6000, 31));
        s.meanwhile = Box::new(|s| if s.now > 4000 { s.wish = Wish::Stop });
        let mut out = Stitcher::new(Vec::new());
        assert_eq!(Auto::new(&mut s, &mut out, 60_000).run().unwrap(), End::Asked);
        let so_far = out.height();
        assert!(so_far > 800 && so_far < 5000, "{so_far}");
        // By hand, in small steps.
        (s.meanwhile, s.wish) = (Box::new(|_: &mut Sim| {}), Wish::GoOn);
        let mut hand = Hand::default();
        for _ in 0..8 {
            s.turn(1).unwrap();
            for _ in 0..8 {
                s.nap(30);
                let f = Frame::new(s.picture().unwrap());
                let r = hand.picture(&mut out, f).unwrap();
                assert!(!matches!(r, Some(Added::Lost | Added::Ambiguous(..))), "{r:?}");
            }
        }
        assert!(out.height() >= so_far + 700, "{} after {so_far}", out.height());
        // Somewhere else it does not go on, and nothing is harmed.
        let there = s.to;
        s.jump(100.0);
        s.now += 300;
        assert_eq!(Auto::new(&mut s, &mut out, 60_000).run().unwrap(), End::Stopped(Trouble::Elsewhere));
        s.jump(there);
        s.now += 300;
        assert_eq!(Auto::new(&mut s, &mut out, 60_000).run().unwrap(), End::Reached);
        assert_eq!(differs(&finish(out, 500), &s.content), None);
    }

    /// Text on the left, and only the lines between the entries on the right.
    fn entries(h: usize) -> Image {
        let mut i = page(1000, h, 77);
        for y in 0..h {
            let line = y % 80 == 79;
            let from = if line { 0 } else { 512 };
            i.px[(y * 1000 + from) * 4..(y + 1) * 4000].chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&if line { [210, 210, 210, 255] } else { [250, 250, 250, 255] }));
        }
        i
    }

    #[test]
    fn a_picture_whose_right_half_is_further_down_is_never_used() {
        let content = entries(6000);
        let mut seed = 5u64;
        for shift in [5usize, -7isize as usize, 40] {
            let mut out = Stitcher::new(Vec::new());
            let mut hand = Hand::default();
            let (mut at, mut torn) = (0usize, 0);
            hand.picture(&mut out, Frame::new(content.crop(0, 0, 1000, HIGH))).unwrap();
            while at + HIGH < content.h {
                // Some small steps while it moves, now and then a torn picture, and then a rest.
                for step in 0..4 {
                    at = (at + 20 + (random(&mut seed) % 50) as usize).min(content.h - HIGH);
                    let mut i = content.crop(0, at, 1000, HIGH);
                    if step > 0 && random(&mut seed) % 2 == 0 {
                        let other = content.crop(0, at.wrapping_add(shift).min(content.h - HIGH), 1000, HIGH);
                        for y in 0..HIGH {
                            i.px[(y * 1000 + 512) * 4..(y + 1) * 4000].copy_from_slice(&other.row(y)[512 * 4..]);
                        }
                        torn += 1;
                    }
                    hand.picture(&mut out, Frame::new(i)).unwrap();
                }
                for _ in 0..2 {
                    let r = hand.picture(&mut out, Frame::new(content.crop(0, at, 1000, HIGH))).unwrap();
                    assert!(!matches!(r, Some(Added::Lost | Added::Ambiguous(..))), "{r:?} at {at}");
                }
            }
            assert!(torn > 20, "{torn}");
            assert_eq!(differs(&finish(out, 1000), &content), None, "{}", shift as isize);
        }
    }

    /// Somebody scrolls to these places, with pictures on the way, and rests at each.
    /// `view` draws the area at a row, in motion or at rest.
    fn hand_over(places: &[usize], w: usize, mut view: impl FnMut(usize, bool) -> Image) -> Image {
        let mut out = Stitcher::new(Vec::new());
        let mut hand = Hand::default();
        let mut at = 0i64;
        hand.picture(&mut out, Frame::new(view(0, false))).unwrap();
        for to in places {
            while at != *to as i64 {
                at += (*to as i64 - at).clamp(-60, 60);
                hand.picture(&mut out, Frame::new(view(at as usize, true))).unwrap();
            }
            for _ in 0..3 {
                let r = hand.picture(&mut out, Frame::new(view(at as usize, false))).unwrap();
                assert!(r != Some(Added::Lost), "at {at}");
            }
        }
        finish(out, w)
    }

    #[test]
    fn a_table_stays_whole_when_scrolling_back_by_full_rows() {
        let mut p = table();
        let mut seed = 6;
        for i in 0..200 {
            let n = random(&mut seed);
            paint(&mut p, 440, i * 30 + 8, 60, 12, |x, y| if n >> (x / 3 + y / 4 * 20) & 1 == 0 { [0; 3] } else { [255; 3] });
        }
        let got = hand_over(&[120, 60, 180, 90, 210, 120, 330, 240, 450, 330, 570, 510, 690, 600], 640, |y, _| p.crop(0, y, 640, HIGH));
        assert_eq!(got.h, 690 + HIGH);
        assert_eq!(differs(&got, &p.crop(0, 0, 640, got.h)), None);
    }

    #[test]
    fn what_was_not_drawn_yet_in_motion_is_replaced() {
        let p = page(640, 4000, 91);
        let mut seed = 9;
        let view = |y: usize, moves: bool| {
            let mut i = p.crop(0, y, 640, HIGH);
            if moves && random(&mut seed) % 2 == 0 {
                // A tile at the lower edge that is still empty.
                paint(&mut i, 256, HIGH - 90, 256, 90, |_, _| [250; 3]);
            }
            i
        };
        let got = hand_over(&[250, 500, 420, 760, 1000, 900, 1300, 1550], 640, view);
        assert_eq!(got.h, 1550 + HIGH);
        assert_eq!(differs(&got, &p.crop(0, 0, 640, got.h)), None);
    }

    #[test]
    fn what_loads_late_and_pushes_the_rest_down_is_there_too() {
        let (above, below) = (page(640, 1000, 93), page(640, 3000, 94));
        let mut picture = Image { w: 640, h: 200, px: vec![0; 640 * 200 * 4] };
        paint(&mut picture, 0, 0, 640, 200, |x, y| [(x * 3) as u8, (y * 5) as u8, (x + y) as u8]);
        for p in picture.px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        let join = |parts: &[&Image]| Image { w: 640, h: parts.iter().map(|p| p.h).sum(), px: parts.iter().flat_map(|p| p.px.clone()).collect() };
        let (before, after) = (join(&[&above, &below]), join(&[&above, &picture, &below]));
        // It appears while the place is near the lower edge, or already further up.
        for at in [650, 700, 760] {
            let mut late = false;
            let view = |y: usize, _: bool| {
                late |= y >= at;
                if late { &after } else { &before }.crop(0, y, 640, HIGH)
            };
            let got = hand_over(&[250, 500, 760, 1000, 1300, 1550], 640, view);
            assert_eq!(got.h, 1550 + HIGH);
            assert_eq!(differs(&got, &after.crop(0, 0, 640, got.h)), None, "{at}");
        }
    }

    #[test]
    fn the_position_shows_what_the_pictures_cannot() {
        let mut c = Check::default();
        assert_eq!(c.compare(0, 50.0), Verdict::Unknown);
        assert_eq!(c.compare(0, 50.4), Verdict::Fits);
        assert_eq!(c.compare(0, 180.0), Verdict::LeftBehind, "still at the first picture");
        assert_eq!(c.compare(300, 350.7), Verdict::Fits);
        // 200 rows appeared within the visible part.
        assert_eq!(c.compare(340, 590.0), Verdict::Changed);
        assert_eq!(c.compare(500, 750.0), Verdict::Fits, "and it goes on from there");
        // A control that counts lines.
        let mut c = Check::default();
        assert_eq!([(0, 0.0), (130, 10.0), (260, 20.0)].map(|(t, r)| c.compare(t, r)), [Verdict::Unknown; 3]);
    }

    /// With a header, a footer, and a round button with a soft shadow, scrolled back and forth.
    #[test]
    fn a_round_button_with_a_shadow_leaves_nothing_behind() {
        const H: usize = 600;
        let rounds: u64 = std::env::var("TRIALS").ok().and_then(|n| n.parse().ok()).unwrap_or(12);
        let one = |round: u64| {
                let p = list(640, 4000, round);
                let view = |y: usize, _: bool| {
                    let mut i = p.crop(0, y, 640, H);
                    let (cx, cy) = (600.0f32, 500.0f32);
                    for yy in 440..565 {
                        for xx in 545..640 {
                            let far = ((xx as f32 - cx).powi(2) + (yy as f32 - cy - 6.0).powi(2)).sqrt();
                            let q = &mut i.px[(yy * 640 + xx) * 4..][..3];
                            let shade = ((44.0 - far) / 16.0).clamp(0.0, 1.0) * 0.35;
                            q.iter_mut().for_each(|c| *c = (*c as f32 * (1.0 - shade)) as u8);
                            if ((xx as f32 - cx).powi(2) + (yy as f32 - cy).powi(2)).sqrt() < 28.0 {
                                let plus = (yy as f32 - cy).abs() < 1.0 && (xx as f32 - cx).abs() < 5.0;
                                q.copy_from_slice(if plus { &[255, 255, 255] } else { &[70, 60, 230] });
                            }
                        }
                    }
                    if round % 3 == 0 {
                        // Plain, with one word on it
                        paint(&mut i, 0, 0, 640, 46, |_, _| [87, 53, 29]);
                        bar(&mut i, 20, 16, 60, 12);
                    } else {
                        bar(&mut i, 0, 0, 640, 46);
                    }
                    bar(&mut i, 0, 560, 640, 40);
                    i
                };
                let mut out = Stitcher::new(Vec::new());
                let mut hand = Hand::default();
                let (mut seed, mut at) = (round * 7919, 0i64);
                hand.picture(&mut out, Frame::new(view(0, false))).unwrap();
                for turn in 0..60 {
                    let often = if round % 2 == 0 { 9 } else { 4 };
                    let step = if turn % often == often - 1 { -100 * (1 + (random(&mut seed) % 3) as i64) } else { 100 * (1 + (random(&mut seed) % 3) as i64) };
                    let to = (at + step).clamp(0, 3400);
                    while at != to {
                        at += (to - at).clamp(-70, 70).clamp(-30 - (random(&mut seed) % 41) as i64, 30 + (random(&mut seed) % 41) as i64);
                        hand.picture(&mut out, Frame::new(view(at as usize, true))).unwrap();
                    }
                    for _ in 0..random(&mut seed) % 4 {
                        hand.picture(&mut out, Frame::new(view(at as usize, false))).unwrap();
                    }
                }
                let got = finish(out, 640);
                // The last place of the button and the footer is right.
                let area = |i: &Image| i.crop(0, 46, 640, got.h - 46 - 170);
                let (g, w) = (area(&got), area(&p));
                let bad = g.px.chunks_exact(4).zip(w.px.chunks_exact(4)).filter(|(a, b)| a != b).count();
                (round, bad, differs(&g, &w).map(|y| y + 46))
            };
        let results: Vec<(u64, usize, Option<usize>)> = std::thread::scope(|s| {
            let one = &one;
            let parts: Vec<_> = (0..6).map(|t| s.spawn(move || (1..=rounds).filter(|r| r % 6 == t).map(one).collect::<Vec<_>>())).collect();
            parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
        });
        let bad: Vec<_> = results.iter().filter(|r| r.1 > 0).collect();
        assert!(bad.is_empty(), "{} of {rounds}: {bad:?}", bad.len());
    }

    #[test]
    fn a_header_that_shines_through_leaves_nothing_behind_when_turning_back() {
        let p = page(640, 4000, 92);
        let view = |y: usize, _: bool| {
            let mut i = p.crop(0, y, 640, HIGH);
            for q in i.px[..50 * 640 * 4].chunks_exact_mut(4) {
                (q[0], q[1], q[2]) = (q[0] / 8 + 90, q[1] / 8 + 70, q[2] / 8 + 60);
            }
            i
        };
        let got = hand_over(&[250, 500, 260, 760, 700, 1300, 1000, 1550], 640, view);
        assert_eq!(got.h, 1550 + HIGH);
        // The header is there once, in the first picture.
        let below = |i: &Image| i.crop(0, 50, 640, got.h - 50);
        assert_eq!(differs(&below(&got), &below(&p)), None);
    }

    #[test]
    fn a_window_that_is_not_drawn_any_more_is_no_end() {
        let mut s = Sim::new(page(500, 6000, 41));
        let mut frozen = None;
        struct Covered<'a>(Sim, &'a mut Option<Image>);
        impl Page for Covered<'_> {
            fn picture(&mut self) -> Result<Image, String> {
                let i = self.0.picture()?;
                if self.0.now < 3000 { return Ok(i) }
                Ok(self.1.get_or_insert(i).clone())
            }
            fn turn(&mut self, n: i32) -> Result<(), String> { self.0.turn(n) }
            fn position(&mut self) -> Option<Position> { self.0.position() }
            fn go(&mut self, p: f64) -> Result<(), String> { self.0.go(p) }
            fn clock(&self) -> u64 { self.0.clock() }
            fn nap(&mut self, ms: u64) { self.0.nap(ms) }
            fn wish(&mut self) -> Wish { Wish::GoOn }
            fn progress(&mut self, _: usize, _: usize) {}
        }
        s.header = 0;
        let mut s = Covered(s, &mut frozen);
        let mut out = Stitcher::new(Vec::new());
        let e = Auto::new(&mut s, &mut out, 60_000).run().unwrap();
        let got = finish(out, 500);
        assert!(got.h < 5000, "{}", got.h);
        assert!(matches!(e, End::Stopped(_)), "{e:?}");
        assert_eq!(differs(&got, &s.0.content.crop(0, 0, 500, got.h)), None);
    }

    #[test]
    fn an_area_that_is_too_low_or_all_alike_is_refused() {
        let mut s = Sim::new(page(500, 5000, 3));
        (s.notch, s.tells) = (350.0, false);
        let (e, got) = capture(&mut s, false, 60_000);
        assert!(matches!(e, End::Stopped(Trouble::TooLow | Trouble::NoFit)), "{e:?}");
        assert_eq!(differs(&got, &s.content.crop(0, 0, 500, got.h)), None);
        let one = page(500, 50, 4);
        let mut s = Sim::new(Image { w: 500, h: 5000, px: one.px.repeat(100) });
        s.tells = false;
        let (e, _) = capture(&mut s, false, 60_000);
        assert!(matches!(e, End::Stopped(_)), "{e:?}");
        let mut s = Sim::new(page(500, HIGH, 3));
        let (e, got) = capture(&mut s, false, 60_000);
        assert_eq!((e, got.h), (End::Reached, HIGH), "nothing to scroll");
    }

    /// The invented program with three columns, of which one scrolls, or all of it, or another one.
    struct Columns {
        s: Sim,
        told: Option<Pane>,
        /// Draws the area at a row.
        draw: Box<dyn Fn(&Image, usize) -> Image>,
    }

    impl Columns {
        fn new(content: Image, told: Option<Pane>, draw: impl Fn(&Image, usize) -> Image + 'static) -> Self {
            Self { s: Sim::new(content), told, draw: Box::new(draw) }
        }

        fn capture(&mut self) -> (End, Image, Option<Pane>, Notes) {
            let mut out = Stitcher::new(Vec::new());
            let mut a = Auto::new(self, &mut out, 60_000);
            let e = a.run().unwrap();
            let (notes, pane) = (a.notes, out.pane());
            (e, finish(out, 800), pane, notes)
        }
    }

    impl Page for Columns {
        fn picture(&mut self) -> Result<Image, String> {
            self.s.now += 5;
            Ok((self.draw)(&self.s.content, self.s.at(self.s.now)))
        }
        fn turn(&mut self, n: i32) -> Result<(), String> { self.s.turn(n) }
        fn position(&mut self) -> Option<Position> { self.s.position() }
        fn go(&mut self, p: f64) -> Result<(), String> { self.s.go(p) }
        fn pane(&mut self) -> Option<Pane> { self.told }
        fn clock(&self) -> u64 { self.s.clock() }
        fn nap(&mut self, ms: u64) { self.s.nap(ms) }
        fn wish(&mut self) -> Wish { Wish::GoOn }
        fn progress(&mut self, _: usize, _: usize) {}
    }

    /// Its rows end higher than those of the area, so the end is reached before the last ones.
    fn columns(content: &Image, y: usize) -> Image {
        panes(content, y.min(content.h - PANE.h), 5)
    }

    #[test]
    fn one_of_three_columns_scrolls() {
        for seed in 1..4 {
            for told in [Some(TOLD), None] {
                let mut c = Columns::new(page(WIDE, 4000, seed), told, columns);
                c.s.loaded = 4000 - PANE.h + HIGH;
                let (e, got, pane, notes) = c.capture();
                let whole = panes_whole(&c.s.content, 5, if told.is_some() { 586 } else { 588 });
                assert_eq!((e, got.h, differs(&got, &whole)), (End::Reached, whole.h, None), "{seed} {told:?} {notes:?}");
                assert_eq!(pane, told);
            }
        }
    }

    /// The pane that was told is a box in the page, and the page scrolls with the box in it.
    #[test]
    fn a_pane_that_moves_with_the_page_is_forgotten() {
        for seed in 1..4 {
            let whole = page(800, 4000, seed);
            let told = Pane { x: 200, y: 100, w: 400, h: 200 };
            let mut c = Columns::new(whole.clone(), Some(told), |p, y| p.crop(0, y, 800, 600));
            c.s.loaded = 4000 - 600 + HIGH;
            let (e, got, pane, notes) = c.capture();
            assert_eq!((e, got.h, differs(&got, &whole), pane), (End::Reached, 4000, None, None), "{seed} {notes:?}");
        }
    }

    /// By hand, another column is scrolled than the one that was told, which is known a little later.
    #[test]
    fn by_hand_any_column_can_be_scrolled() {
        for (told, first) in [(Some(TOLD), false), (Some(TOLD), true), (Some(Pane { x: 160, y: 62, w: 200, h: 524 }), true), (None, true)] {
            let content = page(WIDE, 3000, 6);
            let mut out = Stitcher::new(Vec::new());
            let mut hand = Hand::default();
            if let Some(p) = told.filter(|_| first) {
                out.set_pane(p).unwrap();
            }
            for y in (0..=2000).step_by(25) {
                for k in 0..3 {
                    let f = out.frame(panes(&content, y, 5)).unwrap();
                    let r = hand.picture(&mut out, f).unwrap();
                    assert!(!matches!(r, Some(Added::Lost | Added::Ambiguous(..))), "{told:?} {r:?} at {y}");
                    if let Some(p) = told.filter(|_| !first && y == 0 && k == 1) {
                        assert!(out.set_pane(p).unwrap());
                        hand = Hand::default();
                    }
                }
            }
            let right = told == Some(TOLD);
            assert_eq!(out.pane().is_some(), right);
            let mut whole = panes_whole(&content.crop(0, 0, WIDE, 2000 + PANE.h), 5, if right { 586 } else { 588 });
            // The scroll bar knows of all the rows.
            let real = panes(&content, 0, 5);
            for y in 0..(if right { 586 } else { 588 }) {
                let at = (y * 800 + PANE.x + WIDE) * 4;
                whole.px[at..(y + 1) * 3200].copy_from_slice(&real.px[at..(y + 1) * 3200]);
            }
            let got = finish(out, 800);
            assert_eq!((got.h, differs(&got, &whole)), (whole.h, None), "{told:?} {first}");
        }
    }

    /// After the end of a pane the wheel moves what is around it. That is no content of the pane.
    #[test]
    fn what_is_around_the_pane_is_not_joined_when_it_moves() {
        let (content, outside) = (page(WIDE, 1400, 8), page(800, 2000, 9));
        let mut out = Stitcher::new(Vec::new());
        out.set_pane(Pane { x: 200, y: 100, w: WIDE, h: 400 }).unwrap();
        let view = |inner: usize, outer: usize| {
            let mut i = outside.crop(0, outer, 800, 600);
            for r in 0..400usize {
                if let Some(y) = (r + 100).checked_sub(outer) {
                    i.px[(y * 800 + 200) * 4..][..WIDE * 4].copy_from_slice(content.row(inner + r));
                }
            }
            i
        };
        for y in (0..=1000).step_by(200) {
            let f = out.frame(view(y, 0)).unwrap();
            assert!(matches!(out.add(f, None).unwrap(), Added::Rows(_)));
        }
        for outer in [40, 80] {
            let f = out.frame(view(1000, outer)).unwrap();
            assert_eq!(out.add(f, None).unwrap(), Added::Lost, "{outer}");
        }
        let got = finish(out, 800);
        assert_eq!(got.h, 600 + 1000);
        assert_eq!(differs(&got.crop(200, 100, WIDE, 1400), &content), None);
    }
}
