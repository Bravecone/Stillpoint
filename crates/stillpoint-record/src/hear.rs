//! Reads the sound of a recording: any stretch of it, as 48 kHz stereo.

use std::path::Path;

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING};

use crate::encoder::attributes;
use crate::finish::{AUDIO, read_from};
use crate::timeline::{Frame, RATE, frame_at};
use crate::{During, Res};

/// AAC builds on the frames before it, so decoding starts this much earlier.
const BEFORE: i64 = RATE / 5;
/// Up to this far ahead, decoding on is quicker than jumping.
const DECODE_ON: i64 = RATE;

/// Media Foundation must be running as long as it exists.
pub struct Hearer {
    reader: IMFSourceReader,
    /// Decoded and not yet asked for, starting at frame `first`.
    ready: Vec<Frame>,
    first: i64,
    ended: bool,
}

impl Hearer {
    pub fn open(path: &Path) -> Res<Self> {
        let run = || unsafe {
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), &attributes(1).map_err(|_| MF_E_NOT_INITIALIZED)?)?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(AUDIO, true)?;
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
            t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE as u32 * 4)?;
            reader.SetCurrentMediaType(AUDIO, None, &t)?;
            windows::core::Result::Ok(reader)
        };
        let reader = run().during("opening the sound of the recording")?;
        Ok(Self { reader, ready: Vec::new(), first: 0, ended: false })
    }

    /// `count` frames from frame `from`; silence where the recording has no sound.
    pub fn take(&mut self, from: i64, count: usize) -> Res<Vec<Frame>> {
        let have = self.first + self.ready.len() as i64;
        if from < self.first || from > have + DECODE_ON {
            let at = (from - BEFORE).max(0) * 10_000_000 / RATE;
            unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(at)) }.during("moving in the sound")?;
            (self.first, self.ended) = (from, false);
            self.ready.clear();
        }
        let to = from + count as i64;
        while !self.ended && self.first + (self.ready.len() as i64) < to {
            self.read_on(from)?;
        }
        self.drop_before(from);
        // Now `first` is `from`, unless the sound has ended before it.
        let mut out: Vec<Frame> = self.ready.iter().take(count).copied().collect();
        out.resize(count, [0; 2]);
        Ok(out)
    }

    fn drop_before(&mut self, from: i64) {
        let n = (from - self.first).clamp(0, self.ready.len() as i64);
        self.ready.drain(..n as usize);
        self.first += n;
        if self.ready.is_empty() {
            self.first = self.first.max(from);
        }
    }

    /// Adds the next decoded piece at its own time, with silence in a gap.
    fn read_on(&mut self, from: i64) -> Res<()> {
        let (_, end, time, sample) = read_from(&self.reader, AUDIO).during("decoding the sound")?;
        self.ended = end;
        let Some(s) = sample else { return Ok(()) };
        let run = || unsafe {
            let buffer = s.ConvertToContiguousBuffer()?;
            let (mut p, mut n) = (std::ptr::null_mut(), 0u32);
            buffer.Lock(&mut p, None, Some(&mut n))?;
            let bytes = if p.is_null() { &[] } else { std::slice::from_raw_parts(p, n as usize) };
            let frames: Vec<Frame> = bytes
                .chunks_exact(4)
                .map(|b| [i16::from_le_bytes([b[0], b[1]]), i16::from_le_bytes([b[2], b[3]])])
                .collect();
            buffer.Unlock()?;
            windows::core::Result::Ok(frames)
        };
        let frames = run().during("decoding the sound")?;
        let at = (time * RATE + 5_000_000).div_euclid(10_000_000);
        self.drop_before(from);
        let next = self.first + self.ready.len() as i64;
        // Times are rounded in the file: a difference of a few frames is none.
        let gap = if (at - next).abs() <= 48 && !self.ready.is_empty() { 0 } else { at - next };
        if gap > 0 {
            self.ready.resize(self.ready.len() + gap as usize, [0; 2]);
        }
        self.ready.extend(frames.iter().skip((-gap).max(0) as usize));
        Ok(())
    }
}

/// The sound of the kept parts, one after the other.
pub(crate) struct KeptSound {
    hearer: Hearer,
    /// First and last frame in the result, and how much later they are in the recording.
    parts: Vec<(i64, i64, i64)>,
}

impl KeptSound {
    /// `spans` in 100 ns of the recording, in order.
    pub fn open(path: &Path, spans: &[(i64, i64)]) -> Res<Self> {
        let mut start = 0;
        let part = |&(from, to): &(i64, i64)| {
            let first = frame_at(start);
            start += to - from;
            (first, frame_at(start), frame_at(from) - first)
        };
        Ok(Self { parts: spans.iter().map(part).collect(), hearer: Hearer::open(path)? })
    }

    /// `count` frames of the result from frame `from`; silence after its end. Cuts are faded for
    /// 2 ms, because a jump in the sound would click.
    pub fn take(&mut self, from: i64, count: usize) -> Res<Vec<Frame>> {
        const FADE: i64 = RATE / 500;
        let end = from + count as i64;
        let mut out = Vec::with_capacity(count);
        let last = self.parts.len().saturating_sub(1);
        for (i, &(first, until, shift)) in self.parts.iter().enumerate() {
            let (a, b) = (first.max(from), until.min(end));
            if a >= b {
                continue;
            }
            for (n, f) in self.hearer.take(a + shift, (b - a) as usize)?.into_iter().enumerate() {
                let at = a + n as i64;
                let near = |cut: bool, distance: i64| if cut { distance.min(FADE) } else { FADE };
                let k = near(i > 0, at - first).min(near(i < last, until - 1 - at));
                out.push(f.map(|v| (v as i64 * k / FADE) as i16));
            }
        }
        out.resize(count, [0; 2]);
        Ok(out)
    }
}
