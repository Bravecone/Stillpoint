//! Dual-backend Windows screen capture with cold-start black-frame regression fix:
//!
//!   1. Primary: DXGI Desktop Duplication (multi-adapter, GPU-native).
//!      CRITICAL FIX (Stage 0 black-screen root cause):
//!      On a fresh `DuplicateOutput()` session, the first `AcquireNextFrame` call
//!      commonly returns `S_OK` with `LastPresentTime == 0 && AccumulatedFrames == 0`
//!      (pointer-only metadata packet) and an uninitialized all-black surface.
//!      We strictly require `LastPresentTime != 0 || AccumulatedFrames > 0` before
//!      accepting or caching any frame, loop up to the cold deadline, drain queued
//!      updates on warm sessions for freshness, and fall back to GDI BitBlt if a
//!      completely static screen produces no DWM present before the deadline.
//!   2. Fallback: GDI `BitBlt(SRCCOPY | CAPTUREBLT)` with strict error checking
//!      and deterministic RAII cleanup.

use std::mem::size_of;
use std::ptr::{copy_nonoverlapping, null_mut};
use std::time::{Duration, Instant};

use stillpoint_core::protocol::AdapterSummary;
use stillpoint_core::Rect;
use stillpoint_output::BgraImage;
use stillpoint_windows::get_virtual_screen_bounds;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIDevice3,
    IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::core::Interface;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureBackend {
    DxgiDesktopDuplication,
    GdiBitBlt,
}

impl CaptureBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            CaptureBackend::DxgiDesktopDuplication => "DXGI Desktop Duplication",
            CaptureBackend::GdiBitBlt => "GDI BitBlt (SRCCOPY|CAPTUREBLT)",
        }
    }
}

/// Returns `true` only when DXGI has actually presented desktop image pixels into
/// the acquired texture (not a pointer-only / uninitialized metadata packet).
pub fn is_valid_desktop_frame(info: &DXGI_OUTDUPL_FRAME_INFO) -> bool {
    info.LastPresentTime != 0 || info.AccumulatedFrames > 0
}

pub struct DxgiFrozenOutput {
    pub bounds: Rect,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub texture: ID3D11Texture2D,
    pub last_present_time: i64,
    pub skipped_pointer_only_packets: u32,
}

impl DxgiFrozenOutput {
    pub fn readback_crop(&self, crop_virtual: Rect) -> Result<BgraImage, String> {
        let Some(clipped) = crop_virtual.intersect(self.bounds) else {
            return Err("Crop rectangle does not intersect DXGI output".into());
        };
        let rel_x = (clipped.left - self.bounds.left) as u32;
        let rel_y = (clipped.top - self.bounds.top) as u32;
        let w = clipped.width() as u32;
        let h = clipped.height() as u32;

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };

        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe {
            self.device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .map_err(|e| format!("CreateTexture2D(staging) failed: {e}"))?;
        }
        let staging = staging.ok_or("CreateTexture2D returned None")?;

        let src_box = D3D11_BOX {
            left: rel_x,
            top: rel_y,
            front: 0,
            right: rel_x + w,
            bottom: rel_y + h,
            back: 1,
        };

        unsafe {
            self.context.CopySubresourceRegion(
                &staging,
                0,
                0,
                0,
                0,
                &self.texture,
                0,
                Some(&src_box),
            );

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map(staging) failed: {e}"))?;

            let row_bytes = (w as usize) * 4;
            let mut bgra = vec![0u8; row_bytes * (h as usize)];
            let src_base = mapped.pData as *const u8;
            let src_pitch = mapped.RowPitch as usize;

            for y in 0..(h as usize) {
                copy_nonoverlapping(
                    src_base.add(y * src_pitch),
                    bgra.as_mut_ptr().add(y * row_bytes),
                    row_bytes,
                );
            }

            self.context.Unmap(&staging, 0);
            Ok(BgraImage {
                width: w,
                height: h,
                bgra,
            })
        }
    }
}

pub struct CpuFrozenDesktop {
    pub virtual_bounds: Rect,
    pub image: BgraImage,
}

impl CpuFrozenDesktop {
    pub fn crop(&self, crop_virtual: Rect) -> Result<BgraImage, String> {
        let Some(clipped) = crop_virtual.intersect(self.virtual_bounds) else {
            return Err("Crop rectangle does not intersect virtual desktop".into());
        };
        let rel_x = (clipped.left - self.virtual_bounds.left) as usize;
        let rel_y = (clipped.top - self.virtual_bounds.top) as usize;
        let w = clipped.width() as usize;
        let h = clipped.height() as usize;
        let src_stride = (self.image.width as usize) * 4;
        let dst_stride = w * 4;
        let mut out = vec![0u8; dst_stride * h];

        for y in 0..h {
            let src_off = (rel_y + y) * src_stride + rel_x * 4;
            let dst_off = y * dst_stride;
            out[dst_off..dst_off + dst_stride]
                .copy_from_slice(&self.image.bgra[src_off..src_off + dst_stride]);
        }

        Ok(BgraImage {
            width: w as u32,
            height: h as u32,
            bgra: out,
        })
    }
}

pub enum FrozenDesktop {
    DxgiSingle(DxgiFrozenOutput),
    Cpu {
        desktop: CpuFrozenDesktop,
        backend: CaptureBackend,
    },
}

impl FrozenDesktop {
    pub fn virtual_bounds(&self) -> Rect {
        match self {
            FrozenDesktop::DxgiSingle(o) => o.bounds,
            FrozenDesktop::Cpu { desktop, .. } => desktop.virtual_bounds,
        }
    }

    pub fn backend(&self) -> CaptureBackend {
        match self {
            FrozenDesktop::DxgiSingle(_) => CaptureBackend::DxgiDesktopDuplication,
            FrozenDesktop::Cpu { backend, .. } => *backend,
        }
    }

    pub fn crop_to_bgra(&self, rect: Rect) -> Result<BgraImage, String> {
        match self {
            FrozenDesktop::DxgiSingle(o) => o.readback_crop(rect),
            FrozenDesktop::Cpu { desktop, .. } => desktop.crop(rect),
        }
    }
}

struct OutputDuplicator {
    bounds: Rect,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    /// Owned GPU copy guaranteed to contain a valid presented desktop image
    /// (`LastPresentTime != 0 || AccumulatedFrames > 0`).
    cached_texture: Option<ID3D11Texture2D>,
    last_present_time: i64,
}

pub struct DxgiCaptureEngine {
    outputs: Vec<OutputDuplicator>,
    virtual_bounds: Rect,
    adapters: Vec<AdapterSummary>,
}

impl DxgiCaptureEngine {
    pub fn initialize() -> Result<Self, String> {
        let factory: IDXGIFactory1 = unsafe {
            CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?
        };

        let mut outputs = Vec::new();
        let mut adapters = Vec::new();
        let mut adapter_idx = 0u32;

        loop {
            let adapter = match unsafe { factory.EnumAdapters1(adapter_idx) } {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(format!("EnumAdapters1 failed: {e}")),
            };
            adapter_idx += 1;

            let adesc = unsafe { adapter.GetDesc1() }.ok();
            let adapter_name = adesc
                .as_ref()
                .map(|d| {
                    String::from_utf16_lossy(&d.Description)
                        .trim_end_matches('\0')
                        .to_string()
                })
                .unwrap_or_else(|| "Unknown Adapter".into());
            let vram_mb = adesc
                .as_ref()
                .map(|d| (d.DedicatedVideoMemory as u64) / (1024 * 1024))
                .unwrap_or(0);
            let is_software = adesc
                .as_ref()
                .map(|d| (d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0)
                .unwrap_or(false);

            let mut attached_outputs = Vec::new();
            let mut out_idx = 0u32;
            loop {
                let output = match unsafe { adapter.EnumOutputs(out_idx) } {
                    Ok(o) => o,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(_) => break,
                };
                out_idx += 1;
                if let Ok(desc) = unsafe { output.GetDesc() } {
                    if desc.AttachedToDesktop.as_bool() {
                        attached_outputs.push((output, desc.DesktopCoordinates));
                    }
                }
            }

            adapters.push(AdapterSummary {
                name: adapter_name,
                dedicated_vram_mb: vram_mb,
                attached_outputs: attached_outputs.len(),
                is_software,
            });

            if attached_outputs.is_empty() {
                continue;
            }

            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            unsafe {
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;
            }
            let device = device.ok_or("D3D11CreateDevice returned None device")?;
            let context = context.ok_or("D3D11CreateDevice returned None context")?;

            for (output, coords) in attached_outputs {
                let output1: IDXGIOutput1 = output
                    .cast()
                    .map_err(|e| format!("IDXGIOutput1 cast failed: {e}"))?;
                let duplication = unsafe {
                    output1
                        .DuplicateOutput(&device)
                        .map_err(|e| format!("DuplicateOutput failed: {e}"))?
                };
                outputs.push(OutputDuplicator {
                    bounds: rect_from_win32(coords),
                    device: device.clone(),
                    context: context.clone(),
                    duplication,
                    cached_texture: None,
                    last_present_time: 0,
                });
            }
        }

        if outputs.is_empty() {
            return Err("No attached DXGI outputs found".into());
        }

        let mut vb = outputs[0].bounds;
        for o in &outputs[1..] {
            vb.left = vb.left.min(o.bounds.left);
            vb.top = vb.top.min(o.bounds.top);
            vb.right = vb.right.max(o.bounds.right);
            vb.bottom = vb.bottom.max(o.bounds.bottom);
        }

        Ok(Self {
            outputs,
            virtual_bounds: vb,
            adapters,
        })
    }

    pub fn adapters(&self) -> &[AdapterSummary] {
        &self.adapters
    }

    pub fn output_count(&self) -> usize {
        self.outputs.len()
    }

    pub fn trim_gpu_memory(&self) {
        for out in &self.outputs {
            unsafe {
                out.context.ClearState();
                out.context.Flush();
                if let Ok(dxgi3) = out.device.cast::<IDXGIDevice3>() {
                    dxgi3.Trim();
                }
            }
        }
    }

    /// Acquires a guaranteed-presented frozen desktop snapshot.
    ///
    /// - Cold (`cached_texture.is_none()`): loops until `cold_timeout_ms` skipping
    ///   pointer-only metadata packets (`LastPresentTime == 0 && AccumulatedFrames == 0`)
    ///   so uninitialized black frames are NEVER returned.
    /// - Warm (`cached_texture.is_some()`): drains queued immediate updates (`0 ms`
    ///   timeout) to guarantee frame freshness without overwriting the cache with
    ///   pointer-only packets.
    pub fn capture_frozen(&mut self, cold_timeout_ms: u32) -> Result<FrozenDesktop, String> {
        if self.outputs.len() == 1 {
            let out = &mut self.outputs[0];
            let (tex, lpt, skipped) = acquire_fresh_frame(out, cold_timeout_ms)?;
            return Ok(FrozenDesktop::DxgiSingle(DxgiFrozenOutput {
                bounds: out.bounds,
                device: out.device.clone(),
                context: out.context.clone(),
                texture: tex,
                last_present_time: lpt,
                skipped_pointer_only_packets: skipped,
            }));
        }

        let vb = self.virtual_bounds;
        let vw = vb.width() as usize;
        let vh = vb.height() as usize;
        let mut full = vec![0u8; vw * vh * 4];

        for out in &mut self.outputs {
            let (tex, lpt, skipped) = acquire_fresh_frame(out, cold_timeout_ms)?;
            let frozen = DxgiFrozenOutput {
                bounds: out.bounds,
                device: out.device.clone(),
                context: out.context.clone(),
                texture: tex,
                last_present_time: lpt,
                skipped_pointer_only_packets: skipped,
            };
            let img = frozen.readback_crop(out.bounds)?;
            let ox = (out.bounds.left - vb.left) as usize;
            let oy = (out.bounds.top - vb.top) as usize;
            let rw = img.width as usize;
            for y in 0..(img.height as usize) {
                let dst_off = ((oy + y) * vw + ox) * 4;
                let src_off = y * rw * 4;
                full[dst_off..dst_off + rw * 4]
                    .copy_from_slice(&img.bgra[src_off..src_off + rw * 4]);
            }
        }

        Ok(FrozenDesktop::Cpu {
            desktop: CpuFrozenDesktop {
                virtual_bounds: vb,
                image: BgraImage {
                    width: vb.width() as u32,
                    height: vb.height() as u32,
                    bgra: full,
                },
            },
            backend: CaptureBackend::DxgiDesktopDuplication,
        })
    }
}

fn acquire_fresh_frame(
    out: &mut OutputDuplicator,
    cold_timeout_ms: u32,
) -> Result<(ID3D11Texture2D, i64, u32), String> {
    let mut skipped_pointer_only = 0u32;

    if out.cached_texture.is_none() {
        // Cold start: wait until we receive an actual desktop image presentation
        // (`LastPresentTime != 0 || AccumulatedFrames > 0`).
        let deadline = Instant::now() + Duration::from_millis(cold_timeout_ms as u64);
        loop {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32;
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;

            match unsafe {
                out.duplication
                    .AcquireNextFrame(remaining, &mut info, &mut resource)
            } {
                Ok(()) => {
                    if !is_valid_desktop_frame(&info) {
                        // Pointer-only / uninitialized first packet: release immediately and wait
                        // for the actual desktop frame so we NEVER display an all-black overlay!
                        skipped_pointer_only += 1;
                        unsafe {
                            let _ = out.duplication.ReleaseFrame();
                        }
                        if Instant::now() >= deadline {
                            return Err(
                                "DXGI cold start saw only pointer metadata before timeout (falling back to GDI)"
                                    .into(),
                            );
                        }
                        continue;
                    }

                    let res = resource.ok_or("AcquireNextFrame returned None resource")?;
                    let src_tex: ID3D11Texture2D = res
                        .cast()
                        .map_err(|e| format!("Cast IDXGIResource to ID3D11Texture2D failed: {e}"))?;
                    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                    unsafe { src_tex.GetDesc(&mut src_desc) };
                    let copy_tex =
                        ensure_owned_copy_texture(&out.device, &mut out.cached_texture, &src_desc)?;
                    unsafe {
                        out.context.CopyResource(&copy_tex, &src_tex);
                        let _ = out.duplication.ReleaseFrame();
                    }
                    out.last_present_time = info.LastPresentTime;
                    return Ok((copy_tex, out.last_present_time, skipped_pointer_only));
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    return Err(
                        "DXGI_ERROR_WAIT_TIMEOUT on cold initial frame (static desktop; falling back to GDI)"
                            .into(),
                    );
                }
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    out.cached_texture = None;
                    return Err("DXGI_ERROR_ACCESS_LOST".into());
                }
                Err(e) => return Err(format!("AcquireNextFrame failed: {e}")),
            }
        }
    }

    // Warm session: drain up to 8 immediate packets (`0 ms` timeout) so we always
    // present the freshest desktop image while ignoring pointer-only packets.
    for _ in 0..8 {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        match unsafe { out.duplication.AcquireNextFrame(0, &mut info, &mut resource) } {
            Ok(()) => {
                if is_valid_desktop_frame(&info) {
                    if let Some(res) = resource {
                        if let Ok(src_tex) = res.cast::<ID3D11Texture2D>() {
                            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                            unsafe { src_tex.GetDesc(&mut src_desc) };
                            if let Ok(copy_tex) = ensure_owned_copy_texture(
                                &out.device,
                                &mut out.cached_texture,
                                &src_desc,
                            ) {
                                unsafe {
                                    out.context.CopyResource(&copy_tex, &src_tex);
                                }
                                out.last_present_time = info.LastPresentTime;
                            }
                        }
                    }
                } else {
                    skipped_pointer_only += 1;
                }
                unsafe {
                    let _ = out.duplication.ReleaseFrame();
                }
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => break,
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                out.cached_texture = None;
                return Err("DXGI_ERROR_ACCESS_LOST".into());
            }
            Err(e) => return Err(format!("AcquireNextFrame(warm) failed: {e}")),
        }
    }

    let cached = out
        .cached_texture
        .clone()
        .ok_or("Warm DXGI cache unexpectedly empty")?;
    Ok((cached, out.last_present_time, skipped_pointer_only))
}

fn ensure_owned_copy_texture(
    device: &ID3D11Device,
    slot: &mut Option<ID3D11Texture2D>,
    src_desc: &D3D11_TEXTURE2D_DESC,
) -> Result<ID3D11Texture2D, String> {
    if let Some(existing) = slot {
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe { existing.GetDesc(&mut d) };
        if d.Width == src_desc.Width
            && d.Height == src_desc.Height
            && d.Format == src_desc.Format
        {
            return Ok(existing.clone());
        }
    }

    let desc = D3D11_TEXTURE2D_DESC {
        Width: src_desc.Width,
        Height: src_desc.Height,
        MipLevels: 1,
        ArraySize: 1,
        Format: src_desc.Format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };

    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| format!("CreateTexture2D(copy) failed: {e}"))?;
    }
    let tex = tex.ok_or("CreateTexture2D returned None")?;
    *slot = Some(tex.clone());
    Ok(tex)
}

fn rect_from_win32(r: RECT) -> Rect {
    Rect::new(r.left, r.top, r.right, r.bottom)
}

pub fn capture_desktop_gdi() -> Result<FrozenDesktop, String> {
    let vb = get_virtual_screen_bounds();
    if vb.is_empty() {
        return Err("Virtual screen bounds are empty".into());
    }
    let w = vb.width();
    let h = vb.height();

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err("GetDC(NULL) failed".into());
        }

        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            ReleaseDC(None, screen_dc);
            return Err("CreateCompatibleDC failed".into());
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: (w as u32) * (h as u32) * 4,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut std::ffi::c_void = null_mut();
        let hbm = match CreateDIBSection(
            Some(mem_dc),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        ) {
            Ok(b) => b,
            Err(e) => {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return Err(format!("CreateDIBSection failed: {e}"));
            }
        };

        let old_obj = SelectObject(mem_dc, hbm.into());
        let blt_res = BitBlt(
            mem_dc,
            0,
            0,
            w,
            h,
            Some(screen_dc),
            vb.left,
            vb.top,
            SRCCOPY | CAPTUREBLT,
        );

        let result = if blt_res.is_ok() && !bits_ptr.is_null() {
            let byte_len = (w as usize) * (h as usize) * 4;
            let mut bgra = vec![0u8; byte_len];
            copy_nonoverlapping(bits_ptr as *const u8, bgra.as_mut_ptr(), byte_len);
            Ok(FrozenDesktop::Cpu {
                desktop: CpuFrozenDesktop {
                    virtual_bounds: vb,
                    image: BgraImage {
                        width: w as u32,
                        height: h as u32,
                        bgra,
                    },
                },
                backend: CaptureBackend::GdiBitBlt,
            })
        } else {
            Err(format!("BitBlt failed: {blt_res:?}"))
        };

        let _ = SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbm.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        result
    }
}

/// Captures the frozen desktop via DXGI Desktop Duplication, recreating the DXGI
/// session once on `DXGI_ERROR_ACCESS_LOST`, and falling back cleanly to GDI
/// `BitBlt(SRCCOPY | CAPTUREBLT)` if DXGI cannot produce a valid presented frame
/// within `cold_timeout_ms`.
pub fn capture_frozen_with_fallback(
    dxgi: &mut Option<DxgiCaptureEngine>,
    cold_timeout_ms: u32,
) -> Result<FrozenDesktop, String> {
    if std::env::var_os(stillpoint_core::SYNTHETIC_DESKTOP_TEST_ENV).is_some() {
        return Ok(synthetic_desktop());
    }
    if dxgi.is_none() {
        if let Ok(engine) = DxgiCaptureEngine::initialize() {
            *dxgi = Some(engine);
        }
    }

    if let Some(engine) = dxgi.as_mut() {
        match engine.capture_frozen(cold_timeout_ms) {
            Ok(frozen) => return Ok(frozen),
            Err(err) if err.contains("DXGI_ERROR_ACCESS_LOST") => {
                // Mode switch / secure desktop: drop stale session and try recreating once
                *dxgi = DxgiCaptureEngine::initialize().ok();
                if let Some(recreated) = dxgi.as_mut() {
                    if let Ok(frozen) = recreated.capture_frozen(cold_timeout_ms) {
                        return Ok(frozen);
                    }
                }
            }
            Err(_) => {}
        }
    }

    capture_desktop_gdi()
}

/// A colour gradient with the size of the real desktop.
fn synthetic_desktop() -> FrozenDesktop {
    let vb = get_virtual_screen_bounds();
    let (w, h) = (vb.width().max(1), vb.height().max(1));
    let bgra = (0..h).flat_map(|y| (0..w).flat_map(move |x| [(x * 255 / w) as u8, (y * 255 / h) as u8, 120, 255])).collect();
    FrozenDesktop::Cpu {
        desktop: CpuFrozenDesktop { virtual_bounds: vb, image: BgraImage { width: w as u32, height: h as u32, bgra } },
        backend: CaptureBackend::GdiBitBlt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_pointer_only_metadata_packets_as_invalid_desktop_frames() {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        info.LastPresentTime = 0;
        info.LastMouseUpdateTime = 1915211447240;
        info.AccumulatedFrames = 0;
        assert!(
            !is_valid_desktop_frame(&info),
            "Pointer-only packet (LPT=0, Acc=0) MUST be rejected to prevent black overlay"
        );

        info.LastPresentTime = 1915211480138;
        info.AccumulatedFrames = 1;
        assert!(is_valid_desktop_frame(&info));
    }

    /// Live regression test for the Stage 0 cold-start black-screen bug:
    /// Runs 6 completely cold DXGI initializations and asserts that EVERY captured
    /// desktop frame (whether DXGI or GDI fallback) has non-zero presented pixels.
    #[test]
    fn cold_start_never_produces_black_uninitialized_frame() {
        stillpoint_windows::enable_per_monitor_v2_dpi();
        let vb = get_virtual_screen_bounds();
        let center_patch = Rect::from_xywh(
            vb.left + vb.width() / 4,
            vb.top + vb.height() / 4,
            (vb.width() / 2).min(512),
            (vb.height() / 2).min(512),
        );

        for trial in 0..6 {
            let mut engine: Option<DxgiCaptureEngine> = None;
            let frozen = capture_frozen_with_fallback(&mut engine, 200)
                .expect("capture_frozen_with_fallback should succeed");
            let sample = frozen.crop_to_bgra(center_patch).unwrap();
            let ratio = sample.sample_nonblack_ratio();
            assert!(
                ratio > 0.01,
                "Cold capture trial {trial} via {:?} returned a near-black/uninitialized frame (nonblack_ratio={ratio:.4})",
                frozen.backend()
            );
        }
    }
}
