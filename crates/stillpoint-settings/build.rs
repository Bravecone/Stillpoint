//! Compiles Slint Settings UI and links the Windows PE `VS_VERSION_INFO` resource
//! into `stillpoint-settings.exe` using the canonical build identity from `stillpoint-core`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(out) = Command::new("rc.exe").arg("/?").output() {
        if out.status.success() || !out.stdout.is_empty() || !out.stderr.is_empty() {
            return Some(PathBuf::from("rc.exe"));
        }
    }
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = fs::read_dir(kits_bin) {
        let mut versions: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        versions.reverse();
        for ver_dir in versions {
            let candidate = ver_dir.join("x64").join("rc.exe");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

fn rc_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\"\"")
}

fn embed_version_resource() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let pe_comma = env::var("DEP_STILLPOINT_BUILD_PE_VERSION_COMMA")
        .expect("Missing DEP_STILLPOINT_BUILD_PE_VERSION_COMMA from stillpoint-core");
    let version_display = env::var("DEP_STILLPOINT_BUILD_VERSION_DISPLAY")
        .expect("Missing DEP_STILLPOINT_BUILD_VERSION_DISPLAY from stillpoint-core");
    let version_full = env::var("DEP_STILLPOINT_BUILD_VERSION_FULL")
        .expect("Missing DEP_STILLPOINT_BUILD_VERSION_FULL from stillpoint-core");
    let icon_path = env::var("DEP_STILLPOINT_BUILD_ICON_PATH")
        .expect("Missing DEP_STILLPOINT_BUILD_ICON_PATH from stillpoint-core");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("stillpoint_settings_version.rc");
    let res_path = out_dir.join("stillpoint_settings_version.res");

    // The scripts of an installed Stillpoint go by this description. With the channel in it they
    // leave a test build alone, and Task Manager shows which program is which.
    println!("cargo:rerun-if-env-changed=STILLPOINT_CHANNEL");
    let channel = env::var("STILLPOINT_CHANNEL").ok().filter(|c| !c.is_empty()).map_or(String::new(), |c| format!(" ({c})"));

    let rc_body = format!(
        r#"1 ICON "{icon_file}"

1 VERSIONINFO
FILEVERSION {pe_comma}
PRODUCTVERSION {pe_comma}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "Bravecone\0"
            VALUE "FileDescription", "Stillpoint Settings{channel}\0"
            VALUE "FileVersion", "{file_ver}\0"
            VALUE "InternalName", "stillpoint-settings\0"
            VALUE "LegalCopyright", "Copyright (c) 2026 Bravecone\0"
            VALUE "OriginalFilename", "stillpoint-settings.exe\0"
            VALUE "ProductName", "Stillpoint\0"
            VALUE "ProductVersion", "{prod_ver}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#,
        icon_file = rc_escape(&icon_path),
        channel = rc_escape(&channel),
        pe_comma = pe_comma,
        file_ver = rc_escape(&version_full),
        prod_ver = rc_escape(&version_display),
    );

    fs::write(&rc_path, rc_body).expect("Failed writing stillpoint_settings_version.rc");

    let rc_exe = find_rc_exe().expect(
        "Windows SDK rc.exe not found; cannot embed PE VERSIONINFO resource into stillpoint-settings.exe",
    );
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .expect("Failed invoking Windows SDK rc.exe");
    assert!(
        status.success(),
        "rc.exe failed compiling stillpoint_settings_version.rc (exit={status})"
    );

    println!(
        "cargo:rustc-link-arg-bin=stillpoint-settings={}",
        res_path.display()
    );
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/settings.slint", config)
        .expect("Failed compiling ui/settings.slint");
    embed_version_resource();
}
