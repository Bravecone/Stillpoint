//! What this computer offers: adapters, encoders, and capture features.

use crate::encode::{attributes, codec_guid, friendly_name};
use crate::{Res, d3d};
use serde_json::json;
use windows::Graphics::Capture::{GraphicsCaptureAccess, GraphicsCaptureAccessKind, GraphicsCaptureSession};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

fn encoders(codec: &str, flags: MFT_ENUM_FLAG, luid: Option<[u8; 8]>) -> Vec<String> {
    let out_type = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: codec_guid(codec) };
    let (mut list, mut n) = (std::ptr::null_mut(), 0u32);
    let mut names = Vec::new();
    unsafe {
        let attrs = attributes(1).ok();
        if let (Some(a), Some(l)) = (&attrs, luid) {
            let _ = a.SetBlob(&MFT_ENUM_ADAPTER_LUID, &l);
        }
        let found = match luid {
            Some(_) => MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, None, Some(&out_type), attrs.as_ref(), &mut list, &mut n),
            None => MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, None, Some(&out_type), &mut list, &mut n),
        };
        if found.is_ok() && !list.is_null() {
            for a in std::slice::from_raw_parts_mut(list, n as usize) {
                if let Some(a) = a.take() {
                    names.push(friendly_name(&a).unwrap_or_default());
                }
            }
            CoTaskMemFree(Some(list as _));
        }
    }
    names
}

pub fn run() -> Res<()> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
    let mut adapters = Vec::new();
    for (a, d, name) in d3d::adapters()? {
        let mut outputs = 0;
        while unsafe { a.EnumOutputs(outputs) }.is_ok() { outputs += 1; }
        let mut luid = [0u8; 8];
        luid[..4].copy_from_slice(&d.AdapterLuid.LowPart.to_le_bytes());
        luid[4..].copy_from_slice(&d.AdapterLuid.HighPart.to_le_bytes());
        let hw = |c: &str| encoders(c, MFT_ENUM_FLAG_HARDWARE, Some(luid));
        adapters.push(json!({ "name": name, "displays": outputs, "vram_mb": d.DedicatedVideoMemory / 1048576,
            "h264": hw("h264"), "hevc": hw("hevc"), "av1": hw("av1") }));
    }
    let sw = |c: &str| encoders(c, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT, None);
    let borderless = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
        .and_then(|op| op.join()).map(|s| s.0);
    println!("{}", serde_json::to_string_pretty(&json!({
        "adapters": adapters,
        "software": { "h264": sw("h264"), "hevc": sw("hevc"), "av1": sw("av1") },
        "wgc_supported": GraphicsCaptureSession::IsSupported().unwrap_or(false),
        "borderless_access": match borderless { Ok(4) => "allowed".into(), Ok(v) => format!("status {v}"), Err(e) => e.to_string() },
    }))?);
    Ok(())
}
