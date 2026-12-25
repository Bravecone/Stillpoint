//! Records what the computer plays and the microphone, each only when asked for.
//!
//! Every source has a thread of its own that puts its packets on a [`Timeline`]. The recording
//! loop takes the sound for exactly the stretches of time it keeps, so a pause is cut at the
//! same place in sound and picture. Trouble with a device gives silence and a message; it
//! never ends a recording.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use stillpoint_core::recording::{RecordingOptions, SoundFacts};
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

use crate::timeline::{Frame, RATE, Stamps, Timeline, frame_at};
use crate::{Res, now};

/// Sound is taken this long after it was heard: until then, packets may still arrive.
const LAG: i64 = 1_500_000;
/// Written in pieces of at least this many frames, 50 ms.
const PIECE: usize = RATE as usize / 20;
const POLL: Duration = Duration::from_millis(10);
/// A missing device is looked for again this often.
const RETRY: Duration = Duration::from_secs(1);
/// Wireless microphones need up to a second before they deliver anything.
pub(crate) const MICROPHONE_WITHIN: i64 = 15_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundSource {
    System,
    Microphone,
}

/// The loudest value of each source since it was last asked for.
#[derive(Default)]
pub struct Levels([AtomicU32; 2]);

impl Levels {
    fn heard(&self, source: SoundSource, packet: &[Frame]) {
        let peak = packet.iter().flatten().map(|v| v.unsigned_abs()).max().unwrap_or(0);
        self.0[source as usize].fetch_max(peak as u32, Ordering::Relaxed);
    }

    /// 0.0 is silence, 1.0 the loudest possible.
    pub fn take(&self, source: SoundSource) -> f32 {
        self.0[source as usize].swap(0, Ordering::Relaxed) as f32 / 32768.0
    }
}

/// What a thread needs to deliver sound and say what is wrong.
struct Delivery {
    source: SoundSource,
    timeline: Arc<Mutex<Timeline>>,
    levels: Arc<Levels>,
    facts: Arc<Mutex<SoundFacts>>,
    stop: Arc<AtomicBool>,
    asked: i64,
    /// Set with the first packet, or when the source does not work.
    settled: Arc<AtomicBool>,
    /// `Ok` when the source works (again).
    state: mpsc::Sender<(SoundSource, Result<(), String>)>,
}

impl Delivery {
    fn packet(&self, stamps: &mut Stamps, time: i64, frames: &[Frame]) {
        let read = now();
        self.settled.store(true, Ordering::SeqCst);
        self.levels.heard(self.source, frames);
        let after = (read - time) as f64 / 1e4 - frames.len() as f64 * 1000.0 / RATE as f64;
        self.note(|f| {
            f.read_after_ms = if f.packets == 0 { [after; 2] } else { [f.read_after_ms[0].min(after), f.read_after_ms[1].max(after)] };
            f.packets += 1;
            if f.packets == 1 {
                f.first_after_ms = (read - self.asked) as f64 / 1e4;
            }
        });
        let mut timeline = self.timeline.lock().unwrap_or_else(|e| e.into_inner());
        stamps.add(time, read, frames, &mut |time, frames| timeline.push(time, frames));
    }

    fn note(&self, change: impl FnOnce(&mut SoundFacts)) {
        change(&mut self.facts.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Opens the source again and again until the recording ends.
    fn run(&self, open: &mut dyn FnMut(&Self) -> Result<(), String>) {
        let mut told = None;
        while !self.stopped() {
            if let Err(e) = open(self)
                && told.as_ref() != Some(&e)
            {
                let _ = self.state.send((self.source, Err(e.clone())));
                told = Some(e);
                self.settled.store(true, Ordering::SeqCst);
            }
            if !self.stopped() {
                std::thread::sleep(RETRY);
            }
        }
    }

    fn works(&self) {
        let _ = self.state.send((self.source, Ok(())));
    }
}

pub(crate) struct Sound {
    sources: Vec<Arc<Mutex<Timeline>>>,
    facts: Vec<Arc<Mutex<SoundFacts>>>,
    /// Set as soon as the microphone delivers or is known not to.
    microphone: Option<Arc<AtomicBool>>,
    stop: Arc<AtomicBool>,
    state: mpsc::Receiver<(SoundSource, Result<(), String>)>,
    /// Sources that never delivered anything, with the reason.
    silent: Vec<(SoundSource, Option<String>)>,
    /// Stretches still to be taken: first frame on the clock, and their number.
    waiting: VecDeque<(i64, usize)>,
    ready: Vec<Frame>,
    /// Frames handed out so far.
    written: i64,
}

impl Sound {
    /// `None` when no sound was asked for: then no device is touched.
    pub fn start(options: &RecordingOptions, levels: &Arc<Levels>) -> Res<Option<Self>> {
        let wanted: Vec<_> = [(options.system_sound, SoundSource::System), (options.microphone, SoundSource::Microphone)]
            .into_iter()
            .filter_map(|(on, s)| on.then_some(s))
            .collect();
        if wanted.is_empty() {
            return Ok(None);
        }
        let (tx, state) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (mut sources, mut facts) = (Vec::new(), Vec::new());
        let mut microphone = None;
        for &source in &wanted {
            let timeline = Arc::<Mutex<Timeline>>::default();
            let about = Arc::new(Mutex::new(SoundFacts { microphone: source == SoundSource::Microphone, ..Default::default() }));
            let settled = Arc::<AtomicBool>::default();
            if source == SoundSource::Microphone {
                microphone = Some(settled.clone());
            }
            let delivery = Delivery { settled, source, timeline: timeline.clone(), levels: levels.clone(), facts: about.clone(), asked: now(), stop: stop.clone(), state: tx.clone() };
            // Tests must never reach a real device, whatever else they ask for.
            let test = std::env::var_os(stillpoint_core::SYNTHETIC_DESKTOP_TEST_ENV).is_some();
            let work = move || {
                if test {
                    let generated = Generated::from_env(source);
                    delivery.run(&mut |d| generated.deliver(d));
                } else {
                    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                    delivery.run(&mut |d| from_device(d));
                }
            };
            std::thread::Builder::new().name("sound".into()).spawn(work).map_err(|e| format!("recording sound: {e}"))?;
            sources.push(timeline);
            facts.push(about);
        }
        let silent = wanted.into_iter().map(|s| (s, None)).collect();
        Ok(Some(Self { sources, facts, microphone, stop, state, silent, waiting: VecDeque::new(), ready: Vec::new(), written: 0 }))
    }

    /// Whether the microphone still has to deliver its first packet. System sound says nothing
    /// while nothing plays, so nobody waits for it.
    pub fn is_opening(&self) -> bool {
        self.microphone.as_ref().is_some_and(|m| !m.load(Ordering::SeqCst))
    }

    /// Keeps the sound of one tick: `pts..pts + tick` in the file, heard `shift` later on the
    /// clock. `shift` changes only when something was left out.
    pub fn keep(&mut self, pts: i64, tick: i64, shift: i64) {
        let (from, to) = (frame_at(pts), frame_at(pts + tick));
        self.waiting.push_back((from + frame_at(shift), (to - from) as usize));
    }

    fn take(&mut self, until: i64) {
        while let Some(&(from, count)) = self.waiting.front().filter(|(from, count)| from + *count as i64 <= until) {
            self.waiting.pop_front();
            let at = self.ready.len();
            self.ready.resize(at + count, [0; 2]);
            for s in &self.sources {
                s.lock().unwrap_or_else(|e| e.into_inner()).mix(from, &mut self.ready[at..]);
            }
        }
    }

    /// Hands out what is complete, with the number of its first frame in the file.
    pub fn write(&mut self, to: &mut dyn FnMut(&[Frame], i64) -> Res<()>) -> Res<()> {
        self.take(frame_at(now() - LAG));
        if self.ready.len() < PIECE { Ok(()) } else { self.hand_out(to) }
    }

    fn hand_out(&mut self, to: &mut dyn FnMut(&[Frame], i64) -> Res<()>) -> Res<()> {
        if self.ready.is_empty() {
            return Ok(());
        }
        to(&self.ready, self.written)?;
        self.written += self.ready.len() as i64;
        self.ready.clear();
        Ok(())
    }

    /// Waits for the last packets, at most [`LAG`], and hands out the rest.
    pub fn finish(&mut self, to: &mut dyn FnMut(&[Frame], i64) -> Res<()>) -> Res<()> {
        let end = self.waiting.back().map_or(0, |(from, count)| from + *count as i64);
        while frame_at(now() - LAG) < end
            && self.sources.iter().any(|s| s.lock().unwrap_or_else(|e| e.into_inner()).end() < end)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.stop.store(true, Ordering::SeqCst);
        self.take(i64::MAX);
        self.hand_out(to)
    }

    /// Messages for the user since the last call.
    pub fn messages(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok((source, state)) = self.state.try_recv() {
            match state {
                Ok(()) => self.silent.retain(|(s, _)| *s != source),
                Err(why) => {
                    if let Some(s) = self.silent.iter_mut().find(|(s, _)| *s == source) {
                        s.1 = Some(why.clone());
                    }
                    out.push(why);
                }
            }
        }
        out
    }

    /// How each source was delivered, for the diagnostics.
    pub fn facts(&self) -> Vec<SoundFacts> {
        let each = self.facts.iter().zip(&self.sources).map(|(f, t)| {
            let (f, t) = (f.lock().unwrap_or_else(|e| e.into_inner()), t.lock().unwrap_or_else(|e| e.into_inner()));
            SoundFacts { gaps: t.gaps, gap_ms: t.gap_frames as f64 * 1000.0 / RATE as f64, missing_ms: t.missing as f64 * 1000.0 / RATE as f64, ..f.clone() }
        });
        each.collect()
    }

    /// For the note on the finished file: sources that were asked for and never worked.
    pub fn missing(&mut self) -> Option<String> {
        self.messages();
        let names: Vec<_> = self
            .silent
            .iter()
            .map(|(s, _)| match s {
                SoundSource::System => "the computer's sound",
                SoundSource::Microphone => "the microphone",
            })
            .collect();
        (!names.is_empty()).then(|| format!("Recorded without {}.", names.join(" and ")))
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn problem(source: SoundSource, e: &windows::core::Error) -> String {
    match source {
        SoundSource::Microphone if e.code() == E_ACCESSDENIED => {
            "Windows blocks the microphone. Allow it in Windows Settings > Privacy & security > Microphone.".into()
        }
        SoundSource::Microphone => "The microphone is not available. Its sound is missing until it is back.".into(),
        SoundSource::System => "The sound output is not available. Its sound is missing until it is back.".into(),
    }
}

/// Delivers from the standard device until the recording ends or the device changes.
fn from_device(d: &Delivery) -> Result<(), String> {
    device_packets(d).map_err(|e| problem(d.source, &e))
}

fn device_packets(d: &Delivery) -> windows::core::Result<()> {
    let flow = if d.source == SoundSource::System { eRender } else { eCapture };
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let standard = || -> windows::core::Result<(IMMDevice, String)> {
            let device = devices.GetDefaultAudioEndpoint(flow, eConsole)?;
            let id = device.GetId()?;
            let name = id.to_string().unwrap_or_default();
            CoTaskMemFree(Some(id.0 as _));
            Ok((device, name))
        };
        let (device, opened) = standard()?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: RATE as u32 * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let loopback = if d.source == SoundSource::System { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
        let flags = loopback | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 5_000_000, 0, &format, None)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        let latency = client.GetStreamLatency().unwrap_or(0) as f64 / 1e4;
        d.note(|f| f.latency_ms = latency);
        client.Start()?;
        d.works();
        let mut stamps = Stamps::default();
        let mut look_again = now() + 10_000_000;
        while !d.stopped() {
            std::thread::sleep(POLL);
            while capture.GetNextPacketSize()? > 0 {
                let (mut p, mut n, mut flags, mut heard) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                capture.GetBuffer(&mut p, &mut n, &mut flags, None, Some(&mut heard))?;
                // The first packet always counts as a break.
                if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                    d.note(|f| f.reported_breaks += (f.packets > 0) as u64);
                }
                let time = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 || heard == 0 {
                    now() - n as i64 * 10_000_000 / RATE
                } else {
                    heard as i64
                };
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || p.is_null() {
                    d.packet(&mut stamps, time, &vec![[0; 2]; n as usize]);
                } else {
                    d.packet(&mut stamps, time, std::slice::from_raw_parts(p as *const Frame, n as usize));
                }
                capture.ReleaseBuffer(n)?;
            }
            // Headphones plugged in: go on with the new standard device.
            if now() > look_again {
                look_again = now() + 10_000_000;
                if standard()?.1 != opened {
                    break;
                }
            }
        }
        client.Stop()
    }
}

/// Stands in for the devices in tests: the system clicks at every full second of the clock,
/// the microphone hums quietly.
///
/// `STILLPOINT_TEST_SOUND` can hold `speed=1.001` (a clock that runs fast), `gone=2-4` (no
/// device between these seconds), `delay=0.23` (stamps with the delay of headphones), `opens=0.8`
/// (seconds until the first packet), and `absent` (never a device), separated by commas.
struct Generated {
    source: SoundSource,
    speed: f64,
    gone: (i64, i64),
    absent: bool,
    delay: i64,
    opens: Duration,
    began: i64,
}

impl Generated {
    fn from_env(source: SoundSource) -> Self {
        let text = std::env::var("STILLPOINT_TEST_SOUND").unwrap_or_default();
        let value = |key: &str| text.split(',').find_map(|p| p.strip_prefix(key)?.strip_prefix('='));
        let second = |s: &str| s.parse::<f64>().map_or(0, |s| (s * 1e7) as i64);
        Self {
            source,
            speed: value("speed").and_then(|v| v.parse().ok()).unwrap_or(1.0),
            gone: value("gone").and_then(|v| v.split_once('-')).map_or((0, 0), |(a, b)| (second(a), second(b))),
            delay: value("delay").map_or(0, second),
            opens: Duration::from_nanos(value("opens").map_or(0, second) as u64 * 100),
            absent: text.split(',').any(|p| p == "absent"),
            began: now(),
        }
    }

    fn sample(&self, time: f64) -> i16 {
        match self.source {
            // 5 ms of 2 kHz.
            SoundSource::System => {
                let into = time.rem_euclid(1.0);
                if into < 0.005 { ((into * 2000.0 * std::f64::consts::TAU).sin() * 16_000.0) as i16 } else { 0 }
            }
            SoundSource::Microphone => ((time * 440.0 * std::f64::consts::TAU).sin() * 1000.0) as i16,
        }
    }

    fn missing(&self) -> bool {
        self.absent || (self.gone.0..self.gone.1).contains(&(now() - self.began))
    }

    fn deliver(&self, d: &Delivery) -> Result<(), String> {
        let gone = || problem(self.source, &windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
        if self.missing() {
            return Err(gone());
        }
        d.works();
        std::thread::sleep(self.opens);
        let (start, mut stamps) = (now(), Stamps::default());
        let mut sent = 0i64;
        while !d.stopped() {
            std::thread::sleep(POLL);
            if self.missing() {
                return Err(gone());
            }
            // A device counts frames at its own speed, but hears them when they happen.
            let time = |n: i64| start + (n as f64 * 1e7 / (RATE as f64 * self.speed)) as i64;
            while time(sent + 480) <= now() {
                let packet: Vec<Frame> = (0..480).map(|i| [self.sample(time(sent + i) as f64 / 1e7); 2]).collect();
                d.packet(&mut stamps, time(sent) + self.delay, &packet);
                sent += 480;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without a request, there is nothing that could open a device.
    #[test]
    fn nothing_starts_unless_asked_for() {
        assert!(Sound::start(&RecordingOptions::default(), &Default::default()).unwrap().is_none());
        assert!(!RecordingOptions::default().system_sound && !RecordingOptions::default().microphone);
    }

    #[test]
    fn stretches_follow_each_other_in_the_file() {
        let (_tx, state) = mpsc::channel();
        let timeline = Arc::<Mutex<Timeline>>::default();
        let mut s = Sound {
            sources: vec![timeline.clone()],
            facts: vec![],
            microphone: None,
            stop: Default::default(),
            state,
            silent: vec![],
            waiting: VecDeque::new(),
            ready: vec![],
            written: 0,
        };
        // The sound says which second it belongs to; the second one is a pause.
        for second in 0..3 {
            timeline.lock().unwrap().push(second * 10_000_000, &vec![[second as i16 + 1; 2]; RATE as usize]);
        }
        let tick = 10_000_000 / 60;
        for n in 0..60 {
            s.keep(n * tick, tick, 0);
        }
        for n in 60..120 {
            s.keep(n * tick, tick, 10_000_000);
        }
        let mut file = Vec::new();
        s.finish(&mut |frames, first| {
            assert_eq!(first, file.len() as i64);
            file.extend_from_slice(frames);
            Ok(())
        })
        .unwrap();
        assert_eq!(file.len() as i64, frame_at(120 * tick));
        let change = file.iter().position(|f| f[0] != 1).unwrap();
        assert!((change as i64 - RATE).abs() <= 1, "{change}");
        assert!(file[change..].iter().all(|f| f[0] == 3 || f[0] == 0) && file[change + 1][0] == 3);
    }
}
