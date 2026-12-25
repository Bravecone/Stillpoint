//! Choosing what to record: the options bar under the selection and the line above it that
//! shows the size of the finished video before anything starts.

use stillpoint_core::recording::{
    EncoderSupport, RecordingFormat, RecordingOptions, RecordingPlan, RecordingQuality, plan,
};
use stillpoint_core::{Point, Rect, place_toolbar};

use crate::aperture_ui::{ApertureLayout, ToolbarAction, ToolbarHit};

/// What is recorded. The order is that of the buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordMode {
    Region,
    Window,
    Screen,
}

impl RecordMode {
    pub const ALL: [Self; 3] = [Self::Region, Self::Window, Self::Screen];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordChip {
    Mode(RecordMode),
    Start,
    Fps,
    Quality,
    Pointer,
    /// What the computer plays.
    Sound,
    Microphone,
    /// Offered only where H.264 would shrink the picture.
    FullSize,
}

#[derive(Debug, Clone)]
pub struct RecordingBar {
    pub options: RecordingOptions,
    /// Bounds of every screen and what the graphics card behind it can encode.
    pub screens: Vec<(Rect, EncoderSupport)>,
    /// The mode shown as active.
    pub mode: RecordMode,
    /// An earlier selection is there to go back to with Esc.
    pub can_go_back: bool,
}

fn overlap(a: Rect, b: Rect) -> i64 {
    let w = (a.right.min(b.right) - a.left.max(b.left)).max(0) as i64;
    w * (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0) as i64
}

impl RecordingBar {
    pub fn new(options: RecordingOptions, screens: Vec<(Rect, EncoderSupport)>) -> Self {
        Self { options, screens, mode: RecordMode::Window, can_go_back: false }
    }

    pub fn screen_of(&self, r: Rect) -> Option<(Rect, EncoderSupport)> {
        self.screens.iter().copied().max_by_key(|(s, _)| overlap(*s, r))
    }

    /// One recording covers one screen: the part on the screen that shows most of it.
    pub fn clamp(&self, r: Rect) -> Rect {
        self.screen_of(r).map_or(r, |(s, _)| r.clamp_to(s))
    }

    pub fn screen_at(&self, p: Point) -> Option<Rect> {
        self.screens.iter().map(|s| s.0).find(|s| s.contains(p.x, p.y)).or(self.screens.first().map(|s| s.0))
    }

    /// The screen after this one, for choosing "Screen" again.
    pub fn screen_after(&self, r: Rect) -> Option<Rect> {
        let at = self.screens.iter().position(|s| s.0 == r)?;
        Some(self.screens[(at + 1) % self.screens.len()].0)
    }

    pub fn plan(&self, r: Rect) -> Result<RecordingPlan, String> {
        let r = self.clamp(r);
        let support = self.screen_of(r).map(|s| s.1).unwrap_or_default();
        plan((r.width() as u32, r.height() as u32), &self.options, support)
    }

    /// Text above the selection, and whether it needs attention.
    pub fn headline(&self, r: Rect) -> (String, bool) {
        match self.plan(r) {
            Ok(p) => (p.label(), p.is_reduced() || p.note.is_some()),
            Err(e) => (e, true),
        }
    }

    fn full_size_matters(&self, r: Rect) -> bool {
        let r = self.clamp(r);
        let support = self.screen_of(r).map(|s| s.1).unwrap_or_default();
        let compatible = RecordingOptions { format: RecordingFormat::Compatible, ..self.options };
        support.av1
            && self.options.quality != RecordingQuality::Small
            && plan((r.width() as u32, r.height() as u32), &compatible, support).map_or(true, |p| p.is_reduced())
    }

    /// The line at the top while nothing is selected yet.
    pub fn hint(&self) -> String {
        let how = match self.mode {
            RecordMode::Region => "Drag: Region  ·  [W] Window",
            _ => "Click: Window  ·  Drag: Region  ·  [Tab] Cycle",
        };
        let esc = if self.can_go_back { "Back" } else { "Cancel" };
        format!("Record  ·  {how}  ·  [F] Whole screen  ·  [M] Magnifier  ·  [Esc] {esc}")
    }

    pub fn toggle(&mut self, chip: &RecordChip) {
        let o = &mut self.options;
        match chip {
            RecordChip::Fps => o.fps = if o.fps == 60 { 30 } else { 60 },
            RecordChip::Quality => o.quality = o.quality.next(),
            RecordChip::Pointer => o.show_pointer = !o.show_pointer,
            RecordChip::Sound => o.system_sound = !o.system_sound,
            RecordChip::Microphone => o.microphone = !o.microphone,
            RecordChip::FullSize => {
                o.format = match o.format {
                    RecordingFormat::Compatible => RecordingFormat::FullSize,
                    RecordingFormat::FullSize => RecordingFormat::Compatible,
                }
            }
            RecordChip::Start | RecordChip::Mode(_) => {}
        }
    }

    /// Label, tooltip, width, and whether the chip is switched on.
    pub fn describe(&self, chip: &RecordChip) -> (String, &'static str, f32, bool) {
        let o = &self.options;
        match chip {
            RecordChip::Start => ("Record ↵".into(), "Start recording (Enter)", 84.0, true),
            RecordChip::Fps => (format!("{} fps", o.fps), "Pictures per second: 30 or 60", 58.0, false),
            RecordChip::Quality => (o.quality.label().into(), "Small file, Standard, or High quality", 88.0, false),
            RecordChip::Pointer => (
                if o.show_pointer { "Pointer on" } else { "Pointer off" }.into(),
                "Show the mouse pointer in the video",
                78.0,
                o.show_pointer,
            ),
            RecordChip::Sound => (
                if o.system_sound { "Sound on" } else { "Sound off" }.into(),
                "Record what the computer plays, this time",
                74.0,
                o.system_sound,
            ),
            RecordChip::Microphone => (
                if o.microphone { "Mic on" } else { "Mic off" }.into(),
                "Record the microphone, this time",
                60.0,
                o.microphone,
            ),
            RecordChip::FullSize => (
                "Full size".into(),
                "Keep every pixel with AV1 (needs a recent player)",
                70.0,
                o.format == RecordingFormat::FullSize,
            ),
            RecordChip::Mode(m) => {
                let on = self.mode == *m;
                let (label, tip, again, width) = match m {
                    RecordMode::Region => ("Region", "Record an area (R)", "Draw a new area (R)", 56.0),
                    RecordMode::Window => ("Window", "Record one window (W)", "Choose another window (W)", 60.0),
                    RecordMode::Screen if self.screens.len() > 1 => {
                        ("Screen", "Record all of this screen (F)", "Take the next screen", 56.0)
                    }
                    RecordMode::Screen => ("Screen", "Record all of this screen (F)", "Records all of this screen", 56.0),
                };
                (label.into(), if on { again } else { tip }, width, on)
            }
        }
    }

    pub fn layout(&self, selection: Rect, release: Point, monitor: Rect, scale: f32, moved: Option<Point>) -> ApertureLayout {
        let s = |dip: f32| (dip * scale).round() as i32;
        let (gap, pad, grip, btn_h, pill_h) = (s(4.0), s(6.0), s(18.0), s(30.0), s(42.0));
        // The modes come first, so that they stay in place when other buttons come or go.
        let mut chips: Vec<_> = RecordMode::ALL.map(RecordChip::Mode).into();
        chips.extend([RecordChip::Start, RecordChip::Sound, RecordChip::Microphone, RecordChip::Fps, RecordChip::Quality, RecordChip::Pointer]);
        if self.full_size_matters(selection) {
            chips.push(RecordChip::FullSize);
        }
        // On a narrow screen, what is also in Settings makes room.
        let spare = [RecordChip::Fps, RecordChip::Quality];
        for c in spare {
            let wide = |chips: &[RecordChip]| chips.iter().map(|c| s(self.describe(c).2) + gap).sum::<i32>() + grip + s(32.0) + pad * 2 + gap;
            if wide(&chips) > monitor.width() - s(12.0) {
                chips.retain(|x| *x != c);
            }
        }
        let mut items: Vec<_> = vec![(ToolbarAction::DragGrip, grip, "Drag to move this bar", false)];
        let ready = self.plan(selection).is_ok();
        for c in chips {
            let (_, tip, w, _) = self.describe(&c);
            let off = c == RecordChip::Start && !ready;
            items.push((ToolbarAction::Record(c), s(w), tip, off));
        }
        items.push((ToolbarAction::Cancel, s(32.0), "Cancel (Esc)", false));
        let width = pad * 2 + items.iter().map(|i| i.1 + gap_after(&i.0, gap)).sum::<i32>() - gap;

        let placed = place_toolbar(selection, release, width, pill_h, monitor, s(10.0), s(8.0));
        let edge = s(6.0);
        let at = moved.unwrap_or(Point::new(placed.rect.left, placed.rect.top));
        let left = at.x.clamp(monitor.left + edge, (monitor.right - edge - width).max(monitor.left + edge));
        let top = at.y.clamp(monitor.top + edge, (monitor.bottom - edge - pill_h).max(monitor.top + edge));
        let bar = Rect::from_xywh(left, top, width, pill_h);
        row(bar, pad, gap, btn_h, items)
    }

    /// The bar while nothing is selected yet: only the modes, at the top of the screen.
    pub fn layout_choosing(&self, monitor: Rect, scale: f32, below_hint: bool) -> ApertureLayout {
        let s = |dip: f32| (dip * scale).round() as i32;
        let (gap, pad, btn_h, pill_h) = (s(4.0), s(6.0), s(30.0), s(42.0));
        let mut items: Vec<_> = RecordMode::ALL
            .map(|m| {
                let chip = RecordChip::Mode(m);
                let (_, tip, w, _) = self.describe(&chip);
                (ToolbarAction::Record(chip), s(w), tip, false)
            })
            .into();
        let cancel = if self.can_go_back { "Cancel the recording" } else { "Cancel (Esc)" };
        items.push((ToolbarAction::Cancel, s(32.0), cancel, false));
        let width = pad * 2 + items.iter().map(|i| i.1 + gap_after(&i.0, gap)).sum::<i32>() - gap;
        let left = (monitor.left + monitor.right - width) / 2;
        let top = monitor.top + s(if below_hint { 48.0 } else { 12.0 });
        row(Rect::from_xywh(left, top, width, pill_h), pad, gap, btn_h, items)
    }
}

/// The three modes are joined into one selector.
fn gap_after(action: &ToolbarAction, gap: i32) -> i32 {
    let joined = matches!(action, ToolbarAction::Record(RecordChip::Mode(m)) if *m != RecordMode::Screen);
    if joined { 0 } else { gap }
}

fn row(bar: Rect, pad: i32, gap: i32, btn_h: i32, items: Vec<(ToolbarAction, i32, &'static str, bool)>) -> ApertureLayout {
    let mut x = bar.left + pad;
    let hits = items
        .into_iter()
        .map(|(action, w, tip, disabled)| {
            let rect = Rect::from_xywh(x, bar.top + (bar.height() - btn_h) / 2, w, btn_h);
            x += w + gap_after(&action, gap);
            ToolbarHit { rect, action, tooltip: tip.into(), disabled }
        })
        .collect();
    ApertureLayout { primary_rect: bar, subpill_rect: None, overflow_rect: None, placed_inside: false, hits }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar() -> RecordingBar {
        let all = EncoderSupport { h264: true, av1: true };
        let screens = vec![(Rect::new(0, 0, 5120, 2160), all), (Rect::new(5120, 0, 7040, 1080), EncoderSupport { h264: true, av1: false })];
        RecordingBar::new(RecordingOptions::default(), screens)
    }

    #[test]
    fn the_reduced_size_is_shown_and_can_be_avoided() {
        let mut b = bar();
        let screen = b.screens[0].0;
        assert_eq!(b.headline(screen), ("5120 × 2160 → 4096 × 1728 · 60 fps".into(), true));
        let l = b.layout(screen, Point::new(0, 0), screen, 2.0, None);
        assert!(l.hits.iter().any(|h| h.action == ToolbarAction::Record(RecordChip::FullSize)));
        assert!(l.hits.iter().all(|h| !h.disabled && l.primary_rect.contains(h.rect.left, h.rect.top) && screen.contains(h.rect.left, h.rect.bottom)));
        b.toggle(&RecordChip::FullSize);
        assert_eq!(b.headline(screen), ("5120 × 2160 · 60 fps · AV1".into(), false));
        // Nothing to choose where H.264 keeps the size anyway.
        let small = Rect::new(100, 100, 900, 700);
        assert!(!b.layout(small, Point::new(0, 0), screen, 1.0, None).hits.iter().any(|h| h.action == ToolbarAction::Record(RecordChip::FullSize)));
    }

    #[test]
    fn the_bar_fits_every_selection_screen_edge_and_scale() {
        let modes = |l: &ApertureLayout| -> Vec<Rect> {
            l.hits.iter().filter(|h| matches!(h.action, ToolbarAction::Record(RecordChip::Mode(_)))).map(|h| h.rect).collect()
        };
        let encoders = EncoderSupport { h264: true, av1: true };
        for (x, y, w, h, scales) in [
            (0, 0, 5120, 2160, &[1.0f32, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0][..]),
            (-3840, -500, 3840, 2160, &[1.0, 1.5, 2.0, 3.0]),
            (5120, 700, 1920, 1080, &[1.0, 1.25, 1.5, 2.0]),
            (0, 0, 1080, 1920, &[1.0, 1.25, 1.5]),
            (0, 0, 1280, 720, &[1.0, 1.25, 1.5]),
        ] {
            let screen = Rect::from_xywh(x, y, w, h);
            let b = RecordingBar::new(RecordingOptions::default(), vec![(screen, encoders)]);
            for &scale in scales {
                let mut selections = vec![screen];
                for (sw, sh) in [(16, 16), (300, 200), (w / 2, h / 2), (w, 300), (300, h)] {
                    for (fx, fy) in [(0, 0), (2, 0), (0, 2), (2, 2), (1, 1)] {
                        selections.push(Rect::from_xywh(x + (w - sw) * fx / 2, y + (h - sh) * fy / 2, sw, sh));
                    }
                }
                for sel in selections {
                    let chosen = b.layout(sel, Point::new(sel.right - 1, sel.bottom - 1), screen, scale, None);
                    let choosing = b.layout_choosing(screen, scale, true);
                    for l in [&chosen, &choosing] {
                        let what = format!("{sel:?} on {screen:?} at {scale}");
                        let p = l.primary_rect;
                        assert!(p.clamp_to(screen) == p, "bar outside the screen: {what}");
                        assert!(l.hits.iter().all(|h| h.rect.clamp_to(p) == h.rect), "button outside the bar: {what}");
                        assert!(l.hits.windows(2).all(|h| h[0].rect.right <= h[1].rect.left), "overlap: {what}");
                        let m = modes(l);
                        assert!(m.len() == 3 && m[0].right == m[1].left && m[1].right == m[2].left, "joined: {what}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_modes_keep_their_place_when_other_buttons_come_or_go() {
        let b = bar();
        let screen = b.screens[0].0;
        let at = |sel: Rect| {
            let l = b.layout(sel, Point::new(0, 0), screen, 2.0, Some(Point::new(900, 900)));
            (l.hits.len(), l.hits[1].clone().rect, l.hits[1].action.clone())
        };
        let (small, large) = (at(Rect::new(100, 100, 900, 700)), at(screen));
        assert_eq!((small.0 + 1, small.1, &small.2), (large.0, large.1, &large.2));
        assert_eq!(large.2, ToolbarAction::Record(RecordChip::Mode(RecordMode::Region)));
        assert_eq!(b.screen_after(b.screens[0].0), Some(b.screens[1].0));
        assert_eq!(b.screen_after(b.screens[1].0), Some(b.screens[0].0));
    }

    #[test]
    fn a_selection_across_two_screens_is_cut_to_the_larger_part() {
        let b = bar();
        assert_eq!(b.clamp(Rect::new(5000, 100, 6000, 900)), Rect::new(5120, 100, 6000, 900));
        assert_eq!(b.clamp(Rect::new(3000, 100, 5500, 900)), Rect::new(3000, 100, 5120, 900));
    }

    #[test]
    fn sound_is_off_until_chosen_and_always_offered() {
        let mut b = bar();
        let on = |b: &RecordingBar| [RecordChip::Sound, RecordChip::Microphone].map(|c| b.describe(&c).3);
        assert_eq!(on(&b), [false, false]);
        b.toggle(&RecordChip::Microphone);
        assert_eq!((on(&b), b.options.microphone, b.options.system_sound), ([false, true], true, false));
        // The narrowest screen, with every button.
        let screen = Rect::new(0, 0, 1080, 1920);
        b.screens = vec![(screen, EncoderSupport { h264: true, av1: true })];
        let l = b.layout(screen, Point::new(0, 0), screen, 1.5, None);
        for c in [RecordChip::Start, RecordChip::Sound, RecordChip::Microphone] {
            assert!(l.hits.iter().any(|h| h.action == ToolbarAction::Record(c.clone())), "{c:?}");
        }
    }

    #[test]
    fn without_an_encoder_recording_cannot_be_started() {
        let mut b = bar();
        b.screens = vec![(Rect::new(0, 0, 1920, 1080), EncoderSupport::default())];
        let r = Rect::new(0, 0, 800, 600);
        assert!(b.headline(r).1);
        let l = b.layout(r, Point::new(0, 0), b.screens[0].0, 1.0, None);
        assert!(l.hits.iter().any(|h| h.action == ToolbarAction::Record(RecordChip::Start) && h.disabled));
    }
}
