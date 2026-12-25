//! What an editor needs from a finished clip: jumping to a frame, trimming, and re-encoding.

use crate::encode::{attributes, codec_guid, device_manager, video_type};
use crate::{Res, d3d, flag, opt};
use serde_json::json;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const EOS: u32 = MF_SOURCE_READERF_ENDOFSTREAM.0 as u32;

struct Clip {
    reader: IMFSourceReader,
    size: (u32, u32),
    fps: u32,
    duration: i64,
}

fn open(path: &str, gpu: Option<&d3d::Gpu>) -> Res<Clip> {
    unsafe {
        let a = attributes(3)?;
        if let Some(g) = gpu {
            a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &device_manager(g)?)?;
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        }
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), &a)?;
        let t = reader.GetNativeMediaType(VIDEO, 0)?;
        let s = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let r = t.GetUINT64(&MF_MT_FRAME_RATE)?;
        // A fragmented file from an interrupted recording states no length: then read to its end.
        let d = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION).unwrap_or_default();
        Ok(Clip {
            reader,
            size: ((s >> 32) as u32, s as u32),
            fps: (((r >> 32) as f64) / (r as u32).max(1) as f64).round() as u32,
            duration: u64::try_from(&d).ok().filter(|d| *d > 0).map_or(i64::MAX, |d| d as i64),
        })
    }
}

fn read(reader: &IMFSourceReader, stream: u32) -> Res<(u32, i64, Option<IMFSample>)> {
    let (mut flags, mut ts, mut s) = (0u32, 0i64, None);
    unsafe { reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut s))? };
    Ok((flags, ts, s))
}

fn go_to(reader: &IMFSourceReader, at: i64) -> Res<()> {
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(at))? };
    Ok(())
}

/// Time to show an exact frame (scrubbing) and to fill a strip of 16 key-frame thumbnails.
pub fn seek(args: &[String]) -> Res<()> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
    let path = args.first().ok_or("file?")?;
    let gpu = d3d::create("")?;
    let t = d3d::now_100ns();
    let clip = open(path, (!flag(args, "--software")).then_some(&gpu))?;
    unsafe { clip.reader.SetCurrentMediaType(VIDEO, None, &video_type(MFVideoFormat_NV12, clip.size.0, clip.size.1, clip.fps)?)? };
    let _ = read(&clip.reader, VIDEO)?;
    let open_ms = (d3d::now_100ns() - t) as f64 / 1e4;
    let frame = 10_000_000 / clip.fps as i64;
    let (mut exact, mut key, mut x) = (Vec::new(), Vec::new(), 12345u64);
    for _ in 0..opt(args, "--n", 25) {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let target = ((x >> 33) as i64) % (clip.duration - frame * 2).max(1);
        let t = d3d::now_100ns();
        go_to(&clip.reader, target)?;
        loop {
            let (f, ts, s) = read(&clip.reader, VIDEO)?;
            if f & EOS != 0 || (s.is_some() && ts + frame > target) { break; }
        }
        exact.push((d3d::now_100ns() - t) as f64 / 1e4);
    }
    let strip = d3d::now_100ns();
    for i in 0..16 {
        let t = d3d::now_100ns();
        go_to(&clip.reader, clip.duration * i / 16)?;
        while read(&clip.reader, VIDEO)?.2.is_none() {}
        key.push((d3d::now_100ns() - t) as f64 / 1e4);
    }
    println!("{}", json!({ "ok": true, "size": [clip.size.0, clip.size.1], "open_ms": open_ms,
        "exact_ms_p50": d3d::percentile(&mut exact, 0.5), "exact_ms_p95": d3d::percentile(&mut exact, 0.95),
        "key_ms_p50": d3d::percentile(&mut key, 0.5), "strip16_ms": (d3d::now_100ns() - strip) as f64 / 1e4 }));
    Ok(())
}

/// Writes part of a clip to a new MP4: without re-encoding, or with `--encode`.
pub fn copy(args: &[String]) -> Res<()> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
    let [src, dst, ..] = args else { return Err("source and target?".into()) };
    let encode = flag(args, "--encode");
    let gpu = d3d::create("")?;
    let from = (opt(args, "--from", 0.0) * 1e7) as i64;
    let t = d3d::now_100ns();
    let clip = open(src, encode.then_some(&gpu))?;
    let to = opt::<f64>(args, "--to", f64::INFINITY).min(clip.duration as f64 / 1e7);
    let to = (to * 1e7).min(i64::MAX as f64) as i64;
    let mut frames = 0u64;
    let mut first = None;
    unsafe {
        let a = attributes(4)?;
        a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 0)?;
        if encode {
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &device_manager(&gpu)?)?;
        }
        let w = MFCreateSinkWriterFromURL(&HSTRING::from(dst.as_str()), None, &a)?;
        let native = clip.reader.GetNativeMediaType(VIDEO, 0)?;
        let v = if encode {
            let codec: String = opt(args, "--codec", "h264".into());
            let target = video_type(codec_guid(&codec), clip.size.0, clip.size.1, clip.fps)?;
            target.SetUINT32(&MF_MT_AVG_BITRATE, native.GetUINT32(&MF_MT_AVG_BITRATE).unwrap_or(20_000_000))?;
            let nv12 = video_type(MFVideoFormat_NV12, clip.size.0, clip.size.1, clip.fps)?;
            clip.reader.SetCurrentMediaType(VIDEO, None, &nv12)?;
            let v = w.AddStream(&target)?;
            w.SetInputMediaType(v, &nv12, None)?;
            v
        } else {
            clip.reader.SetCurrentMediaType(VIDEO, None, &native)?;
            let v = w.AddStream(&native)?;
            w.SetInputMediaType(v, &native, None)?;
            v
        };
        let audio = match clip.reader.GetNativeMediaType(AUDIO, 0) {
            Ok(t) => {
                clip.reader.SetCurrentMediaType(AUDIO, None, &t)?;
                let s = w.AddStream(&t)?;
                w.SetInputMediaType(s, &t, None)?;
                Some(s)
            }
            Err(_) => None,
        };
        w.BeginWriting()?;
        if from > 0 { go_to(&clip.reader, from)?; }
        // Reading both streams in time order keeps memory use flat.
        let mut open_streams = vec![(VIDEO, v, 0i64)];
        if let Some(s) = audio { open_streams.push((AUDIO, s, 0)); }
        while !open_streams.is_empty() {
            let i = (0..open_streams.len()).min_by_key(|i| open_streams[*i].2).unwrap();
            let (stream, target, _) = open_streams[i];
            let (f, ts, s) = read(&clip.reader, stream)?;
            open_streams[i].2 = ts;
            if f & EOS != 0 || ts >= to { open_streams.remove(i); continue; }
            let Some(s) = s else { continue };
            if encode && stream == VIDEO && ts < from { continue; }
            if stream == VIDEO { frames += 1; first.get_or_insert(ts); }
            let base = first.unwrap_or(from.min(ts));
            if ts < base { continue; }
            s.SetSampleTime(ts - base)?;
            w.WriteSample(target, &s)?;
        }
        w.Finalize()?;
    }
    let ms = (d3d::now_100ns() - t) as f64 / 1e4;
    println!("{}", json!({ "ok": true, "encoded": encode, "frames": frames, "ms": ms, "fps": frames as f64 / ms * 1000.0,
        "starts_at_s": first.unwrap_or(0) as f64 / 1e7, "asked_s": from as f64 / 1e7 }));
    Ok(())
}
