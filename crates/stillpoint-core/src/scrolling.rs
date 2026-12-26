//! Messages between the tray host and the process that makes a scrolling capture.

use serde::{Deserialize, Serialize};

use crate::geometry::Rect;
use crate::protocol::WorkerResponse;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrollJob {
    /// The window under the marked area, and the area on the screen.
    pub window: isize,
    pub area: Rect,
    /// The finished picture is written here, for the editor.
    pub folder: String,
    /// Where the latest capture is kept if it is not saved.
    pub cache: String,
    pub clipboard_enabled: bool,
    pub auto_save_dir: Option<String>,
    pub filename_prefix: String,
    pub filename_pattern: String,
    pub dark_theme: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ScrollCommand {
    Start { job: Box<ScrollJob> },
    /// The shortcut was pressed again: begins, and later finishes.
    Advance,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ScrollEvent {
    /// The user chose how to scroll, and it began.
    Started,
    /// A `WorkerResponse::Captured`, and what else there is to say.
    Captured { result: Box<WorkerResponse>, note: Option<String> },
    Cancelled,
    Failed { message: String },
}
