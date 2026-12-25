//! The synthetic screen: an off-screen window that never takes focus, drawn entirely by a
//! shader. It looks like scrolling text and moving panels, and carries a machine-readable
//! time stamp so that a recording can be checked frame by frame.

use crate::{Res, d3d, opt};
use std::io::Write;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCSTR, s, w};

// Barcode: 40 cells of 16 x 16 px from (16, 8): white, black, 32 data bits (high bit first),
// then 6 bits holding the number of set bits. Eight colour patches follow at y = 40.
const SHADER: &str = r#"
cbuffer C : register(b0) { uint2 size; uint stamp; uint mode; float t; float3 pad; };
float4 vs(uint id : SV_VertexID) : SV_Position {
  return float4(id == 1 ? 3 : -1, id == 2 ? -3 : 1, 0, 1);
}
uint h(uint3 v) { v = v * 1664525u + 1013904223u; v.x += v.y * v.z; v.y += v.z * v.x; v.z += v.x * v.y;
  v ^= v >> 16; v.x += v.y * v.z; return v.x ^ v.y; }
// Text-like marks: a 5 x 7 random glyph in a 7 x 12 cell, two pixels per dot.
float3 text(int2 p, float3 bg, uint seed, bool colour) {
  int2 q = p / 2; int2 cell = int2(floor(q / float2(7, 12))); int2 g = q - cell * int2(7, 12);
  uint line_len = 20 + h(uint3(cell.y, seed, 7)) % 70, word = h(uint3(cell.x / 6, cell.y, seed));
  if (g.x >= 5 || g.y >= 7 || cell.x < 0 || cell.x > (int)line_len || (cell.x % 6 == 5 && word % 3)) return bg;
  uint bits = h(uint3(cell, seed));
  if (!((bits >> ((g.y * 5 + g.x) % 31)) & 1)) return bg;
  if (!colour) return float3(0.12, 0.14, 0.18);
  uint k = word % 5;
  return k == 0 ? float3(0.95, 0.45, 0.45) : k == 1 ? float3(0.22, 0.74, 0.97) : k == 2 ? float3(0.55, 0.85, 0.45) : float3(0.86, 0.89, 0.93);
}
float4 ps(float4 sp : SV_Position) : SV_Target {
  int2 p = int2(sp.xy);
  if (p.y >= 8 && p.y < 24 && p.x >= 16 && p.x < 16 + 40 * 16) {
    int c = (p.x - 16) / 16; uint b;
    if (c < 2) b = c == 0; else if (c < 34) b = (stamp >> (33 - c)) & 1; else b = (countbits(stamp) >> (39 - c)) & 1;
    return float4(b.xxx, 1);
  }
  if (p.y >= 40 && p.y < 72 && p.x >= 16 && p.x < 16 + 8 * 64) {
    static const float3 k[8] = { {1,0,0}, {0,1,0}, {0,0,1}, {1,1,0}, {0.22,0.741,0.973}, {0.5,0.5,0.5}, {1,1,1}, {0,0,0} };
    return float4(k[(p.x - 16) / 64], 1);
  }
  if (p.y < 88) return float4(0.07, 0.086, 0.12, 1);
  float2 uv = float2(p) / size;
  if (mode == 2) { // worst case: every pixel changes in every frame
    float n = (h(uint3(p / 2, (uint)(t * 60))) & 255) / 255.0;
    return float4(0.5 + 0.5 * cos(t * 3 + uv.xyx * 9 + float3(0, 2, 4)) * (0.6 + 0.4 * n), 1);
  }
  float tt = mode == 1 ? 0 : t;
  if (uv.x < 0.55) return float4(text(p + int2(-40, (int)(tt * 240) - 100), float3(0.96, 0.97, 0.98), 11, false), 1);
  if (uv.y < 0.5) return float4(text(p - int2(size.x * 0.55 + 30, 110), float3(0.05, 0.065, 0.09), 23, true), 1);
  float2 c = float2(0.775 + 0.15 * sin(tt * 1.7), 0.75 + 0.15 * cos(tt * 2.3));
  float2 d = abs(uv - c);
  if (d.x < 0.05 && d.y < 0.07) return float4(0.055, 0.52, 0.78, 1);
  return float4(lerp(float3(0.10, 0.13, 0.2), float3(0.25, 0.32, 0.45), frac(uv.x * 2 + tt * 0.1)), 1);
}
"#;

#[repr(C)]
struct Constants {
    size: [u32; 2],
    stamp: u32,
    mode: u32,
    t: f32,
    pad: [f32; 3],
}

pub struct Painter {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
}

fn compile(entry: PCSTR, target: PCSTR) -> Res<ID3DBlob> {
    let (mut code, mut err) = (None, None);
    let r = unsafe {
        D3DCompile(SHADER.as_ptr() as _, SHADER.len(), None, None, None, entry, target, 0, 0, &mut code, Some(&mut err))
    };
    if r.is_err() {
        let text = err.map(|e| unsafe {
            String::from_utf8_lossy(std::slice::from_raw_parts(e.GetBufferPointer() as *const u8, e.GetBufferSize())).into_owned()
        });
        return Err(format!("shader: {}", text.unwrap_or_default()).into());
    }
    Ok(code.ok_or("no shader code")?)
}

impl Painter {
    pub fn new(device: &ID3D11Device) -> Res<Self> {
        let (v, p) = (compile(s!("vs"), s!("vs_5_0"))?, compile(s!("ps"), s!("ps_5_0"))?);
        let bytes = |b: &ID3DBlob| unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) };
        let (mut vs, mut ps, mut cb) = (None, None, None);
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: 32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        unsafe {
            device.CreateVertexShader(bytes(&v), None, Some(&mut vs))?;
            device.CreatePixelShader(bytes(&p), None, Some(&mut ps))?;
            device.CreateBuffer(&desc, None, Some(&mut cb))?;
        }
        Ok(Self { vs: vs.unwrap(), ps: ps.unwrap(), cb: cb.unwrap() })
    }

    pub fn draw(&self, ctx: &ID3D11DeviceContext, rtv: &ID3D11RenderTargetView, w: u32, h: u32, stamp: u32, t: f32, mode: u32) {
        let c = Constants { size: [w, h], stamp, mode, t, pad: [0.0; 3] };
        let vp = D3D11_VIEWPORT { Width: w as f32, Height: h as f32, MaxDepth: 1.0, ..Default::default() };
        unsafe {
            ctx.UpdateSubresource(&self.cb, 0, None, &c as *const _ as _, 0, 0);
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.RSSetViewports(Some(&[vp]));
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(&self.ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            ctx.Draw(3, 0);
        }
    }
}

pub fn mode_id(name: &str) -> u32 {
    match name {
        "static" => 1,
        "noise" => 2,
        _ => 0,
    }
}

/// Stamp in 0.1 ms; wraps after five days.
pub fn stamp_of(t100ns: i64) -> u32 {
    (t100ns / 1000) as u32
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(h, m, wp, lp) },
    }
}

/// Child process: shows the window until `--secs` have passed or the parent closes stdin.
pub fn run(args: &[String]) -> Res<()> {
    let (w, h): (u32, u32) = (opt(args, "--w", 1920), opt(args, "--h", 1080));
    let mode = mode_id(&opt(args, "--mode", "motion".to_string()));
    let secs: f64 = opt(args, "--secs", 10.0);
    let gpu = d3d::create("")?;
    let hwnd = unsafe {
        let hinst = GetModuleHandleW(None)?;
        let class = w!("RecProbeSyntheticScene");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() });
        // To the right of every monitor: composed by Windows, but never visible to the user.
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN) + 200;
        let hwnd = CreateWindowExW(
            // No activation also keeps it out of the taskbar and Alt+Tab.
            WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            class, w!("Recording probe (synthetic)"), WS_POPUP,
            x, 0, w as i32, h as i32, None, None, Some(hinst.into()), None,
        )?;
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        hwnd
    };
    let factory: IDXGIFactory2 = unsafe { gpu.adapter.GetParent()? };
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: w,
        Height: h,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        ..Default::default()
    };
    let chain = unsafe { factory.CreateSwapChainForHwnd(&gpu.device, hwnd, &desc, None, None)? };
    let painter = Painter::new(&gpu.device)?;
    let back: ID3D11Texture2D = unsafe { chain.GetBuffer(0)? };
    let mut rtv = None;
    unsafe { gpu.device.CreateRenderTargetView(&back, None, Some(&mut rtv))? };
    let rtv = rtv.ok_or("no render target")?;

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = stop.clone();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        seen.store(true, std::sync::atomic::Ordering::SeqCst);
    });

    // For `delivery`: when each picture was drawn and handed to Windows, and ways to draw rarely.
    let log: String = opt(args, "--log", String::new());
    let every: i64 = opt::<i64>(args, "--every-ms", 0) * 10_000;
    let burst: i64 = opt::<i64>(args, "--burst-ms", 0) * 10_000;
    let mut drawn: Vec<(i64, i64)> = Vec::new();
    let start = d3d::now_100ns();
    let mut frames = 0u64;
    loop {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&msg) };
        }
        let now = d3d::now_100ns();
        let t = (now - start) as f64 / 1e7;
        if t > secs || stop.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        let rests = burst > 0 && ((now - start) / burst) % 2 == 1;
        let early = every > 0 && drawn.last().is_some_and(|d| now - d.0 < every);
        if rests || early {
            std::thread::sleep(std::time::Duration::from_millis(1));
            continue;
        }
        painter.draw(&gpu.context, &rtv, w, h, stamp_of(now), t as f32, mode);
        unsafe { chain.Present(1, DXGI_PRESENT(0)).ok()? };
        if frames == 0 {
            println!("{}", hwnd.0 as isize);
        }
        frames += 1;
        if !log.is_empty() || every > 0 {
            drawn.push((now, d3d::now_100ns()));
        }
        if mode == 1 {
            // A still screen: only the stamp changes, once a second, like a clock.
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                if stop.load(std::sync::atomic::Ordering::SeqCst) { break; }
            }
        }
    }
    let spent = (d3d::now_100ns() - start) as f64 / 1e7;
    if !log.is_empty() {
        std::fs::write(&log, serde_json::to_string(&drawn)?)?;
    }
    // The parent may already be gone.
    let _ = writeln!(std::io::stdout(), "{:.1}", frames as f64 / spent);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}

/// Writes one frame as raw BGRA: the reference for picture-quality measurements.
pub fn dump(args: &[String]) -> Res<()> {
    let (w, h): (u32, u32) = (opt(args, "--w", 1920), opt(args, "--h", 1080));
    let mode = mode_id(&opt(args, "--mode", "motion".to_string()));
    let (n, fps): (u32, u32) = (opt(args, "--frame", 0), opt(args, "--fps", 60));
    let gpu = d3d::create("")?;
    let painter = Painter::new(&gpu.device)?;
    let mut desc = D3D11_TEXTURE2D_DESC {
        Width: w, Height: h, MipLevels: 1, ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let (mut tex, mut staging, mut rtv) = (None, None, None);
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    unsafe {
        gpu.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
        desc.BindFlags = 0;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        gpu.device.CreateTexture2D(&desc, None, Some(&mut staging))?;
        let (tex, staging) = (tex.unwrap(), staging.unwrap());
        gpu.device.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
        painter.draw(&gpu.context, &rtv.unwrap(), w, h, n, (n as i64 * (10_000_000 / fps as i64)) as f32 / 1e7, mode);
        gpu.context.CopyResource(&staging, &tex);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        gpu.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        for y in 0..h {
            let row = (m.pData as *const u8).add((y * m.RowPitch) as usize);
            out.extend_from_slice(std::slice::from_raw_parts(row, (w * 4) as usize));
        }
        gpu.context.Unmap(&staging, 0);
    }
    std::fs::write(opt(args, "--out", "frame.bgra".to_string()), out)?;
    Ok(())
}
