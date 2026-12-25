//! Feasibility probe for Stillpoint screen recording.
//!
//! Safety rule, enforced in `record.rs`: only a window created by this program's own child
//! process can be captured. There is no code path that captures a monitor, another program's
//! window, the system's audio mix, or a microphone.

mod audio;
mod d3d;
mod delivery;
mod encode;
mod info;
mod load;
mod playback;
mod record;
mod scene;

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// `--name value` lookup with a default.
pub fn opt<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    args.windows(2)
        .find(|w| w[0] == name)
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(default)
}

pub fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn main() {
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or(&[]).to_vec();
    let result = match args.first().map(String::as_str) {
        Some("info") => info::run(),
        Some("scene") => scene::run(&rest),
        Some("dump") => scene::dump(&rest),
        Some("record") => record::run(&rest),
        Some("delivery") => delivery::run(&rest),
        Some("load") => load::run(&rest),
        Some("seek") => playback::seek(&rest),
        Some("copy") => playback::copy(&rest),
        Some("audio") => audio::run(&rest),
        _ => {
            eprintln!("recprobe info | record | delivery | dump | load | seek | copy | audio  (see ../README.md)");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        println!("{}", serde_json::json!({ "ok": false, "error": e.to_string() }));
        std::process::exit(1);
    }
}
