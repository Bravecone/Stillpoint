//! Structured IPC protocol between the lightweight resident tray host and the
//! on-demand, idle-unloadable GPU capture worker.

use serde::{Deserialize, Serialize};

use crate::geometry::Rect;
use crate::recording::{RecordingOptions, RecordingTarget};

/// A small picture of the latest result for the tray flyout. It is passed on and kept in memory
/// only, so that nothing remains of a capture that the user deletes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub width: u32,
    pub height: u32,
    /// Three bytes per pixel, top row first; in messages as hexadecimal text.
    #[serde(with = "hex")]
    pub bgr: Vec<u8>,
}

impl Preview {
    /// Enough for 84 x 47 DIP at 200 %.
    pub const MAX: (u32, u32) = (168, 94);

    /// Reduces a picture to at most `MAX`; it is never enlarged. `pixel` gives blue, green, red.
    pub fn build(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let k = (Self::MAX.0 as f64 / width as f64).min(Self::MAX.1 as f64 / height as f64).min(1.0);
        let (w, h) = (((width as f64 * k) as u32).max(1), ((height as f64 * k) as u32).max(1));
        let mut bgr = Vec::with_capacity((w * h * 3) as usize);
        let span = |i: u32, of: u32, all: u32| {
            let from = (i as u64 * all as u64 / of as u64) as u32;
            let to = (((i + 1) as u64 * all as u64 / of as u64) as u32).clamp(from + 1, all.max(from + 1));
            // At most eight samples in a row are enough, also for a very large picture.
            (from..to).step_by(((to - from).div_ceil(8)) as usize)
        };
        for y in 0..h {
            for x in 0..w {
                let (mut sum, mut n) = ([0u32; 3], 0);
                for sy in span(y, h, height) {
                    for sx in span(x, w, width) {
                        let p = pixel(sx, sy);
                        (0..3).for_each(|c| sum[c] += p[c] as u32);
                        n += 1;
                    }
                }
                bgr.extend(sum.map(|c| ((c + n / 2) / n) as u8));
            }
        }
        Some(Self { width: w, height: h, bgr })
    }

    /// Whether it may be drawn: messages come from another process.
    pub fn is_valid(&self) -> bool {
        (1..=Self::MAX.0).contains(&self.width)
            && (1..=Self::MAX.1).contains(&self.height)
            && self.bgr.len() == (self.width * self.height * 3) as usize
    }
}

/// Never the content.
impl std::fmt::Debug for Preview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Preview({} x {})", self.width, self.height)
    }
}

mod hex {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        let digit = |n: u8| char::from_digit(n as u32, 16).unwrap_or('0');
        s.serialize_str(&bytes.iter().flat_map(|b| [digit(b >> 4), digit(b & 15)]).collect::<String>())
    }

    pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        let digit = |c: u8| (c as char).to_digit(16).map(|n| n as u8);
        let pairs = text.as_bytes().chunks(2).map(|p| match p {
            [a, b] => Some(digit(*a)? << 4 | digit(*b)?),
            _ => None,
        });
        pairs.collect::<Option<_>>().ok_or_else(|| D::Error::custom("not hexadecimal"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureMode {
    Quick,
    Annotate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureTarget {
    Interactive,
    ActiveWindow,
    PrimaryMonitor,
    AllMonitors,
    Region(Rect),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WorkerRequest {
    Ping,
    Capture {
        mode: CaptureMode,
        target: CaptureTarget,
        delay_ms: u32,
        clipboard_enabled: bool,
        auto_save_dir: Option<String>,
        filename_prefix: String,
        #[serde(default)]
        filename_pattern: Option<String>,
        show_magnifier: bool,
        drag_threshold_dip: f32,
        #[serde(default = "default_true")]
        show_shortcut_hints: bool,
        #[serde(default)]
        dark_theme: Option<bool>,
        #[serde(default)]
        default_color_hex: Option<String>,
        #[serde(default)]
        default_stroke_size: Option<String>,
        #[serde(default)]
        default_stroke_width_px: Option<f32>,
        #[serde(default)]
        default_font_size_px: Option<f32>,
        #[serde(default)]
        default_highlight_width_px: Option<f32>,
        #[serde(default)]
        default_redaction_mode: Option<String>,
        #[serde(default)]
        ephemeral_last_capture_path: Option<String>,
        #[serde(default)]
        quick_capture_adjustable: bool,
        /// Keeps the selection overlay out of a recording that is running.
        #[serde(default)]
        hide_from_capture: bool,
    },
    /// Puts a saved picture on the clipboard.
    CopyImage { path: String },
    /// Lets the user mark the area for a scrolling capture; takes no picture.
    SelectScrolling {
        delay_ms: u32,
        show_magnifier: bool,
        drag_threshold_dip: f32,
        show_shortcut_hints: bool,
        dark_theme: Option<bool>,
        hide_from_capture: bool,
    },
    /// Lets the user choose what to record; takes no picture.
    SelectRecording {
        options: RecordingOptions,
        /// Starts with this area selected, for repeating the last recording.
        preselected: Option<Rect>,
        filename_prefix: String,
        filename_pattern: String,
        delay_ms: u32,
        show_magnifier: bool,
        drag_threshold_dip: f32,
        show_shortcut_hints: bool,
        dark_theme: Option<bool>,
    },
    /// Non-interactive end-to-end verification (captures a known rect without
    /// flashing an overlay or touching the user's clipboard unless requested).
    SelfCheck {
        rect: Rect,
        write_clipboard: bool,
        save_dir: Option<String>,
    },
    Shutdown,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterSummary {
    pub name: String,
    pub dedicated_vram_mb: u64,
    pub attached_outputs: usize,
    pub is_software: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WorkerResponse {
    Pong {
        pid: u32,
        dxgi_ready: bool,
        private_mb: f64,
        working_set_mb: f64,
        gdi_objects: u32,
        user_objects: u32,
        adapters: Vec<AdapterSummary>,
    },
    Captured {
        rect: Rect,
        width: u32,
        height: u32,
        backend: String,
        was_window_pick: bool,
        annotate_mode: bool,
        window_snap_ms: f64,
        freeze_ms: f64,
        overlay_setup_ms: f64,
        commit_to_output_ms: f64,
        png_bytes_len: usize,
        saved_path: Option<String>,
        clipboard_ok: bool,
        clipboard_error: Option<String>,
        save_error: Option<String>,
        #[serde(default)]
        annotation_count: usize,
        #[serde(default)]
        open_editor_path: Option<String>,
        #[serde(default)]
        last_capture_cache_path: Option<String>,
        #[serde(default)]
        preview: Option<Preview>,
    },
    /// Answer to `CopyImage`.
    Copied,
    /// The window under the marked area, and the area.
    ScrollingSelected { window: isize, area: Rect },
    RecordingSelected {
        target: RecordingTarget,
        options: RecordingOptions,
        /// File name without extension.
        stem: String,
    },
    Cancelled {
        backend: String,
        freeze_ms: f64,
        overlay_setup_ms: f64,
    },
    Error {
        stage: String,
        message: String,
    },
    Ack,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_is_small_keeps_its_shape_and_survives_a_message() {
        // Left half black, right half white.
        let p = Preview::build(5120, 2160, |x, _| if x < 2560 { [0; 3] } else { [255; 3] }).unwrap();
        assert_eq!((p.width, p.height), (168, 70));
        assert!(p.is_valid());
        assert_eq!((p.bgr[0], p.bgr[167 * 3]), (0, 255));
        let line = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<Preview>(&line).unwrap(), p);
        assert!(line.len() < 80_000);
        // Never enlarged, and never empty.
        let small = Preview::build(20, 3, |x, y| [x as u8, y as u8, 7]).unwrap();
        assert_eq!((small.width, small.height, &small.bgr[..6]), (20, 3, &[0, 0, 7, 1, 0, 7][..]));
        let line = Preview::build(9000, 2, |_, _| [9; 3]).unwrap();
        assert_eq!((line.width, line.height), (168, 1));
        assert!(Preview::build(0, 5, |_, _| [0; 3]).is_none());
        assert!(!Preview { width: 100, height: 100, bgr: vec![0; 30_000] }.is_valid());
        assert!(!Preview { width: 10, height: 10, bgr: vec![0; 299] }.is_valid());
        for bad in ["abc", "zz"] {
            assert!(serde_json::from_str::<Preview>(&format!(r#"{{"width":1,"height":1,"bgr":"{bad}"}}"#)).is_err());
        }
        assert_eq!(format!("{p:?}"), "Preview(168 x 70)");
    }
}
