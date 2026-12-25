//! Single source of truth for Stillpoint's build identity across:
//! - Windows PE `VS_VERSION_INFO` resources (`stillpoint.exe` & `stillpoint-settings.exe`)
//! - `--version` CLI output
//! - Tray icon tooltip
//! - Settings `Privacy & About` page
//! - `runtime_status.json`
//!
//! Because `stillpoint-core` sets `links = "stillpoint_build"`, Cargo forwards every
//! `cargo:KEY=VALUE` line emitted below as `DEP_STILLPOINT_BUILD_<KEY>` to both binary
//! crates' `build.rs` scripts, guaranteeing bit-for-bit identical version metadata.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fnv1a64_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

fn collect_source_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if matches!(name, "target" | ".git" | "dist")
            {
                continue;
            }
            collect_source_files(&path, out);
        } else if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
            if matches!(ext, "rs" | "slint" | "toml") {
                out.push(path);
            }
        }
    }
}

fn compute_workspace_fingerprint(ws_root: &Path) -> (String, u64) {
    let mut files = Vec::new();
    // Cargo.lock too: the same source with other dependencies is a different build.
    for name in ["Cargo.toml", "Cargo.lock"] {
        let path = ws_root.join(name);
        if path.exists() {
            files.push(path);
        }
    }
    let crates_dir = ws_root.join("crates");
    if crates_dir.exists() {
        collect_source_files(&crates_dir, &mut files);
    }
    files.sort();

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
        if let Ok(rel) = file.strip_prefix(ws_root) {
            let norm = rel.to_string_lossy().replace('\\', "/");
            hash = fnv1a64_update(hash, norm.as_bytes());
            hash = fnv1a64_update(hash, &[0]);
        }
        if let Ok(bytes) = fs::read(file) {
            hash = fnv1a64_update(hash, &bytes);
            hash = fnv1a64_update(hash, &[0xFF]);
        }
    }

    let short_hex = format!("{:08x}", (hash as u32) ^ ((hash >> 32) as u32));
    (short_hex, hash)
}

fn run_git(ws_root: &Path, args: &[&str]) -> Option<String> {
    let candidates = [
        "git",
        r"C:\Program Files\Git\cmd\git.exe",
        r"C:\Program Files\Git\bin\git.exe",
    ];
    for bin in candidates {
        if let Ok(out) = Command::new(bin).args(args).current_dir(ws_root).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Some(s);
            }
        }
    }
    None
}

/// `build-number-base.txt` holds the number of commits before this repository's first one. An
/// update is refused if its number is lower than the installed one, so numbers must keep rising.
/// Without the file, only the commits count.
fn build_number_base(ws_root: &Path) -> u64 {
    let file = ws_root.join("build-number-base.txt");
    if !file.exists() {
        return 0;
    }
    println!("cargo:rerun-if-changed={}", file.display());
    let text = fs::read_to_string(&file).expect("build-number-base.txt cannot be read");
    text.trim().parse().expect("build-number-base.txt must contain one number")
}

fn main() {
    println!("cargo:rerun-if-env-changed=STILLPOINT_BUILD_ID");
    println!("cargo:rerun-if-env-changed=PROFILE");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ws_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(&manifest_dir)
        .to_path_buf();

    let git_dir = ws_root.join(".git");
    if git_dir.exists() {
        let head = git_dir.join("HEAD");
        if head.exists() {
            println!("cargo:rerun-if-changed={}", head.display());
            if let Ok(head_text) = fs::read_to_string(&head) {
                if let Some(ref_path) = head_text.trim().strip_prefix("ref: ") {
                    let full_ref = git_dir.join(ref_path.replace('/', "\\"));
                    if full_ref.exists() {
                        println!("cargo:rerun-if-changed={}", full_ref.display());
                    }
                }
            }
        }
        let index = git_dir.join("index");
        if index.exists() {
            println!("cargo:rerun-if-changed={}", index.display());
        }
    }

    let major: u16 = env::var("CARGO_PKG_VERSION_MAJOR")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let minor: u16 = env::var("CARGO_PKG_VERSION_MINOR")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2);
    let patch: u16 = env::var("CARGO_PKG_VERSION_PATCH")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let semver = format!("{major}.{minor}.{patch}");

    let (src_hash, hash64) = compute_workspace_fingerprint(&ws_root);
    let hash_u16 = ((hash64 % 55_000) + 1_000) as u16; // always in 1000..=55999 (never 0)

    let git_sha = run_git(&ws_root, &["rev-parse", "--short=7", "HEAD"])
        .filter(|s| !s.is_empty());
    let git_dirty = if git_sha.is_some() {
        run_git(&ws_root, &["status", "--porcelain"])
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    } else {
        false
    };
    let git_count: Option<u64> = if git_sha.is_some() {
        run_git(&ws_root, &["rev-list", "--count", "HEAD"])
            .and_then(|s| s.parse::<u64>().ok())
            .map(|count| count + build_number_base(&ws_root))
    } else {
        None
    };

    let (rev_tag, git_display, pe_build_num) = match git_sha {
        Some(sha) if !git_dirty => {
            let b = git_count
                .map(|c| ((c % 60_000).max(1)) as u16)
                .unwrap_or(hash_u16);
            (format!("git.{sha}"), format!("git {sha} (clean)"), b)
        }
        Some(sha) => {
            // Dirty git tree: incorporate source hash so modified dev builds get a distinct PE build number
            let b = ((hash64 % 55_000) + 5_000) as u16;
            (
                format!("git.{sha}-dirty.{}", &src_hash[..4]),
                format!("git {sha}-dirty (src {src_hash})"),
                b,
            )
        }
        None => (
            format!("src.{src_hash}"),
            format!("no-git (src {src_hash})"),
            hash_u16,
        ),
    };

    let profile = env::var("PROFILE").unwrap_or_else(|_| "unknown".into());
    let target = env::var("TARGET").unwrap_or_else(|_| "x86_64-pc-windows-msvc".into());

    let pe_version_comma = format!("{major},{minor},{patch},{pe_build_num}");
    let pe_version_dot = format!("{major}.{minor}.{patch}.{pe_build_num}");
    let version_display = format!("{semver}+{rev_tag}");
    let version_full = format!("{pe_version_dot} ({rev_tag})");

    // Expose to `stillpoint-core` crate code
    println!("cargo:rustc-env=STILLPOINT_SEMVER={semver}");
    println!("cargo:rustc-env=STILLPOINT_PE_VERSION={pe_version_dot}");
    println!("cargo:rustc-env=STILLPOINT_BUILD_NUMBER={pe_build_num}");
    println!("cargo:rustc-env=STILLPOINT_REV_TAG={rev_tag}");
    println!("cargo:rustc-env=STILLPOINT_GIT_REVISION={git_display}");
    println!("cargo:rustc-env=STILLPOINT_VERSION_DISPLAY={version_display}");
    println!("cargo:rustc-env=STILLPOINT_VERSION_FULL={version_full}");
    println!("cargo:rustc-env=STILLPOINT_BUILD_PROFILE={profile}");
    println!("cargo:rustc-env=STILLPOINT_BUILD_TARGET={target}");

    // Generate crisp multi-resolution Stillpoint Optical Aperture `.ico` shared by all executables
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let icon_path = out_dir.join("stillpoint.ico");
    write_stillpoint_ico(&icon_path).expect("Failed generating stillpoint.ico");

    // Export via Cargo `links` metadata (`DEP_STILLPOINT_BUILD_*`) to dependent build scripts
    println!("cargo:SEMVER={semver}");
    println!("cargo:PE_VERSION_COMMA={pe_version_comma}");
    println!("cargo:PE_VERSION_DOT={pe_version_dot}");
    println!("cargo:VERSION_DISPLAY={version_display}");
    println!("cargo:VERSION_FULL={version_full}");
    println!("cargo:GIT_REVISION={git_display}");
    println!("cargo:ICON_PATH={}", icon_path.display());
}

/// Renders a single pixel sample `(u, v)` in `[0, 1]^2` of the Stillpoint Optical Aperture emblem.
/// Returns straight RGBA in `[0.0, 1.0]`.
fn sample_aperture_icon(u: f32, v: f32) -> [f32; 4] {
    // Centered coordinates in [-0.5, 0.5]
    let x = u - 0.5;
    let y = v - 0.5;
    let ax = x.abs();
    let ay = y.abs();

    // Rounded squircle SDF (half-size = 0.435, corner radius = 0.115)
    let half = 0.435_f32;
    let rad = 0.115_f32;
    let qx = (ax - (half - rad)).max(0.0);
    let qy = (ay - (half - rad)).max(0.0);
    let sd_body = (qx * qx + qy * qy).sqrt() + (ax - (half - rad)).max(ay - (half - rad)).min(0.0) - rad;

    if sd_body > 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    // Deep slate gradient body (#0E1726 top -> #162438 bottom)
    let grad = v.clamp(0.0, 1.0);
    let mut r = (14.0 + grad * 9.0) / 255.0;
    let mut g = (23.0 + grad * 13.0) / 255.0;
    let mut b = (38.0 + grad * 18.0) / 255.0;
    let a = 1.0_f32;

    // Subtle luminous cyan rim along outer border (#38BDF8)
    let rim_w = 0.036_f32;
    if sd_body > -rim_w {
        let t = 0.88_f32;
        r = r * (1.0 - t) + (56.0 / 255.0) * t;
        g = g * (1.0 - t) + (189.0 / 255.0) * t;
        b = b * (1.0 - t) + (248.0 / 255.0) * t;
    }

    // Four symmetric L-shaped Optical Aperture viewfinder corner brackets (#38BDF8)
    let br_outer = 0.285_f32;
    let br_inner = 0.215_f32;
    let br_arm = 0.095_f32;
    let in_horiz_arm = ax >= br_arm && ax <= br_outer && ay >= br_inner && ay <= br_outer;
    let in_vert_arm = ay >= br_arm && ay <= br_outer && ax >= br_inner && ax <= br_outer;
    if in_horiz_arm || in_vert_arm {
        r = 56.0 / 255.0;
        g = 189.0 / 255.0;
        b = 248.0 / 255.0;
    }

    // Center luminous optical core: soft cyan halo + crisp ice-white reticle (#E0F2FE)
    let dist_center = (x * x + y * y).sqrt();
    if dist_center < 0.145 {
        let glow = ((0.145 - dist_center) / 0.145).powi(2) * 0.42;
        r = (r + glow * (56.0 / 255.0)).min(1.0);
        g = (g + glow * (189.0 / 255.0)).min(1.0);
        b = (b + glow * (248.0 / 255.0)).min(1.0);
    }
    let core_half = 0.068_f32;
    let core_rad = 0.022_f32;
    let cqx = (ax - (core_half - core_rad)).max(0.0);
    let cqy = (ay - (core_half - core_rad)).max(0.0);
    let sd_core = (cqx * cqx + cqy * cqy).sqrt()
        + (ax - (core_half - core_rad))
            .max(ay - (core_half - core_rad))
            .min(0.0)
        - core_rad;
    if sd_core <= 0.0 {
        r = 224.0 / 255.0;
        g = 242.0 / 255.0;
        b = 254.0 / 255.0;
    }

    [r, g, b, a]
}

fn render_ico_dib_entry(size: u32) -> Vec<u8> {
    let ss: u32 = if size <= 64 { 4 } else { 2 };
    let ss_f = ss as f32;
    let samples = (ss * ss) as f32;

    let xor_len = (size * size * 4) as usize;
    let and_stride = (((size + 31) / 32) * 4) as usize;
    let and_len = and_stride * (size as usize);

    let mut out = Vec::with_capacity(40 + xor_len + and_len);
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&(xor_len as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    let mut and_mask = vec![0u8; and_len];

    // Bottom-up scanlines for ICO DIB
    for row_idx in 0..size {
        let py = size - 1 - row_idx;
        for px in 0..size {
            let mut sum_r = 0.0_f32;
            let mut sum_g = 0.0_f32;
            let mut sum_b = 0.0_f32;
            let mut sum_a = 0.0_f32;
            for sy in 0..ss {
                for sx in 0..ss {
                    let u = (px as f32 + (sx as f32 + 0.5) / ss_f) / (size as f32);
                    let v = (py as f32 + (sy as f32 + 0.5) / ss_f) / (size as f32);
                    let s = sample_aperture_icon(u, v);
                    sum_r += s[0] * s[3];
                    sum_g += s[1] * s[3];
                    sum_b += s[2] * s[3];
                    sum_a += s[3];
                }
            }
            let a = (sum_a / samples).clamp(0.0, 1.0);
            let (r, g, b) = if sum_a > 0.0001 {
                (
                    (sum_r / sum_a).clamp(0.0, 1.0),
                    (sum_g / sum_a).clamp(0.0, 1.0),
                    (sum_b / sum_a).clamp(0.0, 1.0),
                )
            } else {
                (0.0, 0.0, 0.0)
            };
            let ab = (a * 255.0).round() as u8;
            out.push((b * 255.0).round() as u8);
            out.push((g * 255.0).round() as u8);
            out.push((r * 255.0).round() as u8);
            out.push(ab);

            if ab == 0 {
                let byte_idx = (row_idx as usize) * and_stride + (px as usize) / 8;
                let bit_mask = 0x80u8 >> (px % 8);
                and_mask[byte_idx] |= bit_mask;
            }
        }
    }

    out.extend_from_slice(&and_mask);
    out
}

fn write_stillpoint_ico(path: &Path) -> std::io::Result<()> {
    let sizes: &[u32] = &[16, 24, 32, 48, 64, 128];
    let entries: Vec<(u32, Vec<u8>)> = sizes
        .iter()
        .map(|&sz| (sz, render_ico_dib_entry(sz)))
        .collect();

    let count = entries.len() as u16;
    let mut ico = Vec::new();
    // ICONDIR
    ico.extend_from_slice(&0u16.to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&count.to_le_bytes());

    let mut offset = (6 + 16 * entries.len()) as u32;
    for (sz, data) in &entries {
        let dim = if *sz >= 256 { 0u8 } else { *sz as u8 };
        ico.push(dim); // bWidth
        ico.push(dim); // bHeight
        ico.push(0); // bColorCount
        ico.push(0); // bReserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        ico.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        ico.extend_from_slice(&(data.len() as u32).to_le_bytes()); // dwBytesInRes
        ico.extend_from_slice(&offset.to_le_bytes()); // dwImageOffset
        offset += data.len() as u32;
    }
    for (_, data) in &entries {
        ico.extend_from_slice(data);
    }

    fs::write(path, ico)
}
