//! The recording loop: Windows Graphics Capture (or a directly drawn texture) to MP4.

use crate::encode::{Encoder, Settings};
use crate::{Res, d3d, flag, opt, scene};
use serde_json::json;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::Interface;

pub struct Synthetic {
    pub child: Child,
    out: BufReader<std::process::ChildStdout>,
    pub hwnd: HWND,
}

pub fn start_scene(w: u32, h: u32, mode: &str, secs: f64, more: &[String]) -> Res<Synthetic> {
    let mut child = Command::new(std::env::current_exe()?)
        .args(["scene", "--w", &w.to_string(), "--h", &h.to_string(), "--mode", mode, "--secs", &secs.to_string()])
        .args(more)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut out = BufReader::new(child.stdout.take().ok_or("no child output")?);
    let mut line = String::new();
    out.read_line(&mut line)?;
    let hwnd = HWND(line.trim().parse::<isize>().map_err(|_| "the synthetic window did not start")? as _);
    // The safety rule: never capture a window that this probe did not create.
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid != child.id() {
        let _ = child.kill();
        return Err("refused: the window does not belong to the probe".into());
    }
    Ok(Synthetic { child, out, hwnd })
}

pub struct Capture {
    pub session: GraphicsCaptureSession,
    pub pool: Direct3D11CaptureFramePool,
    /// When each picture was delivered, and when Windows composed it.
    pub arrivals: Arc<Mutex<Vec<(i64, i64)>>>,
    pub latest: Arc<Mutex<Option<Direct3D11CaptureFrame>>>,
    arrived: Arc<AtomicU64>,
    borderless: bool,
    min_interval: bool,
}

pub fn start_capture(gpu: &d3d::Gpu, hwnd: HWND, fps: u32, limit: bool) -> Res<Capture> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd).map_err(|e| format!("this window cannot be captured: {e}"))? };
    let dxgi: IDXGIDevice = gpu.device.cast()?;
    let device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 4, item.Size()?)?;
    let session = pool.CreateCaptureSession(&item)?;
    let latest = Arc::new(Mutex::new(None));
    let arrived = Arc::new(AtomicU64::new(0));
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let (l, a, times) = (latest.clone(), arrived.clone(), arrivals.clone());
    pool.FrameArrived(&TypedEventHandler::new(move |p: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
        if let Some(p) = p.as_ref() {
            if let Ok(f) = p.TryGetNextFrame() {
                a.fetch_add(1, Ordering::Relaxed);
                times.lock().unwrap().push((d3d::now_100ns(), f.SystemRelativeTime()?.Duration));
                if let Some(old) = l.lock().unwrap().replace(f) {
                    let _ = old.Close();
                }
            }
        }
        Ok(())
    }))?;
    session.SetIsCursorCaptureEnabled(true)?;
    let borderless = session.SetIsBorderRequired(false).is_ok();
    // Half a frame below the target, so that Windows never skips one that is needed.
    let min_interval = limit && session.SetMinUpdateInterval(TimeSpan { Duration: 5_000_000 / fps as i64 }).is_ok();
    session.StartCapture()?;
    Ok(Capture { session, pool, arrivals, latest, arrived, borderless, min_interval })
}

pub fn wait_until(timer: windows::Win32::Foundation::HANDLE, at: i64) {
    let due = d3d::now_100ns() - at; // negative = relative time in the future
    if due < 0 {
        unsafe {
            let _ = SetWaitableTimer(timer, &due, 0, None, None, false);
            WaitForSingleObject(timer, 1000);
        }
    }
}

pub fn run(args: &[String]) -> Res<()> {
    let (w, h): (u32, u32) = (opt(args, "--w", 1920), opt(args, "--h", 1080));
    let fps: u32 = opt(args, "--fps", 60);
    let secs: f64 = opt(args, "--secs", 8.0);
    let mode: String = opt(args, "--mode", "motion".into());
    let source: String = opt(args, "--source", "wgc".into());
    let crop: Vec<u32> = opt::<String>(args, "--crop", format!("0,0,{w},{h}")).split(',').filter_map(|v| v.parse().ok()).collect();
    let [cl, ct, cw, ch] = crop[..] else { return Err("--crop left,top,width,height".into()) };
    let (cw, ch) = (cw & !1, ch & !1);
    let scale: f64 = opt(args, "--scale", 1.0);
    let even = |v: u32| ((v as f64 * scale / 2.0).round() as u32) * 2;
    let out = (even(cw), even(ch));
    let pause_at: f64 = opt(args, "--pause-at", -1.0);
    let pause_for: f64 = opt(args, "--pause-for", 0.0);
    let abort_at: f64 = opt(args, "--abort-at", -1.0);
    let vfr = flag(args, "--vfr");
    let settings = Settings {
        src: (w, h),
        crop: (cl, ct, cw, ch),
        out,
        fps,
        codec: opt(args, "--codec", "h264".into()),
        hardware: !flag(args, "--software"),
        // About 0.05 bit per pixel: enough for sharp text with modest motion.
        mbps: opt(args, "--mbps", (out.0 as f64 * out.1 as f64 * fps as f64 * 0.05 / 1e6).max(2.0)),
        quality: opt(args, "--quality", 0),
        fragmented: flag(args, "--fmp4"),
        audio: flag(args, "--tone"),
        path: opt(args, "--out", "recording.mp4".into()),
    };
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
    let private_before = d3d::private_mb();
    let mut synthetic = match source.as_str() {
        "wgc" => Some(start_scene(w, h, &mode, secs + 20.0, &[])?),
        _ => None,
    };

    // From here on: what the user would wait for between "start" and the first frame.
    let t0 = d3d::now_100ns();
    let gpu = d3d::create(&opt::<String>(args, "--adapter", String::new()))?;
    // Asks the graphics scheduler to run our short copy ahead of other programs' work.
    let gpu_priority = flag(args, "--gpu-priority") && unsafe { gpu.device.cast::<IDXGIDevice>()?.SetGPUThreadPriority(7).is_ok() };
    let enc = match Encoder::new(&gpu, &settings) {
        Ok(e) => e,
        Err(e) => {
            if let Some(s) = &mut synthetic { let _ = s.child.kill(); }
            return Err(e);
        }
    };
    let setup_ms = (d3d::now_100ns() - t0) as f64 / 1e4;
    let capture = match &synthetic {
        Some(s) => Some(start_capture(&gpu, s.hwnd, fps, !flag(args, "--no-limit"))?),
        None => None,
    };
    // The drawn source needs its own texture; the captured one brings its own.
    let painter = scene::Painter::new(&gpu.device)?;
    let (mut own, mut rtv) = (None, None);
    if capture.is_none() {
        let d = D3D11_TEXTURE2D_DESC {
            Width: w, Height: h, MipLevels: 1, ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..Default::default()
        };
        unsafe {
            gpu.device.CreateTexture2D(&d, None, Some(&mut own))?;
            gpu.device.CreateRenderTargetView(own.as_ref().unwrap(), None, Some(&mut rtv))?;
        }
    }
    if let Some(c) = &capture {
        while c.latest.lock().unwrap().is_none() {
            if d3d::now_100ns() - t0 > 50_000_000 { return Err("no frame arrived within 5 s".into()); }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
    }
    let first_frame_ms = (d3d::now_100ns() - t0) as f64 / 1e4;

    let timer = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)? };
    let frame = 10_000_000 / fps as i64;
    let start = d3d::now_100ns();
    let cpu0 = d3d::cpu_seconds();
    let arrived0 = capture.as_ref().map_or(0, |c| c.arrived.load(Ordering::Relaxed));
    let (mut written, mut repeated, mut dropped, mut skipped, mut late) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut convert_ms, mut write_ms, mut age_ms) = (Vec::new(), Vec::new(), Vec::new());
    let (mut backlog, mut last_content, mut paused, mut last_write) = (0u64, 0i64, 0i64, i64::MIN);
    let (mut peak_private, mut peak_vram, mut audio_done) = (0f64, 0f64, 0u64);
    let ticks = (secs * fps as f64) as i64;
    let mut n = 0i64;
    while n < ticks {
        wait_until(timer, start + n * frame);
        let now = d3d::now_100ns();
        let t = (now - start) as f64 / 1e7;
        if abort_at > 0.0 && t >= abort_at {
            // Simulates a crash or power loss: nothing is flushed or closed.
            unsafe { let _ = TerminateProcess(GetCurrentProcess(), 9); }
        }
        if pause_at >= 0.0 && t >= pause_at && t < pause_at + pause_for {
            paused += frame;
            n += 1;
            continue;
        }
        if now - (start + n * frame) > frame { late += 1; }
        let pts = n * frame - paused;
        n += 1;
        if settings.audio {
            // A 1 kHz beep in the first tenth of every second.
            let until = ((pts + frame) as u64) * 48_000 / 10_000_000;
            let mut pcm = Vec::with_capacity(((until - audio_done) * 2) as usize);
            for i in audio_done..until {
                let on = i % 48_000 < 4_800;
                let v = if on { ((i as f64 / 48.0 * std::f64::consts::TAU).sin() * 9000.0) as i16 } else { 0 };
                pcm.extend([v, v]);
            }
            enc.write_audio(&pcm, audio_done)?;
            audio_done = until;
        }

        let (tex, content, held) = match &capture {
            Some(c) => {
                let guard = c.latest.lock().unwrap();
                let f = guard.as_ref().ok_or("no frame")?;
                let content = f.SystemRelativeTime()?.Duration;
                if vfr && content == last_content && pts - last_write < 10_000_000 {
                    skipped += 1;
                    continue;
                }
                let access: IDirect3DDxgiInterfaceAccess = f.Surface()?.cast()?;
                (unsafe { access.GetInterface::<ID3D11Texture2D>()? }, content, Some(guard))
            }
            None => {
                // Every frame can be drawn again by `dump`, as the reference for picture quality.
                painter.draw(&gpu.context, rtv.as_ref().unwrap(), w, h, (n - 1) as u32, pts as f32 / 1e7, scene::mode_id(&mode));
                (own.clone().unwrap(), now, None)
            }
        };
        if content == last_content { repeated += 1; }
        last_content = content;
        age_ms.push((now - content) as f64 / 1e4);
        let Some(sample) = enc.free_sample() else {
            dropped += 1;
            continue;
        };
        let a = d3d::now_100ns();
        enc.convert(&tex, &sample)?;
        drop(held); // the frame may go back to Windows once the copy is queued
        let b = d3d::now_100ns();
        enc.write(&sample, pts)?;
        last_write = pts;
        written += 1;
        convert_ms.push((b - a) as f64 / 1e4);
        write_ms.push((d3d::now_100ns() - b) as f64 / 1e4);
        backlog = backlog.max(enc.backlog());
        if n % fps as i64 == 0 {
            peak_private = peak_private.max(d3d::private_mb());
            peak_vram = peak_vram.max(d3d::vram_mb(&gpu));
        }
    }
    let wall = (d3d::now_100ns() - start) as f64 / 1e7;
    let cpu = d3d::cpu_seconds() - cpu0;
    let arrived = capture.as_ref().map_or(0, |c| c.arrived.load(Ordering::Relaxed)) - arrived0;
    let (borderless, min_interval) = capture.as_ref().map_or((false, false), |c| (c.borderless, c.min_interval));
    if let Some(c) = &capture {
        let _ = c.session.Close();
        let _ = c.pool.Close();
    }
    let f0 = d3d::now_100ns();
    unsafe { enc.writer.Finalize()? };
    let finalize_ms = (d3d::now_100ns() - f0) as f64 / 1e4;
    let mut scene_fps = 0.0;
    if let Some(s) = &mut synthetic {
        drop(s.child.stdin.take());
        let mut line = String::new();
        let _ = s.out.read_line(&mut line);
        scene_fps = line.trim().parse().unwrap_or(0.0);
        let _ = s.child.wait();
    }
    let size = std::fs::metadata(&settings.path)?.len();
    let length = written as f64 / fps as f64;
    let r1 = |v: &mut Vec<f64>, p| (d3d::percentile(v, p) * 100.0).round() / 100.0;
    let result = json!({
        "ok": true, "adapter": gpu.name, "encoder": enc.encoder_name, "codec": settings.codec,
        "source": source, "mode": mode, "src": [w, h], "out": [out.0, out.1], "fps": fps,
        "seconds": wall, "ticks": ticks, "written": written, "dropped": dropped, "repeated": repeated,
        "skipped_vfr": skipped, "late_ticks": late, "scene_fps": scene_fps, "wgc_frames": arrived,
        "gpu_priority": gpu_priority, "borderless": borderless, "min_interval": min_interval,
        "setup_ms": setup_ms, "first_frame_ms": first_frame_ms, "finalize_ms": finalize_ms,
        "convert_ms_p50": r1(&mut convert_ms, 0.5), "convert_ms_p99": r1(&mut convert_ms, 0.99),
        "write_ms_p50": r1(&mut write_ms, 0.5), "write_ms_p99": r1(&mut write_ms, 0.99),
        "frame_age_ms_p50": r1(&mut age_ms, 0.5), "frame_age_ms_p99": r1(&mut age_ms, 0.99),
        "max_backlog": backlog, "cpu_one_core_pct": (cpu / wall * 1000.0).round() / 10.0,
        "private_mb_before": private_before.round(), "private_mb": peak_private.round(), "vram_mb": peak_vram.round(),
        "file_mb": size as f64 / 1e6, "mbps": size as f64 * 8.0 / 1e6 / length.max(0.1), "target_mbps": settings.mbps,
        "start_stamp": scene::stamp_of(start),
    });
    println!("{result}");
    drop(enc);
    unsafe { let _ = MFShutdown(); }
    Ok(())
}
