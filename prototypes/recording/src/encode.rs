//! GPU conversion (crop, scale, BGRA to NV12 BT.709) and MP4 writing through Media Foundation.

use crate::Res;
use crate::d3d::Gpu;
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, HSTRING, Interface, PWSTR};

#[derive(Clone)]
pub struct Settings {
    pub src: (u32, u32),
    /// Left, top, width, height inside the source.
    pub crop: (u32, u32, u32, u32),
    pub out: (u32, u32),
    pub fps: u32,
    pub codec: String,
    pub hardware: bool,
    pub mbps: f64,
    /// 0 = bitrate mode; otherwise constant quality, 1 to 100.
    pub quality: u32,
    pub fragmented: bool,
    pub audio: bool,
    pub path: String,
}

pub fn codec_guid(name: &str) -> GUID {
    match name {
        "hevc" => MFVideoFormat_HEVC,
        "av1" => MFVideoFormat_AV1,
        _ => MFVideoFormat_H264,
    }
}

fn pair(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

pub fn video_type(sub: GUID, w: u32, h: u32, fps: u32) -> Res<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &sub)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(t)
    }
}

pub fn attributes(n: u32) -> Res<IMFAttributes> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, n)? };
    Ok(a.ok_or("no attributes")?)
}

pub fn device_manager(gpu: &Gpu) -> Res<IMFDXGIDeviceManager> {
    let (mut token, mut m) = (0u32, None);
    unsafe {
        MFCreateDXGIDeviceManager(&mut token, &mut m)?;
        let m: IMFDXGIDeviceManager = m.ok_or("no device manager")?;
        m.ResetDevice(&gpu.device, token)?;
        Ok(m)
    }
}

pub fn friendly_name(a: &IMFAttributes) -> Option<String> {
    let (mut p, mut n) = (PWSTR::null(), 0u32);
    unsafe {
        a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut n).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

pub struct Encoder {
    pub writer: IMFSinkWriter,
    pub encoder_name: String,
    video: u32,
    audio: Option<u32>,
    allocator: IMFVideoSampleAllocatorEx,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext1,
    venum: ID3D11VideoProcessorEnumerator,
    vproc: ID3D11VideoProcessor,
    fps: u32,
}

/// Samples the encoder may hold at once. When it holds all of them, a frame is dropped.
const POOL: u32 = 10;

impl Encoder {
    pub fn new(gpu: &Gpu, s: &Settings) -> Res<Self> {
        unsafe {
            let manager = device_manager(gpu)?;
            let a = attributes(8)?;
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, s.hardware as u32)?;
            a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            a.SetGUID(
                &MF_TRANSCODE_CONTAINERTYPE,
                if s.fragmented { &MFTranscodeContainerType_FMPEG4 } else { &MFTranscodeContainerType_MPEG4 },
            )?;
            if s.hardware {
                a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &manager)?;
            }
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(s.path.as_str()), None, &a)
                .map_err(|e| format!("sink writer: {e}"))?;

            let target = video_type(codec_guid(&s.codec), s.out.0, s.out.1, s.fps)?;
            target.SetUINT32(&MF_MT_AVG_BITRATE, (s.mbps * 1e6) as u32)?;
            if s.codec == "h264" {
                target.SetUINT32(&MF_MT_VIDEO_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            }
            let video = writer.AddStream(&target).map_err(|e| format!("add video stream: {e}"))?;

            let params = attributes(4)?;
            if s.quality > 0 {
                params.SetUINT32(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_Quality.0 as u32)?;
                params.SetUINT32(&CODECAPI_AVEncCommonQuality, s.quality)?;
            }
            // A key frame every two seconds keeps jumping around in the clip quick.
            params.SetUINT32(&CODECAPI_AVEncMPVGOPSize, s.fps * 2)?;
            let input = video_type(MFVideoFormat_NV12, s.out.0, s.out.1, s.fps)?;
            writer
                .SetInputMediaType(video, &input, &params)
                .map_err(|e| format!("encoder rejected {} {}x{}@{}: {e}", s.codec, s.out.0, s.out.1, s.fps))?;

            let audio = if s.audio { Some(add_aac(&writer)?) } else { None };
            writer.BeginWriting().map_err(|e| format!("begin writing: {e}"))?;

            let mut encoder_name = String::from("unknown");
            if let Ok(ex) = writer.cast::<IMFSinkWriterEx>() {
                for i in 0..4 {
                    let (mut cat, mut t) = (GUID::zeroed(), None);
                    if ex.GetTransformForStream(video, i, Some(&mut cat), &mut t).is_err() { break; }
                    if cat != MFT_CATEGORY_VIDEO_ENCODER { continue; }
                    if let Some(at) = t.and_then(|t: IMFTransform| t.GetAttributes().ok()) {
                        encoder_name = friendly_name(&at).unwrap_or_else(|| {
                            if at.GetStringLength(&MFT_ENUM_HARDWARE_URL_Attribute).is_ok() { "hardware (unnamed)".into() } else { "software (Microsoft)".into() }
                        });
                    } else {
                        encoder_name = "software (Microsoft)".into();
                    }
                }
            }

            let mut raw = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut raw)?;
            let allocator = IMFVideoSampleAllocatorEx::from_raw(raw);
            allocator.SetDirectXManager(&manager).map_err(|e| format!("sample pool device: {e}"))?;
            let aa = attributes(2)?;
            aa.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32)?;
            aa.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32)?;
            allocator
                .InitializeSampleAllocatorEx(POOL, POOL, &aa, &input)
                .map_err(|e| format!("sample pool: {e}"))?;

            let vdev: ID3D11VideoDevice = gpu.device.cast()?;
            let vctx: ID3D11VideoContext1 = gpu.context.cast()?;
            let rate = DXGI_RATIONAL { Numerator: s.fps, Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: s.src.0,
                InputHeight: s.src.1,
                OutputFrameRate: rate,
                OutputWidth: s.out.0,
                OutputHeight: s.out.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let venum = vdev.CreateVideoProcessorEnumerator(&desc).map_err(|e| format!("video processor: {e}"))?;
            let vproc = vdev.CreateVideoProcessor(&venum, 0)?;
            let (l, t, w, h) = s.crop;
            let from = RECT { left: l as i32, top: t as i32, right: (l + w) as i32, bottom: (t + h) as i32 };
            let to = RECT { left: 0, top: 0, right: s.out.0 as i32, bottom: s.out.1 as i32 };
            vctx.VideoProcessorSetStreamFrameFormat(&vproc, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vproc, 0, false);
            vctx.VideoProcessorSetStreamSourceRect(&vproc, 0, true, Some(&from));
            vctx.VideoProcessorSetStreamDestRect(&vproc, 0, true, Some(&to));
            vctx.VideoProcessorSetOutputTargetRect(&vproc, true, Some(&to));
            vctx.VideoProcessorSetStreamColorSpace1(&vproc, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            vctx.VideoProcessorSetOutputColorSpace1(&vproc, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);

            Ok(Self { writer, encoder_name, video, audio, allocator, vdev, vctx, venum, vproc, fps: s.fps })
        }
    }

    /// A free NV12 sample, or `None` while the encoder still holds all of them.
    pub fn free_sample(&self) -> Option<IMFSample> {
        // With none free, AllocateSample waits a whole second, so ask first.
        let free = self.allocator.cast::<IMFVideoSampleAllocatorCallback>().and_then(|c| unsafe { c.GetFreeSampleCount() });
        if free.is_ok_and(|n| n <= 0) { return None; }
        unsafe { self.allocator.AllocateSample().ok() }
    }

    /// Crops, scales, and converts `tex` into the sample, all on the GPU.
    pub fn convert(&self, tex: &ID3D11Texture2D, sample: &IMFSample) -> Res<()> {
        unsafe {
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut raw = std::ptr::null_mut();
            buffer.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let target = ID3D11Texture2D::from_raw(raw);
            let slice = buffer.GetSubresourceIndex()?;
            let mut td = D3D11_TEXTURE2D_DESC::default();
            target.GetDesc(&mut td);

            let mut od = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default() };
            if td.ArraySize > 1 {
                od.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2DARRAY;
                od.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_VPOV { MipSlice: 0, FirstArraySlice: slice, ArraySize: 1 };
            }
            let mut out = None;
            self.vdev.CreateVideoProcessorOutputView(&target, &self.venum, &od, Some(&mut out)).map_err(|e| format!("output view: {e}"))?;
            let id = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC { ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D, ..Default::default() };
            let mut input = None;
            self.vdev.CreateVideoProcessorInputView(tex, &self.venum, &id, Some(&mut input)).map_err(|e| format!("input view: {e}"))?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: ManuallyDrop::new(input), ..Default::default() };
            let r = self.vctx.VideoProcessorBlt(&self.vproc, out.as_ref().ok_or("no view")?, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            r.map_err(|e| format!("convert: {e}"))?;
            Ok(())
        }
    }

    pub fn write(&self, sample: &IMFSample, pts: i64) -> Res<()> {
        unsafe {
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(10_000_000 / self.fps as i64)?;
            // Pooled GPU buffers report length 0, and the writer refuses empty samples.
            let buffer = sample.GetBufferByIndex(0)?;
            buffer.SetCurrentLength(buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            self.writer.WriteSample(self.video, sample).map_err(|e| format!("write video: {e}"))?;
        }
        Ok(())
    }

    /// 48 kHz stereo 16-bit samples, starting at `first` samples into the recording.
    pub fn write_audio(&self, pcm: &[i16], first: u64) -> Res<()> {
        let Some(stream) = self.audio else { return Ok(()) };
        unsafe {
            let bytes = (pcm.len() * 2) as u32;
            let buffer = MFCreateMemoryBuffer(bytes)?;
            let mut p = std::ptr::null_mut();
            buffer.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, p, bytes as usize);
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime((first * 10_000_000 / 48_000) as i64)?;
            sample.SetSampleDuration((pcm.len() as i64 / 2) * 10_000_000 / 48_000)?;
            self.writer.WriteSample(stream, &sample)?;
        }
        Ok(())
    }

    /// Frames accepted by the writer but not yet encoded.
    pub fn backlog(&self) -> u64 {
        let mut s = MF_SINK_WRITER_STATISTICS { cb: std::mem::size_of::<MF_SINK_WRITER_STATISTICS>() as u32, ..Default::default() };
        unsafe {
            let _ = self.writer.GetStatistics(self.video, &mut s);
        }
        s.qwNumSamplesReceived.saturating_sub(s.qwNumSamplesEncoded)
    }
}

fn add_aac(writer: &IMFSinkWriter) -> Res<u32> {
    unsafe {
        let make = |sub: &GUID| -> Res<IMFMediaType> {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, sub)?;
            t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
            t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            Ok(t)
        };
        let aac = make(&MFAudioFormat_AAC)?;
        aac.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000)?;
        let stream = writer.AddStream(&aac)?;
        let pcm = make(&MFAudioFormat_PCM)?;
        pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        pcm.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192_000)?;
        writer.SetInputMediaType(stream, &pcm, None)?;
        Ok(stream)
    }
}
