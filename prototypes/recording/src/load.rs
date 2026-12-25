//! An AI-inference-like load on the NVIDIA GPU through CUDA (part of the display driver):
//! steps of short kernels that stream through several gigabytes of memory, like a language
//! model reading its weights once per token. It reports steps per second and their jitter.

use crate::{Res, d3d, opt};
use serde_json::json;
use std::ffi::{CString, c_char, c_void};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{PCSTR, w};

const PTX: &str = r#"
.version 7.0
.target sm_60
.address_size 64
.visible .entry burn(.param .u64 p_buf, .param .u32 p_mask, .param .u32 p_iters, .param .u32 p_offset, .param .u32 p_stride) {
  .reg .pred %p<2>;
  .reg .f32 %f<4>;
  .reg .b32 %r<12>;
  .reg .b64 %rd<6>;
  ld.param.u64 %rd1, [p_buf];
  ld.param.u32 %r1, [p_mask];
  ld.param.u32 %r2, [p_iters];
  ld.param.u32 %r3, [p_offset];
  ld.param.u32 %r4, [p_stride];
  cvta.to.global.u64 %rd2, %rd1;
  mov.u32 %r5, %ctaid.x;
  mov.u32 %r6, %ntid.x;
  mov.u32 %r7, %tid.x;
  mad.lo.s32 %r8, %r5, %r6, %r7;
  add.s32 %r8, %r8, %r3;
  mov.f32 %f1, 0f3F800000;
  mov.f32 %f2, 0f3F7FFF00;
again:
  and.b32 %r9, %r8, %r1;
  mul.wide.u32 %rd3, %r9, 4;
  add.s64 %rd4, %rd2, %rd3;
  ld.global.f32 %f3, [%rd4];
  fma.rn.f32 %f1, %f1, %f2, %f3;
  add.s32 %r8, %r8, %r4;
  sub.s32 %r2, %r2, 1;
  setp.gt.s32 %p1, %r2, 0;
  @%p1 bra again;
  st.global.f32 [%rd4], %f1;
  ret;
}
"#;

macro_rules! cuda {
    ($lib:expr, $name:literal, fn($($t:ty),*)) => {{
        let name = concat!($name, "\0");
        let f = unsafe { GetProcAddress($lib, PCSTR(name.as_ptr())) }.ok_or(concat!("missing ", $name))?;
        unsafe { std::mem::transmute::<_, unsafe extern "system" fn($($t),*) -> i32>(f) }
    }};
}

fn ok(what: &str, code: i32) -> Res<()> {
    if code == 0 { Ok(()) } else { Err(format!("{what}: CUDA error {code}").into()) }
}

pub fn run(args: &[String]) -> Res<()> {
    let secs: f64 = opt(args, "--secs", 8.0);
    let gb: u64 = opt(args, "--gb", 4);
    let kernels: u32 = opt(args, "--kernels", 32);
    let lib = unsafe { LoadLibraryW(w!("nvcuda.dll"))? };
    let init = cuda!(lib, "cuInit", fn(u32));
    let device_get = cuda!(lib, "cuDeviceGet", fn(*mut i32, i32));
    let ctx_create = cuda!(lib, "cuCtxCreate_v2", fn(*mut *mut c_void, u32, i32));
    let module_load = cuda!(lib, "cuModuleLoadData", fn(*mut *mut c_void, *const c_char));
    let get_fn = cuda!(lib, "cuModuleGetFunction", fn(*mut *mut c_void, *mut c_void, *const c_char));
    let mem_alloc = cuda!(lib, "cuMemAlloc_v2", fn(*mut u64, usize));
    let memset = cuda!(lib, "cuMemsetD32_v2", fn(u64, u32, usize));
    let launch = cuda!(lib, "cuLaunchKernel", fn(*mut c_void, u32, u32, u32, u32, u32, u32, u32, *mut c_void, *mut *mut c_void, *mut *mut c_void));
    let sync = cuda!(lib, "cuCtxSynchronize", fn());

    let words = (gb * 1024 * 1024 * 1024 / 4).next_power_of_two();
    let (mut dev, mut ctx, mut module, mut func, mut buf) = (0i32, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0u64);
    let ptx = CString::new(PTX)?;
    unsafe {
        ok("init", init(0))?;
        ok("device", device_get(&mut dev, 0))?;
        // 4 = CU_CTX_SCHED_BLOCKING_SYNC: wait without using a CPU core.
        ok("context", ctx_create(&mut ctx, 4, dev))?;
        ok("module", module_load(&mut module, ptx.as_ptr()))?;
        ok("function", get_fn(&mut func, module, c"burn".as_ptr()))?;
        ok("memory", mem_alloc(&mut buf, (words * 4) as usize))?;
        ok("fill", memset(buf, 0x3A83_126F, words as usize))?;
        ok("sync", sync())?;
    }
    let (block, grid) = (256u32, 4096u32);
    let threads = block * grid;
    let per_kernel = (words / kernels as u64) as u32;
    let mut mask = (words - 1) as u32;
    let mut iters = per_kernel / threads;
    let mut stride = threads;
    println!("ready");
    let mut step_ms = Vec::new();
    let start = d3d::now_100ns();
    while ((d3d::now_100ns() - start) as f64) < secs * 1e7 {
        let t = d3d::now_100ns();
        for k in 0..kernels {
            let mut offset = k * per_kernel;
            let mut params: [*mut c_void; 5] = [
                &mut buf as *mut _ as _, &mut mask as *mut _ as _, &mut iters as *mut _ as _,
                &mut offset as *mut _ as _, &mut stride as *mut _ as _,
            ];
            unsafe { ok("launch", launch(func, grid, 1, 1, block, 1, 1, 0, std::ptr::null_mut(), params.as_mut_ptr(), std::ptr::null_mut()))? };
        }
        unsafe { ok("sync", sync())? };
        step_ms.push((d3d::now_100ns() - t) as f64 / 1e4);
    }
    let wall = (d3d::now_100ns() - start) as f64 / 1e7;
    let n = step_ms.len() as f64;
    println!("{}", json!({ "ok": true, "steps_per_s": n / wall, "gb_per_s": n * (words * 4) as f64 / wall / 1e9,
        "step_ms_p50": d3d::percentile(&mut step_ms, 0.5), "step_ms_p99": d3d::percentile(&mut step_ms, 0.99), "memory_gb": gb }));
    Ok(())
}
