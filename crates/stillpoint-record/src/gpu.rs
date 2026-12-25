//! The graphics card that shows the recorded screen, and what it can encode.

use stillpoint_core::Rect;
use stillpoint_core::recording::EncoderSupport;
use windows::Win32::Foundation::{HMODULE, LUID, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MONITORINFOEXW, MonitorFromRect,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, Interface};

use crate::encoder::attributes;
use crate::{During, Res};

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub adapter: IDXGIAdapter1,
    pub luid: LUID,
    pub name: String,
}

fn text(raw: &[u16]) -> String {
    String::from_utf16_lossy(raw).trim_end_matches('\0').to_string()
}

/// The monitor showing most of `r`, with its bounds.
pub fn monitor_for(r: Rect) -> Option<(HMONITOR, Rect)> {
    let rc = RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let m = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
        let ok = GetMonitorInfoW(m, &mut info).as_bool();
        let b = info.rcMonitor;
        ok.then(|| (m, Rect::new(b.left, b.top, b.right, b.bottom)))
    }
}

/// Time between two refreshes of the screen, in 100 ns units.
pub(crate) fn refresh_time(monitor: HMONITOR) -> i64 {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    let known = unsafe {
        GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool()
            && EnumDisplaySettingsW(windows::core::PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode).as_bool()
    };
    // 0 and 1 stand for "the default of the hardware".
    let hz = if known && mode.dmDisplayFrequency > 1 { mode.dmDisplayFrequency } else { 60 };
    10_000_000 / hz as i64
}

/// Copying between graphics cards would slow down the recorded program, so the card that
/// shows the monitor does the work.
fn adapter_for(monitor: HMONITOR) -> Res<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.during("listing graphics cards")?;
    let mut first = None;
    for i in 0.. {
        let Ok(a) = (unsafe { factory.EnumAdapters1(i) }) else { break };
        let d = unsafe { a.GetDesc1() }.during("reading a graphics card")?;
        for o in 0.. {
            let Ok(out) = (unsafe { a.EnumOutputs(o) }) else { break };
            if unsafe { out.GetDesc() }.is_ok_and(|d| d.Monitor == monitor) {
                return Ok((a, d));
            }
        }
        first.get_or_insert((a, d));
    }
    first.ok_or_else(|| "no graphics card found".into())
}

pub fn adapter_name(monitor: HMONITOR) -> Res<String> {
    Ok(text(&adapter_for(monitor)?.1.Description))
}

/// Hardware encoders on the card that shows `monitor`. Media Foundation must be running.
pub fn encoder_support(monitor: HMONITOR) -> Res<EncoderSupport> {
    let (_, desc) = adapter_for(monitor)?;
    let has = |sub: GUID| -> Res<bool> {
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: sub };
        let filter = attributes(1)?;
        let luid = desc.AdapterLuid;
        let bytes: [u8; 8] = unsafe { std::mem::transmute(luid) };
        let (mut list, mut n) = (std::ptr::null_mut(), 0u32);
        unsafe {
            filter.SetBlob(&MFT_ENUM_ADAPTER_LUID, &bytes).during("choosing the graphics card")?;
            MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, None, Some(&output), &filter, &mut list, &mut n)
                .during("listing encoders")?;
            if !list.is_null() {
                for i in 0..n as usize {
                    drop((*list.add(i)).take());
                }
                CoTaskMemFree(Some(list as _));
            }
        }
        Ok(n > 0)
    };
    Ok(EncoderSupport { h264: has(MFVideoFormat_H264)?, av1: has(MFVideoFormat_AV1)? })
}

impl Gpu {
    pub fn for_monitor(monitor: HMONITOR) -> Res<Self> {
        let (adapter, desc) = adapter_for(monitor)?;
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
            )
            .during("opening the graphics card")?;
        }
        let (device, context) = (device.ok_or("no graphics device")?, context.ok_or("no graphics context")?);
        // The encoder uses the device from its own threads.
        let threads: ID3D11Multithread = context.cast().during("graphics context")?;
        let _ = unsafe { threads.SetMultithreadProtected(true) };
        Ok(Self { device, context, adapter, luid: desc.AdapterLuid, name: text(&desc.Description) })
    }

    /// Graphics memory Windows would still give this process, and what it uses, in MB.
    pub fn video_memory_mb(&self) -> Option<(u64, u64)> {
        let a: IDXGIAdapter3 = self.adapter.cast().ok()?;
        let mut i = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        unsafe { a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut i) }.ok()?;
        Some((i.Budget.saturating_sub(i.CurrentUsage) >> 20, i.CurrentUsage >> 20))
    }

    /// Set when the driver was reset or the card removed.
    pub fn lost(&self) -> Option<String> {
        unsafe { self.device.GetDeviceRemovedReason() }.err().map(|e| e.to_string())
    }
}

/// Left, top, right, bottom or left, top, width, height, in pixels.
pub type Area = (u32, u32, u32, u32);

/// Brings pixels from the graphics card into memory, and keeps the transfer texture for the next
/// time.
#[derive(Default)]
pub(crate) struct ReadBack {
    copy: Option<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)>,
    rows: Vec<u8>,
}

impl ReadBack {
    /// Calls `f` with the pixels of `area` (left, top, right, bottom), as BGRA rows without gaps.
    pub fn with<T>(&mut self, gpu: &Gpu, texture: &ID3D11Texture2D, subresource: u32, area: Area, f: impl FnOnce(&[u8]) -> T) -> Res<T> {
        self.read(&gpu.device, &gpu.context, texture, subresource, area).during("reading a picture")?;
        Ok(f(&self.rows))
    }

    pub fn read(&mut self, device: &ID3D11Device, context: &ID3D11DeviceContext, texture: &ID3D11Texture2D, subresource: u32, (l, t, r, b): Area) -> windows::core::Result<&mut Vec<u8>> {
        let (w, h) = (r - l, b - t);
        let mut from = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut from) };
        if self.copy.as_ref().is_none_or(|(_, d)| (d.Width, d.Height, d.Format) != (w, h, from.Format)) {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..from
            };
            let mut copy = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut copy))? };
            self.copy = Some((copy.expect("a texture"), desc));
        }
        let copy = &self.copy.as_ref().expect("a texture").0;
        self.rows.clear();
        self.rows.reserve((w * h * 4) as usize);
        unsafe {
            let part = D3D11_BOX { left: l, top: t, front: 0, right: r, bottom: b, back: 1 };
            context.CopySubresourceRegion(copy, 0, 0, 0, 0, texture, subresource, Some(&part));
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(copy, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            for y in 0..h as usize {
                self.rows.extend_from_slice(std::slice::from_raw_parts((map.pData as *const u8).add(y * map.RowPitch as usize), w as usize * 4));
            }
            context.Unmap(copy, 0);
        }
        Ok(&mut self.rows)
    }
}
