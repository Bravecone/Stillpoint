//! Privacy-safe customizable filename pattern formatter, curated presets,
//! live previews, Windows filename sanitization, and fallback handling.
//!
//! Default pattern: `{prefix}_{date}_{time}` (e.g. `Stillpoint_2026-12-20_14-35-08`).
//! Optional `{window_title}` and `{process_name}` tokens are NEVER enabled by
//! default and are only queried from the OS when explicitly included in the pattern.

use std::fmt::Write as _;

/// Default privacy-safe filename pattern (contains zero window/process metadata).
pub const DEFAULT_FILENAME_PATTERN: &str = "{prefix}_{date}_{time}";

/// Maximum length for an individual `{window_title}` token after sanitization.
const MAX_WINDOW_TITLE_CHARS: usize = 48;
/// Maximum length for an individual `{process_name}` token after sanitization.
const MAX_PROCESS_NAME_CHARS: usize = 32;
/// Maximum length for the complete formatted filename stem (before extension/collision suffix).
const MAX_STEM_CHARS: usize = 120;

/// Curated filename presets exposed in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilenamePreset {
    pub id: &'static str,
    pub label: &'static str,
    pub pattern: &'static str,
    pub includes_window_metadata: bool,
}

pub const FILENAME_PRESETS: &[FilenamePreset] = &[
    FilenamePreset {
        id: "standard",
        label: "Standard (Default)",
        pattern: "{prefix}_{date}_{time}",
        includes_window_metadata: false,
    },
    FilenamePreset {
        id: "compact",
        label: "Compact Date/Time",
        pattern: "{date}_{time}",
        includes_window_metadata: false,
    },
    FilenamePreset {
        id: "resolution",
        label: "With Resolution",
        pattern: "{prefix}_{date}_{time}_{width}x{height}",
        includes_window_metadata: false,
    },
    FilenamePreset {
        id: "process",
        label: "App & Timestamp",
        pattern: "{process_name}_{date}_{time}",
        includes_window_metadata: true,
    },
    FilenamePreset {
        id: "window",
        label: "App & Window Title",
        pattern: "{date}_{process_name}_{window_title}",
        includes_window_metadata: true,
    },
];

/// Local timestamp breakdown (independent of Win32 types so core stays pure & testable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTimestamp {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

impl LocalTimestamp {
    pub fn sample() -> Self {
        Self {
            year: 2026,
            month: 12,
            day: 20,
            hour: 14,
            minute: 35,
            second: 8,
        }
    }

    pub fn format_date(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn format_time(self) -> String {
        format!("{:02}-{:02}-{:02}", self.hour, self.minute, self.second)
    }
}

/// Capture context values available for filename pattern substitution.
#[derive(Debug, Clone)]
pub struct FilenameContext<'a> {
    pub prefix: &'a str,
    pub timestamp: LocalTimestamp,
    pub width: u32,
    pub height: u32,
    /// Capture mode label, e.g. `"window"`, `"region"`, `"screen"`, `"annotated"`, `"edited"`.
    pub mode: &'a str,
    /// Optional raw window title (only populated when pattern uses `{window_title}`).
    pub window_title: Option<&'a str>,
    /// Optional raw process executable name or stem (only populated when pattern uses `{process_name}`).
    pub process_name: Option<&'a str>,
    /// Optional 1-based counter value used if `{counter}` is present in the pattern.
    pub counter: Option<u32>,
}

/// Returns `true` if `pattern` requests `{window_title}` (case-insensitive).
pub fn pattern_uses_window_title(pattern: &str) -> bool {
    let lower = pattern.to_ascii_lowercase();
    lower.contains("{window_title}") || lower.contains("{title}")
}

/// Returns `true` if `pattern` requests `{process_name}` (case-insensitive).
pub fn pattern_uses_process_name(pattern: &str) -> bool {
    let lower = pattern.to_ascii_lowercase();
    lower.contains("{process_name}") || lower.contains("{process}") || lower.contains("{app}")
}

/// Returns `true` if `pattern` requests any optional window/process metadata token.
pub fn pattern_uses_window_metadata(pattern: &str) -> bool {
    pattern_uses_window_title(pattern) || pattern_uses_process_name(pattern)
}

/// Returns `true` if `pattern` contains an explicit `{counter}` token.
pub fn pattern_uses_counter(pattern: &str) -> bool {
    pattern.to_ascii_lowercase().contains("{counter}")
}

/// Returns `true` for Windows reserved DOS device names (case-insensitive),
/// even when followed by a dot (e.g. `CON`, `nul.txt`, `COM1`, `LPT9`).
pub fn is_windows_reserved_device_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name).trim();
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_forbidden_filename_char(c: char) -> bool {
    if c.is_control() {
        return true;
    }
    // Windows illegal filename characters + path separators
    if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
        return true;
    }
    // Unicode bidi overrides / isolates / zero-width spoofing chars
    matches!(
        c as u32,
        0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF
    )
}

/// Sanitizes an individual token value (e.g., window title or process name)
/// into a safe, clean filename segment bounded to `max_chars` Unicode scalar values.
pub fn sanitize_token_segment(raw: &str, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(max_chars));
    let mut prev_sep = false;

    for ch in raw.chars() {
        if is_forbidden_filename_char(ch) {
            if !prev_sep && !cleaned.is_empty() {
                cleaned.push('_');
                prev_sep = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !prev_sep && !cleaned.is_empty() {
                cleaned.push('_');
                prev_sep = true;
            }
            continue;
        }
        if ch == '_' || ch == '-' {
            if !prev_sep && !cleaned.is_empty() {
                cleaned.push(ch);
                prev_sep = true;
            }
            continue;
        }
        cleaned.push(ch);
        prev_sep = false;
    }

    // Remove path-traversal sequences like ".."
    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", "_");
    }

    let trimmed = cleaned.trim_matches(|c: char| c == '_' || c == '-' || c == '.' || c == ' ');
    let truncated: String = trimmed.chars().take(max_chars).collect();
    truncated
        .trim_matches(|c: char| c == '_' || c == '-' || c == '.' || c == ' ')
        .to_string()
}

/// Sanitizes a full filename stem (after token substitution), enforcing Windows
/// filename rules, collapsing redundant separators, guarding reserved device names,
/// and falling back to a guaranteed-valid timestamp stem if empty.
pub fn sanitize_filename_stem(raw: &str, fallback_prefix: &str, ts: LocalTimestamp) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_STEM_CHARS));
    let mut prev_sep: Option<char> = None;

    for ch in raw.chars() {
        if is_forbidden_filename_char(ch) {
            if prev_sep.is_none() && !out.is_empty() {
                out.push('_');
                prev_sep = Some('_');
            }
            continue;
        }
        if ch == '_' || ch == '-' || ch == ' ' {
            if prev_sep.is_none() && !out.is_empty() {
                out.push(ch);
                prev_sep = Some(ch);
            }
            continue;
        }
        out.push(ch);
        prev_sep = None;
    }

    while out.contains("..") {
        out = out.replace("..", "_");
    }

    // Trim leading/trailing dots, spaces, and dangling separators
    let trimmed = out.trim_matches(|c: char| c == ' ' || c == '.' || c == '_' || c == '-');
    let mut final_stem: String = trimmed.chars().take(MAX_STEM_CHARS).collect();
    final_stem = final_stem
        .trim_matches(|c: char| c == ' ' || c == '.' || c == '_' || c == '-')
        .to_string();

    if final_stem.is_empty() {
        let pfx = sanitize_token_segment(fallback_prefix, 24);
        let pfx = if pfx.is_empty() {
            "Stillpoint".to_string()
        } else {
            pfx
        };
        return format!("{pfx}_{}_{}", ts.format_date(), ts.format_time());
    }

    if is_windows_reserved_device_name(&final_stem) {
        final_stem = format!("capture_{final_stem}");
    }

    final_stem
}

fn clean_process_stem(raw: &str) -> String {
    let trimmed = raw.trim();
    // Strip directory components if a full path was ever passed
    let leaf = trimmed
        .rsplit(|c| c == '\\' || c == '/')
        .next()
        .unwrap_or(trimmed);
    let stem = leaf
        .strip_suffix(".exe")
        .or_else(|| leaf.strip_suffix(".EXE"))
        .unwrap_or(leaf);
    sanitize_token_segment(stem, MAX_PROCESS_NAME_CHARS)
}

fn fallback_window_title(mode: &str) -> &'static str {
    match mode.to_ascii_lowercase().as_str() {
        "screen" => "Screen",
        "window" => "Window",
        "region" => "Region",
        "edited" => "Edited",
        _ => "Capture",
    }
}

fn fallback_process_name(mode: &str) -> &'static str {
    match mode.to_ascii_lowercase().as_str() {
        "window" => "App",
        "edited" => "Editor",
        _ => "Desktop",
    }
}

/// Formats a filename stem (without extension) from `pattern` and `ctx`.
/// Guaranteed to return a non-empty, Windows-safe, path-traversal-free stem.
pub fn format_filename_stem(pattern: &str, ctx: &FilenameContext<'_>) -> String {
    let effective_pattern = if pattern.trim().is_empty() {
        DEFAULT_FILENAME_PATTERN
    } else {
        pattern.trim()
    };

    let clean_prefix = {
        let s = sanitize_token_segment(ctx.prefix, 32);
        if s.is_empty() {
            "Stillpoint".to_string()
        } else {
            s
        }
    };
    let clean_mode = {
        let s = sanitize_token_segment(ctx.mode, 16);
        if s.is_empty() {
            "capture".to_string()
        } else {
            s
        }
    };
    let clean_window = ctx
        .window_title
        .map(|t| sanitize_token_segment(t, MAX_WINDOW_TITLE_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_window_title(ctx.mode).to_string());

    let clean_process = ctx
        .process_name
        .map(clean_process_stem)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_process_name(ctx.mode).to_string());

    let mut rendered = String::with_capacity(effective_pattern.len() + 48);
    let mut chars = effective_pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '{' {
            let mut token = String::new();
            let mut closed = false;
            while let Some(&nc) = chars.peek() {
                if nc == '}' {
                    chars.next();
                    closed = true;
                    break;
                }
                if nc == '{' {
                    break;
                }
                token.push(nc);
                chars.next();
            }
            if closed {
                match token.trim().to_ascii_lowercase().as_str() {
                    "prefix" => rendered.push_str(&clean_prefix),
                    "date" => rendered.push_str(&ctx.timestamp.format_date()),
                    "time" => rendered.push_str(&ctx.timestamp.format_time()),
                    "year" => {
                        let _ = write!(rendered, "{:04}", ctx.timestamp.year);
                    }
                    "month" => {
                        let _ = write!(rendered, "{:02}", ctx.timestamp.month);
                    }
                    "day" => {
                        let _ = write!(rendered, "{:02}", ctx.timestamp.day);
                    }
                    "hour" => {
                        let _ = write!(rendered, "{:02}", ctx.timestamp.hour);
                    }
                    "minute" => {
                        let _ = write!(rendered, "{:02}", ctx.timestamp.minute);
                    }
                    "second" => {
                        let _ = write!(rendered, "{:02}", ctx.timestamp.second);
                    }
                    "width" => {
                        let _ = write!(rendered, "{}", ctx.width.max(1));
                    }
                    "height" => {
                        let _ = write!(rendered, "{}", ctx.height.max(1));
                    }
                    "mode" => rendered.push_str(&clean_mode),
                    "window_title" | "title" => rendered.push_str(&clean_window),
                    "process_name" | "process" | "app" => rendered.push_str(&clean_process),
                    "counter" => {
                        let _ = write!(rendered, "{:03}", ctx.counter.unwrap_or(1));
                    }
                    // Unknown tokens are dropped cleanly rather than leaving braces or raw junk
                    _ => {}
                }
            } else {
                // Unclosed brace: treat literal characters safely
                rendered.push_str(&token);
            }
        } else {
            rendered.push(ch);
        }
    }

    sanitize_filename_stem(&rendered, &clean_prefix, ctx.timestamp)
}

/// Generates live preview strings `(primary_preview, fallback_preview)` for Settings UI.
pub fn preview_filename_pattern(pattern: &str, prefix: &str) -> (String, String) {
    let ts = LocalTimestamp::sample();
    let normal_ctx = FilenameContext {
        prefix,
        timestamp: ts,
        width: 1920,
        height: 1080,
        mode: "window",
        window_title: Some("Quarterly Report — Notes"),
        process_name: Some("Code.exe"),
        counter: Some(1),
    };
    let fallback_ctx = FilenameContext {
        prefix,
        timestamp: ts,
        width: 1920,
        height: 1080,
        mode: "region",
        window_title: None,
        process_name: None,
        counter: Some(1),
    };
    (
        format!("{}.png", format_filename_stem(pattern, &normal_ctx)),
        format!("{}.png", format_filename_stem(pattern, &fallback_ctx)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_pattern_is_privacy_safe_and_matches_legacy_format() {
        assert!(!pattern_uses_window_metadata(DEFAULT_FILENAME_PATTERN));
        let ctx = FilenameContext {
            prefix: "Stillpoint",
            timestamp: LocalTimestamp::sample(),
            width: 1920,
            height: 1080,
            mode: "window",
            window_title: Some("Top Secret HR Doc"),
            process_name: Some("SecretApp.exe"),
            counter: None,
        };
        assert_eq!(
            format_filename_stem(DEFAULT_FILENAME_PATTERN, &ctx),
            "Stillpoint_2026-12-20_14-35-08"
        );
    }

    #[test]
    fn window_title_and_process_tokens_sanitize_and_fallback_cleanly() {
        let pattern = "{date}_{process_name}_{window_title}";
        assert!(pattern_uses_window_title(pattern));
        assert!(pattern_uses_process_name(pattern));

        let ctx = FilenameContext {
            prefix: "Stillpoint",
            timestamp: LocalTimestamp::sample(),
            width: 1280,
            height: 720,
            mode: "window",
            window_title: Some("C:\\Users\\Alice\\Report: Q4 <Draft> | *Final*?..\u{202E}exe"),
            process_name: Some("C:\\Program Files\\App\\Code.exe"),
            counter: None,
        };
        let stem = format_filename_stem(pattern, &ctx);
        assert!(stem.starts_with("2026-12-20_Code_"));
        assert!(!stem.contains('\\'));
        assert!(!stem.contains('/'));
        assert!(!stem.contains(':'));
        assert!(!stem.contains('<'));
        assert!(!stem.contains('>'));
        assert!(!stem.contains('*'));
        assert!(!stem.contains('?'));
        assert!(!stem.contains(".."));
        assert!(!stem.contains('\u{202E}'));

        // Missing metadata falls back cleanly with zero double separators
        let fb_ctx = FilenameContext {
            prefix: "Stillpoint",
            timestamp: LocalTimestamp::sample(),
            width: 1280,
            height: 720,
            mode: "region",
            window_title: None,
            process_name: None,
            counter: None,
        };
        assert_eq!(
            format_filename_stem(pattern, &fb_ctx),
            "2026-12-20_Desktop_Region"
        );
    }

    #[test]
    fn reserved_windows_device_names_and_garbage_patterns_are_guarded() {
        let ts = LocalTimestamp::sample();
        let ctx = FilenameContext {
            prefix: "Stillpoint",
            timestamp: ts,
            width: 800,
            height: 600,
            mode: "window",
            window_title: Some("CON"),
            process_name: Some("NUL.exe"),
            counter: None,
        };
        assert_eq!(format_filename_stem("{window_title}", &ctx), "capture_CON");
        assert_eq!(format_filename_stem("{process_name}", &ctx), "capture_NUL");
        assert_eq!(format_filename_stem("COM1", &ctx), "capture_COM1");
        assert_eq!(format_filename_stem("lpt9.png", &ctx), "capture_lpt9.png");

        // All-illegal pattern falls back cleanly to timestamp
        assert_eq!(
            format_filename_stem("<>:\"/\\|?*   ...", &ctx),
            "Stillpoint_2026-12-20_14-35-08"
        );
    }

    #[test]
    fn long_unicode_titles_truncate_safely_on_char_boundaries() {
        let long_title = "日本語のドキュメントタイトル_".repeat(12);
        let ctx = FilenameContext {
            prefix: "Stillpoint",
            timestamp: LocalTimestamp::sample(),
            width: 100,
            height: 100,
            mode: "window",
            window_title: Some(&long_title),
            process_name: Some("notepad.exe"),
            counter: None,
        };
        let stem = format_filename_stem("{prefix}_{window_title}_{date}", &ctx);
        assert!(stem.chars().count() <= MAX_STEM_CHARS);
        assert!(stem.ends_with("_2026-12-20"));
    }

    #[test]
    fn all_tokens_and_presets_render_valid_previews() {
        for preset in FILENAME_PRESETS {
            let (normal, fallback) = preview_filename_pattern(preset.pattern, "Stillpoint");
            assert!(normal.ends_with(".png"));
            assert!(fallback.ends_with(".png"));
            assert!(normal.len() > 8);
            assert!(fallback.len() > 8);
        }
        let ctx = FilenameContext {
            prefix: "Shot",
            timestamp: LocalTimestamp::sample(),
            width: 2560,
            height: 1440,
            mode: "annotated",
            window_title: Some("Demo"),
            process_name: Some("app.exe"),
            counter: Some(7),
        };
        assert_eq!(
            format_filename_stem(
                "{prefix}-{year}{month}{day}-{hour}{minute}{second}-{mode}-{width}x{height}-{counter}",
                &ctx
            ),
            "Shot-20261220-143508-annotated-2560x1440-007"
        );
    }
}
