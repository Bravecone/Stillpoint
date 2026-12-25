//! Turns the fragmented file of a recording into a normal MP4, also after a crash.

use std::path::{Path, PathBuf};

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING};

use crate::encoder::attributes;
use crate::session::disk_free_mb;
use crate::{During, Res};

pub(crate) const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
pub(crate) const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const EOS: u32 = MF_SOURCE_READERF_ENDOFSTREAM.0 as u32;

/// Name of an unfinished recording: `<stem>.recording.mp4`.
pub fn fragment_path(dir: &Path, stem: &str) -> PathBuf {
    free_name(dir, stem, ".recording.mp4")
}

pub(crate) fn free_name(dir: &Path, stem: &str, end: &str) -> PathBuf {
    (1..)
        .map(|i| dir.join(if i == 1 { format!("{stem}{end}") } else { format!("{stem}_{i}{end}") }))
        .find(|p| !p.exists())
        .expect("a free name")
}

/// Gives `from` its final name, `<stem><end>`, without ever replacing another file.
pub(crate) fn publish(from: &Path, dir: &Path, stem: &str, end: &str) -> Res<PathBuf> {
    for _ in 0..50 {
        let to = free_name(dir, stem, end);
        // Fails if someone created the same name in between.
        match std::fs::hard_link(from, &to) {
            Ok(()) => {
                let _ = std::fs::remove_file(from);
                return Ok(to);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            // FAT drives have no links.
            Err(_) => {
                return std::fs::rename(from, &to).map(|()| to).map_err(|e| format!("naming the recording: {e}"));
            }
        }
    }
    Err("no free file name".into())
}

#[derive(Debug, Clone)]
pub struct Finished {
    pub path: PathBuf,
    pub seconds: f64,
    /// False when the fragmented file was kept as it is.
    pub converted: bool,
    pub note: Option<String>,
}

pub(crate) fn open(path: &Path) -> Res<IMFSourceReader> {
    let a = attributes(1)?;
    unsafe {
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), &a).during("opening the recording")?;
        // A chosen stream that nobody reads would pile up in memory.
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).during("opening the recording")?;
        reader.SetStreamSelection(VIDEO, true).during("opening the recording")?;
        Ok(reader)
    }
}

pub(crate) fn read(reader: &IMFSourceReader) -> windows::core::Result<(bool, i64, Option<IMFSample>)> {
    read_from(reader, VIDEO).map(|(_, end, ts, s)| (end, ts, s))
}

/// The same for a given stream, or for the next sample of any. The first value is the stream.
pub(crate) fn read_from(reader: &IMFSourceReader, stream: u32) -> windows::core::Result<(u32, bool, i64, Option<IMFSample>)> {
    let (mut from, mut flags, mut ts, mut s) = (0u32, 0u32, 0i64, None);
    unsafe { reader.ReadSample(stream, 0, Some(&mut from), Some(&mut flags), Some(&mut ts), Some(&mut s))? };
    Ok((from, flags & EOS != 0, ts, s))
}

/// Whether decoding can start at this frame. The reader's own mark is wrong for the first frame
/// of a fragment, and a wrong mark breaks jumping in the clip.
fn is_key_frame(sample: &IMFSample, codec: GUID) -> windows::core::Result<bool> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut p, mut n) = (std::ptr::null_mut(), 0u32);
        buffer.Lock(&mut p, None, Some(&mut n))?;
        let data = if p.is_null() { &[] } else { std::slice::from_raw_parts(p, n as usize) };
        let key = if codec == MFVideoFormat_AV1 { av1_is_key(data) } else { h264_has_idr(data) };
        buffer.Unlock()?;
        Ok(key)
    }
}

/// NAL unit type 5 behind a start code.
fn h264_has_idr(d: &[u8]) -> bool {
    d.windows(4).any(|w| w[..3] == [0, 0, 1] && w[3] & 31 == 5)
}

/// The first frame header (OBU type 3 or 6) must say "key frame". A sequence header alone proves
/// nothing: the reader puts one in front of every fragment.
fn av1_is_key(mut d: &[u8]) -> bool {
    while let Some(&head) = d.first() {
        let mut at = 1 + (head >> 2 & 1) as usize;
        let mut size = d.len().saturating_sub(at);
        if head & 2 != 0 {
            size = 0;
            for i in 0..8 {
                let Some(&b) = d.get(at) else { return false };
                at += 1;
                size |= ((b & 127) as usize) << (i * 7);
                if b & 128 == 0 {
                    break;
                }
            }
        }
        if matches!(head >> 3 & 15, 3 | 6) {
            // One bit "show an earlier frame", two bits frame type; key frame = 0.
            return d.get(at).is_some_and(|b| b & 0xe0 == 0);
        }
        d = d.get(at.saturating_add(size)..).unwrap_or(&[]);
    }
    false
}

/// Times of the last picture and of the last piece of sound, if there is any.
#[derive(Clone, Copy)]
struct Ends {
    picture: i64,
    sound: Option<i64>,
}

/// Copies pictures and sound without encoding them again. A damaged end is left out.
fn copy(from: &Path, to: &Path) -> Res<Ends> {
    let reader = open(from)?;
    let mut frames = 0u64;
    let mut ends = Ends { picture: 0, sound: None };
    unsafe {
        let native = reader.GetNativeMediaType(VIDEO, 0).during("reading the recording")?;
        reader.SetCurrentMediaType(VIDEO, None, &native).during("reading the recording")?;
        let codec = native.GetGUID(&MF_MT_SUBTYPE).during("reading the recording")?;
        let a = attributes(1)?;
        a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4).during("preparing the file")?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(to), None, &a).during("creating the file")?;
        let stream = writer.AddStream(&native).during("adding the video")?;
        writer.SetInputMediaType(stream, &native, None).during("adding the video")?;
        // Not selected and not offered in recordings without sound.
        let sound = match reader.GetNativeMediaType(AUDIO, 0) {
            Ok(t) => {
                reader.SetStreamSelection(AUDIO, true).during("reading the sound")?;
                reader.SetCurrentMediaType(AUDIO, None, &t).during("reading the sound")?;
                let to = writer.AddStream(&t).during("adding the sound")?;
                writer.SetInputMediaType(to, &t, None).during("adding the sound")?;
                Some(to)
            }
            Err(_) => None,
        };
        writer.BeginWriting().during("writing the file")?;
        let mut open = 1 + sound.is_some() as u32;
        loop {
            let (from, end, ts, sample) = match read_from(&reader, MF_SOURCE_READER_ANY_STREAM.0 as u32) {
                Ok(r) => r,
                Err(_) if frames > 0 => break,
                Err(e) => return Err(format!("reading the recording: {e}")),
            };
            let picture = match reader.GetCurrentMediaType(from).and_then(|t| t.GetMajorType()) {
                Ok(kind) => kind == MFMediaType_Video,
                Err(e) => return Err(format!("reading the recording: {e}")),
            };
            if let (Some(s), Some(to), false) = (&sample, sound, picture) {
                writer.WriteSample(to, s).during("writing the sound")?;
                ends.sound = Some(ts);
            } else if let Some(s) = sample {
                let key = frames == 0 || is_key_frame(&s, codec).during("reading a frame")?;
                s.SetUINT32(&MFSampleExtension_CleanPoint, key as u32).during("marking a frame")?;
                writer.WriteSample(stream, &s).during("writing the file")?;
                frames += 1;
                ends.picture = ts;
            }
            open -= end as u32;
            if open == 0 {
                break;
            }
        }
        if frames == 0 {
            return Err("The interrupted recording contains no complete picture.".into());
        }
        writer.Finalize().during("closing the file")?;
    }
    Ok(ends)
}

/// Time of the last sample of a stream, which must be the only one selected.
unsafe fn last_sample(reader: &IMFSourceReader, stream: u32, near: i64) -> windows::core::Result<Option<i64>> {
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(near))? };
    let mut last = None;
    loop {
        let (_, end, ts, s) = read_from(reader, stream)?;
        if s.is_some() {
            last = Some(ts);
        }
        if end {
            return Ok(last);
        }
    }
}

/// The new file must open, start with a frame, and end with the same frame and the same piece
/// of sound as the original.
fn validate(path: &Path, ends: Ends) -> Res<f64> {
    let last = ends.picture;
    let reader = open(path)?;
    unsafe {
        let native = reader.GetNativeMediaType(VIDEO, 0).during("checking the file")?;
        reader.SetCurrentMediaType(VIDEO, None, &native).during("checking the file")?;
        let first = read(&reader).during("checking the file")?;
        if first.2.is_none() {
            return Err("checking the file: no first frame".into());
        }
        let d = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION).during("checking the length")?;
        let length = u64::try_from(&d).unwrap_or(0) as i64;
        let end = last_sample(&reader, VIDEO, last).during("checking the end")?.unwrap_or(first.1);
        // One millisecond: the file's own clock is coarser than 100 ns.
        if (end - last).abs() > 10_000 || length < last {
            return Err(format!("checking the file: it ends at {:.2} s instead of {:.2} s", end as f64 / 1e7, last as f64 / 1e7));
        }
        if let Some(wanted) = ends.sound {
            reader.SetStreamSelection(VIDEO, false).during("checking the sound")?;
            reader.SetStreamSelection(AUDIO, true).during("checking the sound")?;
            let native = reader.GetNativeMediaType(AUDIO, 0).during("checking the sound")?;
            reader.SetCurrentMediaType(AUDIO, None, &native).during("checking the sound")?;
            let end = last_sample(&reader, AUDIO, wanted).during("checking the sound")?;
            if end.is_none_or(|end| (end - wanted).abs() > 10_000) {
                return Err(format!("checking the file: its sound ends at {:.2} s instead of {:.2} s", end.unwrap_or(0) as f64 / 1e7, wanted as f64 / 1e7));
            }
        }
        Ok(length as f64 / 1e7)
    }
}

/// Converts, checks, and names a recording. The fragmented file is deleted only when the new
/// one has passed the check; if anything fails, it becomes the result itself, because it can
/// be played too. Media Foundation must be running.
pub fn finish(fragment: &Path, stem: &str, reserve_mb: u64) -> Res<Finished> {
    let done = prepare(fragment, stem, reserve_mb)?;
    let path = publish(&done.path, fragment.parent().unwrap_or(Path::new(".")), stem, ".mp4")?;
    if done.converted {
        let _ = std::fs::remove_file(fragment);
    }
    Ok(Finished { path, ..done })
}

/// Everything but the name: the result is the new file under a working name, or `fragment`.
pub(crate) fn prepare(fragment: &Path, stem: &str, reserve_mb: u64) -> Res<Finished> {
    let dir = fragment.parent().unwrap_or(Path::new("."));
    let size_mb = std::fs::metadata(fragment).map_err(|e| format!("The recording is missing: {e}"))?.len() >> 20;
    let work = free_name(dir, stem, ".finishing.mp4");
    // Half the reserve: a recording stopped for lack of space is still converted if it is small.
    let room = disk_free_mb(dir).is_none_or(|free| free > size_mb + reserve_mb / 2);
    let converted = if room {
        copy(fragment, &work).and_then(|ends| {
            let seconds = validate(&work, ends)?;
            // Only a file that has reached the drive may replace the first one.
            let file = std::fs::OpenOptions::new().write(true).open(&work);
            file.and_then(|f| f.sync_all()).map_err(|e| format!("writing the file to the drive: {e}"))?;
            Ok(seconds)
        })
    } else {
        Err("There was no space left to convert it".into())
    };
    match converted {
        Ok(seconds) => Ok(Finished { path: work, seconds, converted: true, note: None }),
        Err(why) => {
            let _ = std::fs::remove_file(&work);
            // Never offer a file that nothing can play: it stays under its working name.
            let seconds = playable_seconds(fragment).ok_or_else(|| why.clone())?;
            Ok(Finished { path: fragment.into(), seconds, converted: false, note: Some(format!("{why}. Some players may not show its length.")) })
        }
    }
}

fn playable_seconds(path: &Path) -> Option<f64> {
    let reader = open(path).ok()?;
    let native = unsafe { reader.GetNativeMediaType(VIDEO, 0) }.ok()?;
    unsafe { reader.SetCurrentMediaType(VIDEO, None, &native) }.ok()?;
    let mut last = None;
    while let Ok((end, ts, s)) = read(&reader) {
        if s.is_some() {
            last = Some(ts);
        }
        if end {
            break;
        }
    }
    last.map(|t| t as f64 / 1e7)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_frames_are_told_from_other_frames() {
        assert!(h264_has_idr(&[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9]));
        assert!(!h264_has_idr(&[0, 0, 0, 1, 0x61, 1, 2, 3]));
        // Time marker, sequence header, frame: first a key frame, then another one.
        assert!(av1_is_key(&[0x12, 0, 0x0a, 2, 9, 9, 0x32, 1, 0x10]));
        assert!(!av1_is_key(&[0x12, 0, 0x0a, 2, 9, 9, 0x32, 1, 0x30]));
        assert!(!av1_is_key(&[0x12, 0, 0x32, 0x81, 0x01, 0x30, 7]));
        assert!(!av1_is_key(&[0x0a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]));
        assert!(!av1_is_key(&[]));
    }
}
