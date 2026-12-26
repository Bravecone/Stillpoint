//! Draws the canvas and the [`viewfinder`] layout. Lengths written as numbers are DIP; `u` turns
//! them into pixels.

use super::*;

/// Colours of the approved design. Neutral greys, so that the window does not tint how the
/// picture looks. Blue means chosen or kept; Copy is the only solid button.
struct Palette {
    canvas: D2D1_COLOR_F,
    panel: D2D1_COLOR_F,
    well: D2D1_COLOR_F,
    raise: D2D1_COLOR_F,
    line: D2D1_COLOR_F,
    ink: D2D1_COLOR_F,
    dim: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    on: D2D1_COLOR_F,
    solid: D2D1_COLOR_F,
    solid_hover: D2D1_COLOR_F,
    on_solid: D2D1_COLOR_F,
}

impl Palette {
    fn new(dark: bool) -> Self {
        let c = |hex: u32| rgba_f((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 1.0);
        if dark {
            Self {
                canvas: c(0x19191b),
                panel: c(0x252528),
                well: c(0x1f1f21),
                raise: c(0x36363a),
                line: c(0x3a3a3f),
                ink: c(0xf3f3f4),
                dim: c(0xa9a9b0),
                accent: c(0x58bdff),
                on: rgba_f(88, 189, 255, 0.16),
                solid: c(0xf3f3f4),
                solid_hover: c(0xdadadb),
                on_solid: c(0x19191b),
            }
        } else {
            Self {
                canvas: c(0xe6e6e8),
                panel: c(0xfdfdfd),
                well: c(0xf4f4f5),
                raise: c(0xe7e7ea),
                line: c(0xd2d2d7),
                ink: c(0x1b1b1d),
                dim: c(0x5d5d65),
                accent: c(0x0878c9),
                on: rgba_f(8, 120, 201, 0.12),
                solid: c(0x1b1b1d),
                solid_hover: c(0x363638),
                on_solid: c(0xffffff),
            }
        }
    }
}

struct Brushes {
    canvas: ID2D1SolidColorBrush,
    panel: ID2D1SolidColorBrush,
    well: ID2D1SolidColorBrush,
    raise: ID2D1SolidColorBrush,
    line: ID2D1SolidColorBrush,
    ink: ID2D1SolidColorBrush,
    dim: ID2D1SolidColorBrush,
    accent: ID2D1SolidColorBrush,
    on: ID2D1SolidColorBrush,
    solid: ID2D1SolidColorBrush,
    solid_hover: ID2D1SolidColorBrush,
    on_solid: ID2D1SolidColorBrush,
    white: ID2D1SolidColorBrush,
    shadow: ID2D1SolidColorBrush,
    /// Dark line around frames and handles, so they show on any picture.
    halo: ID2D1SolidColorBrush,
    /// Over the part a crop removes.
    scrim: ID2D1SolidColorBrush,
    close: ID2D1SolidColorBrush,
}

/// Where text starts in its box.
#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Center,
    Right,
}

/// Everything needed to draw one frame.
struct Painter<'a> {
    gpu: &'a EditorGpu,
    b: Brushes,
    scale: f32,
}

fn area(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left as f32,
        top: r.top as f32,
        right: r.right as f32,
        bottom: r.bottom as f32,
    }
}

fn inflated(r: D2D_RECT_F, by: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left - by,
        top: r.top - by,
        right: r.right + by,
        bottom: r.bottom + by,
    }
}

impl<'a> Painter<'a> {
    fn new(gpu: &'a EditorGpu, dark: bool, scale: f32) -> windows::core::Result<Self> {
        let p = Palette::new(dark);
        let brush = |c: D2D1_COLOR_F| unsafe { gpu.ctx.CreateSolidColorBrush(&c, None) };
        let b = Brushes {
            canvas: brush(p.canvas)?,
            panel: brush(p.panel)?,
            well: brush(p.well)?,
            raise: brush(p.raise)?,
            line: brush(p.line)?,
            ink: brush(p.ink)?,
            dim: brush(p.dim)?,
            accent: brush(p.accent)?,
            on: brush(p.on)?,
            solid: brush(p.solid)?,
            solid_hover: brush(p.solid_hover)?,
            on_solid: brush(p.on_solid)?,
            white: brush(rgba_f(255, 255, 255, 1.0))?,
            shadow: brush(rgba_f(0, 0, 0, if dark { 0.04 } else { 0.012 }))?,
            halo: brush(rgba_f(9, 13, 20, 0.7))?,
            scrim: brush(rgba_f(8, 11, 17, 0.62))?,
            close: brush(rgba_f(196, 43, 28, 1.0))?,
        };
        Ok(Self { gpu, b, scale })
    }

    fn u(&self, dip: f32) -> f32 {
        dip * self.scale
    }

    fn fill(&self, r: D2D_RECT_F, radius: f32, brush: &ID2D1SolidColorBrush) {
        let radius = self.u(radius);
        let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius };
        unsafe { self.gpu.ctx.FillRoundedRectangle(&rr, brush) };
    }

    fn outline(&self, r: D2D_RECT_F, radius: f32, width: f32, brush: &ID2D1SolidColorBrush) {
        let radius = self.u(radius);
        let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius };
        unsafe { self.gpu.ctx.DrawRoundedRectangle(&rr, brush, self.u(width), None) };
    }

    fn stroke(&self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), width: f32, brush: &ID2D1SolidColorBrush) {
        let (a, b) = (Vector2 { X: x0, Y: y0 }, Vector2 { X: x1, Y: y1 });
        unsafe { self.gpu.ctx.DrawLine(a, b, brush, width, None) };
    }

    /// A floating surface with a soft shadow.
    fn card(&self, r: D2D_RECT_F, radius: f32) {
        for step in 1..=9 {
            let by = step as f32 * 1.7;
            let mut s = inflated(r, self.u(by));
            s.top += self.u(5.0);
            s.bottom += self.u(5.0);
            self.fill(s, radius + by, &self.b.shadow);
        }
        self.fill(r, radius, &self.b.panel);
    }

    fn icon(&self, icon: IconKind, r: D2D_RECT_F, size: f32, ink: &ID2D1SolidColorBrush, accent: &ID2D1SolidColorBrush) {
        // `draw_icon` fills two thirds of its box.
        let half = self.u(size) * 0.75;
        let (cx, cy) = ((r.left + r.right) * 0.5, (r.top + r.bottom) * 0.5);
        let r = D2D_RECT_F { left: cx - half, top: cy - half, right: cx + half, bottom: cy + half };
        draw_icon(&self.gpu.d2d_factory, &self.gpu.ctx, icon, r, ink, accent, self.gpu.round_stroke.as_ref());
    }

    /// One line of text in the middle of the box's height; too long, it ends in dots.
    fn text(&self, text: &str, r: D2D_RECT_F, (size, bold): (f32, bool), align: Align, brush: &ID2D1SolidColorBrush) {
        let Some(f) = create_ui_text_format(&self.gpu.dwrite, self.u(size), bold, align == Align::Center) else {
            return;
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            if align == Align::Right {
                let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING);
            }
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            if let Ok(dots) = self.gpu.dwrite.CreateEllipsisTrimmingSign(&f) {
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                };
                let _ = f.SetTrimming(&trim, &dots);
            }
            self.gpu.ctx.DrawText(&wide, &f, &r, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    /// Text over several lines, from the top of the box.
    fn paragraph(&self, text: &str, r: D2D_RECT_F, size: f32, align: Align, brush: &ID2D1SolidColorBrush) {
        let Some(f) = create_ui_text_format(&self.gpu.dwrite, self.u(size), false, align == Align::Center) else {
            return;
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            self.gpu.ctx.DrawText(&wide, &f, &r, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    /// Width of one line in pixels.
    fn measure(&self, text: &str, (size, bold): (f32, bool)) -> f32 {
        let guess = text.chars().count() as f32 * self.u(size) * 0.55;
        let Some(f) = create_ui_text_format(&self.gpu.dwrite, self.u(size), bold, false) else {
            return guess;
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe {
            match self.gpu.dwrite.CreateTextLayout(&wide, &f, 10_000.0, 100.0) {
                Ok(l) if l.GetMetrics(&mut m).is_ok() => m.widthIncludingTrailingWhitespace.ceil(),
                _ => guess,
            }
        }
    }
}

impl EditorState {
    pub(super) fn render(&mut self) {
        self.render_frame(true);
    }

    /// One picture of a playing recording. Waits for the screen, so that it runs evenly.
    pub(super) fn play_and_render(&mut self) {
        let began = std::time::Instant::now();
        self.play_on(stillpoint_record::now());
        self.render_frame(false);
        let _ = unsafe { self.gpu.swap_chain.Present(1, DXGI_PRESENT(0)) };
        // A covered window does not wait for the screen.
        let least = std::time::Duration::from_millis(4);
        std::thread::sleep(least.saturating_sub(began.elapsed()));
    }

    /// Draws one frame. Without `present` the picture stays in the back buffer to be read.
    pub(super) fn render_frame(&mut self, present: bool) {
        if self.gpu.target_bitmap.is_none() {
            return;
        }
        self.refresh_layout();
        if let (Some(c), Some(s)) = (&mut self.clip, self.layout.strip) {
            let count = (s.film.width() as f32 / self.scale / 80.0).round().clamp(4.0, 40.0) as usize;
            c.want_film(self.hwnd, count, s.film.height() as u32);
        }
        let Ok(p) = Painter::new(&self.gpu, self.dark, self.scale) else {
            return;
        };
        unsafe {
            self.gpu.ctx.BeginDraw();
            self.gpu.ctx.Clear(Some(&Palette::new(self.dark).canvas));
            self.gpu.ctx.PushAxisAlignedClip(&area(self.layout.stage), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        self.draw_stage(&p);
        unsafe { self.gpu.ctx.PopAxisAlignedClip() };

        self.draw_title(&p);
        self.draw_time(&p);
        for card in &self.layout.cards {
            p.card(area(*card), 13.0);
        }
        self.draw_welcome(&p);
        self.draw_controls(&p, false);
        self.draw_notice(&p);
        if let Some(m) = self.layout.menu {
            p.card(area(m), 12.0);
            p.outline(area(m), 12.0, 1.0, &p.b.line);
            self.draw_controls(&p, true);
        }
        self.draw_tooltip(&p);

        unsafe {
            let _ = self.gpu.ctx.EndDraw(None, None);
            if present {
                let _ = self.gpu.swap_chain.Present(0, DXGI_PRESENT(0));
            }
        }
    }

    /// The picture, its marks, and the crop.
    fn draw_stage(&self, p: &Painter) {
        if !self.is_open() {
            return;
        }
        let (gpu, ctx, sc) = (&self.gpu, &self.gpu.ctx, self.scale);
        let (ox, oy) = self.image_origin();
        let on_screen = |r: RectF| D2D_RECT_F {
            left: ox + r.left * self.zoom,
            top: oy + r.top * self.zoom,
            right: ox + r.right * self.zoom,
            bottom: oy + r.bottom * self.zoom,
        };
        let (w, h) = self.image_size_f();
        let whole = on_screen(RectF::normalized(0.0, 0.0, w, h));
        let dst = on_screen(self.view());
        unsafe {
            ctx.PushAxisAlignedClip(&dst, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let how = if self.zoom >= 2.0 {
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
            } else if self.zoom < 1.0 {
                // Smooths small pictures of large screens, where plain linear drops lines.
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC
            } else {
                D2D1_INTERPOLATION_MODE_LINEAR
            };
            if let Some(bmp) = self.clip.as_ref().map_or(gpu.image_bitmap.as_ref(), |c| c.bitmap()) {
                ctx.DrawBitmap(bmp, Some(&whole), 1.0, how, None, None);
            } else if let (Some(tiles), Some(image)) = (&gpu.tiles, &self.image) {
                let stage = area(self.layout.stage);
                let visible = D2D_RECT_F { left: dst.left.max(stage.left), top: dst.top.max(stage.top), right: dst.right.min(stage.right), bottom: dst.bottom.min(stage.bottom) };
                tiles.draw(gpu, image, (ox, oy), self.zoom, visible, how);
            }
        }
        let draft = self.current_draft_item();
        for item in self.doc.visible().chain(&draft) {
            draw_annotation_d2d(
                &gpu.d2d_factory,
                ctx,
                &gpu.dwrite,
                item,
                ox,
                oy,
                self.zoom,
                gpu.round_stroke.as_ref(),
                false,
                self.editing_text_id == Some(item.id),
                sc,
            );
        }
        let crop = self.crop_region().map(on_screen);
        if let Some(c) = crop {
            for r in [
                D2D_RECT_F { bottom: c.top, ..dst },
                D2D_RECT_F { top: c.bottom, ..dst },
                D2D_RECT_F { top: c.top, bottom: c.bottom, right: c.left, ..dst },
                D2D_RECT_F { top: c.top, bottom: c.bottom, left: c.right, ..dst },
            ] {
                unsafe { ctx.FillRectangle(&r, &p.b.scrim) };
            }
        }
        unsafe { ctx.PopAxisAlignedClip() };

        if let Some(b) = self.scroll_bar() {
            let line = |(top, bottom): (f32, f32), wide: f32| D2D_RECT_F { left: b.x - p.u(wide), top, right: b.x + p.u(wide), bottom };
            p.fill(line(b.track, 3.5), 3.5, &p.b.halo);
            p.fill(line(b.thumb, 3.5), 3.5, if matches!(self.drag, CanvasDrag::ScrollBar { .. }) { &p.b.accent } else { &p.b.white });
        }
        // Outside the clip, so that frames at the edge of the picture stay whole.
        if let Some(c) = crop {
            self.draw_crop_frame(p, c);
            return;
        }
        if let Some(item) = self.doc.visible().find(|i| Some(i.id) == self.hovered_item_id) {
            if self.doc.selected_id() != Some(item.id) {
                p.outline(inflated(on_screen(item.bounds()), p.u(4.0)), 3.0, 1.5, &p.b.accent);
            }
        }
        if let Some(item) = self.doc.selected_item().filter(|i| self.doc.is_there(i)) {
            if !matches!(item.shape, AnnotationShape::Arrow { .. } | AnnotationShape::Line { .. }) {
                let r = on_screen(item.bounds());
                p.outline(r, 0.0, 3.0, &p.b.halo);
                p.outline(r, 0.0, 1.5, &p.b.accent);
            }
            for (_, at) in item.handles() {
                let dot = |radius: f32| D2D1_ELLIPSE {
                    point: Vector2 { X: ox + at.x * self.zoom, Y: oy + at.y * self.zoom },
                    radiusX: p.u(radius),
                    radiusY: p.u(radius),
                };
                unsafe {
                    ctx.FillEllipse(&dot(6.5), &p.b.halo);
                    ctx.FillEllipse(&dot(5.5), &p.b.accent);
                    ctx.FillEllipse(&dot(4.0), &p.b.white);
                }
            }
        }
    }

    /// Thirds, a thin frame, brackets at the corners, and bars on the sides to pull.
    fn draw_crop_frame(&self, p: &Painter, c: D2D_RECT_F) {
        let (w, h) = (c.right - c.left, c.bottom - c.top);
        if self.drag.is_crop() && w > p.u(60.0) && h > p.u(60.0) {
            let opacity = unsafe { p.b.white.GetOpacity() };
            unsafe { p.b.white.SetOpacity(0.4) };
            for third in [1.0, 2.0] {
                let (x, y) = (c.left + w * third / 3.0, c.top + h * third / 3.0);
                p.stroke((x, c.top), (x, c.bottom), 1.0, &p.b.white);
                p.stroke((c.left, y), (c.right, y), 1.0, &p.b.white);
            }
            unsafe { p.b.white.SetOpacity(opacity) };
        }
        p.outline(c, 0.0, 1.0, &p.b.white);
        // The marks lie on the outer side of the frame, clear of the picture that is kept.
        let len = p.u(20.0).min(w * 0.4).min(h * 0.4).max(p.u(4.0));
        let o = p.u(1.5);
        let corners = [(c.left - o, c.top - o, 1.0, 1.0), (c.right + o, c.top - o, -1.0, 1.0),
            (c.left - o, c.bottom + o, 1.0, -1.0), (c.right + o, c.bottom + o, -1.0, -1.0)];
        for (width, brush) in [(5.0, &p.b.halo), (3.0, &p.b.white)] {
            let (width, half) = (p.u(width), p.u(1.5));
            for (x, y, dx, dy) in corners {
                p.stroke((x - half * dx, y), (x + len * dx, y), width, brush);
                p.stroke((x, y - half * dy), (x, y + len * dy), width, brush);
            }
            let bar = p.u(9.0);
            if w > len * 2.0 + bar * 4.0 {
                let x = (c.left + c.right) * 0.5;
                p.stroke((x - bar, c.top - o), (x + bar, c.top - o), width, brush);
                p.stroke((x - bar, c.bottom + o), (x + bar, c.bottom + o), width, brush);
            }
            if h > len * 2.0 + bar * 4.0 {
                let y = (c.top + c.bottom) * 0.5;
                p.stroke((c.left - o, y - bar), (c.left - o, y + bar), width, brush);
                p.stroke((c.right + o, y - bar), (c.right + o, y + bar), width, brush);
            }
        }
    }

    fn draw_title(&self, p: &Painter) {
        unsafe { self.gpu.ctx.FillRectangle(&area(self.layout.title_bar), &p.b.canvas) };
        let r = area(self.layout.name);
        let name = if self.has_unsaved_edits {
            format!("{UNSAVED_TITLE_MARK}{}", self.display_name())
        } else {
            self.display_name()
        };
        let (iw, ih) = self.image_dims();
        // In a narrow window the name matters more than the size.
        let dims = if iw > 0 && self.gpu.width as f32 / self.scale > 900.0 {
            let length = self.result_time().map(|t| format!(", {}", clip::clock(t.1, 1)));
            format!("{iw} × {ih}{}", length.unwrap_or_default())
        } else {
            String::new()
        };
        let font = (14.0, true);
        let dims_w = if dims.is_empty() { 0.0 } else { p.measure(&dims, (12.5, false)) + p.u(12.0) };
        let end = (r.left + p.measure(&name, font) + 1.0).min(r.right - dims_w);
        if end <= r.left {
            return;
        }
        p.text(&name, D2D_RECT_F { right: end, ..r }, font, Align::Left, &p.b.ink);
        p.text(&dims, D2D_RECT_F { left: end + p.u(10.0), ..r }, (12.5, false), Align::Left, &p.b.dim);
    }

    /// The film with its scale, what is cut out, the blue ends, and the clock.
    fn draw_time(&self, p: &Painter) {
        let (Some(s), Some(c)) = (self.layout.strip, &self.clip) else { return };
        let Some(kept) = c.kept(&self.doc) else { return };
        let (ctx, b) = (&self.gpu.ctx, &p.b);
        let fill = |l: i32, t: i32, r: i32, bottom: i32, brush: &ID2D1SolidColorBrush| unsafe {
            ctx.FillRectangle(&area(Rect::new(l, t, r, bottom)), brush);
        };
        let faint = |brush: &ID2D1SolidColorBrush, opacity: f32, draw: &dyn Fn()| unsafe {
            let was = brush.GetOpacity();
            brush.SetOpacity(opacity);
            draw();
            brush.SetOpacity(was);
        };
        let f = s.film;
        unsafe { ctx.FillRectangle(&area(s.panel), &b.panel) };

        // The scale: round times, never closer than their names need.
        const STEPS: [i64; 11] = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 1800];
        let per_second = f.width() as f32 / (c.length() as f32 / clip::SECOND as f32).max(0.001);
        let step = STEPS.iter().copied().find(|n| *n as f32 * per_second >= p.u(64.0)).unwrap_or(3600) * clip::SECOND;
        for i in 0..=c.length() / step {
            let x = s.x_of(i * step) as f32;
            let half = p.u(30.0);
            let r = D2D_RECT_F { left: x - half, right: x + half, top: s.ruler.top as f32, bottom: s.ruler.bottom as f32 - p.u(4.0) };
            if r.right <= self.gpu.width as f32 {
                p.text(&clip::clock(i * step, 0), r, (11.0, false), Align::Center, &b.dim);
            }
        }

        fill(f.left, f.top, f.right, f.bottom, &b.well);
        let film = c.film();
        for (i, bmp) in film.iter().enumerate() {
            let Some(bmp) = bmp else { continue };
            let x = |i: usize| f.left + (f.width() as i64 * i as i64 / film.len() as i64) as i32;
            let to = area(Rect::new(x(i), f.top, x(i + 1), f.bottom));
            // Fills its place; what does not fit is left out on both sides.
            let size = unsafe { bmp.GetSize() };
            let k = ((to.right - to.left) / size.width).max((to.bottom - to.top) / size.height).max(0.001);
            let (w, h) = ((to.right - to.left) / k, (to.bottom - to.top) / k);
            let (l, t) = ((size.width - w) * 0.5, (size.height - h) * 0.5);
            let from = D2D_RECT_F { left: l, top: t, right: l + w, bottom: t + h };
            unsafe { ctx.DrawBitmap(bmp, Some(&to), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, Some(&from), None) };
        }

        let (first, last) = kept.ends();
        let mut gone = vec![(0, first), (last, c.length())];
        gone.extend(kept.spans().windows(2).map(|w| (w[0].to, w[1].from)));
        faint(&b.panel, 0.86, &|| {
            for (from, to) in &gone {
                fill(s.x_of(*from), f.top, s.x_of(*to), f.bottom, &b.panel);
            }
        });
        let line = p.u(2.0).round() as i32;
        let (a, z) = (s.grips.0.right, s.grips.1.left);
        fill(a, f.top - line, z, f.top, &b.accent);
        fill(a, f.bottom, z, f.bottom + line, &b.accent);
        for (g, inner) in [(s.grips.0, true), (s.grips.1, false)] {
            p.fill(area(g), 5.0, &b.accent);
            // Square on the side of the film.
            let mid = (g.left + g.right) / 2;
            let (l, r) = if inner { (mid, g.right) } else { (g.left, mid) };
            fill(l, g.top, r, g.bottom, &b.accent);
            let (half, tall) = ((line / 2).max(1), p.u(7.5) as i32);
            let cy = (g.top + g.bottom) / 2;
            fill(mid - half, cy - tall, mid - half + line, cy + tall, &b.panel);
        }
        if let Some((from, to)) = c.range {
            let (l, r) = (s.x_of(from), s.x_of(to));
            faint(&b.accent, 0.38, &|| fill(l, f.top, r, f.bottom, &b.accent));
            fill(l, f.top, l + line, f.bottom, &b.ink);
            fill(r - line, f.top, r, f.bottom, &b.ink);
        }

        for bar in &self.layout.bars {
            let r = area(bar.rect);
            let c = bar.mark.color;
            let own = unsafe { ctx.CreateSolidColorBrush(&color_to_d2d(ColorRgba { a: 255, ..c }), None) };
            // Black or white on the panel could not be seen, so what hides is grey.
            let brush = own.as_ref().ok().filter(|_| !bar.mark.hides).unwrap_or(&b.dim);
            if bar.mark.selected {
                p.fill(inflated(r, p.u(2.5)), 6.0, &b.ink);
                p.fill(inflated(r, p.u(1.0)), 4.5, &b.panel);
            }
            p.fill(r, 3.5, brush);
            if !bar.mark.hides {
                // Pale colours need an edge on a pale panel.
                p.outline(r, 3.5, 0.75, &b.line);
            }
        }

        // Where it stands, with an edge that shows on any picture.
        let x = s.x_of(c.position) as f32;
        let top = f.top as f32 - p.u(11.0);
        let bottom = f.bottom as f32 + p.u(2.0);
        let half = p.u(1.0);
        faint(&b.panel, 0.7, &|| p.fill(D2D_RECT_F { left: x - half * 2.0, top, right: x + half * 2.0, bottom }, 0.0, &b.panel));
        p.fill(D2D_RECT_F { left: x - half, top, right: x + half, bottom }, 0.0, &b.ink);
        let dot = D2D1_ELLIPSE { point: Vector2 { X: x, Y: top }, radiusX: p.u(5.0), radiusY: p.u(5.0) };
        unsafe { ctx.FillEllipse(&dot, &b.ink) };

        if let Some((at, all)) = self.result_time() {
            let r = area(s.clock);
            let mid = r.top + p.u(23.0);
            p.text(&clip::clock(at, 2), D2D_RECT_F { bottom: mid, ..r }, (15.0, true), Align::Left, &b.ink);
            p.text(&format!("of {}", clip::clock(all, 1)), D2D_RECT_F { top: mid - p.u(2.0), ..r }, (12.0, false), Align::Left, &b.dim);
        }
    }

    fn draw_welcome(&self, p: &Painter) {
        let Some(r) = self.layout.welcome.map(area) else {
            return;
        };
        p.card(r, 13.0);
        let line = |top: f32, height: f32| D2D_RECT_F {
            left: r.left + p.u(24.0),
            top: r.top + p.u(top),
            right: r.right - p.u(24.0),
            bottom: r.top + p.u(top + height),
        };
        p.text("Open a picture", line(20.0, 28.0), (17.0, true), Align::Center, &p.b.ink);
        p.paragraph(
            "Drop a file here, or choose one. The original stays as it is unless you replace it.",
            line(52.0, 40.0),
            13.0,
            Align::Center,
            &p.b.dim,
        );
    }

    /// Whether the pointer is on this control, rather than on another one that does the same.
    fn is_hovered(&self, c: &Control) -> bool {
        !c.disabled
            && c.action.is_some()
            && c.action == self.hovered
            && c.rect.contains(self.last_mouse.x, self.last_mouse.y)
    }

    fn draw_controls(&self, p: &Painter, in_menu: bool) {
        if !in_menu {
            for d in &self.layout.dividers {
                unsafe { self.gpu.ctx.FillRectangle(&area(*d), &p.b.line) };
            }
        }
        for w in &self.layout.wells {
            // A well belongs to the menu if it lies in it.
            let inside = self.layout.menu.is_some_and(|m| m.contains(w.left, w.top) && m.contains(w.right - 1, w.bottom - 1));
            if inside == in_menu {
                p.fill(area(*w), 8.0, &p.b.well);
            }
        }
        for c in self.layout.controls.iter().filter(|c| c.in_menu == in_menu) {
            self.draw_control(p, c);
        }
    }

    fn draw_control(&self, p: &Painter, c: &Control) {
        let b = &p.b;
        let r = area(c.rect);
        let hot = self.is_hovered(c);
        let ink = if c.disabled { &b.dim } else if c.on { &b.accent } else { &b.ink };
        let opacity = unsafe { b.dim.GetOpacity() };
        if c.disabled {
            unsafe { b.dim.SetOpacity(0.45) };
        }
        let accent = if c.disabled { &b.dim } else { &b.accent };
        let ground = |radius: f32| {
            if c.on {
                p.fill(r, radius, &b.on);
            } else if hot {
                p.fill(r, radius, &b.raise);
            }
        };
        let part = |left: f32, right: f32| D2D_RECT_F { left: r.left + p.u(left), right: r.right - p.u(right), ..r };
        match &c.look {
            Look::Tool { named } => {
                ground(9.0);
                let Some(EditorAction::SelectTool(tool)) = c.action else {
                    return;
                };
                if *named {
                    let upper = D2D_RECT_F { top: r.top + p.u(3.0), bottom: r.top + p.u(27.0), ..r };
                    p.icon(IconKind::Tool(tool), upper, 21.0, ink, accent);
                    let lower = D2D_RECT_F { top: r.top + p.u(26.0), bottom: r.bottom - p.u(3.0), ..r };
                    p.text(viewfinder::tool_name(tool), lower, (10.5, false), Align::Center, ink);
                } else {
                    p.icon(IconKind::Tool(tool), r, 21.0, ink, accent);
                }
            }
            Look::Icon(icon) => {
                ground(8.0);
                p.icon(*icon, r, 20.0, ink, accent);
            }
            Look::IconText(icon, word) => {
                ground(9.0);
                self.icon_and_word(p, r, Some(*icon), word, false, ink, accent);
            }
            Look::Text(text) => {
                ground(8.0);
                p.text(text, r, (13.0, false), Align::Center, ink);
            }
            Look::IconLabel(icon, text) => {
                ground(8.0);
                self.icon_and_word(p, r, Some(*icon), text, false, ink, accent);
            }
            Look::Round(icon) => {
                p.fill(r, 21.0, if hot { &b.line } else { &b.raise });
                p.icon(*icon, r, 22.0, ink, &b.ink);
            }
            Look::Gap(text) => {
                if hot {
                    p.fill(r, 0.0, &b.raise);
                }
                if p.measure(text, (11.5, false)) < r.right - r.left {
                    p.text(text, r, (11.5, false), Align::Center, if hot { &b.ink } else { &b.dim });
                }
            }
            Look::Strong(text) => {
                ground(8.0);
                p.text(text, r, (13.5, true), Align::Center, accent);
            }
            Look::Solid { icon, text, joined } => {
                let fill = if hot || c.on { &b.solid_hover } else { &b.solid };
                let mid = (r.left + r.right) * 0.5;
                match joined {
                    Joined::No => p.fill(r, 9.0, fill),
                    Joined::Right => {
                        p.fill(r, 9.0, fill);
                        p.fill(D2D_RECT_F { left: mid, ..r }, 3.0, fill);
                    }
                    Joined::Left => {
                        p.fill(r, 9.0, fill);
                        p.fill(D2D_RECT_F { right: mid, ..r }, 3.0, fill);
                    }
                }
                self.icon_and_word(p, r, *icon, text, true, &b.on_solid, &b.on_solid);
            }
            Look::Dot(color) => {
                let dot = |radius: f32| D2D1_ELLIPSE {
                    point: Vector2 { X: (r.left + r.right) * 0.5, Y: (r.top + r.bottom) * 0.5 },
                    radiusX: p.u(radius),
                    radiusY: p.u(radius),
                };
                let ctx = &self.gpu.ctx;
                unsafe {
                    if c.on {
                        ctx.DrawEllipse(&dot(11.0), &b.accent, p.u(2.0), None);
                    } else if hot {
                        ctx.FillEllipse(&dot(12.0), &b.raise);
                    }
                    if let Ok(fill) = ctx.CreateSolidColorBrush(&color_to_d2d(*color), None) {
                        ctx.FillEllipse(&dot(8.5), &fill);
                    }
                    ctx.DrawEllipse(&dot(8.0), &b.line, p.u(1.0), None);
                }
            }
            Look::Slider => {
                if let Some(spec) = self.contextual_size_spec() {
                    let color = self.doc.selected_item().map_or(self.active_color, |i| i.color);
                    draw_contextual_size_slider(&self.gpu.ctx, r, spec, color, &b.line, &b.accent, &b.ink, hot, self.scale);
                }
            }
            Look::Segment(word) => {
                if c.on || hot {
                    p.fill(r, 6.0, &b.raise);
                }
                p.text(word, r, (12.5, c.on), Align::Center, &b.ink);
            }
            Look::Caption(kind) => self.draw_caption(p, r, *kind, hot),
            Look::MenuItem { icon, label, hint } => {
                if hot {
                    p.fill(r, 8.0, &b.raise);
                }
                let text_from = if let Some(icon) = icon {
                    p.icon(*icon, D2D_RECT_F { right: r.left + p.u(36.0), ..r }, 18.0, ink, accent);
                    38.0
                } else {
                    11.0
                };
                p.text(label, part(text_from, 10.0), (13.0, false), Align::Left, ink);
                p.text(hint, part(60.0, 11.0), (12.0, false), Align::Right, &b.dim);
            }
            Look::Label { text, centered } => {
                let align = if *centered { Align::Center } else { Align::Left };
                p.text(text, r, (12.0, false), align, &b.dim);
            }
            Look::Progress(percent) => {
                p.fill(r, 1.5, &b.line);
                p.fill(D2D_RECT_F { right: r.left + (r.right - r.left) * (*percent).min(100) as f32 / 100.0, ..r }, 1.5, &b.accent);
            }
            Look::Note(text) => p.paragraph(text, r, 12.5, Align::Left, &b.dim),
        }
        unsafe { b.dim.SetOpacity(opacity) };
    }

    /// An icon and a word, centred together.
    #[allow(clippy::too_many_arguments)]
    fn icon_and_word(
        &self,
        p: &Painter,
        r: D2D_RECT_F,
        icon: Option<IconKind>,
        word: &str,
        bold: bool,
        ink: &ID2D1SolidColorBrush,
        accent: &ID2D1SolidColorBrush,
    ) {
        let Some(icon) = icon else {
            return p.text(word, r, (13.5, bold), Align::Center, ink);
        };
        if word.is_empty() {
            return p.icon(icon, r, 18.0, ink, accent);
        }
        let (side, gap) = (p.u(19.0), p.u(7.0));
        let word_w = p.measure(word, (13.5, bold)) + 1.0;
        let x = ((r.left + r.right) - (side + gap + word_w)) * 0.5;
        p.icon(icon, D2D_RECT_F { left: x, right: x + side, ..r }, 19.0, ink, accent);
        p.text(word, D2D_RECT_F { left: x + side + gap, right: r.right, ..r }, (13.5, bold), Align::Left, ink);
    }

    fn draw_caption(&self, p: &Painter, r: D2D_RECT_F, kind: CaptionButton, hot: bool) {
        let ctx = &self.gpu.ctx;
        let ink = if hot && kind == CaptionButton::Close { &p.b.white } else { &p.b.ink };
        if hot {
            let ground = if kind == CaptionButton::Close { &p.b.close } else { &p.b.raise };
            unsafe { ctx.FillRectangle(&r, ground) };
        }
        // Whole pixels plus a half keep thin lines sharp.
        let line = self.scale.round().max(1.0);
        let half = p.u(5.0).round();
        let at = |v: f32| v.round() + if line as i32 % 2 == 1 { 0.5 } else { 0.0 };
        let (cx, cy) = (at((r.left + r.right) * 0.5), at((r.top + r.bottom) * 0.5));
        let square = |dx: f32, dy: f32, half: f32| D2D_RECT_F {
            left: cx - half + dx,
            top: cy - half + dy,
            right: cx + half + dx,
            bottom: cy + half + dy,
        };
        unsafe {
            match kind {
                CaptionButton::Minimize => p.stroke((cx - half, cy), (cx + half, cy), line, ink),
                CaptionButton::Maximize if IsZoomed(self.hwnd).as_bool() => {
                    let (o, h) = (p.u(1.5).round(), half - p.u(1.0).round());
                    ctx.DrawRectangle(&square(-o, o, h), ink, line, None);
                    let b = square(o, -o, h);
                    p.stroke((b.left, b.top), (b.right, b.top), line, ink);
                    p.stroke((b.right, b.top), (b.right, b.bottom), line, ink);
                }
                CaptionButton::Maximize => ctx.DrawRectangle(&square(0.0, 0.0, half), ink, line, None),
                CaptionButton::Close => {
                    p.stroke((cx - half, cy - half), (cx + half, cy + half), line, ink);
                    p.stroke((cx - half, cy + half), (cx + half, cy - half), line, ink);
                }
            }
        }
    }

    /// The last message, at the top where no card is.
    fn draw_notice(&self, p: &Painter) {
        if !self.notice || self.status_text.is_empty() {
            return;
        }
        let stage = area(self.layout.stage);
        let font = (13.0, false);
        let room = stage.right - stage.left - p.u(32.0);
        let w = (p.measure(&self.status_text, font) + p.u(32.0)).min(room);
        let left = ((stage.left + stage.right - w) * 0.5).round();
        // Under the card of a saving that goes on.
        let top = stage.top + p.u(if self.saving.is_some() || self.looking.is_some() { 70.0 } else { 12.0 }).round();
        let r = D2D_RECT_F { left, top, right: left + w, bottom: top + p.u(36.0).round() };
        p.card(r, 10.0);
        p.outline(r, 10.0, 1.0, &p.b.line);
        let inner = D2D_RECT_F { left: r.left + p.u(12.0), right: r.right - p.u(12.0), ..r };
        p.text(&self.status_text, inner, font, Align::Center, &p.b.ink);
    }

    fn draw_tooltip(&self, p: &Painter) {
        if !self.show_tooltip || !matches!(self.drag, CanvasDrag::None) {
            return;
        }
        let Some(c) = self.control_at(self.last_mouse).filter(|c| !c.tooltip.is_empty() && !c.on_open_menu(self.menu)) else {
            return;
        };
        let target = area(c.rect);
        let font = (12.5, false);
        let (w, h) = (p.measure(&c.tooltip, font) + p.u(20.0), p.u(28.0).round());
        let (win_w, win_h) = (self.gpu.width as f32, self.gpu.height as f32);
        let edge = p.u(6.0);
        let left = ((target.left + target.right - w) * 0.5).min(win_w - w - edge).max(edge).round();
        // Under buttons in the upper half, over those in the lower half.
        let top = if target.top < win_h * 0.5 { target.bottom + edge } else { target.top - h - p.u(9.0) }.round();
        let r = D2D_RECT_F { left, top, right: left + w, bottom: top + h };
        p.card(r, 7.0);
        p.fill(r, 7.0, &p.b.solid);
        p.text(&c.tooltip, r, font, Align::Center, &p.b.on_solid);
    }
}
