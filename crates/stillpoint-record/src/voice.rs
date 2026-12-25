//! Plays the sound of the kept parts on the standard output, and says what is being heard, so
//! that the pictures can follow it.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

use crate::hear::KeptSound;
use crate::timeline::{RATE, frame_at};
use crate::{During, MediaFoundation, Res, now};

const SECOND: i64 = 10_000_000;
/// Sound handed to Windows ahead of time.
const AHEAD: i64 = 2_000_000;
const POLL: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Heard {
    /// The device is still being opened.
    NotYet,
    /// This moment of the result, in 100 ns.
    At(i64),
    /// There is no sound output, or it went away.
    Failed,
}

/// Heard at a moment of [`now`]; `None` in between until the first sound comes out.
type State = Mutex<Result<Option<(i64, i64)>, ()>>;

/// Sound that plays until this is dropped.
pub struct Voice {
    state: Arc<State>,
    stop: Arc<AtomicBool>,
}

impl Voice {
    /// `from` is a time of the result.
    pub fn start(path: &Path, spans: &[(i64, i64)], from: i64) -> Self {
        let (state, stop) = (Arc::new(Mutex::new(Ok(None))), Arc::<AtomicBool>::default());
        let (tell, stopped, path, spans) = (state.clone(), stop.clone(), path.to_path_buf(), spans.to_vec());
        let work = move || {
            // Tests must never reach a real device, whatever else they ask for.
            let test = std::env::var_os(stillpoint_core::SYNTHETIC_DESKTOP_TEST_ENV).is_some();
            let play = || -> Res<()> {
                let _mf = MediaFoundation::start()?;
                let sound = KeptSound::open(&path, &spans)?;
                if test { pretend(sound, from, &tell, &stopped) } else { on_device(sound, from, &tell, &stopped) }
            };
            if play().is_err() {
                *tell.lock().unwrap_or_else(|e| e.into_inner()) = Err(());
            }
        };
        if std::thread::Builder::new().name("voice".into()).spawn(work).is_err() {
            *state.lock().unwrap_or_else(|e| e.into_inner()) = Err(());
        }
        Self { state, stop }
    }

    /// What is heard at `at`, a time of [`now`].
    pub fn heard(&self, at: i64) -> Heard {
        match *self.state.lock().unwrap_or_else(|e| e.into_inner()) {
            Ok(None) => Heard::NotYet,
            Ok(Some((heard, when))) => Heard::At(heard + (at - when).max(0)),
            Err(()) => Heard::Failed,
        }
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn tell(state: &State, heard: i64, when: i64) {
    *state.lock().unwrap_or_else(|e| e.into_inner()) = Ok(Some((heard, when)));
}

/// Reads as the device would, at the same pace, without one.
fn pretend(mut sound: KeptSound, from: i64, state: &State, stop: &AtomicBool) -> Res<()> {
    let (began, mut read) = (now(), frame_at(from));
    while !stop.load(Ordering::SeqCst) {
        let at = now();
        let to = frame_at(from + at - began + AHEAD);
        sound.take(read, (to - read) as usize)?;
        read = to;
        tell(state, from + at - began, at);
        std::thread::sleep(POLL);
    }
    Ok(())
}

fn on_device(mut sound: KeptSound, from: i64, state: &State, stop: &AtomicBool) -> Res<()> {
    const WHAT: &str = "playing sound";
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).during(WHAT)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).during(WHAT)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).during(WHAT)?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: RATE as u32 * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, AHEAD, 0, &format, None).during(WHAT)?;
        let room = client.GetBufferSize().during(WHAT)?;
        let out: IAudioRenderClient = client.GetService().during(WHAT)?;
        let clock: IAudioClock = client.GetService().during(WHAT)?;
        let per_second = clock.GetFrequency().during(WHAT)?.max(1);
        let (first, mut next, mut started) = (frame_at(from), frame_at(from), false);
        while !stop.load(Ordering::SeqCst) {
            let free = room - client.GetCurrentPadding().during(WHAT)?;
            if free > 0 {
                // Decoded first: Windows waits for the memory it lends.
                let frames = sound.take(next, free as usize)?;
                let to = out.GetBuffer(free).during(WHAT)?;
                std::ptr::copy_nonoverlapping(frames.as_ptr() as *const u8, to, size_of_val(&frames[..]));
                out.ReleaseBuffer(free, 0).during(WHAT)?;
                next += free as i64;
            }
            if !started {
                client.Start().during(WHAT)?;
                started = true;
            }
            let (mut played, mut when) = (0u64, 0u64);
            clock.GetPosition(&mut played, Some(&mut when)).during(WHAT)?;
            if played > 0 {
                let heard = (played as i128 * SECOND as i128 / per_second as i128) as i64;
                tell(state, first * SECOND / RATE + heard, when as i64);
            }
            std::thread::sleep(POLL);
        }
        let _ = client.Stop();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays 2.5 s of the quiet test sound for real, so it only runs when asked for:
    /// `cargo test -p stillpoint-record --lib -- --ignored a_real_device`, without the switch
    /// for tests.
    #[test]
    #[ignore = "plays sound"]
    fn a_real_device_keeps_time() {
        assert!(std::env::var_os(stillpoint_core::SYNTHETIC_DESKTOP_TEST_ENV).is_none(), "this one needs the device");
        let _mf = MediaFoundation::start().unwrap();
        let dir = std::env::temp_dir().join(format!("stillpoint-voice-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::sample::QUIET.store(true, Ordering::Relaxed);
        let path = crate::sample::write(&dir, "sound", (640, 360), &crate::sample::uneven(120), true).unwrap().expect("an encoder");
        let began = now();
        let voice = Voice::start(&path, &[(0, SECOND), (2 * SECOND, 4 * SECOND)], SECOND / 2);
        let mut seen = Vec::new();
        while now() - began < 25 * SECOND / 10 {
            if let Heard::At(t) = voice.heard(now()) {
                seen.push((now(), t));
            }
            assert_ne!(voice.heard(now()), Heard::Failed);
            std::thread::sleep(Duration::from_millis(4));
        }
        drop(voice);
        let (a, b) = (seen[0], seen[seen.len() - 1]);
        println!("first heard after {:.0} ms at {:.0} ms", (a.0 - began) as f64 / 1e4, a.1 as f64 / 1e4);
        let half = seen[seen.len() / 2];
        println!("second half: {:.1} ms of clock, {:.1} ms heard", (b.0 - half.0) as f64 / 1e4, (b.1 - half.1) as f64 / 1e4);
        let jumps = seen.windows(2).map(|w| ((w[1].1 - w[0].1) - (w[1].0 - w[0].0)).abs()).max().unwrap();
        println!("largest jump {:.1} ms", jumps as f64 / 1e4);
        assert!(((b.1 - half.1) - (b.0 - half.0)).abs() < 100_000, "it does not run at the right pace");
        assert!(a.1 >= SECOND / 2 && jumps < 400_000);
        std::thread::sleep(Duration::from_millis(200));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
