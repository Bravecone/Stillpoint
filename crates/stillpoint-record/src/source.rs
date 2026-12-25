//! Reads a recording for the editor: any moment, exactly or quickly, and one picture after the
//! other. Decoding and the conversion to BGRA run on the graphics card where it can.

use std::path::Path;

use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING, Interface};

use crate::encoder::{attributes, device_manager, pair};
use crate::finish::{AUDIO, VIDEO, read};
use crate::gpu::ReadBack;
use crate::{During, Res};

/// The clock of an MP4 file is coarser than 100 ns, so equal times can differ by this much.
pub(crate) const SAME: i64 = 5_000;
/// Up to this far ahead, decoding on is quicker than jumping to a key frame; those are 2 s apart.
const DECODE_ON: i64 = 10_000_000;

/// One picture of the recording, as a texture of the device given to [`Source::open`].
#[derive(Clone)]
pub struct Picture {
    /// From the start of the recording, in 100 ns, like all times here.
    pub time: i64,
    pub duration: i64,
    pub texture: ID3D11Texture2D,
    pub slice: u32,
    /// Without it the decoder would write the next picture into the same texture.
    _sample: IMFSample,
}

impl Picture {
    fn covers(&self, time: i64) -> bool {
        self.time + self.duration > time + SAME
    }
}

/// An open recording. Media Foundation must be running as long as it exists.
pub struct Source {
    reader: IMFSourceReader,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pub size: (u32, u32),
    pub length: i64,
    pub has_sound: bool,
    /// Pictures per second on average, as the file says.
    pub rate: f64,
    /// The picture handed out last; decoding goes on behind it.
    last: Option<Picture>,
}

/// Converting to BGRA, Windows would also spread the pictures evenly over the length. Recordings
/// have pictures of uneven length, so this is switched off; without that, no time would be right.
unsafe fn keep_times(reader: &IMFSourceReader) -> windows::core::Result<()> {
    let ex: IMFSourceReaderEx = reader.cast()?;
    let mut done = Err(windows::core::Error::from(MF_E_TRANSFORM_TYPE_NOT_SET));
    for i in 0..8 {
        let (mut category, mut t) = (GUID::zeroed(), None::<IMFTransform>);
        if unsafe { ex.GetTransformForStream(VIDEO, i, Some(&mut category), &mut t) }.is_err() {
            break;
        }
        if let (true, Some(t)) = (category == MFT_CATEGORY_VIDEO_PROCESSOR, t) {
            unsafe { t.GetAttributes()?.SetUINT32(&MF_XVP_DISABLE_FRC, 1)? };
            done = Ok(());
        }
    }
    done
}

impl Source {
    /// `device` needs `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`.
    pub fn open(path: &Path, device: &ID3D11Device) -> Res<Self> {
        unsafe {
            let context = device.GetImmediateContext().during("graphics context")?;
            // The decoder uses the device from its own threads.
            let threads: ID3D11Multithread = context.cast().during("graphics context")?;
            let _ = threads.SetMultithreadProtected(true);
            let a = attributes(3)?;
            a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &device_manager(device)?).during("preparing the decoder")?;
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1).during("preparing the decoder")?;
            a.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1).during("preparing the decoder")?;
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), &a).during("opening the recording")?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).during("opening the recording")?;
            reader.SetStreamSelection(VIDEO, true).map_err(|_| "This file contains no video.".to_string())?;
            let wanted = MFCreateMediaType().during("preparing the decoder")?;
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).during("preparing the decoder")?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).during("preparing the decoder")?;
            reader.SetCurrentMediaType(VIDEO, None, &wanted).during("decoding the recording")?;
            keep_times(&reader).during("preparing the decoder")?;
            let size = reader.GetCurrentMediaType(VIDEO).and_then(|t| t.GetUINT64(&MF_MT_FRAME_SIZE)).during("reading the size")?;
            let length = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION).during("reading the length")?;
            let length = u64::try_from(&length).during("reading the length")? as i64;
            let rate = reader.GetNativeMediaType(VIDEO, 0).and_then(|t| t.GetUINT64(&MF_MT_FRAME_RATE)).unwrap_or(pair(30, 1));
            let rate = (rate >> 32) as f64 / (rate as u32).max(1) as f64;
            let has_sound = reader.GetNativeMediaType(AUDIO, 0).is_ok();
            Ok(Self { reader, device: device.clone(), context, size: ((size >> 32) as u32, size as u32), length, has_sound, rate, last: None })
        }
    }

    /// The next picture, or `None` at the end.
    pub fn next(&mut self) -> Res<Option<Picture>> {
        loop {
            let (end, time, sample) = read(&self.reader).during("decoding the recording")?;
            if let Some(s) = sample {
                let run = || unsafe {
                    let buffer: IMFDXGIBuffer = s.GetBufferByIndex(0)?.cast()?;
                    let mut raw = std::ptr::null_mut();
                    buffer.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
                    let texture = ID3D11Texture2D::from_raw(raw);
                    windows::core::Result::Ok(Picture { time, duration: s.GetSampleDuration()?, texture, slice: buffer.GetSubresourceIndex()?, _sample: s.clone() })
                };
                let picture = run().during("reading a picture")?;
                self.last = Some(picture.clone());
                return Ok(Some(picture));
            }
            if end {
                return Ok(None);
            }
        }
    }

    /// The key frame at or before `time`: quick, for dragging along the timeline.
    pub fn near(&mut self, time: i64) -> Res<Picture> {
        self.last = None;
        unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(time.clamp(0, self.length))) }.during("moving in the recording")?;
        self.next()?.ok_or_else(|| "There is no picture at this place.".into())
    }

    /// Exactly the picture shown at `time`; after the end, the last one.
    pub fn at(&mut self, time: i64) -> Res<Picture> {
        let close = self.last.as_ref().filter(|p| p.time <= time + SAME && time - p.time < DECODE_ON).cloned();
        let mut picture = match close {
            Some(p) => p,
            None => self.near(time)?,
        };
        while !picture.covers(time) {
            match self.next()? {
                Some(p) => picture = p,
                None => break,
            }
        }
        Ok(picture)
    }

    /// The pixels of a picture as BGRA rows without gaps, always opaque.
    pub fn pixels(&self, picture: &Picture) -> Res<Vec<u8>> {
        let mut reader = ReadBack::default();
        let area = (0, 0, self.size.0, self.size.1);
        let out = reader.read(&self.device, &self.context, &picture.texture, picture.slice, area).during("reading a picture")?;
        out.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        Ok(std::mem::take(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Gpu;
    use crate::sample::{COLOURS, number, uneven, write};

    const SIZE: (u32, u32) = (640, 360);
    const FRAMES: usize = 150;

    /// Uses the encoder and decoder of this computer, but no screen content.
    #[test]
    fn every_moment_shows_its_picture() {
        let _mf = crate::MediaFoundation::start().unwrap();
        // Pictures of uneven length: Windows would spread them evenly if it were allowed to.
        let times = uneven(FRAMES);
        let stem = format!("stillpoint-source-test-{}", std::process::id());
        let Some(path) = write(&std::env::temp_dir(), &stem, SIZE, &times, false).unwrap() else {
            return;
        };
        let gpu = Gpu::for_monitor(Default::default()).unwrap();
        let mut s = Source::open(&path, &gpu.device).unwrap();
        let shown = |s: &Source, p: &Picture| number(&s.pixels(p).unwrap(), SIZE);
        assert_eq!((s.size, s.has_sound), (SIZE, false));
        let end = times[FRAMES - 1].0 + times[FRAMES - 1].1;
        assert!((s.length - end).abs() < 400_000, "{} instead of {end}", s.length);
        // One after the other.
        for n in 0..FRAMES {
            let p = s.next().unwrap().expect("a picture");
            assert_eq!(shown(&s, &p), n);
            assert!((p.time - times[n].0).abs() <= SAME, "{n}: {} instead of {}", p.time, times[n].0);
        }
        assert!(s.next().unwrap().is_none());
        // Jumping: to the start, the middle, and just before the end of a picture.
        for i in 0..90 {
            let n = i * 67 % FRAMES;
            let (at, long) = times[n];
            let p = s.at(at + [0, long / 2, long - 2 * SAME][i % 3]).unwrap();
            assert_eq!(shown(&s, &p), n, "jump {i}");
        }
        let p = s.at(end + 50_000_000).unwrap();
        assert_eq!(shown(&s, &p), FRAMES - 1, "after the end");
        // A picture that is kept must not change while decoding goes on.
        let held = s.at(times[10].0).unwrap();
        for n in 11..60 {
            s.at(times[n].0).unwrap();
        }
        assert_eq!(shown(&s, &held), 10, "a picture in use was overwritten");
        let p = s.near(times[100].0).unwrap();
        assert!(shown(&s, &p) <= 100, "a key frame is never later");
        // Colours as recorded.
        let px = s.pixels(&p).unwrap();
        for (i, c) in COLOURS.iter().enumerate() {
            let at = (SIZE.1 as usize * 3 / 4 * SIZE.0 as usize + i * 160 + 80) * 4;
            let off = (0..3).map(|k| px[at + k].abs_diff(c[k])).max().unwrap();
            assert!(off <= 6, "colour {i}: {:?} instead of {c:?}", &px[at..at + 3]);
        }
        drop((s, p, held));
        std::fs::remove_file(path).unwrap();
    }
}
