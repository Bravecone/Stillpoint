//! The Viewfinder layout: a title bar, a free canvas, and a row of cards that floats over its
//! lower edge (properties, tools, output). Pure: a [`Model`] goes in, places come out, so every
//! window size can be checked without a window. Lengths are in DIP; places are whole pixels.
//!
//! The specification is `prototypes/editor/editor.html`, layout "viewfinder".

use super::*;

/// Everything the layout depends on.
#[derive(Debug, Clone)]
pub(super) struct Model {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    /// A picture is open. Without one there are no tools, only ways to open one.
    pub picture: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    pub zoom_percent: u32,
    pub tool: ToolKind,
    pub props: Props,
    pub menu: Menu,
    pub format: ExportFormat,
    pub export_percent: u32,
    pub export_dims: (u32, u32),
    pub has_original: bool,
    pub hints: bool,
    /// Only for a recording: what its time strip shows.
    pub time: Option<Time>,
    /// Work on a recording that goes on beside the editing.
    pub busy: Option<Busy>,
}

/// How much is done, in percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Busy {
    Saving(u32),
    Looking(u32),
}

impl Model {
    /// Height of the time strip, kept free below the cards.
    fn below(&self) -> f32 {
        if self.time.is_some() { TIME_STRIP } else { 0.0 }
    }
}

/// Times are in 100 ns from the start of the file.
#[derive(Debug, Clone)]
pub(super) struct Time {
    pub length: i64,
    pub kept: Vec<Span>,
    /// The chosen stretch.
    pub range: Option<(i64, i64)>,
    pub playing: bool,
    /// The marks, from the back to the front.
    pub marks: Vec<Shown>,
}

/// When a mark is there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Shown {
    pub id: u64,
    pub color: ColorRgba,
    pub hides: bool,
    pub selected: bool,
    pub from: i64,
    pub to: i64,
}

/// The bar of a mark under the film.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Bar {
    pub rect: Rect,
    pub mark: Shown,
}

/// Places of the time strip.
#[derive(Debug, Clone, Copy)]
pub(super) struct Strip {
    pub panel: Rect,
    pub clock: Rect,
    /// The scale over the film; dragging there moves through time.
    pub ruler: Rect,
    pub film: Rect,
    /// The blue ends, outside the kept part.
    pub grips: (Rect, Rect),
    pub length: i64,
}

impl Strip {
    pub fn x_of(&self, time: i64) -> i32 {
        self.film.left + (time as i128 * self.film.width() as i128 / self.length.max(1) as i128) as i32
    }

    pub fn time_at(&self, x: i32) -> i64 {
        let along = (x - self.film.left).clamp(0, self.film.width());
        (along as i128 * self.length as i128 / self.film.width().max(1) as i128) as i64
    }
}

/// Properties of the selected mark, or of the next one.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Props {
    None,
    Crop {
        shape: CropShape,
        dims: (u32, u32),
    },
    Mark {
        tool: ToolKind,
        selected: bool,
        color: ColorRgba,
        size: Option<ContextualSizeSpec>,
        filled: Option<bool>,
        plate: Option<bool>,
        redact: Option<RedactMode>,
        /// Another mark exists, so the order means something.
        can_reorder: bool,
        /// Only for a mark of a recording: how long it is there in the result, or always.
        shown: Option<Option<i64>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Menu {
    None,
    File,
    Zoom,
    Mark,
    /// When the selected mark is there.
    Shown,
    Output,
    /// What to do with the chosen stretch of a recording; opens by itself.
    Range,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CaptionButton {
    Minimize,
    Maximize,
    Close,
}

/// How a control is drawn.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Look {
    Tool { named: bool },
    Icon(IconKind),
    /// Icon with a word, or the icon alone where room is short.
    IconText(IconKind, &'static str),
    Text(String),
    IconLabel(IconKind, String),
    /// Round, for playing and pausing.
    Round(IconKind),
    /// A removed part of a recording, with its length.
    Gap(String),
    /// Bold text button: the usual next step.
    Strong(&'static str),
    /// The one solid button. `joined` says which side touches its neighbour.
    Solid { icon: Option<IconKind>, text: &'static str, joined: Joined },
    Dot(ColorRgba),
    Slider,
    Segment(&'static str),
    Caption(CaptionButton),
    MenuItem { icon: Option<IconKind>, label: &'static str, hint: &'static str },
    /// Words that are not a control.
    Label { text: String, centered: bool },
    Note(String),
    /// A thin line, filled up to this percentage.
    Progress(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Joined {
    No,
    Right,
    Left,
}

#[derive(Debug, Clone)]
pub(super) struct Control {
    pub rect: Rect,
    pub look: Look,
    /// `None` for words that only inform.
    pub action: Option<EditorAction>,
    pub tooltip: String,
    /// Chosen, pressed, or open.
    pub on: bool,
    pub disabled: bool,
    pub in_menu: bool,
}

impl Control {
    /// Opens the menu that is open already, so it needs no explanation.
    pub fn on_open_menu(&self, open: Menu) -> bool {
        open != Menu::None && self.action == Some(EditorAction::ToggleMenu(open))
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Layout {
    pub controls: Vec<Control>,
    /// Floating cards, which keep presses away from the canvas.
    pub cards: Vec<Rect>,
    /// Backgrounds behind segmented choices.
    pub wells: Vec<Rect>,
    pub dividers: Vec<Rect>,
    pub menu: Option<Rect>,
    pub title_bar: Rect,
    /// Where the name of the file and its size are written.
    pub name: Rect,
    /// Part of the window the picture may lie under.
    pub stage: Rect,
    /// Part of the stage that nothing covers; a fitted picture stays inside.
    pub clear: Rect,
    /// The card shown while no picture is open.
    pub welcome: Option<Rect>,
    pub strip: Option<Strip>,
    pub bars: Vec<Bar>,
}

pub(super) const TITLE_BAR: f32 = 44.0;
pub(super) const TIME_STRIP: f32 = 100.0;
/// Height of a bar under the film, and from one row to the next.
const BAR: f32 = 7.0;
const BAR_ROW: f32 = 10.0;
/// Width of a blue end of the film.
const GRIP: f32 = 12.0;
/// Below this width the tools show no names.
const NAMES_FROM: f32 = 900.0;
/// Up to this width the properties have a row of their own. Those of a recording are wider,
/// because a mark has a time there.
fn has_two_rows(w: f32, recording: bool) -> bool {
    w <= if recording { 1290.0 } else { 1165.0 }
}
const TIGHT_TO: f32 = 650.0;
const CAPTION_W: f32 = 46.0;

pub(super) const TOOL_GROUPS: [&[ToolKind]; 3] = [
    &[ToolKind::Select, ToolKind::Crop],
    &[
        ToolKind::Arrow,
        ToolKind::Line,
        ToolKind::Rect,
        ToolKind::Ellipse,
        ToolKind::Highlight,
        ToolKind::Pen,
        ToolKind::Text,
        ToolKind::Step,
    ],
    &[ToolKind::Redact],
];

/// The short name written under the tool's icon.
pub(super) fn tool_name(tool: ToolKind) -> &'static str {
    match tool {
        ToolKind::Select => "Select",
        ToolKind::Crop => "Crop",
        ToolKind::Arrow => "Arrow",
        ToolKind::Line => "Line",
        ToolKind::Rect => "Box",
        ToolKind::Ellipse => "Ellipse",
        ToolKind::Highlight => "Marker",
        ToolKind::Pen => "Pen",
        ToolKind::Text => "Text",
        ToolKind::Step => "Step",
        ToolKind::Redact => "Hide",
    }
}

fn color_name(c: ColorRgba) -> &'static str {
    const NAMES: [&str; 5] = ["Red", "Blue", "Amber", "Green", "White"];
    match INK_PALETTE.iter().position(|p| *p == c) {
        Some(i) => NAMES[i],
        None => "Black",
    }
}

/// Collects controls while a card or menu is laid out from left to right.
struct Builder {
    scale: f32,
    hints: bool,
    in_menu: bool,
    out: Layout,
}

impl Builder {
    fn px(&self, l: f32, t: f32, r: f32, b: f32) -> Rect {
        let p = |v: f32| (v * self.scale).round() as i32;
        Rect::new(p(l), p(t), p(r), p(b))
    }

    /// Tooltip with its shortcut, if shortcuts are shown.
    fn tip(&self, text: &str, key: &str) -> String {
        if self.hints && !key.is_empty() {
            format!("{text} ({key})")
        } else {
            text.to_string()
        }
    }

    fn add(&mut self, (l, t, r, b): (f32, f32, f32, f32), look: Look, action: EditorAction) -> &mut Control {
        let rect = self.px(l, t, r, b);
        self.out.controls.push(Control {
            rect,
            look,
            action: Some(action),
            tooltip: String::new(),
            on: false,
            disabled: false,
            in_menu: self.in_menu,
        });
        self.out.controls.last_mut().expect("just added")
    }

    fn say(&mut self, (l, t, r, b): (f32, f32, f32, f32), look: Look) {
        let rect = self.px(l, t, r, b);
        self.out.controls.push(Control {
            rect,
            look,
            action: None,
            tooltip: String::new(),
            on: false,
            disabled: false,
            in_menu: self.in_menu,
        });
    }

    /// A choice between a few words. Returns the right edge.
    fn segments<T: PartialEq + Copy>(
        &mut self,
        (x, y, h): (f32, f32, f32),
        items: &[(T, &'static str, f32, &str)],
        chosen: T,
        action: impl Fn(T) -> EditorAction,
    ) -> f32 {
        let width: f32 = items.iter().map(|i| i.2).sum::<f32>() + 4.0;
        let well = self.px(x, y, x + width, y + h);
        self.out.wells.push(well);
        let mut l = x + 2.0;
        for (value, word, w, tip) in items {
            let c = self.add((l, y + 2.0, l + w, y + h - 2.0), Look::Segment(word), action(*value));
            c.on = *value == chosen;
            c.tooltip = tip.to_string();
            l += w;
        }
        x + width
    }
}

/// One part of the properties card: its width and how to place it.
enum Part {
    Dots(&'static [ColorRgba], ColorRgba),
    Slider(ContextualSizeSpec),
    Toggle(IconKind, bool, EditorAction, &'static str),
    Method(RedactMode),
    Shapes(CropShape),
    Dims(u32, u32),
    Reset,
    Done,
    Shown(Option<i64>),
    More,
    Delete,
}

const PROP_GAP: f32 = 4.0;
const PROP_PAD: f32 = 9.0;

fn parts(props: &Props) -> Vec<Part> {
    match props {
        Props::None => Vec::new(),
        Props::Crop { shape, dims } => {
            vec![Part::Shapes(*shape), Part::Dims(dims.0, dims.1), Part::Reset, Part::Done]
        }
        Props::Mark { selected, color, size, filled, plate, redact, shown, .. } => {
            let mut v = Vec::new();
            if let Some(mode) = redact {
                v.push(Part::Method(*mode));
            }
            match redact {
                Some(RedactMode::Opaque) => v.push(Part::Dots(&REDACT_SWATCHES, *color)),
                Some(RedactMode::VisualBlur) => {}
                None => v.push(Part::Dots(&INK_PALETTE, *color)),
            }
            if let Some(spec) = size {
                v.push(Part::Slider(*spec));
            }
            if let Some(on) = filled {
                v.push(Part::Toggle(IconKind::FilledBox, *on, EditorAction::ToggleRectFill, "Filled"));
            }
            if let Some(on) = plate {
                v.push(Part::Toggle(
                    IconKind::TextPlate,
                    *on,
                    EditorAction::ToggleTextPill,
                    "Dark plate behind the text",
                ));
            }
            if let Some(length) = shown {
                v.push(Part::Shown(*length));
            }
            if *selected {
                v.push(Part::More);
                v.push(Part::Delete);
            }
            v
        }
    }
}

const SHAPES: [(CropShape, &str, f32, &str); 4] = [
    (CropShape::Free, "Free", 44.0, "Any shape"),
    (CropShape::Wide, "16:9", 46.0, "Keep 16:9"),
    (CropShape::Classic, "4:3", 40.0, "Keep 4:3"),
    (CropShape::Square, "1:1", 38.0, "Keep a square"),
];
const METHODS: [(RedactMode, &str, f32, &str); 2] = [
    (RedactMode::Opaque, "Solid", 50.0, "Cannot be recovered"),
    (
        RedactMode::VisualBlur,
        "Blur",
        46.0,
        "Can sometimes be made readable again. Use Solid for secrets.",
    ),
];

impl Part {
    fn width(&self, slider: f32) -> f32 {
        match self {
            Self::Dots(c, _) => c.len() as f32 * 26.0,
            Self::Slider(_) => slider + 40.0,
            Self::Toggle(..) => 34.0,
            Self::Method(_) => METHODS.iter().map(|i| i.2).sum::<f32>() + 4.0,
            Self::Shapes(_) => SHAPES.iter().map(|i| i.2).sum::<f32>() + 4.0,
            Self::Dims(..) => 88.0,
            Self::Reset => 50.0,
            Self::Done => 50.0,
            Self::Shown(_) => 64.0,
            Self::More | Self::Delete => 32.0,
        }
    }

    /// Places the part from `x`, around the middle line `cy`.
    fn place(&self, b: &mut Builder, x: f32, cy: f32, slider: f32) {
        let w = self.width(slider);
        let row = |h: f32| (x, cy - h * 0.5, x + w, cy + h * 0.5);
        match self {
            Self::Dots(colors, current) => {
                for (i, c) in colors.iter().enumerate() {
                    let l = x + i as f32 * 26.0;
                    let d = b.add((l, cy - 15.0, l + 26.0, cy + 15.0), Look::Dot(*c), EditorAction::SetColor(*c));
                    d.on = c == current;
                    d.tooltip = color_name(*c).into();
                }
            }
            Self::Slider(spec) => {
                b.add((x, cy - 15.0, x + slider, cy + 15.0), Look::Slider, EditorAction::SizeSlider);
                b.say(
                    (x + slider, cy - 15.0, x + w, cy + 15.0),
                    Look::Label { text: format!("{:.0} px", spec.value), centered: true },
                );
            }
            Self::Toggle(icon, on, action, tip) => {
                let c = b.add(row(34.0), Look::Icon(*icon), action.clone());
                c.on = *on;
                c.tooltip = (*tip).into();
            }
            Self::Method(mode) => {
                b.segments((x, cy - 17.0, 34.0), &METHODS, *mode, EditorAction::SetRedactMode);
            }
            Self::Shapes(shape) => {
                b.segments((x, cy - 17.0, 34.0), &SHAPES, *shape, EditorAction::SetCropShape);
            }
            Self::Dims(iw, ih) => {
                b.say(row(30.0), Look::Label { text: format!("{iw} × {ih}"), centered: true })
            }
            Self::Reset => {
                b.add(row(34.0), Look::Text("Reset".into()), EditorAction::ResetCrop).tooltip =
                    "Back to the whole picture".into();
            }
            Self::Done => {
                let tip = b.tip("Crop the picture", "Enter");
                b.add(row(34.0), Look::Strong("Done"), EditorAction::ApplyCrop).tooltip = tip;
            }
            Self::Shown(length) => {
                let text = length.map_or("Always".into(), |l| format!("{} s", clip::seconds(l)));
                b.add(row(34.0), Look::Text(text), EditorAction::ToggleMenu(Menu::Shown)).tooltip = "When it is there".into();
            }
            Self::More => {
                b.add(row(34.0), Look::Icon(IconKind::More), EditorAction::ToggleMenu(Menu::Mark)).tooltip =
                    "Order, duplicate".into();
            }
            Self::Delete => {
                let tip = b.tip("Delete", "Del");
                b.add(row(34.0), Look::Icon(IconKind::Delete), EditorAction::DeleteSelected).tooltip = tip;
            }
        }
    }
}

fn props_width(parts: &[Part], slider: f32) -> f32 {
    if parts.is_empty() {
        return 0.0;
    }
    let inner: f32 = parts.iter().map(|p| p.width(slider)).sum();
    inner + (parts.len() - 1) as f32 * PROP_GAP + 2.0 * PROP_PAD
}

/// The part of the window that stays free. Depends on the window alone, not on what is selected,
/// so the picture does not move when properties come and go.
fn clear_area(w: f32, h: f32, below: f32) -> (f32, f32, f32, f32) {
    let (row, _) = deck_heights(w);
    let second = if has_two_rows(w, below > 0.0) { 52.0 } else { 0.0 };
    let bottom = h - below - (row + 28.0 + second);
    (20.0, TITLE_BAR + 8.0, w - 20.0, bottom.max(TITLE_BAR + 40.0))
}

/// [`Layout::clear`] for a window, without laying out the rest.
pub(super) fn clear_rect(width: u32, height: u32, scale: f32, below: f32) -> Rect {
    let scale = scale.max(0.5);
    let (l, t, r, b) = clear_area(width as f32 / scale, height as f32 / scale, below);
    let p = |v: f32| (v * scale).round() as i32;
    Rect::new(p(l), p(t), p(r), p(b))
}

/// Height of the tool row and distance to the lower edge.
fn deck_heights(w: f32) -> (f32, f32) {
    if w <= NAMES_FROM { (48.0, if w <= TIGHT_TO { 8.0 } else { 12.0 }) } else { (54.0, 12.0) }
}

pub(super) fn layout(m: &Model) -> Layout {
    let scale = m.scale.max(0.5);
    let (w, h) = (m.width as f32 / scale, m.height as f32 / scale);
    let mut b = Builder { scale, hints: m.hints, in_menu: false, out: Layout::default() };
    b.out.title_bar = b.px(0.0, 0.0, w, TITLE_BAR);
    b.out.stage = b.px(0.0, TITLE_BAR, w, h - m.below());
    b.out.clear = clear_rect(m.width, m.height, m.scale, m.below());

    title_bar(&mut b, m, w);
    if m.picture {
        deck(&mut b, m, w, h - m.below());
    } else {
        welcome(&mut b, w, h);
    }
    if let Some(t) = &m.time {
        time_strip(&mut b, t, w, h);
    }
    if let Some(busy) = m.busy {
        busy_card(&mut b, busy, w);
    }
    if m.menu == Menu::Range {
        range_menu(&mut b, m, w);
    } else {
        menu(&mut b, m, w, h);
    }
    b.out
}

fn title_bar(b: &mut Builder, m: &Model, w: f32) {
    let mut r = w;
    for (kind, action) in [
        (CaptionButton::Close, EditorAction::CloseWindow),
        (CaptionButton::Maximize, EditorAction::MaximizeWindow),
        (CaptionButton::Minimize, EditorAction::MinimizeWindow),
    ] {
        b.add((r - CAPTION_W, 0.0, r, TITLE_BAR), Look::Caption(kind), action);
        r -= CAPTION_W;
    }
    r -= 8.0;
    if m.picture {
        let zw = 62.0;
        let c = b.add(
            (r - zw, 5.0, r, 39.0),
            Look::Text(format!("{}%", m.zoom_percent)),
            EditorAction::ToggleMenu(Menu::Zoom),
        );
        c.tooltip = "Zoom".into();
        c.on = m.menu == Menu::Zoom;
        r -= zw + 7.0;
        let line = b.px(r - 1.0, 12.0, r, 32.0);
        b.out.dividers.push(line);
        r -= 8.0;
        for (icon, action, tip, key, can) in [
            (IconKind::Redo, EditorAction::Redo, "Redo", "Ctrl+Y", m.can_redo),
            (IconKind::Undo, EditorAction::Undo, "Undo", "Ctrl+Z", m.can_undo),
        ] {
            let tip = b.tip(tip, key);
            let c = b.add((r - 34.0, 5.0, r, 39.0), Look::Icon(icon), action);
            c.tooltip = tip;
            c.disabled = !can;
            r -= 36.0;
        }
    }
    let c = b.add((7.0, 5.0, 41.0, 39.0), Look::Icon(IconKind::Mark), EditorAction::ToggleMenu(Menu::File));
    c.tooltip = "Open or paste a picture".into();
    c.on = m.menu == Menu::File;
    b.out.name = b.px(47.0, 0.0, (r - 8.0).max(48.0), TITLE_BAR);
}

fn deck(b: &mut Builder, m: &Model, w: f32, h: f32) {
    let named = w > NAMES_FROM;
    let tight = w <= TIGHT_TO;
    let two_rows = has_two_rows(w, m.time.is_some());
    let (card_h, edge) = deck_heights(w);
    let side = if tight { 6.0 } else { 12.0 };
    let gap = 8.0;

    // Widths of the two fixed cards.
    let count = TOOL_GROUPS.iter().map(|g| g.len()).sum::<usize>() as f32;
    let line = if named { 11.0 } else if tight { 3.0 } else { 7.0 };
    let lines = (TOOL_GROUPS.len() - 1) as f32 * line;
    let (save_w, copy_w, arrow_w) = if named { (79.0, 84.0, 28.0) } else { (37.0, 81.0, 26.0) };
    let output_w = save_w + copy_w + arrow_w + 4.0 + 10.0;
    let room = w - 2.0 * side - gap - output_w - 10.0 - lines;
    let wish: f32 = if w > 1230.0 { 47.0 } else if named { 45.0 } else { 38.0 };
    let tool_w = wish.min((room / count).floor());
    let tool_h = if named { 44.0 } else { 38.0 };
    let tools_w = tool_w * count + lines + 10.0;

    let bottom = h - edge;
    let top = bottom - card_h;
    let cy = (top + bottom) * 0.5;

    // The tools stay in place whether or not there are properties beside them.
    let slider = if w > 1230.0 { 86.0 } else { 70.0 };
    let parts = parts(&m.props);
    let props_w = props_width(&parts, slider);
    let tools_x = if two_rows {
        (w - tools_w - gap - output_w) * 0.5
    } else {
        let free = w - 2.0 * side - 3.0 * gap - tools_w - output_w;
        let first: f32 = if m.time.is_some() { 478.0 } else if w > 1230.0 { 410.0 } else { 393.0 };
        side + (free * 0.5).max(first.min(free)) + gap
    };

    let card = b.px(tools_x, top, tools_x + tools_w, bottom);
    b.out.cards.push(card);
    let mut x = tools_x + 5.0;
    for (i, group) in TOOL_GROUPS.iter().enumerate() {
        if i > 0 {
            let l = b.px(x + (line - 1.0) * 0.5, cy - 12.0, x + (line + 1.0) * 0.5, cy + 12.0);
            b.out.dividers.push(l);
            x += line;
        }
        for &tool in *group {
            let tip = b.tip(tool_name(tool), tool.shortcut_char());
            let c = b.add(
                (x, cy - tool_h * 0.5, x + tool_w, cy + tool_h * 0.5),
                Look::Tool { named },
                EditorAction::SelectTool(tool),
            );
            c.on = m.tool == tool;
            c.tooltip = tip;
            x += tool_w;
        }
    }

    let out_x = tools_x + tools_w + gap;
    let card = b.px(out_x, top, out_x + output_w, bottom);
    b.out.cards.push(card);
    let bh = if named { 42.0 } else { 38.0 };
    let (bt, bb) = (cy - bh * 0.5, cy + bh * 0.5);
    let mut x = out_x + 5.0;
    let tip = b.tip("Save a copy", "Ctrl+S");
    let look = if named { Look::IconText(IconKind::Save, "Save") } else { Look::Icon(IconKind::Save) };
    b.add((x, bt, x + save_w, bb), look, EditorAction::SaveCopy).tooltip = tip;
    x += save_w + 2.0;
    let tip = b.tip(if m.time.is_some() { "Copy the recording as a file" } else { "Copy the picture" }, "Ctrl+C");
    b.add(
        (x, bt, x + copy_w, bb),
        Look::Solid { icon: Some(IconKind::Copy), text: "Copy", joined: Joined::Right },
        EditorAction::CopyClipboard,
    )
    .tooltip = tip;
    x += copy_w + 2.0;
    let c = b.add(
        (x, bt, x + arrow_w, bb),
        Look::Solid { icon: Some(IconKind::ChevronDown), text: "", joined: Joined::Left },
        EditorAction::ToggleMenu(Menu::Output),
    );
    c.tooltip = "Format, size, and other ways to save".into();

    if parts.is_empty() {
        return;
    }
    let (px, pt, pb) = if two_rows {
        ((w - props_w) * 0.5, top - gap - 46.0, top - gap)
    } else {
        (tools_x - gap - props_w, top, bottom)
    };
    let card = b.px(px, pt, px + props_w, pb);
    b.out.cards.push(card);
    let mut x = px + PROP_PAD;
    for p in &parts {
        p.place(b, x, (pt + pb) * 0.5, slider);
        x += p.width(slider) + PROP_GAP;
    }
}

/// Play, the clock, and the film with its scale. The film shows the whole file, so removed parts
/// can be brought back.
fn time_strip(b: &mut Builder, t: &Time, w: f32, h: f32) {
    let top = h - TIME_STRIP;
    let tight = w <= TIGHT_TO;
    let pad = if tight { 8.0 } else { 14.0 };
    let (icon, tip) = if t.playing { (IconKind::Pause, "Pause") } else { (IconKind::Play, "Play") };
    let tip = b.tip(tip, "Space");
    b.add((pad, top + 18.0, pad + 42.0, top + 60.0), Look::Round(icon), EditorAction::TogglePlay).tooltip = tip;
    let clock_l = pad + 52.0;
    let clock_r = clock_l + if tight { 62.0 } else { 78.0 };
    // Beside the film: cutting out what nobody needs to see.
    let named = w > NAMES_FROM;
    let still_w = if named { 164.0 } else { 38.0 };
    let still = (w - pad - still_w, top + 28.0, w - pad, top + 69.0);
    let c = if named {
        b.add(still, Look::IconLabel(IconKind::Cut, "Remove still parts".into()), EditorAction::RemoveStill)
    } else {
        b.add(still, Look::Icon(IconKind::Cut), EditorAction::RemoveStill)
    };
    c.tooltip = "Remove still parts: cut out where nothing moves and nothing is heard".into();
    let end = w - pad - still_w - 8.0;
    let film = b.px(clock_r + 8.0 + GRIP, top + 26.0, end - GRIP, top + 71.0);
    let mut s = Strip {
        panel: b.px(0.0, top, w, h),
        clock: b.px(clock_l, top + 18.0, clock_r, top + 60.0),
        ruler: b.px(clock_r + 8.0 + GRIP, top + 5.0, end - GRIP, top + 26.0),
        film,
        grips: Default::default(),
        length: t.length,
    };
    let (first, last) = (t.kept.first().map_or(0, |s| s.from), t.kept.last().map_or(t.length, |s| s.to));
    let grip = (GRIP * b.scale).round() as i32;
    let over = (2.0 * b.scale).round() as i32;
    let (a, z) = (s.x_of(first), s.x_of(last));
    s.grips = (Rect::new(a - grip, film.top - over, a, film.bottom + over), Rect::new(z, film.top - over, z + grip, film.bottom + over));
    for pair in t.kept.windows(2) {
        let (from, to) = (pair[0].to, pair[1].from);
        let rect = Rect::new(s.x_of(from), film.top, s.x_of(to), film.bottom);
        // Too narrow to hit; Undo and "Bring back" of a wider one still work.
        if rect.width() as f32 >= 4.0 * b.scale {
            let tooltip = "Bring back".to_string();
            let look = Look::Gap(format!("{} s", clip::seconds(to - from)));
            b.out.controls.push(Control { rect, look, action: Some(EditorAction::BringBack(from)), tooltip, on: false, disabled: false, in_menu: false });
        }
    }
    b.out.strip = Some(s);
    b.out.bars = bars(&s, &t.marks, b.scale);
}

/// Two rows are enough for most recordings; what does not fit lies on others in the second one.
fn bars(s: &Strip, marks: &[Shown], scale: f32) -> Vec<Bar> {
    let px = |v: f32| (v * scale).round() as i32;
    let mut order: Vec<&Shown> = marks.iter().collect();
    order.sort_by_key(|m| m.from);
    let mut ends = [i32::MIN; 2];
    let mut out: Vec<Bar> = Vec::new();
    for m in order {
        // Even the shortest one can be hit.
        let l = s.x_of(m.from).min(s.film.right - px(BAR));
        let r = s.x_of(m.to).max(l + px(BAR));
        let row = if ends[0] <= l { 0 } else { 1 };
        ends[row] = ends[row].max(r + px(1.0));
        let t = s.film.bottom + px(5.0) + row as i32 * px(BAR_ROW);
        out.push(Bar { rect: Rect::new(l, t, r, t + px(BAR)), mark: *m });
    }
    // The chosen one is never covered.
    out.sort_by_key(|b| b.mark.selected);
    out
}

/// At the top, where messages appear too.
fn busy_card(b: &mut Builder, busy: Busy, w: f32) {
    let (text, percent, cancel, tip) = match busy {
        Busy::Saving(p) => ("Saving the recording", p, EditorAction::CancelSaving, "Stop saving; no file is written"),
        Busy::Looking(p) => ("Looking for still parts", p, EditorAction::CancelLooking, "Stop; nothing is removed"),
    };
    let (cw, t) = (300.0, TITLE_BAR + 12.0);
    let l = ((w - cw) * 0.5).round();
    let card = b.px(l, t, l + cw, t + 50.0);
    b.out.cards.push(card);
    b.say((l + 16.0, t + 6.0, l + 210.0, t + 36.0), Look::Label { text: format!("{text}, {percent}%"), centered: false });
    b.say((l + 16.0, t + 40.0, l + cw - 16.0, t + 43.0), Look::Progress(percent));
    b.add((l + 214.0, t + 6.0, l + cw - 10.0, t + 36.0), Look::Text("Cancel".into()), cancel).tooltip = tip.into();
}

/// What can be done with the chosen stretch, right above it.
fn range_menu(b: &mut Builder, m: &Model, w: f32) {
    let (Some(s), Some((from, to))) = (b.out.strip, m.time.as_ref().and_then(|t| t.range)) else {
        return;
    };
    let (cut_w, keep_w, pad) = (134.0, 142.0, 6.0);
    let mw = cut_w + keep_w + 2.0 * pad + 2.0;
    let mid = (s.x_of(from) + s.x_of(to)) as f32 / (2.0 * b.scale);
    let l = (mid - mw * 0.5).clamp(8.0, (w - mw - 8.0).max(8.0));
    let bottom = s.film.top as f32 / b.scale - 22.0;
    let t = bottom - 46.0;
    b.out.menu = Some(b.px(l, t, l + mw, bottom));
    b.in_menu = true;
    let tip = b.tip("Remove this part", "Del");
    let word = format!("Cut out {} s", clip::seconds(to - from));
    let row = |x: f32, w: f32| (x, t + pad, x + w, bottom - pad);
    b.add(row(l + pad, cut_w), Look::IconLabel(IconKind::Cut, word), EditorAction::CutOut).tooltip = tip;
    b.add(row(l + pad + cut_w + 2.0, keep_w), Look::IconLabel(IconKind::Keep, "Keep only this".into()), EditorAction::KeepOnly).tooltip =
        "Remove everything else".into();
}

fn welcome(b: &mut Builder, w: f32, h: f32) {
    let (cw, ch) = (400.0f32.min(w - 24.0), 176.0);
    let l = (w - cw) * 0.5;
    let t = (TITLE_BAR + (h - TITLE_BAR - ch) * 0.5).max(TITLE_BAR + 8.0);
    b.out.welcome = Some(b.px(l, t, l + cw, t + ch));
    let (y, mid) = (t + ch - 24.0 - 42.0, l + cw * 0.5);
    let tip = b.tip("Open a picture", "Ctrl+O");
    b.add(
        (mid - 142.0, y, mid - 2.0, y + 42.0),
        Look::Solid { icon: Some(IconKind::Open), text: "Open…", joined: Joined::No },
        EditorAction::OpenFile,
    )
    .tooltip = tip;
    let tip = b.tip("Paste the picture on the clipboard", "Ctrl+V");
    b.add(
        (mid + 4.0, y, mid + 142.0, y + 42.0),
        Look::IconText(IconKind::Paste, "Paste"),
        EditorAction::PasteClipboard,
    )
    .tooltip = tip;
}

type Item = (Option<IconKind>, &'static str, &'static str, EditorAction, bool);

fn menu(b: &mut Builder, m: &Model, w: f32, h: f32) {
    let anchor = b
        .out
        .controls
        .iter()
        .find(|c| c.action == Some(EditorAction::ToggleMenu(m.menu)))
        .map(|c| c.rect);
    let Some(anchor) = anchor else {
        return; // Closed, or its button is gone.
    };
    let (al, at, ar, ab) = (
        anchor.left as f32 / b.scale,
        anchor.top as f32 / b.scale,
        anchor.right as f32 / b.scale,
        anchor.bottom as f32 / b.scale,
    );
    const ROW: f32 = 34.0;
    const PAD: f32 = 6.0;
    let z = |a: ZOrderAction| EditorAction::Reorder(a);
    let items: Vec<Item> = match m.menu {
        Menu::None | Menu::Range => return,
        Menu::File => vec![
            (Some(IconKind::Open), "Open…", "Ctrl+O", EditorAction::OpenFile, true),
            (Some(IconKind::Paste), "Paste picture", "Ctrl+V", EditorAction::PasteClipboard, true),
        ],
        Menu::Zoom => vec![
            (None, "Fit", "Ctrl+0", EditorAction::ZoomFit, true),
            (None, "100%", "Ctrl+1", EditorAction::ZoomTo(100), true),
            (None, "200%", "", EditorAction::ZoomTo(200), true),
            (None, "50%", "", EditorAction::ZoomTo(50), true),
        ],
        Menu::Mark => {
            let can = matches!(m.props, Props::Mark { can_reorder: true, .. });
            vec![
                (Some(IconKind::BringToFront), "To the front", "Ctrl+Shift+]", z(ZOrderAction::BringToFront), can),
                (Some(IconKind::BringForward), "One forward", "Ctrl+]", z(ZOrderAction::BringForward), can),
                (Some(IconKind::SendBackward), "One back", "Ctrl+[", z(ZOrderAction::SendBackward), can),
                (Some(IconKind::SendToBack), "To the back", "Ctrl+Shift+[", z(ZOrderAction::SendToBack), can),
                (Some(IconKind::Copy), "Duplicate", "Ctrl+D", EditorAction::Duplicate, true),
            ]
        }
        Menu::Shown => vec![
            (None, "Whole recording", "", EditorAction::SetShown(ShownFor::Always), true),
            (None, "3 seconds from here", "", EditorAction::SetShown(ShownFor::ThreeSeconds), true),
            (None, "From here to the end", "", EditorAction::SetShown(ShownFor::Rest), true),
        ],
        Menu::Output => {
            let mut v: Vec<Item> = vec![(None, "Save as…", "Ctrl+Shift+S", EditorAction::SaveAs, true)];
            if m.time.is_some() {
                v.insert(0, (None, "Copy this frame as an image", "", EditorAction::CopyFrame, true));
            }
            if m.has_original {
                v.push((None, "Replace the original…", "", EditorAction::OverwriteOriginal, m.format != ExportFormat::Gif));
            }
            v
        }
    };
    let (mw, head) = match m.menu {
        Menu::Output => (284.0, 178.0),
        Menu::Mark => (238.0, 0.0),
        Menu::Zoom => (164.0, 0.0),
        _ => (214.0, 0.0),
    };
    let mh = head + items.len() as f32 * ROW + 2.0 * PAD;
    // Under a button of the title bar, over a button of the cards.
    let l = if m.menu == Menu::File { al } else { ar - mw }.clamp(8.0, (w - mw - 8.0).max(8.0));
    let t = if at < h * 0.5 { ab + 6.0 } else { at - mh - 10.0 }.max(4.0);
    b.out.menu = Some(b.px(l, t, l + mw, t + mh));
    b.in_menu = true;
    let mut y = t + PAD;
    if m.menu == Menu::Output {
        let third = (mw - 2.0 * PAD - 8.0 - 4.0) / 3.0;
        let (x, dims) = (l + PAD + 4.0, m.export_dims);
        let formats = [
            (ExportFormat::Png, "PNG", third, ""),
            (ExportFormat::Jpg, "JPG", third, ""),
            (ExportFormat::Bmp, "BMP", third, ""),
        ];
        let half = third * 1.5;
        let moving = [
            (ExportFormat::Mp4, "MP4", half, "A video, with sound if there is any"),
            (ExportFormat::Gif, "GIF", half, "An animated picture for places that take no video"),
        ];
        let formats: &[_] = if m.time.is_some() { &moving } else { &formats };
        b.segments((x, y + 4.0, 34.0), formats, m.format, EditorAction::SetFormat);
        let top = y;
        let sizes = [(100, "Full size", third, ""), (75, "75%", third, ""), (50, "50%", third, "")];
        b.segments((x, top + 42.0, 34.0), &sizes, m.export_percent, EditorAction::SetExportSize);
        b.say(
            (x + 4.0, top + 80.0, l + mw - PAD - 8.0, top + 130.0),
            Look::Note(match &m.time {
                Some(t) => {
                    let left = t.kept.iter().map(|s| s.to - s.from).sum();
                    let gif = if m.format == ExportFormat::Gif { ", 12.5 pictures per second, no sound" } else { "" };
                    format!("{} × {} px, {}{gif}. What you hid with Solid cannot be recovered from the copy.", dims.0, dims.1, clip::clock(left, 1))
                }
                None => format!("{} × {} px. What you hid with Solid cannot be recovered from the copy.", dims.0, dims.1),
            }),
        );
        b.add(
            (x, top + 134.0, l + mw - PAD - 4.0, top + 172.0),
            Look::Solid { icon: None, text: "Save a copy", joined: Joined::No },
            EditorAction::SaveCopy,
        );
        y += head;
    }
    for (icon, label, hint, action, enabled) in items {
        let hint = if m.hints { hint } else { "" };
        let look = Look::MenuItem { icon, label, hint };
        b.add((l + PAD, y, l + mw - PAD, y + ROW), look, action).disabled = !enabled;
        y += ROW;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(w: f32, h: f32, scale: f32) -> Model {
        Model {
            width: (w * scale).round() as u32,
            height: (h * scale).round() as u32,
            scale,
            picture: true,
            can_undo: true,
            can_redo: false,
            zoom_percent: 100,
            tool: ToolKind::Arrow,
            props: Props::None,
            menu: Menu::None,
            format: ExportFormat::Png,
            export_percent: 100,
            export_dims: (1920, 1080),
            has_original: true,
            hints: true,
            time: None,
            busy: None,
        }
    }

    fn recording(range: Option<(i64, i64)>) -> Option<Time> {
        let s = clip::SECOND;
        let kept = [(s, 20 * s), (21 * s, 40 * s), (40 * s + s / 10, 95 * s)].map(|(from, to)| Span { from, to });
        let mark = |id: u64, from: i64, to: i64| Shown { id, color: INK_PALETTE[0], hides: false, selected: id == 2, from: from * s / 10, to: to * s / 10 };
        let marks = vec![mark(1, 0, 1000), mark(2, 20, 50), mark(3, 40, 70), mark(4, 70, 100), mark(5, 999, 1000)];
        Some(Time { length: 100 * s, kept: kept.to_vec(), range, playing: false, marks })
    }

    /// The time strip takes its place from the picture, never from the cards.
    #[test]
    fn the_time_strip_fits_below_everything_at_any_size() {
        for scale in [1.0, 1.5, 2.0, 3.0] {
            let mut w = 640.0;
            while w <= 2600.0 {
                for range in [None, Some((0, clip::SECOND)), Some((99 * clip::SECOND, 100 * clip::SECOND)), Some((0, 100 * clip::SECOND))] {
                    for menu in [Menu::None, Menu::Range, Menu::Output, Menu::Zoom] {
                        let busy = (menu != Menu::Zoom).then_some(if menu == Menu::None { Busy::Looking(100) } else { Busy::Saving(43) });
                        let format = if menu == Menu::None { ExportFormat::Mp4 } else { ExportFormat::Gif };
                        let m = Model { time: recording(range), busy, menu, format, ..model(w, 440.0, scale) };
                        let l = layout(&m);
                        let at = format!("{w} wide at {scale}, {range:?}, {menu:?}");
                        selftest::check_controls(&l, m.width, m.height).unwrap_or_else(|e| panic!("{at}: {e}"));
                        let s = l.strip.expect("a strip");
                        assert!(l.cards.iter().all(|c| c.bottom <= s.panel.top) && l.stage.bottom <= s.panel.top, "{at}: covered");
                        assert!(s.film.width() as f32 > 300.0 * scale, "{at}: the film is too short");
                        assert!(s.clock.right <= s.film.left - (GRIP * scale) as i32, "{at}: the clock is covered");
                        assert!(l.bars.len() == 5 && l.bars[4].mark.id == 2, "{at}: the chosen bar is in front");
                        assert!(l.bars.iter().all(|b| b.rect.top > s.grips.0.bottom && b.rect.bottom <= s.panel.bottom && b.rect.width() as f32 >= 6.0 * scale), "{at}: a bar cannot be hit");
                        assert!(l.clear.height() as f32 > 150.0 * scale, "{at}: no room for the picture");
                        assert_eq!(l.menu.is_some(), menu != Menu::None && (menu != Menu::Range || range.is_some()), "{at}");
                        let gaps = l.controls.iter().filter(|c| matches!(c.look, Look::Gap(_))).count();
                        assert!(gaps == 1 || w * scale > 2000.0 && gaps == 2, "{at}: {gaps} removed parts");
                    }
                }
                w += 41.0;
            }
        }
    }

    #[test]
    fn bars_take_a_second_row_only_where_they_would_meet() {
        let l = layout(&Model { time: recording(None), ..model(1600.0, 700.0, 1.0) });
        let s = l.strip.unwrap();
        let row = |id: u64| l.bars.iter().find(|b| b.mark.id == id).map(|b| (b.rect.top - s.film.bottom) / 10).unwrap();
        assert_eq!([1, 2, 3, 4, 5].map(row), [0, 1, 1, 1, 1]);
        let mut time = recording(None);
        time.as_mut().unwrap().marks.remove(0);
        let l = layout(&Model { time, ..model(1600.0, 700.0, 1.0) });
        let row = |id: u64| l.bars.iter().find(|b| b.mark.id == id).map(|b| (b.rect.top - s.film.bottom) / 10).unwrap();
        assert_eq!([2, 3, 4, 5].map(row), [0, 1, 0, 0]);
    }

    /// With a time, the properties are wider, and there the cards must fit just the same.
    #[test]
    fn a_mark_of_a_recording_fits_at_any_size() {
        for scale in [1.0, 1.5, 2.0] {
            let mut w = 640.0;
            while w <= 2600.0 {
                let mut places = Vec::new();
                for mut props in all_props() {
                    if let Props::Mark { selected: true, shown, .. } = &mut props {
                        *shown = Some(Some(12_345 * clip::SECOND));
                    }
                    for menu in [Menu::None, Menu::Shown, Menu::Mark] {
                        let m = Model { props: props.clone(), menu, time: recording(None), ..model(w, 440.0, scale) };
                        let l = layout(&m);
                        let at = format!("{w} wide at {scale}, {props:?}, {menu:?}");
                        selftest::check_controls(&l, m.width, m.height).unwrap_or_else(|e| panic!("{at}: {e}"));
                        assert!(l.cards.iter().all(|c| c.top >= l.clear.bottom), "{at}: a card covers the picture");
                        assert!(menu != Menu::Shown || l.menu.is_some() == matches!(props, Props::Mark { selected: true, .. }), "{at}");
                        places.push((l.cards[0], l.clear));
                    }
                }
                assert!(places.windows(2).all(|p| p[0] == p[1]), "{w}: something moved");
                w += 23.0;
            }
        }
    }

    #[test]
    fn places_on_the_film_and_times_match() {
        let s = layout(&Model { time: recording(None), ..model(1200.0, 700.0, 1.5) }).strip.unwrap();
        assert_eq!((s.time_at(s.film.left - 99), s.time_at(s.film.right + 99)), (0, 100 * clip::SECOND));
        for x in s.film.left..=s.film.right {
            assert!((s.x_of(s.time_at(x)) - x).abs() <= 1);
        }
        assert_eq!((s.grips.0.right, s.grips.1.left), (s.x_of(clip::SECOND), s.x_of(95 * clip::SECOND)));
    }

    fn all_props() -> Vec<Props> {
        let size = ToolSizing::from_config(None, None, None, None);
        let mark = |tool, redact: Option<RedactMode>, selected| Props::Mark {
            tool,
            selected,
            color: INK_PALETTE[0],
            size: size.spec_for_tool(tool, redact.unwrap_or(RedactMode::Opaque)),
            filled: (tool == ToolKind::Rect).then_some(true),
            plate: (tool == ToolKind::Text).then_some(true),
            redact,
            can_reorder: true,
            shown: None,
        };
        let mut v = vec![Props::None, Props::Crop { shape: CropShape::Wide, dims: (12800, 10800) }];
        for selected in [false, true] {
            for tool in [ToolKind::Arrow, ToolKind::Rect, ToolKind::Text, ToolKind::Step] {
                v.push(mark(tool, None, selected));
            }
            v.push(mark(ToolKind::Redact, Some(RedactMode::Opaque), selected));
            v.push(mark(ToolKind::Redact, Some(RedactMode::VisualBlur), selected));
        }
        v
    }

    /// Every control inside the window, nothing on top of anything else, and every tool there,
    /// at every width, scaling, property set, and open menu.
    #[test]
    fn nothing_overlaps_or_leaves_the_window_at_any_size() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 3.0] {
            let mut w = 600.0;
            while w <= 2600.0 {
                for props in all_props() {
                    for menu in [Menu::None, Menu::File, Menu::Zoom, Menu::Mark, Menu::Output] {
                        let m = Model { props: props.clone(), menu, ..model(w, 400.0, scale) };
                        let l = layout(&m);
                        let at = format!("{w} wide at {scale}, {props:?}, {menu:?}");
                        selftest::check_controls(&l, m.width, m.height).unwrap_or_else(|e| panic!("{at}: {e}"));
                        let tools = l
                            .controls
                            .iter()
                            .filter(|c| matches!(c.action, Some(EditorAction::SelectTool(_))))
                            .count();
                        assert_eq!(tools, 11, "{at}: a tool is missing");
                    }
                }
                w += 13.0;
            }
        }
    }

    /// The tools must not jump when properties appear, and no card may cover the fitted picture.
    #[test]
    fn tools_stay_in_place_and_the_picture_stays_free() {
        for w in [624.0, 760.0, 900.0, 1100.0, 1166.0, 1240.0, 1920.0, 2560.0] {
            let mut places = Vec::new();
            for props in all_props() {
                let l = layout(&Model { props, ..model(w, 700.0, 1.0) });
                assert!(
                    l.cards.iter().all(|c| c.top >= l.clear.bottom),
                    "{w}: a card covers the picture"
                );
                places.push((l.cards[0], l.cards[1], l.clear));
            }
            assert!(places.windows(2).all(|p| p[0] == p[1]), "{w}: something moved");
        }
    }

    #[test]
    fn names_go_before_tools_do() {
        let named = |w| layout(&model(w, 700.0, 1.0)).controls.iter().any(|c| c.look == Look::Tool { named: true });
        assert!(named(901.0));
        assert!(!named(900.0));
    }

    #[test]
    fn without_a_picture_there_is_only_a_way_to_open_one() {
        let l = layout(&Model { picture: false, ..model(700.0, 440.0, 1.0) });
        assert!(l.cards.is_empty() && l.welcome.is_some());
        assert!(l.controls.iter().any(|c| c.action == Some(EditorAction::OpenFile)));
        assert!(!l.controls.iter().any(|c| c.action == Some(EditorAction::SaveCopy)));
    }
}
