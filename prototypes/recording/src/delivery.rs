//! Where do missing pictures come from? Records the probe's own window with the same loop as
//! Stillpoint and writes down when each thing happened: drawn, composed by Windows, delivered,
//! used, encoded. `delivery.py` draws the conclusions and checks them against what was drawn.

use crate::encode::{Encoder, Settings};
use crate::record::{start_capture, start_scene, wait_until};
use crate::{Res, d3d, opt};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFStartup};
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::core::Interface;

/// Timing of the frames that Windows composes for the whole desktop. It holds no content.
fn watch_compositor(stop: Arc<AtomicBool>) -> Vec<[i64; 5]> {
    let mut out = Vec::new();
    let (mut last, mut missed) = (0u64, 0i64);
    while !stop.load(Ordering::SeqCst) {
        if let Ok(id) = unsafe { DCompositionGetFrameId(COMPOSITION_FRAME_ID_COMPLETED) } {
            for i in (if last == 0 { id } else { last + 1 })..=id {
                let mut s = COMPOSITION_FRAME_STATS::default();
                if unsafe { DCompositionGetStatistics(i, &mut s, 0, None, None) }.is_ok() {
                    out.push([i as i64, s.startTime as i64, s.targetTime as i64, s.framePeriod as i64, d3d::now_100ns()]);
                } else {
                    missed += 1;
                }
            }
            last = last.max(id);
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    out.push([-1, missed, 0, 0, 0]);
    out
}

pub fn run(args: &[String]) -> Res<()> {
    let (w, h): (u32, u32) = (opt(args, "--w", 5120), opt(args, "--h", 2160));
    let secs: f64 = opt(args, "--secs", 6.0);
    let folder: String = opt(args, "--out", ".".into());
    // Provoked faults: the loop stands still for a while every two seconds; frames are withheld.
    let hold: i64 = opt::<i64>(args, "--hold-ms", 0) * 10_000;
    let hog: usize = opt(args, "--hog", 0);
    let hog_from: f64 = opt(args, "--hog-from", 2.0);
    let drawn = format!("{folder}/drawn.json");
    let more: Vec<String> = ["--log", &drawn, "--every-ms", &opt(args, "--every-ms", 0).to_string(), "--burst-ms", &opt(args, "--burst-ms", 0).to_string()].map(String::from).to_vec();
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
    let mut scene = start_scene(w, h, &opt(args, "--mode", "motion".to_string()), secs + 20.0, &more)?;
    let gpu = d3d::create("")?;
    let even = |v: u32| if w > 4096 { (v as u64 * 4096 / w as u64) as u32 & !1 } else { v & !1 };
    let enc = Encoder::new(&gpu, &Settings {
        src: (w, h), crop: (0, 0, w, h), out: (even(w), even(h)), fps: 60, codec: "h264".into(), hardware: true,
        mbps: 26.0, quality: 0, fragmented: true, audio: false, path: format!("{folder}/delivery.mp4"),
    })?;
    let capture = start_capture(&gpu, scene.hwnd, 60, true)?;
    while capture.latest.lock().unwrap().is_none() {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let stop = Arc::new(AtomicBool::new(false));
    let seen = stop.clone();
    let compositor = std::thread::spawn(move || watch_compositor(seen));

    let timer = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)? };
    let tick = 10_000_000 / 60;
    let start = d3d::now_100ns();
    let (mut n, mut last, mut last_pts, mut next_hold) = (0i64, 0i64, i64::MIN / 2, start + 20_000_000);
    let mut withheld = Vec::new();
    // scheduled, really began, composed time of the picture used, result, frames waiting in the encoder
    let mut ticks: Vec<(i64, i64, i64, &str, u64)> = Vec::new();
    while (n * tick) as f64 / 1e7 < secs {
        let at = start + n * tick;
        wait_until(timer, at);
        if hold > 0 && d3d::now_100ns() > next_hold {
            std::thread::sleep(std::time::Duration::from_nanos(hold as u64 * 100));
            next_hold += 20_000_000;
        }
        let now = d3d::now_100ns();
        if hog > 0 && withheld.is_empty() && (now - start) as f64 / 1e7 > hog_from {
            for i in 0..hog {
                let t = d3d::now_100ns();
                let sample = enc.free_sample();
                eprintln!("slot {i}: {} after {:.1} ms, encoder holds {}", if sample.is_some() { "free" } else { "none" }, (d3d::now_100ns() - t) as f64 / 1e4, enc.backlog());
                withheld.extend(sample);
            }
        }
        let pts = n * tick;
        n += 1;
        let guard = capture.latest.lock().unwrap();
        let f = guard.as_ref().ok_or("no frame")?;
        let composed = f.SystemRelativeTime()?.Duration;
        if composed == last && pts - last_pts < 1_000_000 {
            ticks.push((at, now, composed, "same", enc.backlog()));
            continue;
        }
        let Some(sample) = enc.free_sample() else {
            ticks.push((at, now, composed, "full", enc.backlog()));
            continue;
        };
        let access: IDirect3DDxgiInterfaceAccess = f.Surface()?.cast()?;
        enc.convert(&unsafe { access.GetInterface::<ID3D11Texture2D>()? }, &sample)?;
        drop(guard);
        enc.write(&sample, pts)?;
        ticks.push((at, now, composed, if composed == last { "repeat" } else { "new" }, enc.backlog()));
        (last, last_pts) = (composed, pts);
    }
    stop.store(true, Ordering::SeqCst);
    let composed = compositor.join().map_err(|_| "compositor thread")?;
    let arrivals = capture.arrivals.lock().unwrap().clone();
    let _ = capture.session.Close();
    let _ = capture.pool.Close();
    drop(withheld);
    drop(scene.child.stdin.take());
    let _ = scene.child.wait();
    std::fs::write(format!("{folder}/events.json"), json!({ "ticks": ticks, "arrivals": arrivals, "composed": composed }).to_string())?;
    println!("{}", json!({ "ok": true, "ticks": ticks.len(), "arrivals": arrivals.len(), "composed": composed.len() }));
    Ok(())
}
