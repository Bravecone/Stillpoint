//! Screen recording: what will be recorded, at which size, and how the tray host and the
//! recorder process talk to each other. No Windows calls here, so that the overlay can show
//! the result of [`plan`] before anything starts.

use serde::{Deserialize, Serialize};

use crate::geometry::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingQuality {
    /// At most 1920 pixels wide and high.
    Small,
    #[default]
    Standard,
    High,
}

impl RecordingQuality {
    pub const ALL: [Self; 3] = [Self::Small, Self::Standard, Self::High];

    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "Small file",
            Self::Standard => "Standard",
            Self::High => "High quality",
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }

    /// Target in bits per pixel and frame at 60 frames per second.
    fn bits_per_pixel(self) -> f64 {
        match self {
            Self::Small => 0.05,
            Self::Standard => 0.06,
            Self::High => 0.12,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingFormat {
    /// H.264: plays everywhere, at most 4096 pixels wide.
    #[default]
    Compatible,
    /// AV1 where H.264 would have to shrink the picture; needs a recent player.
    FullSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    H264,
    Av1,
}

impl Codec {
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Av1 => "AV1",
        }
    }
}

/// Encoders of the graphics card that shows the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EncoderSupport {
    pub h264: bool,
    pub av1: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingOptions {
    pub quality: RecordingQuality,
    pub format: RecordingFormat,
    /// 30 or 60.
    pub fps: u32,
    pub show_pointer: bool,
    /// Lets the processor encode when the graphics card cannot. Off by default: it costs
    /// more than a full core and gigabytes of memory.
    pub allow_software: bool,
    /// What the computer plays. Off unless the user switches it on.
    #[serde(default)]
    pub system_sound: bool,
    /// Off unless the user switches it on.
    #[serde(default)]
    pub microphone: bool,
}

impl RecordingOptions {
    /// What is heard, in the user's words; `None` without sound.
    pub fn sound_label(&self) -> Option<&'static str> {
        match (self.system_sound, self.microphone) {
            (true, true) => Some("sound and microphone"),
            (true, false) => Some("sound"),
            (false, true) => Some("microphone"),
            (false, false) => None,
        }
    }
}

impl Default for RecordingOptions {
    fn default() -> Self {
        Self {
            quality: RecordingQuality::Standard,
            format: RecordingFormat::Compatible,
            fps: 60,
            show_pointer: true,
            allow_software: false,
            system_sound: false,
            microphone: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordingPlan {
    pub source: (u32, u32),
    pub output: (u32, u32),
    pub fps: u32,
    pub codec: Codec,
    pub hardware: bool,
    pub mbps: f64,
    /// Why this differs from what was asked for, in the user's words.
    pub note: Option<String>,
}

/// Largest H.264 picture every encoder here accepts (level 5.2).
const H264_SIDE: u32 = 4096;
const H264_PIXELS: u64 = 9_437_184;
const SMALL_SIDE: u32 = 1920;
/// Encoders refuse very small pictures; those get black edges instead.
const MIN_OUTPUT: (u32, u32) = (256, 144);

pub const NO_HARDWARE_ENCODER: &str = "The graphics card cannot encode video here. To record with the processor instead, turn that on in Settings > Recording.";

/// Scales down, never up, to fit both limits; even numbers, as the encoders require.
fn fit((w, h): (u32, u32), side: u32, pixels: u64) -> (u32, u32) {
    let (fw, fh) = (w as f64, h as f64);
    let k = (side as f64 / fw.max(fh)).min((pixels as f64 / (fw * fh)).sqrt()).min(1.0);
    let even = |v: f64| ((v * k + 0.001) as u32 & !1).max(2);
    (even(fw), even(fh))
}

pub fn plan(source: (u32, u32), options: &RecordingOptions, support: EncoderSupport) -> Result<RecordingPlan, String> {
    if source.0 == 0 || source.1 == 0 {
        return Err("The selected area is empty.".into());
    }
    let mut fps = if options.fps <= 30 { 30 } else { 60 };
    let mut note = None;
    let mut codec = Codec::H264;
    if options.format == RecordingFormat::FullSize {
        let too_large = options.quality != RecordingQuality::Small && fit(source, H264_SIDE, H264_PIXELS) != fit(source, u32::MAX, u64::MAX);
        if support.av1 && (too_large || !support.h264) {
            codec = Codec::Av1;
        } else if too_large {
            note = Some("AV1 is not available on this graphics card".to_string());
        }
    }
    let hardware = codec == Codec::Av1 || support.h264;
    if !hardware && !options.allow_software {
        return Err(NO_HARDWARE_ENCODER.into());
    }
    let (mut side, mut pixels) = match codec {
        Codec::H264 => (H264_SIDE, H264_PIXELS),
        Codec::Av1 => (8192, 8192 * 4320),
    };
    if options.quality == RecordingQuality::Small || !hardware {
        side = SMALL_SIDE;
        pixels = pixels.min(SMALL_SIDE as u64 * SMALL_SIDE as u64);
    }
    if !hardware {
        fps = 30;
        note = Some("encoded by the processor".into());
    }
    let (w, h) = fit(source, side, pixels);
    let mut output = (w.max(MIN_OUTPUT.0), h.max(MIN_OUTPUT.1));
    if codec == Codec::Av1 {
        // AV1 encoders fill up to a multiple of 16 themselves and then report the larger size;
        // a narrow black edge is better than repeated lines.
        output = (output.0.next_multiple_of(16), output.1.next_multiple_of(16));
    }
    // Half the frames need more than half the bits: neighbouring frames differ more.
    let rate = if fps == 30 { 36.0 } else { 60.0 };
    let mbps = (output.0 as f64 * output.1 as f64 * rate * options.quality.bits_per_pixel() / 1e6).clamp(1.5, 100.0);
    Ok(RecordingPlan { source, output, fps, codec, hardware, mbps, note })
}

impl RecordingPlan {
    /// Whether the file has fewer pixels than the screen shows.
    pub fn is_reduced(&self) -> bool {
        self.output.0 + 1 < self.source.0 || self.output.1 + 1 < self.source.1
    }

    /// `5120 × 2160 → 4096 × 1728 · 60 fps`
    pub fn label(&self) -> String {
        let mut s = format!("{} × {}", self.source.0, self.source.1);
        if self.is_reduced() {
            s += &format!(" → {} × {}", self.output.0, self.output.1);
        }
        s += &format!(" · {} fps", self.fps);
        if self.codec == Codec::Av1 {
            s += " · AV1";
        }
        if let Some(n) = &self.note {
            s += &format!(" · {n}");
        }
        s
    }

    /// Where a source of this size goes inside the output: centred, whole, never enlarged.
    pub fn placement(&self, (w, h): (u32, u32)) -> (u32, u32, u32, u32) {
        let (ow, oh) = (self.output.0 as f64, self.output.1 as f64);
        let k = (ow / w.max(1) as f64).min(oh / h.max(1) as f64).min(1.0);
        let even = |v: f64| ((v + 0.001) as u32 & !1).max(2);
        let (pw, ph) = (even(w as f64 * k), even(h as f64 * k));
        (((self.output.0 - pw) / 2) & !1, ((self.output.1 - ph) / 2) & !1, pw, ph)
    }

    /// Rough graphics memory needed: conversion targets, encoder references, captured frames.
    /// Measured: 331 MB at 5120 × 2160, 131 MB at 1920 × 1080 (from a 5120 × 2160 screen).
    pub fn video_memory_mb(&self) -> u64 {
        let px = |(w, h): (u32, u32)| w as u64 * h as u64;
        60 + (px(self.output) * 16 + px(self.source) * 12) / 1_048_576
    }
}

/// What is recorded, in physical pixels of the virtual desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordingTarget {
    /// The window itself, also while it is covered or moves.
    Window { hwnd: isize, bounds: Rect },
    /// A fixed part of one screen, or all of it.
    Region { bounds: Rect },
}

impl RecordingTarget {
    pub fn bounds(&self) -> Rect {
        match self {
            Self::Window { bounds, .. } | Self::Region { bounds } => *bounds,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingJob {
    pub target: RecordingTarget,
    pub options: RecordingOptions,
    pub directory: String,
    /// File name without extension.
    pub stem: String,
    /// Exists while a recording is unfinished, so that it can be recovered.
    pub journal: String,
    /// 0 = no limit.
    pub max_minutes: u32,
    /// The recording stops when the drive has less space left than this.
    pub reserve_mb: u64,
    /// A frame around what is recorded. It is never in the file.
    #[serde(default = "yes")]
    pub show_frame: bool,
    /// Colours of the selection: dark, light, or as Windows.
    #[serde(default)]
    pub dark_theme: Option<bool>,
}

fn yes() -> bool {
    true
}

/// Contents of the journal file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingJournal {
    pub pid: u32,
    pub fragment: String,
    pub stem: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum RecorderCommand {
    Start { job: Box<RecordingJob> },
    Pause,
    Resume,
    Stop,
    Discard,
    /// Finish the interrupted recording named in this journal.
    Recover { journal: String },
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    User,
    WindowClosed,
    DisplayChanged,
    DiskFull,
    TimeLimit,
    FileLimit,
    /// The graphics driver, encoder, or drive failed; the part before that was kept.
    Failure,
    /// Finished after the recorder or the computer had stopped.
    Recovered,
}

impl StopReason {
    /// `None` for an ordinary stop.
    pub fn message(self) -> Option<&'static str> {
        match self {
            Self::User => None,
            Self::WindowClosed => Some("Saved: the window was closed"),
            Self::DisplayChanged => Some("Saved: the screen changed"),
            Self::DiskFull => Some("Saved: the drive is almost full"),
            Self::TimeLimit => Some("Saved: the time limit was reached"),
            Self::FileLimit => Some("Saved: the drive allows no larger file"),
            Self::Failure => Some("Recording failed; first part saved"),
            Self::Recovered => Some("Interrupted recording recovered"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RecorderEvent {
    Ready { pid: u32 },
    Started { plan: RecordingPlan, encoder: String },
    Paused { reason: Option<String> },
    Resumed,
    /// Shown while recording, for example when frames are lost.
    Warning { message: String },
    /// Recording has ended; the file is being finished.
    Finishing,
    Finished { file: FinishedRecording },
    /// Follows `Finished` when the first picture could be read.
    Preview { preview: crate::protocol::Preview },
    Discarded,
    Failed { message: String },
}

/// Where frames of a recording came from and went. All but the estimate are facts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FrameCounts {
    pub written: u64,
    /// The same picture written again. Normal while the screen does not change.
    pub repeated: u64,
    /// The recorder itself was held up while the picture was moving.
    pub missed_by_recorder: u64,
    /// The encoder had no room for another frame.
    pub missed_by_encoder: u64,
    /// Time left out because the recorder stood still, for example while the computer slept.
    pub missing_seconds: f64,
    /// Moments at which Windows probably had a newer picture but handed it over too late.
    /// Never a reason for a warning.
    pub late_from_windows_estimate: u64,
}

impl FrameCounts {
    pub fn lost(&self) -> u64 {
        self.missed_by_recorder + self.missed_by_encoder
    }
}

/// How a source of sound was delivered. Numbers only, no device names and no content.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundFacts {
    pub microphone: bool,
    pub packets: u64,
    /// Breaks between packets that were filled with silence. Normal for system sound, which is
    /// not delivered while nothing plays; a fault for a microphone.
    pub gaps: u64,
    pub gap_ms: f64,
    /// Sound that never came: the time covered by the packets less their length.
    pub missing_ms: f64,
    /// Until the first packet came, from opening the device.
    pub first_after_ms: f64,
    /// Breaks that Windows itself reported. Some devices report many without any.
    pub reported_breaks: u64,
    /// When packets were read, counted from the end of the time they are stamped with. Negative:
    /// stamped with a time still to come.
    pub read_after_ms: [f64; 2],
    /// Delay of the device according to Windows.
    pub latency_ms: f64,
}

/// Diagnostics of the last recording, kept as `last_recording.json` in the data folder.
/// They hold no names, paths, or content.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingDiagnostics {
    pub version: String,
    pub encoder: String,
    pub plan: RecordingPlan,
    pub ended_by: StopReason,
    pub seconds: f64,
    pub frames: FrameCounts,
    #[serde(default)]
    pub sound: Vec<SoundFacts>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinishedRecording {
    pub path: String,
    pub seconds: f64,
    pub bytes: u64,
    pub reason: StopReason,
    #[serde(default)]
    pub frames: FrameCounts,
    /// Something the user should know about the file.
    pub note: Option<String>,
}

/// `0:42`, `12:05`, `1:02:03`
pub fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: EncoderSupport = EncoderSupport { h264: true, av1: true };
    const NONE: EncoderSupport = EncoderSupport { h264: false, av1: false };

    fn options() -> RecordingOptions {
        RecordingOptions::default()
    }

    #[test]
    fn full_screen_is_reduced_for_h264_and_says_so() {
        let p = plan((5120, 2160), &options(), ALL).unwrap();
        assert_eq!((p.output, p.codec, p.hardware), ((4096, 1728), Codec::H264, true));
        assert!(p.is_reduced());
        assert_eq!(p.label(), "5120 × 2160 → 4096 × 1728 · 60 fps");
    }

    #[test]
    fn av1_keeps_the_full_size() {
        let o = RecordingOptions { format: RecordingFormat::FullSize, fps: 30, ..options() };
        let p = plan((5120, 2160), &o, ALL).unwrap();
        assert_eq!((p.output, p.codec), ((5120, 2160), Codec::Av1));
        assert_eq!(p.label(), "5120 × 2160 · 30 fps · AV1");
        let p = plan((5120, 2160), &o, EncoderSupport { h264: true, av1: false }).unwrap();
        assert_eq!((p.output, p.codec), ((4096, 1728), Codec::H264));
        assert!(p.label().contains("AV1 is not available"));
        // H.264 is enough here.
        let p = plan((2560, 1440), &o, ALL).unwrap();
        assert_eq!((p.output, p.codec, p.note), ((2560, 1440), Codec::H264, None));
        let p = plan((5000, 1003), &o, ALL).unwrap();
        assert_eq!((p.output, p.codec, p.is_reduced()), ((5008, 1008), Codec::Av1, false));
        assert_eq!(p.placement((5000, 1003)), (4, 2, 5000, 1002));
    }

    #[test]
    fn the_processor_encodes_only_when_allowed_and_then_visibly_less() {
        assert_eq!(plan((1920, 1080), &options(), NONE).unwrap_err(), NO_HARDWARE_ENCODER);
        let o = RecordingOptions { allow_software: true, ..options() };
        let p = plan((3840, 2160), &o, NONE).unwrap();
        assert_eq!((p.output, p.fps, p.hardware), ((1920, 1080), 30, false));
        assert!(p.label().contains("encoded by the processor"));
        assert!(plan((3840, 2160), &o, ALL).unwrap().hardware);
    }

    #[test]
    fn sizes_are_even_within_limits_and_never_enlarged() {
        for (w, h) in [(1, 1), (7, 3000), (333, 777), (4097, 4097), (1081, 1921), (7680, 4320), (5120, 200)] {
            for quality in RecordingQuality::ALL {
                for format in [RecordingFormat::Compatible, RecordingFormat::FullSize] {
                    let p = plan((w, h), &RecordingOptions { quality, format, ..options() }, ALL).unwrap();
                    let (ow, oh) = p.output;
                    assert!(ow % 2 == 0 && oh % 2 == 0, "{w}x{h}: {ow}x{oh}");
                    assert!(ow <= w.max(MIN_OUTPUT.0) + 15 && oh <= h.max(MIN_OUTPUT.1) + 15);
                    if p.codec == Codec::H264 {
                        assert!(ow <= H264_SIDE && oh <= H264_SIDE && ow as u64 * oh as u64 <= H264_PIXELS);
                    }
                    let (x, y, pw, ph) = p.placement((w, h));
                    assert!(x + pw <= ow && y + ph <= oh, "{w}x{h} in {ow}x{oh}: {x},{y} {pw}x{ph}");
                }
            }
        }
        let p = plan((1920, 1080), &options(), ALL).unwrap();
        assert_eq!((p.output, p.placement((1920, 1080))), ((1920, 1080), (0, 0, 1920, 1080)));
        // An odd size loses one pixel row; that is not worth a warning.
        assert!(!plan((1921, 1081), &options(), ALL).unwrap().is_reduced());
    }

    #[test]
    fn a_resized_window_stays_whole_inside_the_picture() {
        let p = plan((1600, 900), &options(), ALL).unwrap();
        assert_eq!(p.placement((3200, 900)), (0, 224, 1600, 450));
        assert_eq!(p.placement((800, 600)), (400, 150, 800, 600));
    }

    #[test]
    fn messages_survive_the_pipe() {
        let job = RecordingJob {
            target: RecordingTarget::Window { hwnd: 0x1234, bounds: Rect::new(-10, 0, 100, 50) },
            options: options(), directory: "d".into(), stem: "s".into(), journal: "j".into(),
            max_minutes: 30, reserve_mb: 1024, show_frame: true, dark_theme: None,
        };
        let raw = serde_json::to_string(&RecorderCommand::Start { job: Box::new(job.clone()) }).unwrap();
        let RecorderCommand::Start { job: back } = serde_json::from_str(&raw).unwrap() else { panic!() };
        assert_eq!(back.target, job.target);
        assert!(!raw.contains('\n'));
        assert_eq!((clock(42.9), clock(725.0), clock(3723.0)), ("0:42".into(), "12:05".into(), "1:02:03".into()));
    }
}
