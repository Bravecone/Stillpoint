//! Per-session browser content viewport cache, frozen-frame scrollbar verification,
//! and nested target hit-testing for the interactive capture overlay.

use std::collections::{HashMap, HashSet};

use stillpoint_capture::FrozenDesktop;
use stillpoint_core::{Point, Rect};
use stillpoint_output::BgraImage;
use stillpoint_windows::{
    BrowserEngine, DetectedWindow, WindowSnapshot, native_scrollbar_thickness,
    resolve_browser_viewports_with_registered,
};

/// Active hover target resolved for a cursor position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoverTarget {
    pub rect: Rect,
    pub hwnd: isize,
    pub pid: u32,
    pub is_browser_content: bool,
}

/// Caches resolved browser content viewports for the duration of a single capture session.
///
/// Boundaries are queried lazily on first hover over a browser window and reused on
/// every subsequent mouse movement with zero Win32, UIA, or GPU readback overhead.
pub struct BrowserTargetCache<'a> {
    frozen: &'a FrozenDesktop,
    cache: HashMap<isize, Vec<Rect>>,
    registered_browsers: Option<HashSet<String>>,
}

impl<'a> BrowserTargetCache<'a> {
    pub fn new(frozen: &'a FrozenDesktop) -> Self {
        Self {
            frozen,
            cache: HashMap::new(),
            registered_browsers: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn seed(&mut self, hwnd: isize, viewports: Vec<Rect>) {
        self.cache.insert(hwnd, viewports);
    }

    fn viewports_for(&mut self, win: &DetectedWindow, vb: Rect) -> &[Rect] {
        if !self.cache.contains_key(&win.hwnd) {
            let resolved = resolve_browser_viewports_with_registered(
                win.hwnd,
                win.pid,
                win.bounds,
                &mut self.registered_browsers,
            );
            let mut trimmed_list = Vec::with_capacity(resolved.len());
            for vp in resolved {
                let Some(clipped) = vp.raw_rect.intersect(win.bounds).and_then(|r| r.intersect(vb))
                else {
                    continue;
                };
                let trimmed = trim_scrollbars(clipped, vp.engine, vp.dpi, self.frozen);
                if trimmed.width() >= 64 && trimmed.height() >= 64 && trimmed != win.bounds {
                    trimmed_list.push(trimmed);
                }
            }
            self.cache.insert(win.hwnd, trimmed_list);
        }
        self.cache.get(&win.hwnd).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Resolves the active hover target at cursor `p`.
    ///
    /// When `enabled` is true and the topmost window is a supported browser:
    /// - Cursor inside a resolved webpage viewport selects that content viewport first.
    /// - Cursor over tabs, address bar, bookmarks, sidebars, docked DevTools, or
    ///   scrollbars selects the full browser window.
    /// - Pressing Tab (`cycle_index > 0`) cycles smoothly through nested content viewport,
    ///   full browser window, and any windows behind it.
    pub fn resolve_target(
        &mut self,
        snapshot: &WindowSnapshot,
        vb: Rect,
        p: Point,
        cycle_index: usize,
        enabled: bool,
    ) -> Option<HoverTarget> {
        let hits = snapshot.hits_at(p.x, p.y);
        if hits.is_empty() {
            return None;
        }

        if !enabled {
            let w = hits[cycle_index % hits.len()];
            return Some(HoverTarget {
                rect: w.bounds,
                hwnd: w.hwnd,
                pid: w.pid,
                is_browser_content: false,
            });
        }

        // Fast path for normal hover (cycle_index == 0): only inspect the topmost window.
        if cycle_index == 0 {
            let top = hits[0];
            let content = self
                .viewports_for(top, vb)
                .iter()
                .copied()
                .find(|r| r.contains(p.x, p.y));
            return Some(match content {
                Some(rect) => HoverTarget {
                    rect,
                    hwnd: top.hwnd,
                    pid: top.pid,
                    is_browser_content: true,
                },
                None => HoverTarget {
                    rect: top.bounds,
                    hwnd: top.hwnd,
                    pid: top.pid,
                    is_browser_content: false,
                },
            });
        }

        // Tab-cycle path: expand each hit window with its nested content viewport (if cursor is in it).
        let mut targets = Vec::with_capacity(hits.len() + 2);
        for w in hits {
            let content = self
                .viewports_for(w, vb)
                .iter()
                .copied()
                .find(|r| r.contains(p.x, p.y));
            if let Some(rect) = content {
                targets.push(HoverTarget {
                    rect,
                    hwnd: w.hwnd,
                    pid: w.pid,
                    is_browser_content: true,
                });
            }
            targets.push(HoverTarget {
                rect: w.bounds,
                hwnd: w.hwnd,
                pid: w.pid,
                is_browser_content: false,
            });
        }
        Some(targets[cycle_index % targets.len()])
    }
}

/// Trims native vertical and/or horizontal browser scrollbars from `raw_rect` only when
/// their geometry is verified against the frozen desktop pixels.
pub fn trim_scrollbars(
    raw_rect: Rect,
    engine: BrowserEngine,
    dpi: u32,
    frozen: &FrozenDesktop,
) -> Rect {
    let scale = (dpi.max(96) as f32 / 96.0).max(1.0);
    let (sb_w, sb_h) = native_scrollbar_thickness(engine, dpi);
    // Gecko browsers (e.g. Zen Browser, or Firefox pages using `scrollbar-width: thin`)
    // may render a 12-DIP scrollbar instead of the default Windows SM_CXVSCROLL width.
    let thin = (12.0 * scale).round().max(10.0) as i32;
    let v_widths: &[i32] = match engine {
        BrowserEngine::Gecko if thin != sb_w => &[sb_w, thin],
        _ => &[sb_w],
    };
    let h_heights: &[i32] = match engine {
        BrowserEngine::Gecko if thin != sb_h => &[sb_h, thin],
        _ => &[sb_h],
    };

    let mut rect = raw_rect;

    for &cand_w in v_widths {
        if rect.width() >= cand_w * 6 && rect.height() >= cand_w * 4 {
            let strip_rect = Rect::new(rect.right - cand_w, rect.top, rect.right, rect.bottom);
            if let Ok(strip) = frozen.crop_to_bgra(strip_rect) {
                if is_vertical_scrollbar_strip(&strip, scale) {
                    rect.right -= cand_w;
                    break;
                }
            }
        }
    }

    for &cand_h in h_heights {
        if rect.height() >= cand_h * 6 && rect.width() >= cand_h * 4 {
            let strip_rect = Rect::new(rect.left, rect.bottom - cand_h, rect.right, rect.bottom);
            if let Ok(strip) = frozen.crop_to_bgra(strip_rect) {
                if is_horizontal_scrollbar_strip(&strip, scale) {
                    rect.bottom -= cand_h;
                    break;
                }
            }
        }
    }

    rect
}

#[inline]
fn rgb_at(img: &BgraImage, x: usize, y: usize) -> [u8; 3] {
    let off = (y * img.width as usize + x) * 4;
    [img.bgra[off + 2], img.bgra[off + 1], img.bgra[off]]
}

#[inline]
fn rgb_dist(a: [u8; 3], b: [u8; 3]) -> i32 {
    (a[0] as i32 - b[0] as i32).abs()
        + (a[1] as i32 - b[1] as i32).abs()
        + (a[2] as i32 - b[2] as i32).abs()
}

fn median_rgb(samples: &[[u8; 3]]) -> [u8; 3] {
    if samples.is_empty() {
        return [0, 0, 0];
    }
    let mut rs: Vec<u8> = samples.iter().map(|c| c[0]).collect();
    let mut gs: Vec<u8> = samples.iter().map(|c| c[1]).collect();
    let mut bs: Vec<u8> = samples.iter().map(|c| c[2]).collect();
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = samples.len() / 2;
    [rs[mid], gs[mid], bs[mid]]
}

/// Verifies whether a candidate vertical edge strip contains a native browser scrollbar
/// (uniform track margins on both sides + exactly one contiguous contrasting centered thumb).
///
/// Rejects solid backgrounds without a thumb, hidden scrollbars (`scrollbar-width: none`),
/// and webpage UI/text/images along the right edge so actual page content is never cropped.
pub fn is_vertical_scrollbar_strip(strip: &BgraImage, scale: f32) -> bool {
    let w = strip.width as usize;
    let h = strip.height as usize;
    if w < 8 || h < w * 4 {
        return false;
    }

    let top_pad = w.min(h / 4);
    // Reserve 2*w at the far end to skip both the arrow button and an optional
    // perpendicular scrollbar corner square (when both V and H scrollbars are visible).
    let bottom_pad = (w * 2).min(h / 4);
    let y0 = top_pad;
    let y1 = h - bottom_pad;
    let total = y1.saturating_sub(y0);
    if total < 32 {
        return false;
    }

    let inset = (scale.round() as usize).clamp(1, (w / 4).max(1));
    let x_l = inset;
    let x_r = w - 1 - inset;
    let x_c0 = (w * 2) / 5;
    let x_c1 = ((w * 3) / 5).max(x_c0).min(w - 1);
    let x_mid = w / 2;

    let mut left_samples = Vec::with_capacity(total);
    let mut right_samples = Vec::with_capacity(total);
    for y in y0..y1 {
        left_samples.push(rgb_at(strip, x_l, y));
        right_samples.push(rgb_at(strip, x_r, y));
    }
    let track_l = median_rgb(&left_samples);
    let track_r = median_rgb(&right_samples);
    if rgb_dist(track_l, track_r) > 36 {
        return false;
    }

    let margin_ok = (0..total)
        .filter(|&i| rgb_dist(left_samples[i], track_l) <= 18 && rgb_dist(right_samples[i], track_r) <= 18)
        .count();
    // Allow up to ~16% of rows to differ (e.g. translucent scrollbar track over a sticky header).
    if margin_ok * 100 < total * 84 {
        return false;
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum RowKind {
        Track,
        Thumb,
        Transition,
    }

    let mut kinds = Vec::with_capacity(total);
    let mut thumb_colors: Vec<(usize, [u8; 3])> = Vec::new();
    for (idx, y) in (y0..y1).enumerate() {
        let cm = rgb_at(strip, x_mid, y);
        let mut center_spread = 0;
        for x in x_c0..=x_c1 {
            center_spread = center_spread.max(rgb_dist(rgb_at(strip, x, y), cm));
        }
        let d_min = rgb_dist(cm, track_l).min(rgb_dist(cm, track_r));
        let d_max = rgb_dist(cm, track_l).max(rgb_dist(cm, track_r));
        if center_spread <= 20 && d_max <= 22 {
            kinds.push(RowKind::Track);
        } else if center_spread <= 20 && d_min >= 24 {
            kinds.push(RowKind::Thumb);
            thumb_colors.push((idx, cm));
        } else {
            kinds.push(RowKind::Transition);
        }
    }

    let transition_rows = kinds.iter().filter(|&&k| k == RowKind::Transition).count();
    let max_transitions = (total / 15).max((10.0 * scale).ceil() as usize);
    if transition_rows > max_transitions {
        return false;
    }

    // Count contiguous thumb runs, bridging up to 2px anti-aliased transitions.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < kinds.len() {
        if kinds[i] == RowKind::Thumb {
            let start = i;
            let mut end = i;
            let mut j = i + 1;
            while j < kinds.len() {
                if kinds[j] == RowKind::Thumb {
                    end = j;
                    j += 1;
                } else if j + 1 < kinds.len() && kinds[j] == RowKind::Transition && kinds[j + 1] == RowKind::Thumb {
                    end = j + 1;
                    j += 2;
                } else {
                    break;
                }
            }
            runs.push((start, end));
            i = end + 1;
        } else {
            i += 1;
        }
    }

    if runs.len() != 1 {
        return false;
    }
    let (run_start, run_end) = runs[0];
    let thumb_h = run_end - run_start + 1;
    let min_thumb = (10.0 * scale).round().max(8.0) as usize;
    if thumb_h < min_thumb || thumb_h * 100 >= total * 97 {
        return false;
    }

    // Verify the interior of the thumb has a coherent color distinct from the track.
    let cap = (thumb_h / 5).min((6.0 * scale).ceil() as usize);
    let inner_start = run_start + cap;
    let inner_end = run_end.saturating_sub(cap);
    let inner_colors: Vec<[u8; 3]> = thumb_colors
        .iter()
        .filter(|&&(idx, _)| idx >= inner_start && idx <= inner_end)
        .map(|&(_, c)| c)
        .collect();
    if inner_colors.is_empty() {
        return false;
    }
    let thumb_med = median_rgb(&inner_colors);
    if rgb_dist(thumb_med, track_l).min(rgb_dist(thumb_med, track_r)) < 24 {
        return false;
    }
    let thumb_uniform = inner_colors
        .iter()
        .filter(|&&c| rgb_dist(c, thumb_med) <= 24)
        .count();
    thumb_uniform * 100 >= inner_colors.len() * 85
}

/// Verifies whether a candidate bottom edge strip contains a native horizontal browser scrollbar.
pub fn is_horizontal_scrollbar_strip(strip: &BgraImage, scale: f32) -> bool {
    let w = strip.width as usize;
    let h = strip.height as usize;
    if h < 8 || w < h * 4 {
        return false;
    }
    // Transpose the horizontal strip (w x h) into a vertical strip (h x w) and reuse the verifier.
    let mut transposed = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let dst = (x * h + y) * 4;
            transposed[dst..dst + 4].copy_from_slice(&strip.bgra[src..src + 4]);
        }
    }
    let img = BgraImage {
        width: h as u32,
        height: w as u32,
        bgra: transposed,
    };
    is_vertical_scrollbar_strip(&img, scale)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stillpoint_capture::{CaptureBackend, CpuFrozenDesktop};
    use stillpoint_windows::ElevationStatus;

    fn make_vertical_strip(
        w: u32,
        h: u32,
        track: [u8; 3],
        thumb: Option<(u32, u32, [u8; 3])>,
    ) -> BgraImage {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let mut col = track;
                if let Some((t0, t1, tc)) = thumb {
                    let margin = (w / 5).max(2);
                    if y >= t0 && y < t1 && x >= margin && x < w - margin {
                        col = tc;
                    }
                }
                let off = ((y * w + x) * 4) as usize;
                bgra[off] = col[2];
                bgra[off + 1] = col[1];
                bgra[off + 2] = col[0];
                bgra[off + 3] = 255;
            }
        }
        BgraImage { width: w, height: h, bgra }
    }

    #[test]
    fn scrollbar_detector_accepts_classic_and_fluent_scrollbars_at_1x_and_2x() {
        // Dark Chrome/Edge scrollbar at 1x (15px) and 2x (30px)
        let dark_1x = make_vertical_strip(15, 600, [44, 44, 44], Some((40, 160, [130, 130, 130])));
        assert!(is_vertical_scrollbar_strip(&dark_1x, 1.0));

        let dark_2x = make_vertical_strip(30, 1200, [36, 36, 36], Some((80, 320, [120, 120, 120])));
        assert!(is_vertical_scrollbar_strip(&dark_2x, 2.0));

        // Light classic scrollbar at 1x
        let light_1x = make_vertical_strip(15, 600, [241, 241, 241], Some((200, 380, [193, 193, 193])));
        assert!(is_vertical_scrollbar_strip(&light_1x, 1.0));

        // Vertical scrollbar when a horizontal scrollbar is also present (bottom corner square + bottom arrow above it)
        let mut with_corner = make_vertical_strip(15, 600, [44, 44, 44], Some((40, 160, [130, 130, 130])));
        for y in 570..585u32 {
            for x in 4..11u32 {
                let off = ((y * 15 + x) * 4) as usize;
                with_corner.bgra[off..off + 4].copy_from_slice(&[140, 140, 140, 255]);
            }
        }
        assert!(is_vertical_scrollbar_strip(&with_corner, 1.0));

        // Thin 12-DIP Gecko scrollbar at 2x (24px) with translucent track over a sticky header
        let mut thin_translucent = make_vertical_strip(24, 1500, [18, 51, 142], Some((60, 320, [111, 131, 185])));
        for y in 0..140u32 {
            for x in 0..24u32 {
                if x < 5 || x >= 19 {
                    let off = ((y * 24 + x) * 4) as usize;
                    thin_translucent.bgra[off..off + 4].copy_from_slice(&[29, 9, 9, 255]);
                }
            }
        }
        assert!(is_vertical_scrollbar_strip(&thin_translucent, 2.0));

        // Horizontal scrollbar at 1x (transpose)
        let mut h_bgra = vec![0u8; (600 * 15 * 4) as usize];
        for y in 0..15u32 {
            for x in 0..600u32 {
                let col = if x >= 40 && x < 220 && y >= 3 && y < 12 {
                    [130u8, 130, 130]
                } else {
                    [44u8, 44, 44]
                };
                let off = ((y * 600 + x) * 4) as usize;
                h_bgra[off..off + 4].copy_from_slice(&[col[2], col[1], col[0], 255]);
            }
        }
        let horiz = BgraImage { width: 600, height: 15, bgra: h_bgra };
        assert!(is_horizontal_scrollbar_strip(&horiz, 1.0));
    }

    #[test]
    fn scrollbar_detector_rejects_plain_backgrounds_and_webpage_content() {
        // Solid background (overflow: hidden / no scrollbar)
        let solid = make_vertical_strip(15, 600, [31, 31, 31], None);
        assert!(!is_vertical_scrollbar_strip(&solid, 1.0));

        // Multiple separate icons/buttons along right edge (2+ runs -> NOT a scrollbar)
        let mut multi = make_vertical_strip(15, 600, [240, 240, 240], Some((60, 120, [80, 80, 80])));
        for y in 260..320u32 {
            for x in 3..12u32 {
                let off = ((y * 15 + x) * 4) as usize;
                multi.bgra[off..off + 4].copy_from_slice(&[80, 80, 80, 255]);
            }
        }
        assert!(!is_vertical_scrollbar_strip(&multi, 1.0));

        // High-contrast vertical photo/gradient strip (margins not uniform)
        let mut grad = vec![0u8; (15 * 600 * 4) as usize];
        for y in 0..600u32 {
            for x in 0..15u32 {
                let off = ((y * 15 + x) * 4) as usize;
                let v = ((y * 255) / 600) as u8;
                grad[off..off + 4].copy_from_slice(&[v, 255 - v, (x * 15) as u8, 255]);
            }
        }
        let grad_img = BgraImage { width: 15, height: 600, bgra: grad };
        assert!(!is_vertical_scrollbar_strip(&grad_img, 1.0));
    }

    #[test]
    fn nested_target_contracts_inside_content_expands_on_chrome_and_cycles_with_tab() {
        let vb = Rect::new(0, 0, 1600, 1000);
        let frozen = FrozenDesktop::Cpu {
            desktop: CpuFrozenDesktop {
                virtual_bounds: vb,
                image: BgraImage {
                    width: 1600,
                    height: 1000,
                    bgra: vec![40; 1600 * 1000 * 4],
                },
            },
            backend: CaptureBackend::GdiBitBlt,
        };
        let browser_win = Rect::new(100, 50, 1300, 900);
        let content_vp = Rect::new(104, 170, 1280, 896);
        let behind_win = Rect::new(50, 20, 1400, 950);
        let snapshot = WindowSnapshot {
            windows: vec![
                DetectedWindow {
                    hwnd: 10,
                    pid: 100,
                    bounds: browser_win,
                    raw_rect: browser_win,
                    used_dwm_bounds: true,
                    is_maximized: false,
                    elevation: ElevationStatus::Normal,
                },
                DetectedWindow {
                    hwnd: 20,
                    pid: 200,
                    bounds: behind_win,
                    raw_rect: behind_win,
                    used_dwm_bounds: true,
                    is_maximized: false,
                    elevation: ElevationStatus::Normal,
                },
            ],
            stats: Default::default(),
        };

        let mut cache = BrowserTargetCache::new(&frozen);
        cache.seed(10, vec![content_vp]);
        cache.seed(20, vec![]);

        // Cursor over browser toolbar/tabs -> full browser window
        let t_chrome = cache.resolve_target(&snapshot, vb, Point::new(500, 90), 0, true).unwrap();
        assert_eq!(t_chrome.rect, browser_win);
        assert!(!t_chrome.is_browser_content);
        assert_eq!(t_chrome.hwnd, 10);

        // Cursor moves into rendered webpage -> contracts to content viewport
        let t_content = cache.resolve_target(&snapshot, vb, Point::new(500, 400), 0, true).unwrap();
        assert_eq!(t_content.rect, content_vp);
        assert!(t_content.is_browser_content);
        assert_eq!(t_content.hwnd, 10);

        // Cursor moves over right scrollbar strip -> expands back to full browser window
        let t_sb = cache.resolve_target(&snapshot, vb, Point::new(1290, 400), 0, true).unwrap();
        assert_eq!(t_sb.rect, browser_win);
        assert!(!t_sb.is_browser_content);

        // Tab cycling inside webpage: content -> full browser window -> window behind
        let t_tab1 = cache.resolve_target(&snapshot, vb, Point::new(500, 400), 1, true).unwrap();
        assert_eq!(t_tab1.rect, browser_win);
        assert!(!t_tab1.is_browser_content);

        let t_tab2 = cache.resolve_target(&snapshot, vb, Point::new(500, 400), 2, true).unwrap();
        assert_eq!(t_tab2.rect, behind_win);
        assert!(!t_tab2.is_browser_content);
        assert_eq!(t_tab2.hwnd, 20);

        // Disabled mode (e.g. recording/scrolling) always selects full window
        let t_off = cache.resolve_target(&snapshot, vb, Point::new(500, 400), 0, false).unwrap();
        assert_eq!(t_off.rect, browser_win);
        assert!(!t_off.is_browser_content);
    }
}
