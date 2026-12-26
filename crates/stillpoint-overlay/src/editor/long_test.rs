//! The editor with the longest picture that scrolling capture makes, through real window messages.

use super::*;
use std::time::Instant;

/// The number of its row is written into every pixel, and each column has its own shade.
fn numbered(w: u32, h: u32) -> BgraImage {
    let mut bgra = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        for x in 0..w {
            // Large, dark blocks that stay visible when the picture is made small
            let block = if (x / 200 + y / 500) % 2 == 0 { 60 } else { 200 };
            bgra.extend_from_slice(&[y as u8, (y >> 8) as u8, block, 255]);
        }
    }
    BgraImage { width: w, height: h, bgra }
}

fn with_editor(image: BgraImage, dir: &Path, f: impl FnOnce(HWND, *mut EditorState)) {
    let opts = EditorLaunchOptions { initial_image: Some(image), default_dir: Some(dir.to_path_buf()), dark_theme: Some(true), ..Default::default() };
    let (hwnd, state) = create_editor_state(opts, false).unwrap();
    let raw = Box::into_raw(state);
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize) };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(hwnd, raw)));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(raw));
    }
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

fn screen(st: &mut EditorState) -> BgraImage {
    st.render_frame(false);
    let (width, height, bgra) = st.gpu.readback_backbuffer_bgra().unwrap();
    BgraImage { width, height, bgra }
}

fn pixel(i: &BgraImage, x: u32, y: u32) -> [u8; 3] {
    let at = (y as usize * i.width as usize + x as usize) * 4;
    [i.bgra[at], i.bgra[at + 1], i.bgra[at + 2]]
}

/// As if somebody had pulled at the frame. Tests do not depend on the screen of the computer then.
fn resize(hwnd: HWND, (w, h): (i32, i32)) {
    unsafe { SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
}

/// The colour that is drawn at a point of the picture, which has to be in view.
fn seen(st: &EditorState, s: &BgraImage, at: PointF) -> [u8; 3] {
    let ((ox, oy), c) = (st.image_origin(), st.canvas_rect());
    let (x, y) = (ox + at.x * st.zoom, oy + at.y * st.zoom);
    assert!(x >= c.left && x < c.right && y >= c.top && y < c.bottom, "{at:?} is at {x}, {y}, outside of {c:?}");
    pixel(s, x as u32, y as u32)
}

/// The editor's window on a screen of 1024 x 768, and others whose free space is odd or even.
const WINDOWS: [(i32, i32); 4] = [(942, 662), (1201, 900), (1200, 901), (1801, 1003)];

/// At 100 % one pixel of the picture is one pixel of the screen, whatever the size of the window.
#[test]
fn at_full_size_nothing_is_blurred() {
    for (w, h) in [(300u32, 200u32), (301, 201)] {
        // Black and white in turn, so that the smallest shift gives grey.
        let image = BgraImage { width: w, height: h, bgra: (0..w * h).flat_map(|i| [[0, 0, 0, 255], [255; 4]][((i % w + i / w) % 2) as usize]).collect() };
        with_editor(image.clone(), &std::env::temp_dir(), |hwnd, raw| {
            for size in WINDOWS {
                resize(hwnd, size);
                let st = unsafe { &mut *raw };
                st.zoom_to(1.0);
                let s = screen(st);
                // The corners are rounded or under something else.
                for (x, y) in (20..h - 20).flat_map(|y| (20..w - 20).map(move |x| (x, y))) {
                    assert_eq!(seen(st, &s, PointF::new(x as f32, y as f32)), pixel(&image, x, y), "{w} x {h}, window {size:?}, at {x}, {y}");
                }
            }
        });
    }
}

/// The same picture once as one texture and once in tiles.
#[test]
fn tiles_look_like_one_texture() {
    let (w, h) = (2600, 3700);
    let mut seed = 7u32;
    // Even noise, so that nothing but a seam can make one row or column stand out.
    let mut noise = numbered(w, h);
    for p in noise.bgra.chunks_exact_mut(4) {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        p[..3].copy_from_slice(&seed.to_le_bytes()[..3]);
    }
    // Soft waves: scaling cannot change them, but whatever is in the wrong place differs.
    let wave = |at: u32, length: f32| (at as f32 * std::f32::consts::TAU / length).sin();
    let mut waves = numbered(w, h);
    for (i, p) in waves.bgra.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        p[..3].copy_from_slice(&[128.0 + 120.0 * wave(x, 130.0), 128.0 + 120.0 * wave(y, 130.0), 128.0 + 60.0 * (wave(x, 170.0) + wave(y, 190.0))].map(|v| v.round() as u8));
    }
    std::thread::scope(|s| {
        for (image, soft) in [(noise, false), (waves, true)] {
            s.spawn(move || with_editor(image, &std::env::temp_dir(), |hwnd, raw| WINDOWS.iter().for_each(|size| compare_tiles(hwnd, raw, *size, soft))));
        }
    });
}

fn compare_tiles(hwnd: HWND, raw: *mut EditorState, size: (i32, i32), soft: bool) {
    resize(hwnd, size);
    let st = unsafe { &mut *raw };
    let software = crate::is_software(&st.gpu.d3d_device);
    // At 0.083 the picture ends between two pixels of the screen.
    for zoom in [0.07, 0.083, 0.21, 0.5, 0.73, 1.0, 1.7, 3.0] {
        for (dx, dy) in [(0.0, 0.0), (-310.3, 477.6)] {
            (st.zoom, st.auto_fit, st.pan_x, st.pan_y) = (zoom, false, dx, dy);
            let one = screen(st);
            let texture = st.gpu.image_bitmap.take();
            assert!(texture.is_some());
            st.gpu.tiles = Some(Default::default());
            let tiles = screen(st);
            (st.gpu.image_bitmap, st.gpu.tiles) = (texture, None);
            let width = one.width as usize;
            let ((ox, oy), (w, h)) = (st.image_origin(), st.image_size_f());
            let (right, bottom) = (ox + w * zoom, oy + h * zoom);
            let (mut most, mut outermost, mut rows, mut columns) = (0, 0, vec![0u64; one.height as usize], vec![0u64; width]);
            for (i, (a, b)) in one.bgra.iter().zip(&tiles.bgra).enumerate() {
                let d = a.abs_diff(*b);
                let (x, y) = ((i / 4 % width) as f32, (i / 4 / width) as f32);
                // Where the picture ends within a pixel of the screen
                let last = x == right.floor() && right.fract() > 0.0 || y == bottom.floor() && bottom.fract() > 0.0;
                let m = if last { &mut outermost } else { &mut most };
                *m = d.max(*m);
                rows[i / 4 / width] += d as u64;
                columns[i / 4 % width] += d as u64;
            }
            let place = format!("window {size:?}, zoom {zoom}, moved by {dx}, soft {soft}");
            let allowed = match zoom {
                // Whole pixels stay whole pixels.
                1.0 | 3.0 => 0,
                _ if soft => 2,
                // Between two pixels. The software renderer has fewer steps there, which only the
                // hard edges of noise show.
                1.7 => if software { 6 } else { 2 },
                // Smaller, smooth scaling begins at another place in each bitmap. In noise that is
                // seen everywhere, so a single pixel says nothing.
                _ => 255,
            };
            assert!(most <= allowed, "{place}: a pixel differs by {most}, not {allowed} at most");
            // There, the last pixel of a reduced tile is the mean of fewer rows.
            assert!(outermost <= if soft { 4 } else { 255 }, "{place}: an outermost pixel differs by {outermost}");
            // A seam would be one row or column that differs more than the others do.
            for (what, mut sums, across) in [("row", rows, width), ("column", columns, one.height as usize)] {
                sums.sort_unstable();
                let mean = |sum: u64| sum as f64 / across as f64 / 4.0;
                let (usual, worst) = (mean(sums[sums.len() * 9 / 10]), mean(sums[sums.len() - 1]));
                assert!(worst < usual * 1.75 + 1.0, "{place}: a {what} differs by {worst:.1}, others by {usual:.1}");
            }
        }
    }
}

#[test]
fn a_picture_of_sixty_thousand_rows_can_be_edited() {
    let dir = std::env::temp_dir().join(format!("stillpoint-long-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (w, h) = (2000u32, 60_000u32);
    let whole = numbered(w, h);
    with_editor(whole.clone(), &dir, |hwnd, raw| {
        // Each message has its own access to the state, as in the program.
        #[allow(clippy::mut_from_ref)]
        fn at<'a>(raw: *mut EditorState) -> &'a mut EditorState {
            unsafe { &mut *raw }
        }
        let time = |what: &str, from: Instant| println!("LONG {what}: {:.0} ms", from.elapsed().as_secs_f64() * 1000.0);
        let send = |msg: u32, wp: usize, lp: isize| {
            let _ = unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(LPARAM(lp))) };
        };
        // The row under the middle of the window, read from what is drawn.
        let row_shown = || {
            let st = at(raw);
            let s = screen(st);
            let p = Point::new(s.width as i32 / 2, s.height as i32 / 2);
            let want = st.screen_to_img(p).y;
            let [low, high, _] = pixel(&s, p.x as u32, p.y as u32);
            (want as i32, low as i32 + high as i32 * 256)
        };
        let check_row = |what: &str| {
            let (want, got) = row_shown();
            assert!((want - got).abs() <= 2, "{what}: row {got} instead of {want}");
            want
        };

        // Opens at full width, at the top, and not as a thread in the middle.
        let st = at(raw);
        assert!(st.gpu.image_bitmap.is_none() && st.gpu.tiles.is_some());
        assert!(st.first_row().abs() < 0.5 && st.zoom > 0.3, "zoom {} at row {}", st.zoom, st.first_row());
        let t = Instant::now();
        screen(st);
        time("first picture", t);
        // Keys and the wheel.
        send(WM_KEYDOWN, VK_NEXT.0 as usize, 0);
        assert!(at(raw).first_row() > 300.0);
        send(WM_KEYDOWN, VK_END.0 as usize, 0);
        let c = at(raw).canvas_rect();
        let last = at(raw).screen_to_img(Point::new(0, c.bottom as i32)).y;
        assert!((last - h as f32).abs() < 4.0, "ends at row {last}");
        let mut middle = POINT { x: at(raw).gpu.width as i32 / 2, y: at(raw).gpu.height as i32 / 2 };
        let _ = unsafe { ClientToScreen(hwnd, &mut middle) };
        let place = (middle.y as isize & 0xffff) << 16 | middle.x as isize & 0xffff;
        send(WM_MOUSEWHEEL, 120 << 16, place);
        assert!(at(raw).first_row() < last, "the wheel scrolls");
        let zoom = at(raw).zoom;
        send(WM_MOUSEWHEEL, 120 << 16 | MK_CONTROL, place);
        assert!(at(raw).zoom > zoom, "and zooms with Ctrl");
        // Everywhere the right rows are drawn, at every zoom.
        let mut most = 0f64;
        for z in [1.0, 2.0, 0.6] {
            let st = at(raw);
            st.zoom_to(z);
            for part in 0..5 {
                let st = at(raw);
                st.scroll_by(-1e7);
                st.scroll_by(part as f32 * h as f32 * z / 5.0);
                check_row(&format!("zoom {z}, part {part}"));
                most = most.max(at(raw).gpu.tiles.as_ref().unwrap().megabytes());
            }
        }
        println!("LONG tiles: up to {most:.0} MB on the graphics card");
        assert!(most < 260.0, "{most} MB");
        // The bar: drag to the middle.
        let st = at(raw);
        st.zoom_to(1.0);
        st.scroll_by(-1e7);
        let b = st.scroll_bar().unwrap();
        let (x, y) = (b.x as isize, (b.thumb.0 + b.thumb.1) as isize / 2);
        send(WM_LBUTTONDOWN, 1, y << 16 | x);
        send(WM_MOUSEMOVE, 1, (((b.track.0 + b.track.1) / 2.0) as isize) << 16 | x);
        send(WM_LBUTTONUP, 0, (((b.track.0 + b.track.1) / 2.0) as isize) << 16 | x);
        let row = check_row("after dragging the bar");
        assert!((row - h as i32 / 2).abs() < 800, "at {row}");
        assert!(at(raw).doc.is_empty(), "nothing was drawn by it");
        // All of it at once, quickly after the first time.
        let st = at(raw);
        let t = Instant::now();
        st.handle_action(EditorAction::ZoomFit);
        let s = screen(st);
        time("the whole picture", t);
        let cr = st.canvas_rect();
        assert!(h as f32 * st.zoom <= cr.bottom - cr.top + 1.0, "zoom {}", st.zoom);
        let (ox, oy) = st.image_origin();
        let reds: Vec<u8> = (0..20).map(|i| pixel(&s, (ox + 8.0 * st.zoom) as u32 + 1, (oy + (i as f32 * 3000.0 + 1500.0) * st.zoom) as u32)[2]).collect();
        assert!(reds.iter().all(|r| (55..=205).contains(r)), "{reds:?}");

        // Marks near the end, one of each kind that changes pixels.
        let st = at(raw);
        let solid = RectF::normalized(100.0, 55_000.0, 400.0, 55_100.0);
        st.doc.add_item(REDACT_SWATCHES[0], 0.0, AnnotationShape::Redact { rect: solid, mode: RedactMode::Opaque });
        st.doc.add_item(INK_PALETTE[0], 12.0, AnnotationShape::Redact { rect: RectF::normalized(600.0, 20.0, 900.0, 59_900.0), mode: RedactMode::VisualBlur });
        st.doc.add_item(INK_PALETTE[1], 10.0, AnnotationShape::Line { start: PointF::new(1500.0, 100.0), end: PointF::new(1500.0, 59_000.0) });
        st.doc.select(None);
        st.mark_edited();
        st.zoom_to(1.0);
        st.scroll_by(-1e7);
        st.scroll_by(54_800.0);
        let colour = [REDACT_SWATCHES[0].b, REDACT_SWATCHES[0].g, REDACT_SWATCHES[0].r];
        let before = (at(raw).gpu.width as i32, at(raw).gpu.height as i32);
        // In a small window, the left part of the picture is out of view until it is moved.
        for size in [WINDOWS[0], WINDOWS[3], before] {
            resize(hwnd, size);
            let st = at(raw);
            st.scroll_by(-1e7);
            st.scroll_by(54_800.0);
            let c = st.canvas_rect();
            st.pan_x = 0.0;
            st.pan_x = (c.left + c.right) / 2.0 - 250.0 - st.image_origin().0;
            let s = screen(st);
            assert_eq!(seen(st, &s, PointF::new(250.0, 55_050.0)), colour, "the mark is where it belongs, window {size:?}");
            for (x, y) in [(98.0, 55_050.0), (402.0, 55_050.0), (250.0, 54_998.0), (250.0, 55_102.0)] {
                assert_eq!(seen(st, &s, PointF::new(x, y)), pixel(&whole, x as u32, y as u32), "and nowhere else, window {size:?}");
            }
        }
        let st = at(raw);
        st.pan_x = 0.0;
        let t = Instant::now();
        let png = dir.join("long.png");
        st.save_flattened_to(&png, false);
        time("saving as PNG with marks", t);
        assert!(!st.has_unsaved_edits, "{}", st.status_text);
        let t = Instant::now();
        let back = BgraImage::load_from_file(&png).unwrap();
        time("opening it", t);
        assert_eq!((back.width, back.height), (w, h));
        assert_eq!(pixel(&back, 101, 55_099), colour);
        assert_eq!(pixel(&back, 99, 55_099), pixel(&whole, 99, 55_099));
        let ink = [INK_PALETTE[1].b, INK_PALETTE[1].g, INK_PALETTE[1].r];
        for y in [200, 4095, 4096, 16_384, 30_000, 58_900] {
            assert_eq!(pixel(&back, 1500, y), ink, "the line at row {y}");
            assert_eq!(pixel(&back, 1600, y), pixel(&whole, 1600, y));
        }
        // Blurred: the edge between two blocks is soft.
        assert!((80..180).contains(&pixel(&back, 799, 30_100)[2]), "{:?}", pixel(&back, 799, 30_100));
        drop(back);

        // Cropping across the end of one texture, and back.
        let st = at(raw);
        st.handle_action(EditorAction::SelectTool(ToolKind::Crop));
        assert!(st.zoom == 1.0, "it stays where it was");
        st.pending_crop = Some(RectF::normalized(50.0, 10_000.0, 1950.0, 40_000.0));
        let t = Instant::now();
        send(WM_KEYDOWN, VK_RETURN.0 as usize, 0);
        time("cropping", t);
        let st = at(raw);
        assert_eq!(st.image_dims(), (1900, 30_000));
        assert!(st.first_row().abs() < 0.5);
        assert_eq!(pixel(st.image.as_ref().unwrap(), 0, 0), pixel(&whole, 50, 10_000));
        let other: usize = st.image.as_ref().unwrap().bgra.len();
        for ext in ["jpg", "bmp"] {
            let t = Instant::now();
            let path = dir.join(format!("part.{ext}"));
            st.save_flattened_to(&path, false);
            time(&format!("saving {} MB as {ext} with marks", other / 1_000_000), t);
            let back = BgraImage::load_from_file(&path).unwrap_or_else(|e| panic!("{e}, {}", st.status_text));
            assert_eq!((back.width, back.height), (1900, 30_000));
            assert!(pixel(&back, 1700, 29_990)[2].abs_diff(pixel(&whole, 1750, 39_990)[2]) < 9);
        }
        let t = Instant::now();
        st.handle_action(EditorAction::Undo);
        time("taking the crop back", t);
        assert!(st.image.as_ref().unwrap().bgra == whole.bgra, "the picture is back");
        assert_eq!(st.doc.len(), 3);
        // As for copying, in half the size.
        st.handle_action(EditorAction::SetExportSize(50));
        let t = Instant::now();
        let small = st.export_image().unwrap();
        time("half the size", t);
        assert_eq!((small.width, small.height), (1000, 30_000));
        assert_eq!(pixel(&small, 120, 27_525), colour);
    });
    std::fs::remove_dir_all(&dir).unwrap();
}
