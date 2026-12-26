//! Deterministic CPU annotation compositor & irreversible opaque redaction pass.
//!
//! Security guarantee:
//! `RedactMode::Opaque` overwrites every pixel strictly inside the redaction
//! rectangle with an exact opaque RGB value (`alpha = 255`, zero blending with
//! the original pixel). `enforce_opaque_redactions` can also be invoked as a
//! final post-pass after Direct2D/DirectWrite export so GPU anti-aliasing or
//! blending can NEVER leak underlying pixels through an opaque redaction box.

use stillpoint_output::BgraImage;

use crate::{
    AnnotationDocument, AnnotationItem, AnnotationShape, ColorRgba, PointF, RectF, RedactMode,
    point_to_segment_dist,
};

#[inline]
fn blend_pixel(buf: &mut [u8], width: usize, height: usize, x: i32, y: i32, c: ColorRgba, cov: f32) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 || cov <= 0.0 {
        return;
    }
    let alpha = ((c.a as f32 / 255.0) * cov).clamp(0.0, 1.0);
    let idx = (y as usize * width + x as usize) * 4;
    let inv = 1.0 - alpha;
    buf[idx] = (c.b as f32 * alpha + buf[idx] as f32 * inv).round() as u8;
    buf[idx + 1] = (c.g as f32 * alpha + buf[idx + 1] as f32 * inv).round() as u8;
    buf[idx + 2] = (c.r as f32 * alpha + buf[idx + 2] as f32 * inv).round() as u8;
    buf[idx + 3] = 255;
}

/// Overwrites every pixel inside `rect` with an exact opaque solid color.
/// Zero blending with original pixels — mathematically irreversible.
pub fn fill_opaque_rect(img: &mut BgraImage, rect: RectF, color: ColorRgba) {
    let w = img.width as i32;
    let h = img.height as i32;
    let x0 = (rect.left.floor() as i32).clamp(0, w);
    let y0 = (rect.top.floor() as i32).clamp(0, h);
    let x1 = (rect.right.ceil() as i32).clamp(0, w);
    let y1 = (rect.bottom.ceil() as i32).clamp(0, h);
    let stride = img.width as usize;

    for y in y0..y1 {
        let row = y as usize * stride;
        for x in x0..x1 {
            let idx = (row + x as usize) * 4;
            img.bgra[idx] = color.b;
            img.bgra[idx + 1] = color.g;
            img.bgra[idx + 2] = color.r;
            img.bgra[idx + 3] = 255;
        }
    }
}

/// Applies a separable multi-pass box blur inside `rect` (clearly labeled
/// visual-only softening, NOT a substitute for opaque redaction).
pub fn apply_visual_blur_rect(img: &mut BgraImage, rect: RectF, radius: i32) {
    let w = img.width as i32;
    let h = img.height as i32;
    let x0 = (rect.left.floor() as i32).clamp(0, w);
    let y0 = (rect.top.floor() as i32).clamp(0, h);
    let x1 = (rect.right.ceil() as i32).clamp(0, w);
    let y1 = (rect.bottom.ceil() as i32).clamp(0, h);
    let rw = (x1 - x0) as usize;
    let rh = (y1 - y0) as usize;
    if rw < 2 || rh < 2 {
        return;
    }

    let r = radius.clamp(2, 18) as usize;
    let row = img.width as usize * 4;
    let (left, bytes) = (x0 as usize * 4, rw * 4);
    // Three passes of a box blur come close to a Gaussian one. Each reaches `r` rows further, so
    // a band needs that many more on both sides, as they were before.
    let reach = 3 * r;
    let mut above: Vec<u8> = Vec::new();
    for top in (0..rh).step_by(BLUR_BAND) {
        let end = (top + BLUR_BAND).min(rh);
        let below = (end + reach).min(rh);
        let line = |y: usize| (y0 as usize + y) * row + left;
        let mut patch = std::mem::take(&mut above);
        let before = patch.len() / bytes;
        for y in top..below {
            patch.extend_from_slice(&img.bgra[line(y)..line(y) + bytes]);
        }
        let keep = before + (end - top);
        above = patch[keep.saturating_sub(reach) * bytes..keep * bytes].to_vec();
        let mut tmp = vec![0u8; patch.len()];
        for _ in 0..3 {
            for (from, to) in patch.chunks_exact(bytes).zip(tmp.chunks_exact_mut(bytes)) {
                box_blur(from, to, 1, r);
            }
            box_blur(&tmp, &mut patch, rw, r);
        }
        for y in top..end {
            let from = (before + y - top) * bytes;
            img.bgra[line(y)..line(y) + bytes].copy_from_slice(&patch[from..from + bytes]);
        }
    }
}

/// Rows that are blurred at once, so that the memory needed does not depend on the height.
const BLUR_BAND: usize = 1024;

/// Every pixel becomes the mean of itself and up to `r` neighbours on both sides. With `across` 1
/// they are beside each other, and with the width of the picture above each other.
fn box_blur(from: &[u8], to: &mut [u8], across: usize, r: usize) {
    let count = from.len() / 4 / across;
    let mut sums = vec![[0u32; 3]; across];
    let add = |sums: &mut [[u32; 3]], i: usize, sign: u32| {
        for (sum, p) in sums.iter_mut().zip(from[i * across * 4..].chunks_exact(4)) {
            (0..3).for_each(|c| sum[c] = sum[c].wrapping_add(sign.wrapping_mul(p[c] as u32)));
        }
    };
    (0..r.min(count)).for_each(|i| add(&mut sums, i, 1));
    for (i, out) in to.chunks_exact_mut(across * 4).enumerate() {
        if i + r < count {
            add(&mut sums, i + r, 1);
        }
        if i > r {
            add(&mut sums, i - r - 1, u32::MAX);
        }
        let n = ((i + r).min(count - 1) - i.saturating_sub(r) + 1) as u32;
        for (p, sum) in out.chunks_exact_mut(4).zip(&sums) {
            p.copy_from_slice(&[(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8, 255]);
        }
    }
}

fn draw_segment_aa(img: &mut BgraImage, a: PointF, b: PointF, thickness: f32, color: ColorRgba) {
    let w = img.width as usize;
    let h = img.height as usize;
    let half = (thickness * 0.5).max(0.75);
    let pad = half + 1.5;
    let x0 = (a.x.min(b.x) - pad).floor() as i32;
    let y0 = (a.y.min(b.y) - pad).floor() as i32;
    let x1 = (a.x.max(b.x) + pad).ceil() as i32;
    let y1 = (a.y.max(b.y) + pad).ceil() as i32;

    for y in y0.max(0)..=y1.min(h as i32 - 1) {
        for x in x0.max(0)..=x1.min(w as i32 - 1) {
            let d = point_to_segment_dist(PointF::new(x as f32 + 0.5, y as f32 + 0.5), a, b);
            let cov = (half + 0.75 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(&mut img.bgra, w, h, x, y, color, cov);
            }
        }
    }
}

fn draw_filled_triangle(img: &mut BgraImage, p0: PointF, p1: PointF, p2: PointF, color: ColorRgba) {
    let w = img.width as usize;
    let h = img.height as usize;
    let x0 = p0.x.min(p1.x).min(p2.x).floor() as i32 - 1;
    let y0 = p0.y.min(p1.y).min(p2.y).floor() as i32 - 1;
    let x1 = p0.x.max(p1.x).max(p2.x).ceil() as i32 + 1;
    let y1 = p0.y.max(p1.y).max(p2.y).ceil() as i32 + 1;

    let edge = |a: PointF, b: PointF, c: PointF| (c.x - a.x) * (b.y - a.y) - (c.y - a.y) * (b.x - a.x);
    let area = edge(p0, p1, p2);
    if area.abs() < 1e-4 {
        return;
    }

    for y in y0.max(0)..=y1.min(h as i32 - 1) {
        for x in x0.max(0)..=x1.min(w as i32 - 1) {
            let p = PointF::new(x as f32 + 0.5, y as f32 + 0.5);
            let w0 = edge(p1, p2, p);
            let w1 = edge(p2, p0, p);
            let w2 = edge(p0, p1, p);
            let inside = if area > 0.0 {
                w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0
            } else {
                w0 <= 0.0 && w1 <= 0.0 && w2 <= 0.0
            };
            if inside {
                blend_pixel(&mut img.bgra, w, h, x, y, color, 1.0);
            }
        }
    }
}

/// Computes the 3 vertices of a crisp proportional arrowhead pointing from `start` to `end`.
pub fn arrow_head_vertices(
    start: PointF,
    end: PointF,
    stroke_width: f32,
) -> Option<(PointF, PointF, PointF, PointF)> {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = (dx * dx + dy * dy).sqrt();
    if !len.is_finite() || len < 2.0 {
        return None;
    }
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;
    // Never panic when `len * 0.65 < 12.0` (short drags 2..18 px): scale arrowhead
    // proportionally to the arrow length while keeping normal arrows >= 12 px.
    let head_len = (stroke_width * 4.2).max(12.0).min(len * 0.65).max(1.5);
    let head_half_w = head_len * 0.48;
    let base = PointF::new(end.x - ux * head_len, end.y - uy * head_len);
    let shaft_end = PointF::new(end.x - ux * (head_len * 0.72), end.y - uy * (head_len * 0.72));
    let left = PointF::new(base.x + px * head_half_w, base.y + py * head_half_w);
    let right = PointF::new(base.x - px * head_half_w, base.y - py * head_half_w);
    Some((shaft_end, end, left, right))
}

fn draw_rect_shape(img: &mut BgraImage, rect: RectF, thickness: f32, color: ColorRgba, filled: bool) {
    let w = img.width as usize;
    let h = img.height as usize;
    if filled {
        let mut fill_col = color;
        fill_col.a = 64;
        let x0 = (rect.left.floor() as i32).max(0);
        let y0 = (rect.top.floor() as i32).max(0);
        let x1 = (rect.right.ceil() as i32).min(w as i32);
        let y1 = (rect.bottom.ceil() as i32).min(h as i32);
        for y in y0..y1 {
            for x in x0..x1 {
                blend_pixel(&mut img.bgra, w, h, x, y, fill_col, 1.0);
            }
        }
    }
    let tl = PointF::new(rect.left, rect.top);
    let tr = PointF::new(rect.right, rect.top);
    let br = PointF::new(rect.right, rect.bottom);
    let bl = PointF::new(rect.left, rect.bottom);
    draw_segment_aa(img, tl, tr, thickness, color);
    draw_segment_aa(img, tr, br, thickness, color);
    draw_segment_aa(img, br, bl, thickness, color);
    draw_segment_aa(img, bl, tl, thickness, color);
}

fn draw_ellipse_shape(img: &mut BgraImage, rect: RectF, thickness: f32, color: ColorRgba) {
    let w = img.width as usize;
    let h = img.height as usize;
    let cx = (rect.left + rect.right) * 0.5;
    let cy = (rect.top + rect.bottom) * 0.5;
    let rx = (rect.width() * 0.5).max(1.0);
    let ry = (rect.height() * 0.5).max(1.0);
    let half = (thickness * 0.5).max(0.75);
    let pad = half + 2.0;

    let x0 = (rect.left - pad).floor() as i32;
    let y0 = (rect.top - pad).floor() as i32;
    let x1 = (rect.right + pad).ceil() as i32;
    let y1 = (rect.bottom + pad).ceil() as i32;

    for y in y0.max(0)..=y1.min(h as i32 - 1) {
        for x in x0.max(0)..=x1.min(w as i32 - 1) {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let nx = dx / rx;
            let ny = dy / ry;
            let r_norm = (nx * nx + ny * ny).sqrt();
            if r_norm < 1e-4 {
                continue;
            }
            // Approximate Euclidean distance to ellipse boundary via gradient magnitude
            let gx = nx / rx;
            let gy = ny / ry;
            let g_len = (gx * gx + gy * gy).sqrt().max(1e-5);
            let dist = ((r_norm - 1.0).abs() * r_norm) / g_len;
            let cov = (half + 0.75 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(&mut img.bgra, w, h, x, y, color, cov);
            }
        }
    }
}

fn draw_filled_circle(img: &mut BgraImage, center: PointF, radius: f32, color: ColorRgba) {
    let w = img.width as usize;
    let h = img.height as usize;
    let x0 = (center.x - radius - 1.5).floor() as i32;
    let y0 = (center.y - radius - 1.5).floor() as i32;
    let x1 = (center.x + radius + 1.5).ceil() as i32;
    let y1 = (center.y + radius + 1.5).ceil() as i32;
    for y in y0.max(0)..=y1.min(h as i32 - 1) {
        for x in x0.max(0)..=x1.min(w as i32 - 1) {
            let d = PointF::new(x as f32 + 0.5, y as f32 + 0.5).dist(center);
            let cov = (radius + 0.75 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(&mut img.bgra, w, h, x, y, color, cov);
            }
        }
    }
}

/// Minimal 5×7 bitmap glyph lookup for CPU-only fallback rendering (Direct2D/DirectWrite
/// handles interactive & GPU export text, while this keeps CPU flattening self-contained).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x0E, 0x11, 0x01, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' | 'a' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' | 'b' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' | 'c' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' | 'd' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' | 'e' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' | 'f' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' | 'g' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' | 'h' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' | 'i' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' | 'j' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' | 'k' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' | 'l' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' | 'm' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' | 'n' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' | 'o' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' | 'p' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' | 'q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' | 'r' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' | 's' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' | 't' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' | 'u' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' | 'v' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' | 'w' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' | 'x' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' | 'y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' | 'z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        ' ' => [0x00; 7],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F],
    }
}

fn draw_bitmap_text(img: &mut BgraImage, origin: PointF, text: &str, scale_px: i32, color: ColorRgba) {
    let s = scale_px.max(1);
    let w = img.width as usize;
    let h = img.height as usize;
    for (line_idx, line) in text.split('\n').enumerate() {
        let base_y = origin.y.round() as i32 + line_idx as i32 * (9 * s);
        for (ci, ch) in line.chars().enumerate() {
            let base_x = origin.x.round() as i32 + ci as i32 * (6 * s);
            let rows = glyph_5x7(ch);
            for (ry, bits) in rows.iter().enumerate() {
                for rx in 0..5 {
                    if (bits & (1 << (4 - rx))) != 0 {
                        for dy in 0..s {
                            for dx in 0..s {
                                blend_pixel(
                                    &mut img.bgra,
                                    w,
                                    h,
                                    base_x + rx * s + dx,
                                    base_y + ry as i32 * s + dy,
                                    color,
                                    1.0,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn rasterize_item(img: &mut BgraImage, item: &AnnotationItem) {
    match &item.shape {
        AnnotationShape::Arrow { start, end } => {
            if let Some((shaft_end, tip, left, right)) =
                arrow_head_vertices(*start, *end, item.stroke_width)
            {
                draw_segment_aa(img, *start, shaft_end, item.stroke_width, item.color);
                draw_filled_triangle(img, tip, left, right, item.color);
            } else {
                draw_segment_aa(img, *start, *end, item.stroke_width, item.color);
            }
        }
        AnnotationShape::Line { start, end } => {
            draw_segment_aa(img, *start, *end, item.stroke_width, item.color);
        }
        AnnotationShape::Rect { rect, filled } => {
            draw_rect_shape(img, *rect, item.stroke_width, item.color, *filled);
        }
        AnnotationShape::Ellipse { rect } => {
            draw_ellipse_shape(img, *rect, item.stroke_width, item.color);
        }
        AnnotationShape::Pen { points } => {
            for seg in points.windows(2) {
                draw_segment_aa(img, seg[0], seg[1], item.stroke_width, item.color);
            }
        }
        AnnotationShape::Highlight { points } => {
            let mut hl = item.color;
            hl.a = 96; // ~38% translucent highlighter
            for seg in points.windows(2) {
                draw_segment_aa(img, seg[0], seg[1], item.stroke_width, hl);
            }
        }
        AnnotationShape::Text {
            origin,
            text,
            font_px,
            with_pill,
        } => {
            if text.is_empty() {
                return;
            }
            if *with_pill {
                let b = item.bounds();
                let x0 = (b.left.floor() as i32).max(0);
                let y0 = (b.top.floor() as i32).max(0);
                let x1 = (b.right.ceil() as i32).min(img.width as i32);
                let y1 = (b.bottom.ceil() as i32).min(img.height as i32);
                let pill = ColorRgba::rgba(14, 18, 26, 220);
                let w = img.width as usize;
                let h = img.height as usize;
                for y in y0..y1 {
                    for x in x0..x1 {
                        blend_pixel(&mut img.bgra, w, h, x, y, pill, 1.0);
                    }
                }
            }
            let s = (*font_px / 7.5).round() as i32;
            draw_bitmap_text(
                img,
                PointF::new(origin.x + 6.0, origin.y + 4.0),
                text,
                s,
                item.color,
            );
        }
        AnnotationShape::Step {
            center,
            number,
            radius_px,
        } => {
            draw_filled_circle(img, *center, *radius_px + 2.0, ColorRgba::rgb(9, 13, 20));
            draw_filled_circle(img, *center, *radius_px, item.color);
            let txt = number.to_string();
            let s = (*radius_px / 8.0).round().max(1.0) as i32;
            let tw = txt.len() as f32 * 6.0 * s as f32;
            let th = 7.0 * s as f32;
            draw_bitmap_text(
                img,
                PointF::new(center.x - tw * 0.5 + 1.0, center.y - th * 0.5),
                &txt,
                s,
                ColorRgba::rgb(255, 255, 255),
            );
        }
        AnnotationShape::Redact { rect, mode } => match mode {
            RedactMode::Opaque => fill_opaque_rect(img, *rect, item.color),
            RedactMode::VisualBlur => {
                let rad = if item.stroke_width >= 4.0 {
                    item.stroke_width.round() as i32
                } else {
                    10
                };
                apply_visual_blur_rect(img, *rect, rad);
            }
        },
    }
}

/// Pre-pass that irreversibly overwrites every base-image pixel inside any
/// `RedactMode::Opaque` box BEFORE annotations are composited. Guarantees that
/// even if a user places a callout or arrow above a redaction in Z-order, zero
/// original underlying screenshot pixels exist anywhere under the redaction.
pub fn purge_base_under_opaque_redactions(img: &mut BgraImage, doc: &AnnotationDocument) {
    for item in doc.items() {
        if let AnnotationShape::Redact {
            rect,
            mode: RedactMode::Opaque,
        } = item.shape
        {
            fill_opaque_rect(img, rect, item.color);
        }
    }
}

/// Flattens an `AnnotationDocument` onto a copy of `base` in exact Z-order,
/// guaranteeing that opaque redactions irreversibly overwrite every original
/// pixel and every lower-Z annotation in their bounds.
pub fn flatten_annotations(base: &BgraImage, doc: &AnnotationDocument) -> BgraImage {
    let mut out = base.clone();
    purge_base_under_opaque_redactions(&mut out, doc);
    for item in doc.items() {
        rasterize_item(&mut out, item);
    }
    out
}

/// Final security post-pass: guarantees every `RedactMode::Opaque` box strictly
/// overwrites all covered pixels with exact solid RGB values (`alpha=255`).
pub fn enforce_opaque_redactions(img: &mut BgraImage, doc: &AnnotationDocument) {
    for item in doc.items() {
        if let AnnotationShape::Redact {
            rect,
            mode: RedactMode::Opaque,
        } = item.shape
        {
            fill_opaque_rect(img, rect, item.color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HandleKind, INK_PALETTE, REDACT_SWATCHES, StrokePreset};

    fn synthetic_high_contrast_image(w: u32, h: u32) -> BgraImage {
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 13 + y * 7) % 256) as u8;
                let g = ((x * 5 + y * 19) % 256) as u8;
                let b = ((x ^ y) % 256) as u8;
                bgra.extend_from_slice(&[b, g, r, 255]);
            }
        }
        BgraImage {
            width: w,
            height: h,
            bgra,
        }
    }

    /// The definition, without any shortcut.
    fn plain_blur(img: &mut BgraImage, (x0, y0, x1, y1): (usize, usize, usize, usize), r: usize) {
        let at = |x: usize, y: usize| (y * img.width as usize + x) * 4;
        for _ in 0..3 {
            for down in [false, true] {
                let from = img.bgra.clone();
                for y in y0..y1 {
                    for x in x0..x1 {
                        let (i, lo, hi) = if down { (y, y0, y1) } else { (x, x0, x1) };
                        let near = i.saturating_sub(r).max(lo)..(i + r + 1).min(hi);
                        for c in 0..3 {
                            let sum: u32 = near.clone().map(|k| from[if down { at(x, k) } else { at(k, y) } + c] as u32).sum();
                            img.bgra[at(x, y) + c] = (sum / near.len() as u32) as u8;
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn blur_in_bands_is_the_plain_blur() {
        // Higher than two bands, with a last one that is lower than the reach.
        for (h, rect) in [(2300, (3, 5, 37, 5 + 2 * BLUR_BAND + 9)), (60, (0, 0, 40, 60)), (60, (10, 20, 13, 24))] {
            for r in [2, 7, 18] {
                let start = synthetic_high_contrast_image(40, h);
                let (mut want, mut got) = (start.clone(), start);
                plain_blur(&mut want, rect, r);
                apply_visual_blur_rect(&mut got, RectF::normalized(rect.0 as f32, rect.1 as f32, rect.2 as f32, rect.3 as f32), r as i32);
                assert!(got.bgra == want.bgra, "{h} rows, {rect:?}, radius {r}");
            }
        }
    }

    #[test]
    fn opaque_redaction_irreversibly_destroys_all_covered_pixels() {
        let base = synthetic_high_contrast_image(200, 120);
        let redact_rect = RectF::normalized(40.0, 30.0, 140.0, 80.0);
        let redact_color = REDACT_SWATCHES[0]; // #090D14

        let mut doc = AnnotationDocument::new();
        doc.add_item(
            redact_color,
            1.0,
            AnnotationShape::Redact {
                rect: redact_rect,
                mode: RedactMode::Opaque,
            },
        );

        let flattened = flatten_annotations(&base, &doc);
        let stride = flattened.width as usize;

        // Every single pixel inside [40..140, 30..80] MUST equal exact solid redact_color
        for y in 30..80usize {
            for x in 40..140usize {
                let off = (y * stride + x) * 4;
                assert_eq!(
                    &flattened.bgra[off..off + 4],
                    &[redact_color.b, redact_color.g, redact_color.r, 255],
                    "Pixel ({x},{y}) inside opaque redaction leaked original data!"
                );
            }
        }

        // Pixels outside the redaction box MUST remain 100% untouched
        let outside_off = (10 * stride + 10) * 4;
        assert_eq!(
            &flattened.bgra[outside_off..outside_off + 4],
            &base.bgra[outside_off..outside_off + 4]
        );

        // Verify PNG round-trip preserves exact bit-identical opaque redaction
        let png_bytes = flattened.encode_png().unwrap();
        let decoded = BgraImage::decode_png(&png_bytes).unwrap();
        for y in 30..80usize {
            for x in 40..140usize {
                let off = (y * stride + x) * 4;
                assert_eq!(
                    &decoded.bgra[off..off + 4],
                    &[redact_color.b, redact_color.g, redact_color.r, 255],
                    "Decoded PNG pixel ({x},{y}) differed from opaque redaction!"
                );
            }
        }
    }

    #[test]
    fn undo_redo_edit_move_resize_and_step_numbering_work_accurately() {
        let mut doc = AnnotationDocument::new();
        assert!(!doc.can_undo());

        let arrow_id = doc.add_item(
            INK_PALETTE[0],
            4.0,
            AnnotationShape::Arrow {
                start: PointF::new(10.0, 10.0),
                end: PointF::new(110.0, 60.0),
            },
        );
        let step1 = doc.add_step(PointF::new(50.0, 50.0), INK_PALETTE[1], 16.0);
        let step2 = doc.add_step(PointF::new(100.0, 50.0), INK_PALETTE[1], 16.0);
        assert_eq!(doc.len(), 3);
        assert_eq!(doc.next_step_number(), 3);

        // Hit-test topmost finds step2
        assert_eq!(doc.hit_test_topmost(PointF::new(100.0, 50.0), 6.0), Some(step2));
        // Hit-test arrow shaft (away from step1 at (50, 50))
        assert_eq!(doc.hit_test_topmost(PointF::new(25.0, 17.5), 8.0), Some(arrow_id));

        // Select arrow, move, and drag its End handle
        doc.select(Some(arrow_id));
        doc.push_undo_snapshot();
        doc.selected_item_mut().unwrap().translate(20.0, 10.0);
        doc.selected_item_mut()
            .unwrap()
            .drag_handle(HandleKind::End, PointF::new(180.0, 90.0));
        assert!(doc.set_selected_color(INK_PALETTE[3]));
        assert!(doc.set_selected_preset(StrokePreset::Large, 1.0));

        // Undo color/preset/move/step2 cleanly
        assert!(doc.undo()); // undo preset
        assert!(doc.undo()); // undo color
        assert!(doc.undo()); // undo move+handle
        assert!(doc.undo()); // undo step2
        assert_eq!(doc.len(), 2);
        assert_eq!(doc.next_step_number(), 2);

        // Redo restores step2
        assert!(doc.redo());
        assert_eq!(doc.len(), 3);
        assert_eq!(doc.next_step_number(), 3);

        // Delete step1
        doc.select(Some(step1));
        assert!(doc.delete_selected());
        assert_eq!(doc.len(), 2);
    }

    #[test]
    fn short_and_degenerate_arrows_never_panic() {
        // Regression test for the Stage 2 Image Editor crash (0xc0000409) where dragging
        // an arrow between 2..18 px called clamp(12.0, len * 0.65) with min > max.
        let origin = PointF::new(100.0, 100.0);
        for d in [0.0f32, 0.5, 1.9, 2.0, 2.1, 3.0, 5.0, 10.0, 18.0, 18.4, 18.5, 50.0, 300.0] {
            let res = arrow_head_vertices(origin, PointF::new(100.0 + d, 100.0), 4.0);
            if d < 2.0 {
                assert!(res.is_none());
            } else {
                assert!(res.is_some(), "Expected valid arrowhead for len={d}");
            }
        }
        assert!(arrow_head_vertices(origin, PointF::new(f32::NAN, 100.0), 4.0).is_none());
    }

    #[test]
    fn flatten_renders_arrow_rect_text_and_visual_blur_without_panicking() {
        let base = synthetic_high_contrast_image(300, 200);
        let mut doc = AnnotationDocument::new();
        doc.add_item(
            INK_PALETTE[0],
            4.0,
            AnnotationShape::Arrow {
                start: PointF::new(20.0, 20.0),
                end: PointF::new(140.0, 90.0),
            },
        );
        doc.add_item(
            INK_PALETTE[1],
            3.0,
            AnnotationShape::Rect {
                rect: RectF::normalized(150.0, 20.0, 260.0, 100.0),
                filled: false,
            },
        );
        doc.add_item(
            INK_PALETTE[4],
            3.0,
            AnnotationShape::Text {
                origin: PointF::new(30.0, 130.0),
                text: "STEP 1: OK".into(),
                font_px: 18.0,
                with_pill: true,
            },
        );
        doc.add_item(
            REDACT_SWATCHES[0],
            1.0,
            AnnotationShape::Redact {
                rect: RectF::normalized(180.0, 120.0, 280.0, 180.0),
                mode: RedactMode::VisualBlur,
            },
        );
        let out = flatten_annotations(&base, &doc);
        assert_eq!(out.width, 300);
        assert_eq!(out.height, 200);
        assert_ne!(out.bgra, base.bgra);
    }

    #[test]
    fn z_order_reordering_and_anchor_stable_resizing_behave_predictably() {
        use crate::{ToolKind, ToolSizing, ZOrderAction};

        let mut doc = AnnotationDocument::new();
        let a = doc.add_item(
            INK_PALETTE[0],
            4.0,
            AnnotationShape::Rect {
                rect: RectF::normalized(10.0, 10.0, 100.0, 80.0),
                filled: true,
            },
        );
        let b = doc.add_item(
            INK_PALETTE[1],
            4.0,
            AnnotationShape::Rect {
                rect: RectF::normalized(40.0, 30.0, 140.0, 110.0),
                filled: true,
            },
        );
        let c = doc.add_item(
            INK_PALETTE[2],
            4.0,
            AnnotationShape::Step {
                center: PointF::new(60.0, 50.0),
                number: 1,
                radius_px: 17.0,
            },
        );
        assert_eq!(doc.selected_z_position(), Some((2, 3)));
        assert!(doc.reorder_selected(ZOrderAction::SendToBack));
        assert_eq!(doc.items()[0].id, c);
        assert!(doc.reorder_selected(ZOrderAction::BringForward));
        assert_eq!(doc.items()[1].id, c);
        assert!(doc.reorder_selected(ZOrderAction::BringToFront));
        assert_eq!(doc.items()[2].id, c);
        assert!(doc.reorder_selected(ZOrderAction::SendBackward));
        assert_eq!(doc.items()[1].id, c);
        assert!(doc.undo());
        assert_eq!(doc.items()[2].id, c);

        // Anchor-stable flip: drag TopLeft of `a` (10,10)-(100,80) past Right (150, 120)
        doc.select(Some(a));
        let orig = doc.selected_item().unwrap().clone();
        doc.selected_item_mut().unwrap().drag_handle_from_origin(
            &orig,
            HandleKind::TopLeft,
            PointF::new(150.0, 120.0),
            false,
        );
        if let AnnotationShape::Rect { rect, .. } = doc.selected_item().unwrap().shape {
            assert_eq!(rect.left, 100.0);
            assert_eq!(rect.top, 80.0);
            assert_eq!(rect.right, 150.0);
            assert_eq!(rect.bottom, 120.0);
        } else {
            panic!("Expected Rect");
        }

        // Contextual sizing replaces S/M/L cleanly
        let mut sizing = ToolSizing::default();
        let spec = sizing.spec_for_tool(ToolKind::Arrow, RedactMode::Opaque).unwrap();
        assert_eq!(spec.value, 4.0);
        assert_eq!(spec.value_from_fraction(0.5), 13.0);
        sizing.set_for_tool(ToolKind::Text, RedactMode::Opaque, 32.0);
        assert_eq!(sizing.font_px, 32.0);

        // Cycle selection across all 3 items
        doc.select(Some(b));
        let next = doc.cycle_selection(true);
        assert!(next.is_some());
    }

    #[test]
    fn opaque_redaction_respects_z_order_while_eliminating_base_pixels() {
        let base_a = synthetic_high_contrast_image(160, 120);
        // Second completely different base image inside the same redaction region
        let mut base_b = base_a.clone();
        for y in 20..100usize {
            for x in 20..140usize {
                let off = (y * 160 + x) * 4;
                base_b.bgra[off] = 250;
                base_b.bgra[off + 1] = 10;
                base_b.bgra[off + 2] = 240;
            }
        }

        let mut doc = AnnotationDocument::new();
        // Item below redaction
        doc.add_item(
            INK_PALETTE[3],
            5.0,
            AnnotationShape::Rect {
                rect: RectF::normalized(30.0, 30.0, 130.0, 90.0),
                filled: true,
            },
        );
        // Opaque redaction in middle
        let redact_rect = RectF::normalized(20.0, 20.0, 140.0, 100.0);
        doc.add_item(
            REDACT_SWATCHES[0],
            1.0,
            AnnotationShape::Redact {
                rect: redact_rect,
                mode: RedactMode::Opaque,
            },
        );
        // Item deliberately placed ABOVE redaction (e.g. an arrow pointing onto it)
        doc.add_item(
            INK_PALETTE[0],
            4.0,
            AnnotationShape::Arrow {
                start: PointF::new(40.0, 60.0),
                end: PointF::new(110.0, 60.0),
            },
        );

        let out_a = flatten_annotations(&base_a, &doc);
        let out_b = flatten_annotations(&base_b, &doc);

        // Every single pixel inside the redaction box MUST be 100% identical regardless
        // of the underlying secret image (`base_a` vs `base_b`) — mathematical proof of zero leakage!
        for y in 20..100usize {
            for x in 20..140usize {
                let off = (y * 160 + x) * 4;
                assert_eq!(
                    &out_a.bgra[off..off + 4],
                    &out_b.bgra[off..off + 4],
                    "Base image difference leaked into redacted region at ({x},{y})!"
                );
            }
        }
    }
}
