//! Checks audio capture limited to one process tree: this probe's own. It plays a tone at
//! -60 dBFS (practically inaudible) and must find that tone, and nothing else, in what it
//! records. Other programs, the system mix, and microphones are never opened.

use crate::{Res, d3d, opt};
use serde_json::json;
use std::sync::mpsc;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{Interface, Ref, implement};

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Done(mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX { wFormatTag: 1, nChannels: 2, nSamplesPerSec: 48_000, nAvgBytesPerSec: 192_000, nBlockAlign: 4, wBitsPerSample: 16, cbSize: 0 }
}

fn own_loopback() -> Res<IAudioClient> {
    let mut p = AUDIOCLIENT_ACTIVATION_PARAMS { ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, ..Default::default() };
    p.Anonymous.ProcessLoopbackParams = AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
        TargetProcessId: std::process::id(),
        ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    };
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Done(tx).into();
    unsafe {
        let mut v = PROPVARIANT::default();
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB { cbSize: std::mem::size_of_val(&p) as u32, pBlobData: &mut p as *mut _ as *mut u8 };
        let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&v), &handler)?;
        // The blob points at `p` on this stack, so it must not be freed as COM memory.
        std::mem::forget(v);
        rx.recv_timeout(std::time::Duration::from_secs(3))?;
        let (mut hr, mut unk) = (windows::core::HRESULT(0), None);
        op.GetActivateResult(&mut hr, &mut unk)?;
        hr.ok()?;
        Ok(unk.ok_or("no audio client")?.cast()?)
    }
}

pub fn run(args: &[String]) -> Res<()> {
    let secs: f64 = opt(args, "--secs", 4.0);
    unsafe {
        let t0 = d3d::now_100ns();
        let cap = own_loopback()?;
        cap.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, &format(), None)?;
        let capture: IAudioCaptureClient = cap.GetService()?;
        let activate_ms = (d3d::now_100ns() - t0) as f64 / 1e4;

        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let out: IAudioClient = devices.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
        out.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, 2_000_000, 0, &format(), None)?;
        let render: IAudioRenderClient = out.GetService()?;
        let size = out.GetBufferSize()?;
        let (mut played, mut got, mut gaps) = (0u64, Vec::<i16>::new(), 0);
        cap.Start()?;
        out.Start()?;
        let start = d3d::now_100ns();
        let (mut first_qpc, mut last_qpc, mut last_len) = (0u64, 0u64, 0u64);
        while ((d3d::now_100ns() - start) as f64) < secs * 1e7 {
            let free = size - out.GetCurrentPadding()?;
            if free > 0 {
                let p = render.GetBuffer(free)? as *mut i16;
                for i in 0..free as usize {
                    let v = (((played + i as u64) as f64 / 48.0 * std::f64::consts::TAU).sin() * 33.0) as i16;
                    *p.add(i * 2) = v;
                    *p.add(i * 2 + 1) = v;
                }
                render.ReleaseBuffer(free, 0)?;
                played += free as u64;
            }
            while capture.GetNextPacketSize()? > 0 {
                let (mut p, mut n, mut f, mut qpc) = (std::ptr::null_mut(), 0, 0, 0u64);
                capture.GetBuffer(&mut p, &mut n, &mut f, None, Some(&mut qpc))?;
                if f & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 { gaps += 1; }
                if first_qpc == 0 { first_qpc = qpc; }
                (last_qpc, last_len) = (qpc, n as u64);
                got.extend_from_slice(std::slice::from_raw_parts(p as *const i16, n as usize * 2));
                capture.ReleaseBuffer(n)?;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = out.Stop();
        let _ = cap.Stop();
        // Share of the energy at exactly 1 kHz in the last second.
        let left: Vec<f64> = got.iter().step_by(2).map(|v| *v as f64).collect();
        let tail = &left[left.len().saturating_sub(48_000)..];
        let (mut re, mut im, mut all) = (0.0, 0.0, 0.0);
        for (i, v) in tail.iter().enumerate() {
            let a = i as f64 / 48.0 * std::f64::consts::TAU;
            re += v * a.cos();
            im += v * a.sin();
            all += v * v;
        }
        let tone = 2.0 * (re * re + im * im) / tail.len().max(1) as f64;
        let clock = (last_qpc - first_qpc) as f64 / 1e7;
        println!("{}", json!({ "ok": true, "activate_ms": activate_ms, "captured_s": left.len() as f64 / 48_000.0,
            "clock_s": clock + last_len as f64 / 48_000.0, "discontinuities": gaps,
            "peak": tail.iter().fold(0f64, |m, v| m.max(v.abs())), "tone_share": if all > 0.0 { tone / all } else { 0.0 } }));
    }
    Ok(())
}
