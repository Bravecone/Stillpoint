use super::*;

use std::borrow::Cow;

/// Left, top, right, and bottom of the pixels that `r` touches.
fn whole_pixels(img: &BgraImage, r: RectF) -> [u32; 4] {
    let within = |v: f32, all: u32| v.clamp(0.0, all as f32) as u32;
    [within(r.left.floor(), img.width), within(r.top.floor(), img.height), within(r.right.ceil(), img.width), within(r.bottom.ceil(), img.height)]
}

impl EditorState {
    /// Free part of the canvas; a fitted picture stays inside.
    pub(super) fn canvas_rect(&self) -> D2D_RECT_F {
        let r = viewfinder::clear_rect(self.gpu.width, self.gpu.height, self.scale, self.time_strip());
        D2D_RECT_F {
            left: r.left as f32,
            top: r.top as f32,
            right: r.right as f32,
            bottom: r.bottom as f32,
        }
    }

    /// Height of the time strip in DIP.
    fn time_strip(&self) -> f32 {
        if self.clip.is_some() { viewfinder::TIME_STRIP } else { 0.0 }
    }

    /// A picture or a recording is open.
    pub(super) fn is_open(&self) -> bool {
        self.image.is_some() || self.clip.is_some()
    }

    /// The control at `p`; an open menu lies above everything else.
    pub(super) fn control_at(&self, p: Point) -> Option<&Control> {
        let at = |menu: bool| {
            self.layout
                .controls
                .iter()
                .rev()
                .find(|c| c.in_menu == menu && c.action.is_some() && c.rect.contains(p.x, p.y))
        };
        if self.layout.menu.is_some_and(|r| r.contains(p.x, p.y)) {
            return at(true);
        }
        at(false)
    }

    /// Whether `p` lies on a card, a menu, or the title bar, where nothing may be drawn.
    pub(super) fn point_in_chrome(&self, p: Point) -> bool {
        self.layout.menu.is_some_and(|r| r.contains(p.x, p.y))
            || self.layout.cards.iter().any(|r| r.contains(p.x, p.y))
            || !self.layout.stage.contains(p.x, p.y)
    }

    /// Shows a short message, which goes away by itself.
    pub(super) fn say(&mut self, text: impl Into<String>) {
        self.status_text = text.into();
        self.notice = !self.status_text.is_empty();
        // Messages that need reading stay a little longer.
        let ms = 2500 + 40 * self.status_text.chars().count() as u32;
        unsafe { SetTimer(Some(self.hwnd), NOTICE_TIMER, ms, None) };
    }

    /// What the properties card shows.
    pub(super) fn props(&self) -> Props {
        if !self.is_open() {
            return Props::None;
        }
        if self.active_tool == ToolKind::Crop {
            let dims = self.pending_crop_dims().unwrap_or_else(|| self.image_dims());
            return Props::Crop { shape: self.crop_shape, dims };
        }
        let Some(tool) = self.contextual_tool() else {
            return Props::None;
        };
        let item = self.doc.selected_item();
        let redact = (tool == ToolKind::Redact).then(|| match item.map(|i| &i.shape) {
            Some(AnnotationShape::Redact { mode, .. }) => *mode,
            _ => self.redact_mode,
        });
        Props::Mark {
            tool,
            selected: item.is_some(),
            color: match item {
                Some(i) => i.color,
                None if redact.is_some() => self.active_redact_color,
                None => self.active_color,
            },
            size: self.contextual_size_spec(),
            filled: (tool == ToolKind::Rect).then(|| self.is_filled()),
            plate: (tool == ToolKind::Text).then(|| self.has_plate()),
            redact,
            can_reorder: self.doc.len() > 1,
            shown: item.filter(|_| self.clip.is_some()).map(|i| i.shown.map(|s| self.doc.kept().map_or(0, |k| k.within(s)))),
        }
    }

    fn is_filled(&self) -> bool {
        match self.doc.selected_item().map(|i| &i.shape) {
            Some(AnnotationShape::Rect { filled, .. }) => *filled,
            _ => self.rect_filled,
        }
    }

    fn has_plate(&self) -> bool {
        match self.doc.selected_item().map(|i| &i.shape) {
            Some(AnnotationShape::Text { with_pill, .. }) => *with_pill,
            _ => self.text_pill,
        }
    }

    pub(super) fn refresh_layout(&mut self) {
        self.layout = viewfinder::layout(&Model {
            width: self.gpu.width,
            height: self.gpu.height,
            scale: self.scale,
            picture: self.is_open(),
            can_undo: self.can_undo() || self.editing_text_id.is_some(),
            can_redo: self.can_redo(),
            zoom_percent: (self.zoom * 100.0).round() as u32,
            tool: self.active_tool,
            props: self.props(),
            menu: self.menu,
            format: self.format,
            export_percent: self.export_percent,
            export_dims: self.export_dims(),
            has_original: self.original_path.is_some(),
            hints: self.show_shortcut_hints,
            time: self.time(),
            busy: self.saving.as_ref().map(|s| Busy::Saving(s.percent())).or(self.looking.as_ref().map(|l| Busy::Looking(l.percent()))),
        });
    }

    /// Text annotation a double-click at `p` would open for editing.
    pub(super) fn text_item_at(&self, p: Point) -> Option<u64> {
        if !self.is_open()
            || self.active_tool == ToolKind::Crop
            || self.point_in_chrome(p)
            || self.menu != Menu::None
        {
            return None;
        }
        let id = self
            .doc
            .hit_test_topmost(self.screen_to_img(p), 8.0 / self.zoom.max(0.25))?;
        self.doc
            .items()
            .iter()
            .any(|i| i.id == id && matches!(i.shape, AnnotationShape::Text { .. }))
            .then_some(id)
    }

    pub(super) fn contextual_tool(&self) -> Option<ToolKind> {
        match self.doc.selected_item() {
            Some(item) => Some(item.tool_kind()),
            None => self.active_tool.has_contextual_properties().then_some(self.active_tool),
        }
    }

    pub(super) fn contextual_size_spec(&self) -> Option<ContextualSizeSpec> {
        if let Some(sel) = self.doc.selected_item() {
            return sel.size_spec();
        }
        self.sizing.spec_for_tool(self.active_tool, self.redact_mode)
    }

    pub(super) fn apply_contextual_size(&mut self, val: f32, push_undo: bool) {
        let ctx_tool = self.contextual_tool().unwrap_or(self.active_tool);
        let redact_mode = match self.doc.selected_item().map(|i| &i.shape) {
            Some(AnnotationShape::Redact { mode, .. }) => *mode,
            _ => self.redact_mode,
        };
        let clamped = self.sizing.set_for_tool(ctx_tool, redact_mode, val);
        if self.doc.set_selected_size_value(clamped, push_undo) {
            self.mark_edited();
        }
    }

    pub(super) fn step_contextual_size(&mut self, delta_steps: i32) {
        let Some(spec) = self.contextual_size_spec() else {
            return;
        };
        let next = (spec.value + spec.step * delta_steps as f32).clamp(spec.min, spec.max);
        if next == spec.value {
            return; // Already at the limit: not an edit, so keep Redo intact.
        }
        self.apply_contextual_size(next, true);
    }

    pub(super) fn apply_slider_at_x(&mut self, track_rect: Rect, x: i32, push_undo: bool) {
        let Some(spec) = self.contextual_size_spec() else {
            return;
        };
        let pad = (6.0 * self.scale).round() as i32;
        let x0 = track_rect.left + pad;
        let x1 = (track_rect.right - pad).max(x0 + 4);
        let frac = ((x - x0) as f32 / (x1 - x0) as f32).clamp(0.0, 1.0);
        let val = spec.value_from_fraction(frac);
        self.apply_contextual_size(val, push_undo);
    }

    pub(super) fn mark_edited(&mut self) {
        let was_saved = !std::mem::replace(&mut self.has_unsaved_edits, true);
        self.edits_copied = false;
        if let Some(s) = &mut self.saving {
            s.changed = true;
        }
        if was_saved {
            // `open_editors` reads the title, so it must never lag behind.
            self.update_window_title();
        }
    }

    /// Whether closing or another picture would lose edits that were neither saved nor copied.
    pub(super) fn has_edits_to_lose(&self) -> bool {
        self.is_open() && !self.edits_copied && (self.has_unsaved_edits || self.crop_changes())
    }

    /// Shows another picture, at once if nothing is lost. Otherwise the outer loop asks first;
    /// the picture is already loaded, so an unreadable one never leads to a question.
    pub(super) fn replace_content(&mut self, content: Content, path: Option<PathBuf>) {
        self.finish_text_edit();
        if self.has_edits_to_lose() {
            self.incoming = Some((content, path));
            self.pending_dialog = Some(PendingDialog::ConfirmReplace);
        } else {
            self.load_content(content, path);
        }
    }

    /// The whole picture, also where a crop of a recording hides some of it.
    fn full_dims(&self) -> (u32, u32) {
        match (&self.image, &self.clip) {
            (Some(i), _) => (i.width, i.height),
            (None, Some(c)) => c.size(),
            (None, None) => (0, 0),
        }
    }

    /// The part of the picture on the canvas. The crop of a recording is applied only when it is
    /// saved, so it is hidden here, and shown again while the Crop tool is active.
    pub(super) fn view(&self) -> RectF {
        let (w, h) = self.full_dims();
        let all = RectF::normalized(0.0, 0.0, w as f32, h as f32);
        if self.active_tool == ToolKind::Crop { all } else { self.doc.frame().unwrap_or(all) }
    }

    /// Size of what is on the canvas.
    pub(super) fn image_dims(&self) -> (u32, u32) {
        let v = self.view();
        (v.width() as u32, v.height() as u32)
    }

    /// Where the upper left corner of the whole picture is in the window.
    /// Where the picture begins on the screen, always on a whole pixel. Between two pixels, all of
    /// it would be blurred at 100 %, and enlarged rows would have uneven heights.
    pub(super) fn image_origin(&self) -> (f32, f32) {
        let (x, y) = self.exact_origin();
        (x.round(), y.round())
    }

    /// The same before rounding, so that nothing adds up when one place leads to the next.
    pub(super) fn exact_origin(&self) -> (f32, f32) {
        let cr = self.canvas_rect();
        let cw = cr.right - cr.left;
        let ch = cr.bottom - cr.top;
        let (w, h) = self.image_dims();
        let iw = w as f32 * self.zoom;
        let ih = h as f32 * self.zoom;
        (
            cr.left + (cw - iw) * 0.5 + self.pan_x - self.view().left * self.zoom,
            cr.top + (ch - ih) * 0.5 + self.pan_y - self.view().top * self.zoom,
        )
    }

    pub(super) fn screen_to_img(&self, p: Point) -> PointF {
        let (ox, oy) = self.image_origin();
        let z = self.zoom.max(0.001);
        PointF::new((p.x as f32 - ox) / z, (p.y as f32 - oy) / z)
    }

    pub(super) fn fit_to_window(&mut self) {
        (self.auto_fit, self.by_width) = (true, false);
        let (w, h) = self.image_dims();
        if w == 0 || h == 0 {
            self.zoom = 1.0;
            self.pan_x = 0.0;
            self.pan_y = 0.0;
            return;
        }
        let cr = self.canvas_rect();
        let aw = (cr.right - cr.left).max(64.0);
        let ah = (cr.bottom - cr.top).max(64.0);
        let zx = aw / (w as f32);
        let zy = ah / (h as f32);
        self.zoom = zx.min(zy).clamp(self.min_zoom(), 4.0);
        // Prefer crisp 100% when close to it, but never push the edges out of view.
        if self.zoom > 0.94 && self.zoom < 1.06 && w as f32 <= aw && h as f32 <= ah {
            self.zoom = 1.0;
        }
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    /// Zooms so that the point of the picture under `(x, y)` stays there.
    pub(super) fn zoom_at(&mut self, (x, y): (f32, f32), to: f32) {
        let (ox, oy) = self.exact_origin();
        // Stops once at 100% on the way past it.
        let to = if (self.zoom - 1.0) * (to - 1.0) < 0.0 { 1.0 } else { to.clamp(self.min_zoom(), MAX_ZOOM) };
        let k = to / self.zoom.max(0.001);
        let (nx, ny) = (x - (x - ox) * k, y - (y - oy) * k);
        self.auto_fit = false;
        self.zoom = to;
        (self.pan_x, self.pan_y) = (0.0, 0.0);
        let (cx, cy) = self.exact_origin();
        (self.pan_x, self.pan_y) = (nx - cx, ny - cy);
    }

    /// Zooms around the middle of the free canvas.
    pub(super) fn zoom_to(&mut self, to: f32) {
        let r = self.canvas_rect();
        self.zoom_at(((r.left + r.right) * 0.5, (r.top + r.bottom) * 0.5), to);
    }

    /// The name shown in the title bar.
    pub(super) fn display_name(&self) -> String {
        self.saved_copy_path
            .as_ref()
            .or(self.original_path.as_ref())
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| if self.is_open() { "New picture" } else { "Stillpoint Editor" }.into())
    }

    pub(super) fn update_window_title(&self) {
        let dirty = if self.has_unsaved_edits { UNSAVED_TITLE_MARK } else { "" };
        let name = self.display_name();
        let title = if self.is_open() { format!("{dirty}{name} — Stillpoint Editor") } else { name };
        let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
        }
    }

    pub(super) fn load_content(&mut self, content: Content, original_path: Option<PathBuf>) {
        self.finish_text_edit();
        if let Some(s) = &mut self.saving {
            s.other = true;
        }
        self.looking = None;
        match content {
            Content::Picture(img) => {
                self.gpu.upload_image(&img);
                (self.image, self.clip) = (Some(img), None);
                self.doc = AnnotationDocument::new();
                if matches!(self.format, ExportFormat::Mp4 | ExportFormat::Gif) {
                    self.format = ExportFormat::Png;
                }
            }
            Content::Recording(clip) => {
                (self.gpu.image_bitmap, self.gpu.tiles) = (None, None);
                self.doc = AnnotationDocument::for_recording(clip.length());
                self.doc.look_at(clip.moment());
                self.format = ExportFormat::Mp4;
                (self.image, self.clip) = (None, Some(clip));
                self.active_tool = ToolKind::Select;
            }
        }
        self.menu = Menu::None;
        self.image_undo.clear();
        self.image_redo.clear();
        self.view_before_crop = None;
        self.hovered_item_id = None;
        self.drag = CanvasDrag::None;
        self.reset_crop();
        if let Some(p) = &original_path {
            self.format = ExportFormat::of(p);
        }
        self.original_path = original_path;
        self.saved_copy_path = None;
        self.has_unsaved_edits = false;
        self.edits_copied = false;
        self.open_view();
        self.update_window_title();
    }

    pub(super) fn load_file_from_path(&mut self, path: PathBuf) {
        let content = if clip::is_recording(&path) {
            Clip::open(&path, &self.gpu).map(|c| Content::Recording(Box::new(c)))
        } else {
            BgraImage::load_from_file(&path).map(Content::Picture)
        };
        match content {
            Ok(content) => self.replace_content(content, Some(path)),
            Err(e) => {
                self.say(format!("Could not open file: {e}"));
            }
        }
    }

    pub(super) fn paste_from_clipboard(&mut self) {
        match BgraImage::read_from_clipboard() {
            Ok(img) => self.replace_content(Content::Picture(img), None),
            Err(e) => {
                self.say(e);
            }
        }
    }

    /// Ends text editing. Returns true if a newly placed text box was still blank and has
    /// been removed without leaving an Undo step.
    pub(super) fn finish_text_edit(&mut self) -> bool {
        let Some(id) = self.editing_text_id.take() else {
            return false;
        };
        self.text_edit_needs_snapshot = false;
        let blank = self.doc.items().iter().any(|i| {
            i.id == id
                && matches!(&i.shape, AnnotationShape::Text { text, .. } if text.trim().is_empty())
        });
        blank && self.doc.discard_blank_text(id)
    }

    pub(super) fn copy_flattened_to_clipboard(&mut self) {
        self.finish_text_edit();
        self.pause();
        self.sharpen();
        let Some(flat) = self.export_image() else {
            self.say("Open or paste an image first");
            return;
        };
        let (w, h) = (flat.width, flat.height);
        match copy_image_to_clipboard(&flat) {
            Ok(()) => {
                drop(flat);
                // One picture of a recording does not hold its edits.
                self.edits_copied = self.clip.is_none();
                let what = if self.clip.is_some() { "Copied this picture" } else if self.crop_removes_pixels() { "Copied the crop" } else { "Copied" };
                self.say(format!("{what}, {w} × {h}"));
            }
            Err(e) => {
                drop(flat);
                self.say(format!("Clipboard error: {e}"));
            }
        }
    }

    /// Prepares parameters for a Save As dialog without running the modal loop while borrowed.
    pub(super) fn prepare_save_as_dialog(&mut self) -> Option<(HWND, String, Option<PathBuf>)> {
        if !self.is_open() {
            self.say("Open or paste an image first");
            return None;
        }
        let extension = self.format.extension();
        let suggested_path = if let Some(ref orig) = self.original_path {
            suggest_edited_copy_path(&orig.with_extension(extension))
        } else {
            let dir = self
                .default_dir
                .clone()
                .unwrap_or_else(|| PathBuf::from("."));
            // An adjusted crop is applied on save, so name the file after that size.
            let (iw, ih) = self.export_dims();
            let ctx = FilenameContext {
                prefix: &self.filename_prefix,
                timestamp: current_local_timestamp(),
                width: iw.max(1),
                height: ih.max(1),
                mode: "edited",
                window_title: None,
                process_name: None,
                counter: None,
            };
            let stem = format_filename_stem(&self.filename_pattern, &ctx);
            dir.join(format!("{stem}.{extension}"))
        };
        let default_name = suggested_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Stillpoint-edited.png")
            .to_string();
        let init_dir = suggested_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .or_else(|| self.default_dir.clone());
        Some((self.hwnd, default_name, init_dir))
    }

    pub(super) fn save_flattened_to(&mut self, path: &Path, overwrote_original: bool) {
        if self.clip.is_some() {
            if overwrote_original {
                return self.start_saving(Goal::Replace(path.to_path_buf()));
            }
            // Never a recording in a file that says it is something else.
            let end = self.format.extension();
            let mut path = path.to_path_buf();
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case(end)) {
                path.as_mut_os_string().push(format!(".{end}"));
                // Windows has asked about the other name.
                if path.exists() {
                    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    return self.say(format!("{name} exists already, so nothing was saved. Choose another name."));
                }
            }
            return self.start_saving(Goal::Save(path));
        }
        let Some(flat) = self.export_image() else {
            return;
        };
        let (w, h) = (flat.width, flat.height);
        let saved = flat.save_to_file(path);
        drop(flat);
        match saved {
            Ok(bytes_len) => {
                // The file now holds the cropped image, so make the editor match it. A
                // cancelled dialog or failed save leaves the selection adjustable.
                let cropped = self.crop_removes_pixels();
                if cropped {
                    self.apply_crop();
                }
                self.has_unsaved_edits = false;
                if overwrote_original {
                    self.saved_copy_path = None;
                } else {
                    self.saved_copy_path = Some(path.to_path_buf());
                    self.format = ExportFormat::of(path);
                }
                let fname = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("image");
                let size = format!("{w} × {h}, {} KB", bytes_len.div_ceil(1024));
                self.say(if overwrote_original {
                    format!("Replaced {fname}: {size}")
                } else {
                    format!("Saved {fname}: {size}")
                });
                self.update_window_title();
            }
            Err(e) => {
                self.say(format!("Save failed: {e}"));
            }
        }
    }

    /// Size of the whole picture.
    pub(super) fn image_size_f(&self) -> (f32, f32) {
        let (w, h) = self.full_dims();
        (w as f32, h as f32)
    }

    /// Current crop region, including a new region still being drawn.
    pub(super) fn crop_region(&self) -> Option<RectF> {
        if let CanvasDrag::DrawCrop { origin, current } = &self.drag {
            let drawn = self.crop_shape.drawn(*origin, *current, self.image_size_f(), self.zoom);
            if drawn.is_some() {
                return drawn;
            }
        }
        self.pending_crop
    }

    pub(super) fn is_full_image(&self, r: RectF) -> bool {
        let (w, h) = self.image_size_f();
        r.left <= 0.0 && r.top <= 0.0 && r.right >= w && r.bottom >= h
    }

    /// True when the crop region would actually remove pixels.
    pub(super) fn crop_removes_pixels(&self) -> bool {
        self.crop_region().is_some_and(|r| !self.is_full_image(r))
    }

    /// True when the crop region differs from the crop there is.
    pub(super) fn crop_changes(&self) -> bool {
        match self.crop_region() {
            Some(r) if self.clip.is_some() => self.doc.frame() != self.frame_of(r),
            Some(r) => !self.is_full_image(r),
            None => false,
        }
    }

    /// The crop of a recording for this region: whole pixels and even sizes, as video needs them.
    fn frame_of(&self, r: RectF) -> Option<RectF> {
        let (w, h) = self.image_size_f();
        let even = |from: f32, to: f32, all: f32| {
            let from = (from.max(0.0) * 0.5).floor() * 2.0;
            let to = ((to.min(all) * 0.5).ceil() * 2.0).min((all * 0.5).floor() * 2.0);
            (from.min(to - 2.0).max(0.0), to)
        };
        let ((l, right), (t, bottom)) = (even(r.left, r.right, w), even(r.top, r.bottom, h));
        (!self.is_full_image(r)).then(|| RectF::normalized(l, t, right, bottom))
    }

    /// Output size of an adjusted, not yet applied crop.
    pub(super) fn pending_crop_dims(&self) -> Option<(u32, u32)> {
        self.crop_region()
            .filter(|r| !self.is_full_image(*r))
            .map(|r| (r.width() as u32, r.height() as u32))
    }

    /// Re-initializes crop state for the current tool and image: the full image while the
    /// Crop tool is active, otherwise nothing.
    pub(super) fn reset_crop(&mut self) {
        if self.drag.is_crop() {
            self.drag = CanvasDrag::None;
        }
        self.crop_region_undo.clear();
        self.crop_region_redo.clear();
        self.crop_shape = CropShape::Free;
        let (w, h) = self.image_size_f();
        self.pending_crop = (self.active_tool == ToolKind::Crop && w > 0.0 && h > 0.0)
            .then(|| self.doc.frame().unwrap_or(RectF::normalized(0.0, 0.0, w, h)));
    }

    pub(super) fn crop_hit_at(&self, p: Point) -> CropHit {
        let Some(r) = self.pending_crop else {
            return CropHit::Draw;
        };
        let pt = self.screen_to_img(p);
        // Constant physical grab distance at every zoom level and DPI.
        let tol = 9.0 * self.scale / self.zoom.max(0.05);
        if let Some(h) = hit_test_rect_perimeter(r, pt, tol) {
            CropHit::Resize(h)
        } else if r.contains(pt) && !self.is_full_image(r) {
            CropHit::Move
        } else {
            // A full-image region cannot move, so dragging inside it draws a new one.
            CropHit::Draw
        }
    }

    /// The picture as it is saved or copied, in the chosen size. Made smaller only after
    /// everything is drawn into it, so hidden pixels cannot shine through.
    pub(super) fn export_image(&self) -> Option<Cow<'_, BgraImage>> {
        let flat = self.flatten_for_export()?;
        if self.export_percent == 100 { Some(flat) } else { Some(Cow::Owned(flat.reduced_to(self.export_percent))) }
    }

    /// Size of the picture [`Self::export_image`] makes.
    pub(super) fn export_dims(&self) -> (u32, u32) {
        let (w, h) = self.pending_crop_dims().unwrap_or_else(|| self.image_dims());
        let p = self.export_percent;
        if self.clip.is_some() && self.format == ExportFormat::Gif {
            return stillpoint_record::gif_size((w & !1, h & !1), p);
        }
        ((w * p).div_ceil(100), (h * p).div_ceil(100))
    }

    /// Flattened image for file and clipboard output. While a crop is being adjusted this
    /// is exactly the highlighted region, so exports never contain pixels the user has
    /// visibly cropped away. Editor state is left untouched.
    /// Without marks and crop it is the picture itself and not another copy.
    pub(super) fn flatten_for_export(&self) -> Option<Cow<'_, BgraImage>> {
        let still;
        let img = match (&self.image, &self.clip) {
            (Some(img), _) => img,
            (None, Some(c)) => {
                still = c.still().ok()?;
                &still
            }
            (None, None) => return None,
        };
        if let Some(r) = self.crop_region().or(self.doc.frame()).filter(|r| !self.is_full_image(*r)) {
            let whole = img;
            let (img, doc) = self.cropped_state(whole, r)?;
            return Some(Cow::Owned(match flatten_onto(img, &doc) {
                Ok(done) => done,
                Err(_) => flatten_annotations(&self.cropped_state(whole, r)?.0, &doc),
            }));
        }
        let doc = self.doc_now();
        match &self.image {
            Some(img) if doc.is_empty() => Some(Cow::Borrowed(img)),
            _ => Some(Cow::Owned(flatten_annotations_high_quality(img, &doc))),
        }
    }

    /// The document for one picture. Of a recording, only the marks that are there now.
    fn doc_now(&self) -> AnnotationDocument {
        match &self.clip {
            Some(c) => self.doc.of_moment(c.moment()),
            None => self.doc.clone(),
        }
    }

    /// Image and annotations as they would be after cropping to `r`.
    fn cropped_state(&self, img: &BgraImage, r: RectF) -> Option<(BgraImage, AnnotationDocument)> {
        let [x0, y0, x1, y1] = whole_pixels(img, r);
        let (cw, ch) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
        if cw == 0 || ch == 0 {
            return None;
        }
        let cropped = img.crop(x0, y0, cw, ch).ok()?;
        let mut doc = self.doc_now();
        doc.shift_all(-(x0 as f32), -(y0 as f32));
        // Older snapshots use pre-crop coordinates; they stay reachable via `image_undo`.
        doc.clear_history();
        doc.select(None);
        Some((cropped, doc))
    }

    /// Crops to `r`. `redo_doc` restores the annotation state (including its own history)
    /// from a previously undone crop.
    pub(super) fn crop_to(&mut self, r: RectF, redo_doc: Option<AnnotationDocument>) -> bool {
        let Some((cropped, fresh_doc)) = self.image.as_ref().and_then(|img| self.cropped_state(img, r)) else {
            return false;
        };
        if redo_doc.is_none() {
            self.image_redo.clear();
        }
        let rest = self.image.as_ref().map(|img| scroll::Rest::new(img, whole_pixels(img, r)));
        self.gpu.upload_image(&cropped);
        self.image = Some(cropped);
        let mut prev_doc = std::mem::replace(&mut self.doc, redo_doc.unwrap_or(fresh_doc));
        prev_doc.clear_redo();
        if let Some(rest) = rest {
            self.image_undo.push(CropUndo {
                rest,
                doc: prev_doc,
                rect: r,
            });
        }
        self.after_image_change();
        true
    }

    /// Common state after the canvas image was swapped by crop, undo, or redo.
    pub(super) fn after_image_change(&mut self) {
        self.mark_edited();
        self.hovered_item_id = None;
        self.view_before_crop = None;
        self.active_tool = ToolKind::Select;
        self.reset_crop();
        self.open_view();
        self.update_window_title();
    }

    pub(super) fn apply_crop(&mut self) {
        let Some(cr) = self.crop_region() else {
            return;
        };
        if self.clip.is_some() {
            // The document remembers it; the file and its pictures stay whole.
            let frame = self.frame_of(cr);
            self.leave_crop(ToolKind::Select);
            if self.doc.set_frame(frame) {
                self.mark_edited();
                self.fit_to_window();
            }
        } else if self.is_full_image(cr) {
            self.leave_crop(ToolKind::Select);
        } else {
            self.crop_to(cr, None);
        }
    }

    /// Enters Crop on the full image. When zoomed or panned so that some edges are out of
    /// reach, temporarily fits the image and remembers the view for `leave_crop_view`.
    pub(super) fn enter_crop(&mut self) {
        self.active_tool = ToolKind::Crop;
        self.reset_crop();
        if self.is_long() {
            // As a whole it would be too small to hit a row. It can be scrolled while cropping.
        } else if self.auto_fit {
            self.fit_to_window();
        } else if !self.image_edges_reachable() {
            self.view_before_crop = Some((self.zoom, self.pan_x, self.pan_y));
            self.fit_to_window();
        }
    }

    /// Leaves Crop without applying it, returning to the earlier view unless the user
    /// zoomed or panned in the meantime (which clears `auto_fit`).
    pub(super) fn leave_crop(&mut self, next_tool: ToolKind) {
        self.active_tool = next_tool;
        self.reset_crop();
        let view = self.view_before_crop.take();
        if self.auto_fit && !self.is_long() {
            if let Some((zoom, pan_x, pan_y)) = view {
                self.auto_fit = false;
                self.zoom = zoom;
                self.pan_x = pan_x;
                self.pan_y = pan_y;
            } else {
                self.fit_to_window();
            }
        }
    }

    pub(super) fn image_edges_reachable(&self) -> bool {
        let cr = self.canvas_rect();
        let (ox, oy) = self.image_origin();
        let (ox, oy) = (ox + self.view().left * self.zoom, oy + self.view().top * self.zoom);
        let (w, h) = (self.view().width(), self.view().height());
        // The free canvas keeps clear of the resize border and the cards; one pixel for rounding.
        ox >= cr.left - 1.0
            && oy >= cr.top - 1.0
            && ox + w * self.zoom <= cr.right + 1.0
            && oy + h * self.zoom <= cr.bottom + 1.0
    }

    /// Records a completed region change so Undo/Redo can step through adjustments.
    pub(super) fn record_crop_change(&mut self, before: Option<RectF>) {
        if let Some(prev) = before {
            if self.pending_crop != before {
                self.edits_copied = false;
                self.crop_region_undo.push(prev);
                self.crop_region_redo.clear();
            }
        }
    }

    pub(super) fn finish_crop_drag(&mut self, drag: &CanvasDrag) {
        match drag {
            CanvasDrag::DrawCrop { origin, current } => {
                let before = self.pending_crop;
                let drawn =
                    self.crop_shape.drawn(*origin, *current, self.image_size_f(), self.zoom);
                if drawn.is_some() {
                    self.pending_crop = drawn;
                }
                self.record_crop_change(before);
            }
            CanvasDrag::MoveCrop { orig, .. } | CanvasDrag::ResizeCrop { orig, .. } => {
                self.record_crop_change(Some(*orig));
            }
            _ => {}
        }
    }

    pub(super) fn can_undo(&self) -> bool {
        !self.crop_region_undo.is_empty() || self.can_undo_edit()
    }

    pub(super) fn can_undo_edit(&self) -> bool {
        self.doc.can_undo() || !self.image_undo.is_empty()
    }

    pub(super) fn can_redo(&self) -> bool {
        !self.crop_region_redo.is_empty()
            || (self.crop_region_undo.is_empty() && self.can_redo_edit())
    }

    pub(super) fn can_redo_edit(&self) -> bool {
        self.doc.can_redo()
            || self
                .image_redo
                .last()
                .is_some_and(|r| r.base_serial == self.doc.edit_serial())
    }

    /// Reverts the most recent change: region adjustments while cropping, then annotation
    /// edits and crops in the exact reverse order they were made.
    pub(super) fn undo(&mut self) {
        if self.finish_text_edit() {
            // Dropping a blank, just-placed text box is the whole undo.
            return;
        }
        if let Some(prev) = self.crop_region_undo.pop() {
            self.crop_region_redo.extend(self.pending_crop.replace(prev));
            return;
        }
        if !self.can_undo_edit() {
            return;
        }
        if self.active_tool == ToolKind::Crop {
            self.leave_crop(ToolKind::Select);
        }
        self.pause();
        let frame = self.doc.frame();
        if self.doc.undo() {
            self.mark_edited();
            self.after_frame_change(frame);
        } else if let Some(prev) = self.image_undo.pop() {
            self.image = self.image.take().map(|part| prev.rest.with(&part));
            if let Some(whole) = &self.image {
                self.gpu.upload_image(whole);
            }
            let cropped_doc = std::mem::replace(&mut self.doc, prev.doc);
            self.image_redo.push(CropRedo {
                rect: prev.rect,
                doc: cropped_doc,
                base_serial: self.doc.edit_serial(),
            });
            self.after_image_change();
        }
    }

    pub(super) fn redo(&mut self) {
        self.finish_text_edit();
        if let Some(next) = self.crop_region_redo.pop() {
            self.crop_region_undo.extend(self.pending_crop.replace(next));
            return;
        }
        if !self.can_redo() {
            // Anything left refers to a branch that newer edits replaced.
            if !self.can_redo_edit() {
                self.image_redo.clear();
            }
            return;
        }
        if self.active_tool == ToolKind::Crop {
            self.leave_crop(ToolKind::Select);
        }
        self.pause();
        let frame = self.doc.frame();
        if self.doc.redo() {
            self.mark_edited();
            self.after_frame_change(frame);
        } else if let Some(next) = self.image_redo.pop() {
            self.crop_to(next.rect, Some(next.doc));
        }
    }

    /// Undo or Redo may have brought back another crop of a recording.
    fn after_frame_change(&mut self, before: Option<RectF>) {
        if self.doc.frame() != before {
            self.fit_to_window();
        }
    }

    /// Applies a change to the text being edited; re-editing existing text records one
    /// Undo step on its first change.
    pub(super) fn edit_text(&mut self, change: impl FnOnce(&mut String)) {
        let Some(id) = self.editing_text_id else {
            return;
        };
        if self.doc.selected_id() != Some(id) {
            return;
        }
        if std::mem::take(&mut self.text_edit_needs_snapshot) {
            self.doc.push_undo_snapshot();
        }
        if let Some(it) = self.doc.selected_item_mut() {
            if let AnnotationShape::Text { ref mut text, .. } = it.shape {
                change(text);
            }
        }
        self.mark_edited();
    }

    pub(super) fn current_draft_item(&self) -> Option<AnnotationItem> {
        if let CanvasDrag::DrawShape {
            tool,
            origin,
            current,
            points,
        } = &self.drag
        {
            let (col, sw, shape) = match tool {
                ToolKind::Arrow => (
                    self.active_color,
                    self.sizing.stroke_px,
                    AnnotationShape::Arrow {
                        start: *origin,
                        end: *current,
                    },
                ),
                ToolKind::Line => (
                    self.active_color,
                    self.sizing.stroke_px,
                    AnnotationShape::Line {
                        start: *origin,
                        end: *current,
                    },
                ),
                ToolKind::Rect => (
                    self.active_color,
                    self.sizing.stroke_px,
                    AnnotationShape::Rect {
                        rect: RectF::normalized(origin.x, origin.y, current.x, current.y),
                        filled: self.rect_filled,
                    },
                ),
                ToolKind::Ellipse => (
                    self.active_color,
                    self.sizing.stroke_px,
                    AnnotationShape::Ellipse {
                        rect: RectF::normalized(origin.x, origin.y, current.x, current.y),
                    },
                ),
                ToolKind::Pen => (
                    self.active_color,
                    self.sizing.stroke_px,
                    AnnotationShape::Pen {
                        points: points.clone(),
                    },
                ),
                ToolKind::Highlight => (
                    self.active_color,
                    self.sizing.highlight_px,
                    AnnotationShape::Highlight {
                        points: points.clone(),
                    },
                ),
                ToolKind::Redact => (
                    self.active_redact_color,
                    self.sizing.blur_radius_px,
                    AnnotationShape::Redact {
                        rect: RectF::normalized(origin.x, origin.y, current.x, current.y),
                        mode: self.redact_mode,
                    },
                ),
                _ => return None,
            };
            Some(AnnotationItem {
                id: 0,
                color: col,
                stroke_width: sw,
                shape,
                shown: None,
            })
        } else {
            None
        }
    }

    /// Window commands are posted: they send messages that need the state again.
    fn post_command(&self, command: u32) {
        let _ = unsafe {
            PostMessageW(Some(self.hwnd), WM_SYSCOMMAND, WPARAM(command as usize), LPARAM(0))
        };
    }

    pub(super) fn handle_action(&mut self, action: EditorAction) {
        // Choosing a format or size leaves the menu open, so the result can be read there.
        self.menu = match action {
            EditorAction::ToggleMenu(m) if self.menu != m => m,
            EditorAction::SetFormat(_) | EditorAction::SetExportSize(_) => self.menu,
            _ => Menu::None,
        };
        match action {
            EditorAction::OpenFile => {
                self.pending_dialog = Some(PendingDialog::OpenFile);
            }
            EditorAction::PasteClipboard => {
                self.paste_from_clipboard();
            }
            EditorAction::SaveCopy => {
                self.pending_dialog = Some(PendingDialog::SaveCopy);
            }
            EditorAction::SaveAs => {
                self.pending_dialog = Some(PendingDialog::SaveAs);
            }
            EditorAction::OverwriteOriginal => {
                self.pending_dialog = Some(PendingDialog::OverwriteOriginal);
            }
            EditorAction::CopyClipboard if self.clip.is_some() => self.copy_recording(),
            EditorAction::CopyClipboard | EditorAction::CopyFrame => self.copy_flattened_to_clipboard(),
            EditorAction::CancelSaving => self.cancel_saving(),
            EditorAction::SelectTool(t) => {
                self.finish_text_edit();
                let was_crop = self.active_tool == ToolKind::Crop;
                if t == ToolKind::Crop {
                    // Re-selecting Crop keeps the region being adjusted.
                    if !was_crop {
                        self.enter_crop();
                    }
                } else if was_crop {
                    // Going on to another tool accepts the crop, like Done; Esc drops it.
                    if self.crop_changes() {
                        self.apply_crop();
                        self.active_tool = t;
                    } else {
                        self.leave_crop(t);
                    }
                } else {
                    self.active_tool = t;
                }
                if t != ToolKind::Select {
                    self.doc.select(None);
                }
            }
            EditorAction::Undo => self.undo(),
            EditorAction::Redo => self.redo(),
            EditorAction::ZoomOut => self.zoom_to(self.zoom / 1.25),
            EditorAction::ZoomIn => self.zoom_to(self.zoom * 1.25),
            EditorAction::ZoomTo(percent) => self.zoom_to(percent as f32 / 100.0),
            EditorAction::ZoomFit => {
                self.view_before_crop = None;
                self.fit_to_window();
            }
            EditorAction::SetColor(c) => {
                if self.active_tool == ToolKind::Redact
                    || matches!(
                        self.doc.selected_item().map(|i| i.tool_kind()),
                        Some(ToolKind::Redact)
                    )
                {
                    self.active_redact_color = c;
                } else {
                    self.active_color = c;
                }
                if self.doc.set_selected_color(c) {
                    self.mark_edited();
                }
            }
            EditorAction::Duplicate => {
                if self.doc.duplicate_selected(18.0).is_some() {
                    self.mark_edited();
                }
            }
            EditorAction::SetCropShape(shape) => {
                self.crop_shape = shape;
                let before = self.pending_crop;
                self.pending_crop = before.map(|r| shape.fitted(r));
                self.record_crop_change(before);
            }
            EditorAction::ResetCrop => {
                let before = self.pending_crop;
                let (w, h) = self.image_size_f();
                self.crop_shape = CropShape::Free;
                self.pending_crop = Some(RectF::normalized(0.0, 0.0, w, h));
                self.record_crop_change(before);
            }
            // Another kind of copy asks for a name again, so it never replaces the last one.
            EditorAction::SetFormat(f) => {
                if std::mem::replace(&mut self.format, f) != f {
                    self.saved_copy_path = None;
                }
            }
            EditorAction::SetExportSize(percent) => {
                if std::mem::replace(&mut self.export_percent, percent) != percent {
                    self.saved_copy_path = None;
                }
            }
            EditorAction::MinimizeWindow => self.post_command(SC_MINIMIZE),
            EditorAction::MaximizeWindow => {
                let zoomed = unsafe { IsZoomed(self.hwnd).as_bool() };
                self.post_command(if zoomed { SC_RESTORE } else { SC_MAXIMIZE });
            }
            EditorAction::CloseWindow => self.post_command(SC_CLOSE),
            EditorAction::SizeSlider | EditorAction::ToggleMenu(_) => {}
            EditorAction::Reorder(zact) => {
                if self.doc.reorder_selected(zact) {
                    self.mark_edited();
                }
            }
            EditorAction::ToggleRectFill => {
                self.rect_filled = !self.is_filled();
                if matches!(
                    self.doc.selected_item().map(|i| &i.shape),
                    Some(AnnotationShape::Rect { .. })
                ) {
                    self.doc.push_undo_snapshot();
                    if let Some(it) = self.doc.selected_item_mut() {
                        if let AnnotationShape::Rect { ref mut filled, .. } = it.shape {
                            *filled = self.rect_filled;
                        }
                    }
                    self.mark_edited();
                }
            }
            EditorAction::ToggleTextPill => {
                self.text_pill = !self.has_plate();
                if matches!(
                    self.doc.selected_item().map(|i| &i.shape),
                    Some(AnnotationShape::Text { .. })
                ) {
                    self.doc.push_undo_snapshot();
                    if let Some(it) = self.doc.selected_item_mut() {
                        if let AnnotationShape::Text { ref mut with_pill, .. } = it.shape {
                            *with_pill = self.text_pill;
                        }
                    }
                    self.mark_edited();
                }
            }
            EditorAction::SetRedactMode(m) => {
                self.redact_mode = m;
                if self.doc.set_selected_redact_mode(m) {
                    self.mark_edited();
                }
            }
            EditorAction::DeleteSelected => {
                self.finish_text_edit();
                if self.doc.delete_selected() {
                    self.mark_edited();
                }
            }
            EditorAction::ApplyCrop => self.apply_crop(),
            EditorAction::CancelCrop => self.leave_crop(ToolKind::Select),
            EditorAction::TogglePlay => self.toggle_play(),
            EditorAction::CutOut => self.cut_range(false),
            EditorAction::KeepOnly => self.cut_range(true),
            EditorAction::BringBack(from) => self.bring_back(from),
            EditorAction::SetShown(how) => self.show_selected(how),
            EditorAction::RemoveStill => self.look_for_still(),
            EditorAction::CancelLooking => {
                if self.looking.take().is_some() {
                    self.say("Stopped. Nothing was removed.");
                }
            }
        }
    }

}

pub(super) fn paths_match_case_insensitive(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}
