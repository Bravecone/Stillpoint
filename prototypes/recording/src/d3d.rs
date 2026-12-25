//! Direct3D 11 device creation, process metrics, and the high-resolution clock.

use crate::Res;
use windows::Win32::Foundation::{FILETIME, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::core::Interface;

/// Clock in 100 ns units: the unit and time base of both Windows Graphics Capture and
/// Media Foundation.
pub fn now_100ns() -> i64 {
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    ((c as i128) * 10_000_000 / (f.max(1) as i128)) as i64
}

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub adapter: IDXGIAdapter1,
    pub name: String,
}

pub fn adapters() -> Res<Vec<(IDXGIAdapter1, DXGI_ADAPTER_DESC1, String)>> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut out = Vec::new();
    for i in 0.. {
        let Ok(a) = (unsafe { factory.EnumAdapters1(i) }) else { break };
        let d = unsafe { a.GetDesc1()? };
        let name = String::from_utf16_lossy(&d.Description).trim_end_matches('\0').to_string();
        out.push((a, d, name));
    }
    Ok(out)
}

/// First adapter whose name contains `want` (case-insensitive); empty = first one.
pub fn create(want: &str) -> Res<Gpu> {
    let (adapter, _, name) = adapters()?
        .into_iter()
        .find(|(_, _, n)| n.to_lowercase().contains(&want.to_lowercase()))
        .ok_or("no matching graphics adapter")?;
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    let (device, context) = (device.ok_or("no device")?, context.ok_or("no context")?);
    // The encoder uses the device from its own threads.
    let mt: ID3D11Multithread = context.cast()?;
    unsafe {
        let _ = mt.SetMultithreadProtected(true);
    }
    Ok(Gpu { device, context, adapter, name })
}

/// Video memory this process uses on the adapter, in MB.
pub fn vram_mb(gpu: &Gpu) -> f64 {
    let Ok(a3) = gpu.adapter.cast::<IDXGIAdapter3>() else { return 0.0 };
    let mut i = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    let _ = unsafe { a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut i) };
    i.CurrentUsage as f64 / 1048576.0
}

pub fn private_mb() -> f64 {
    let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = std::mem::size_of_val(&c) as u32;
    unsafe {
        let _ = GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            size,
        );
    }
    c.PrivateUsage as f64 / 1048576.0
}

/// CPU time used by this process so far, in seconds.
pub fn cpu_seconds() -> f64 {
    let mut t = [FILETIME::default(); 4];
    let [a, b, k, u] = &mut t;
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), a, b, k, u);
    }
    let s = |f: &FILETIME| (((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64) as f64 / 1e7;
    s(&t[2]) + s(&t[3])
}

pub fn percentile(values: &mut [f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f64::total_cmp);
    values[((values.len() - 1) as f64 * p).round() as usize]
}
