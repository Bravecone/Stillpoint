//! Conversion on the graphics card (crop, scale, BGRA to NV12 in BT.709) and MP4 writing.

use std::mem::ManuallyDrop;
use std::path::Path;

use stillpoint_core::recording::{Codec, RecordingPlan};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, HSTRING, Interface, PWSTR};

use crate::gpu::Gpu;
use crate::timeline::{Frame, RATE};
use crate::{During, Res};

pub(crate) fn pair(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

fn video_type(sub: GUID, (w, h): (u32, u32), fps: u32) -> Res<IMFMediaType> {
    let make = || unsafe {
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
        windows::core::Result::Ok(t)
    };
    make().during("describing the video")
}

pub(crate) fn attributes(n: u32) -> Res<IMFAttributes> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, n) }.during("creating attributes")?;
    a.ok_or_else(|| "no attributes".into())
}

pub(crate) fn device_manager(device: &ID3D11Device) -> Res<IMFDXGIDeviceManager> {
    let (mut token, mut m) = (0u32, None);
    unsafe {
        MFCreateDXGIDeviceManager(&mut token, &mut m).during("sharing the graphics card")?;
        let m: IMFDXGIDeviceManager = m.ok_or("no device manager")?;
        m.ResetDevice(device, token).during("sharing the graphics card")?;
        Ok(m)
    }
}

/// Name of the encoder the writer chose, and whether it runs on the graphics card.
fn chosen_encoder(writer: &IMFSinkWriter, stream: u32) -> (String, bool) {
    let Ok(ex) = writer.cast::<IMFSinkWriterEx>() else { return ("unknown".into(), false) };
    for i in 0..8 {
        let (mut category, mut t) = (GUID::zeroed(), None::<IMFTransform>);
        if unsafe { ex.GetTransformForStream(stream, i, Some(&mut category), &mut t) }.is_err() {
            break;
        }
        if category != MFT_CATEGORY_VIDEO_ENCODER {
            continue;
        }
        let Some(a) = t.and_then(|t| unsafe { t.GetAttributes() }.ok()) else { break };
        let hardware = unsafe { a.GetStringLength(&MFT_ENUM_HARDWARE_URL_Attribute) }.is_ok();
        let (mut p, mut n) = (PWSTR::null(), 0u32);
        let name = unsafe {
            a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut n).ok().and_then(|()| {
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0 as _));
                s
            })
        };
        return (name.unwrap_or_else(|| if hardware { "graphics card" } else { "processor" }.into()), hardware);
    }
    ("processor".into(), false)
}

/// Where the picture comes from and goes to: size of the captured texture, the part of it to
/// record, and the output.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Layout {
    pub texture: (u32, u32),
    /// Left, top, width, height.
    pub from: (u32, u32, u32, u32),
    pub to: (u32, u32, u32, u32),
}

struct Converter {
    layout: Layout,
    venum: ID3D11VideoProcessorEnumerator,
    vproc: ID3D11VideoProcessor,
}

pub(crate) struct Encoder {
    pub writer: IMFSinkWriter,
    pub name: String,
    video: u32,
    sound: Option<u32>,
    allocator: IMFVideoSampleAllocatorEx,
    free: IMFVideoSampleAllocatorCallback,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext1,
    output: (u32, u32),
    fps: u32,
    converter: Option<Converter>,
}

/// One AAC track, 48 kHz stereo with 192 kbit/s. Many players play only the first track, so
/// system sound and microphone share it.
fn add_sound(writer: &IMFSinkWriter) -> windows::core::Result<u32> {
    let describe = |sub: &GUID, bytes_per_second: u32| unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, sub)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_second)?;
        windows::core::Result::Ok(t)
    };
    unsafe {
        let stream = writer.AddStream(&describe(&MFAudioFormat_AAC, 24_000)?)?;
        let pcm = describe(&MFAudioFormat_PCM, RATE as u32 * 4)?;
        pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        writer.SetInputMediaType(stream, &pcm, None)?;
        Ok(stream)
    }
}

/// Frames the encoder may hold at once. When it holds all of them, a frame is lost instead of
/// letting memory grow.
const POOL: u32 = 10;

fn rect((l, t, w, h): (u32, u32, u32, u32)) -> RECT {
    RECT { left: l as i32, top: t as i32, right: (l + w) as i32, bottom: (t + h) as i32 }
}

impl Encoder {
    pub fn new(gpu: &Gpu, plan: &RecordingPlan, sound: bool, path: &Path) -> Res<Self> {
        let codec = match plan.codec {
            Codec::H264 => MFVideoFormat_H264,
            Codec::Av1 => MFVideoFormat_AV1,
        };
        unsafe {
            let manager = device_manager(&gpu.device)?;
            let a = attributes(4)?;
            let set = || {
                a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, plan.hardware as u32)?;
                a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
                a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_FMPEG4)?;
                if plan.hardware { a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &manager)?; }
                windows::core::Result::Ok(())
            };
            set().during("preparing the file")?;
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path), None, &a).during("creating the file")?;

            let target = video_type(codec, plan.output, plan.fps)?;
            target.SetUINT32(&MF_MT_AVG_BITRATE, (plan.mbps * 1e6) as u32).during("bit rate")?;
            if plan.codec == Codec::H264 {
                target.SetUINT32(&MF_MT_VIDEO_PROFILE, eAVEncH264VProfile_High.0 as u32).during("profile")?;
            }
            let video = writer.AddStream(&target).during("adding the video")?;
            let params = attributes(1)?;
            // A key frame every two seconds keeps jumping around in the clip quick.
            params.SetUINT32(&CODECAPI_AVEncMPVGOPSize, plan.fps * 2).during("key frames")?;
            let input = video_type(MFVideoFormat_NV12, plan.output, plan.fps)?;
            writer.SetInputMediaType(video, &input, &params).map_err(|e| {
                format!("{} encoder refused {} × {} at {} fps: {e}", plan.codec.label(), plan.output.0, plan.output.1, plan.fps)
            })?;
            let sound = if sound { Some(add_sound(&writer).during("adding the sound")?) } else { None };
            writer.BeginWriting().during("starting the encoder")?;

            // Media Foundation may quietly take the processor when the graphics card refuses.
            let (name, hardware) = chosen_encoder(&writer, video);
            if plan.hardware && !hardware {
                return Err("The graphics card's encoder could not be started. It may be in use by other programs.".into());
            }

            let mut raw = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut raw).during("frame memory")?;
            let allocator = IMFVideoSampleAllocatorEx::from_raw(raw);
            allocator.SetDirectXManager(&manager).during("frame memory")?;
            let aa = attributes(2)?;
            aa.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32).during("frame memory")?;
            aa.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32).during("frame memory")?;
            allocator.InitializeSampleAllocatorEx(POOL, POOL, &aa, &input)
                .map_err(|e| format!("Not enough graphics memory for this recording ({e})."))?;

            let free = allocator.cast().during("frame memory")?;
            let vdev = gpu.device.cast().during("video processor")?;
            let vctx = gpu.context.cast().during("video processor")?;
            Ok(Self { writer, name, video, sound, allocator, free, vdev, vctx, output: plan.output, fps: plan.fps, converter: None })
        }
    }

    /// Prepares the conversion; does nothing while the layout stays the same.
    pub fn arrange(&mut self, layout: Layout) -> Res<()> {
        if self.converter.as_ref().is_some_and(|c| c.layout == layout) {
            return Ok(());
        }
        let rate = DXGI_RATIONAL { Numerator: self.fps, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: layout.texture.0,
            InputHeight: layout.texture.1,
            OutputFrameRate: rate,
            OutputWidth: self.output.0,
            OutputHeight: self.output.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        unsafe {
            let venum = self.vdev.CreateVideoProcessorEnumerator(&desc).during("video processor")?;
            let vproc = self.vdev.CreateVideoProcessor(&venum, 0).during("video processor")?;
            let whole = rect((0, 0, self.output.0, self.output.1));
            let c = &self.vctx;
            c.VideoProcessorSetStreamFrameFormat(&vproc, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            c.VideoProcessorSetStreamAutoProcessingMode(&vproc, 0, false);
            c.VideoProcessorSetStreamSourceRect(&vproc, 0, true, Some(&rect(layout.from)));
            c.VideoProcessorSetStreamDestRect(&vproc, 0, true, Some(&rect(layout.to)));
            c.VideoProcessorSetOutputTargetRect(&vproc, true, Some(&whole));
            let black = D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
            c.VideoProcessorSetOutputBackgroundColor(&vproc, false, &black);
            c.VideoProcessorSetStreamColorSpace1(&vproc, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            c.VideoProcessorSetOutputColorSpace1(&vproc, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            self.converter = Some(Converter { layout, venum, vproc });
        }
        Ok(())
    }

    /// A free frame, or `None` while the encoder still holds all of them.
    pub fn free_sample(&self) -> Option<IMFSample> {
        // With none free, AllocateSample waits a whole second before it says so.
        if unsafe { self.free.GetFreeSampleCount() }.is_ok_and(|n| n <= 0) {
            return None;
        }
        unsafe { self.allocator.AllocateSample().ok() }
    }

    /// Crops, scales, and converts `tex` into the sample, all on the graphics card.
    pub fn convert(&self, tex: &ID3D11Texture2D, sample: &IMFSample) -> Res<()> {
        let conv = self.converter.as_ref().ok_or("not arranged")?;
        let run = || unsafe {
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut raw = std::ptr::null_mut();
            buffer.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let target = ID3D11Texture2D::from_raw(raw);
            let mut td = D3D11_TEXTURE2D_DESC::default();
            target.GetDesc(&mut td);
            let mut od = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default() };
            if td.ArraySize > 1 {
                od.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2DARRAY;
                od.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_VPOV { MipSlice: 0, FirstArraySlice: buffer.GetSubresourceIndex()?, ArraySize: 1 };
            }
            let (mut out, mut input) = (None, None);
            self.vdev.CreateVideoProcessorOutputView(&target, &conv.venum, &od, Some(&mut out))?;
            let id = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC { ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D, ..Default::default() };
            self.vdev.CreateVideoProcessorInputView(tex, &conv.venum, &id, Some(&mut input))?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: ManuallyDrop::new(input), ..Default::default() };
            let r = self.vctx.VideoProcessorBlt(&conv.vproc, out.as_ref().expect("view"), 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            r
        };
        run().during("converting a frame")
    }

    /// `first` is the number of the first of these frames in the file.
    pub fn write_sound(&self, frames: &[Frame], first: i64) -> Res<()> {
        let Some(stream) = self.sound else { return Ok(()) };
        let time = |frame: i64| frame * 10_000_000 / RATE;
        let run = || unsafe {
            let bytes = size_of_val(frames);
            let buffer = MFCreateMemoryBuffer(bytes as u32)?;
            let mut p = std::ptr::null_mut();
            buffer.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(frames.as_ptr() as *const u8, p, bytes);
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time(first))?;
            sample.SetSampleDuration(time(first + frames.len() as i64) - time(first))?;
            self.writer.WriteSample(stream, &sample)
        };
        run().during("writing the sound")
    }

    /// The file stores durations, not times, so a wrong one shifts everything after it.
    pub fn write(&self, sample: &IMFSample, pts: i64, duration: i64) -> Res<()> {
        let run = || unsafe {
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(duration)?;
            // Pooled graphics buffers report length 0, and the writer refuses empty samples.
            let buffer = sample.GetBufferByIndex(0)?;
            buffer.SetCurrentLength(buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            self.writer.WriteSample(self.video, sample)
        };
        run().during("writing a frame")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stillpoint_core::recording::{RecordingOptions, plan};

    /// Uses the encoder of this computer, but no screen content.
    #[test]
    fn a_full_encoder_says_so_at_once() {
        let _mf = crate::MediaFoundation::start().unwrap();
        let monitor = Default::default();
        let support = crate::encoder_support(monitor).unwrap();
        if !support.h264 {
            return;
        }
        let path = std::env::temp_dir().join(format!("stillpoint-encoder-test-{}.mp4", std::process::id()));
        let gpu = Gpu::for_monitor(monitor).unwrap();
        let plan = plan((1280, 720), &RecordingOptions::default(), support).unwrap();
        let encoder = Encoder::new(&gpu, &plan, false, &path).unwrap();
        let mut held: Vec<_> = (0..POOL).map_while(|_| encoder.free_sample()).collect();
        assert!(held.len() >= 8, "only {} free", held.len());
        let asked = std::time::Instant::now();
        while encoder.free_sample().is_some_and(|s| { held.push(s); true }) {}
        assert!(asked.elapsed().as_millis() < 100, "waited {:?}", asked.elapsed());
        held.pop();
        // Windows takes a returned frame back a few milliseconds later.
        let again = (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(1));
            encoder.free_sample().is_some()
        });
        assert!(again, "a returned frame can be used again");
        drop((held, encoder));
        let _ = std::fs::remove_file(path);
    }
}
