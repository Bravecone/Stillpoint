//! Screen recording with what Windows provides: Windows Graphics Capture, the Direct3D 11
//! video processor, and Media Foundation. Used only inside the recorder process, except for
//! [`encoder_support`], which the selection overlay asks before a recording starts.
//!
//! A recording is written as a fragmented MP4, which stays playable when the process is
//! killed, and becomes a normal MP4 at the end ([`finish`]).

mod capture;
mod check;
mod encoder;
mod export;
mod gif;
mod gpu;
mod hear;
mod late;
mod preview;
mod session;
mod sound;
mod source;
mod still;
mod timeline;
mod voice;
mod window;

pub mod finish;
#[doc(hidden)]
pub mod sample;

pub use check::Cover;
pub use export::{Export, Marks, Output, Stopped, When, export, replace};
pub use gif::size as gif_size;
pub use hear::Hearer;
pub use gpu::{Gpu, adapter_name, encoder_support, monitor_for};
pub use preview::first_picture;
pub use sound::{Levels, SoundSource};
pub use source::{Picture, Source};
pub use still::{Look, find_still};
pub use window::{Pixels, WindowPart};
pub use voice::{Heard, Voice};
pub use session::{Control, Limits, Outcome, Prepared, disk_free_mb, file_limit_mb};

pub type Res<T> = Result<T, String>;

/// Adds what was being done to a Windows error.
pub(crate) trait During<T> {
    fn during(self, what: &str) -> Res<T>;
}

impl<T> During<T> for windows::core::Result<T> {
    fn during(self, what: &str) -> Res<T> {
        self.map_err(|e| format!("{what}: {e}"))
    }
}

/// Starts Media Foundation for this process; stopped again when dropped.
pub struct MediaFoundation(());

impl MediaFoundation {
    pub fn start() -> Res<Self> {
        use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_LITE, MFStartup};
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.during("starting Media Foundation")?;
        Ok(Self(()))
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::Media::MediaFoundation::MFShutdown() };
    }
}

/// Performance counter in 100 ns units, the time base of captured frames and of MP4 samples.
pub fn now() -> i64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (c as i128 * 10_000_000 / f.max(1) as i128) as i64
}
