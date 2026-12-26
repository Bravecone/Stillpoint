//! Draws the marks into every picture of a recording that is being saved, on the graphics card.
//!
//! The marks are drawn as one transparent picture that is laid over each frame, and again only
//! when one appears or goes. Before
//! that, everything hidden with Solid is painted over and Blur is computed anew for every frame,
//! in the same order as for a single picture.

use std::rc::Rc;

use stillpoint_annotate::{AnnotationDocument, AnnotationShape, ColorRgba, Moment, RectF, RedactMode, Span};
use stillpoint_record::{Cover, Gpu, Marks, Res, When};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::core::Interface;
use windows_numerics::Vector2;

use crate::d2d_draw::{color_to_d2d, create_round_stroke_style, draw_marks};

/// Whole pixels that `r` touches, inside the picture. `None` if there are none.
fn pixels(r: RectF, (w, h): (u32, u32)) -> Option<D2D_RECT_U> {
    let clamp = |v: f32, max: u32| v.clamp(0.0, max as f32) as u32;
    let out = D2D_RECT_U { left: clamp(r.left.floor(), w), top: clamp(r.top.floor(), h), right: clamp(r.right.ceil(), w), bottom: clamp(r.bottom.ceil(), h) };
    (out.right > out.left && out.bottom > out.top).then_some(out)
}

fn floats(r: D2D_RECT_U) -> D2D_RECT_F {
    D2D_RECT_F { left: r.left as f32, top: r.top as f32, right: r.right as f32, bottom: r.bottom as f32 }
}

struct Blur {
    place: D2D_RECT_U,
    /// The covered part of the current frame.
    patch: ID2D1Bitmap1,
    effect: ID2D1Effect,
}

pub(crate) struct VideoMarks {
    doc: AnnotationDocument,
    size: (u32, u32),
    /// The marks prepared below.
    there: Vec<u64>,
    covers: Option<Rc<Vec<Cover>>>,
    factory: ID2D1Factory1,
    dwrite: IDWriteFactory,
    ctx: ID2D1DeviceContext,
    threads: ID3D11Multithread,
    solid: Vec<(D2D_RECT_F, ID2D1SolidColorBrush)>,
    blurs: Vec<Blur>,
    over: Option<ID2D1Bitmap1>,
    /// The marked picture. Direct2D cannot draw into the format of the decoder.
    result: (ID3D11Texture2D, ID2D1Bitmap1),
    /// The frame given last, for reading.
    frame: Option<(ID3D11Texture2D, ID2D1Bitmap1)>,
}

fn bitmap(ctx: &ID2D1DeviceContext, (w, h): (u32, u32), alpha: D2D1_ALPHA_MODE, options: D2D1_BITMAP_OPTIONS) -> Res<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: alpha },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: options,
        ..Default::default()
    };
    unsafe { ctx.CreateBitmap(D2D_SIZE_U { width: w, height: h }, None, 0, &props) }.map_err(|e| format!("memory for the marks: {e}"))
}

fn of_texture(ctx: &ID2D1DeviceContext, t: &ID3D11Texture2D, alpha: D2D1_ALPHA_MODE, options: D2D1_BITMAP_OPTIONS) -> windows::core::Result<ID2D1Bitmap1> {
    unsafe {
        let surface: IDXGISurface = t.cast()?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: surface.GetDesc()?.Format, alphaMode: alpha },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: options,
            ..Default::default()
        };
        ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props))
    }
}

impl VideoMarks {
    pub fn new(gpu: &Gpu, size: (u32, u32), doc: &AnnotationDocument) -> Res<Self> {
        let run = || unsafe {
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let ctx = factory.CreateDevice(&gpu.device.cast::<IDXGIDevice>()?)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            ctx.SetDpi(96.0, 96.0);
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: size.0,
                Height: size.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            let mut texture = None;
            gpu.device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.expect("a texture");
            let target = of_texture(&ctx, &texture, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_TARGET)?;
            windows::core::Result::Ok((factory, ctx, dwrite, gpu.context.cast::<ID3D11Multithread>()?, (texture, target)))
        };
        let (factory, ctx, dwrite, threads, result) = run().map_err(|e| format!("preparing the marks: {e}"))?;
        let doc = doc.of_moment(None);
        Ok(Self { doc, size, there: Vec::new(), covers: None, factory, dwrite, ctx, threads, solid: Vec::new(), blurs: Vec::new(), over: None, result, frame: None })
    }

    /// Prepares exactly these marks.
    fn prepare(&mut self, doc: &AnnotationDocument) -> Res<()> {
        let size = self.size;
        (self.covers, self.solid, self.blurs) = (None, Vec::new(), Vec::new());
        let mut hidden = Vec::new();
        for item in doc.items() {
            let AnnotationShape::Redact { rect, mode } = item.shape else { continue };
            let Some(place) = pixels(rect, size) else { continue };
            match mode {
                RedactMode::Opaque => {
                    let brush = unsafe { self.ctx.CreateSolidColorBrush(&color_to_d2d(item.color), None) }.map_err(|e| format!("preparing the marks: {e}"))?;
                    self.solid.push((floats(place), brush));
                    hidden.push((place, item.color));
                }
                RedactMode::VisualBlur => {
                    let radius = if item.stroke_width >= 4.0 { item.stroke_width.round() } else { 10.0 }.clamp(2.0, 18.0);
                    let blur = self.blur(place, radius)?;
                    self.blurs.push(blur);
                }
            }
        }
        if !doc.is_empty() {
            let over = match self.over.take() {
                Some(o) => o,
                None => bitmap(&self.ctx, size, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_TARGET)?,
            };
            let stroke = create_round_stroke_style(&self.factory);
            self.on(&over, |c| unsafe {
                c.Clear(Some(&D2D1_COLOR_F::default()));
                // Coloured edges of letters need to know what is behind them.
                c.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                draw_marks(&self.factory, c, &self.dwrite, stroke.as_ref(), doc, size, (0.0, 0.0));
                Ok(())
            })?;
            if !hidden.is_empty() {
                let covers: Res<Vec<_>> = hidden.into_iter().map(|(place, colour)| self.cover(&over, place, colour)).collect();
                self.covers = Some(Rc::new(covers?));
            }
            self.over = Some(over);
        }
        Ok(())
    }

    /// Where the drawn marks leave nothing but this colour.
    fn cover(&self, over: &ID2D1Bitmap1, place: D2D_RECT_U, colour: ColorRgba) -> Res<Cover> {
        let (w, h) = ((place.right - place.left) as usize, (place.bottom - place.top) as usize);
        let copy = bitmap(&self.ctx, (w as u32, h as u32), D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW)?;
        let colour = [colour.b, colour.g, colour.r];
        let mut plain = Vec::with_capacity(w * h);
        let read = |plain: &mut Vec<bool>| unsafe {
            copy.CopyFromBitmap(None, over, Some(&place))?;
            let map = copy.Map(D2D1_MAP_OPTIONS_READ)?;
            for y in 0..h {
                let row = std::slice::from_raw_parts(map.bits.add(y * map.pitch as usize), w * 4);
                plain.extend(row.chunks_exact(4).map(|p| p[..3] == colour && p[3] == 255));
            }
            copy.Unmap()
        };
        unsafe { self.threads.Enter() };
        let done = read(&mut plain);
        unsafe { self.threads.Leave() };
        done.map_err(|e: windows::core::Error| format!("preparing the check: {e}"))?;
        Ok(Cover { place: (place.left, place.top, place.right, place.bottom), colour, plain })
    }

    /// Three box blurs of this radius, as for a single picture, are close to this bell curve.
    fn blur(&self, place: D2D_RECT_U, radius: f32) -> Res<Blur> {
        let deviation = (((2.0 * radius + 1.0).powi(2) - 1.0) / 4.0).sqrt();
        let patch = bitmap(&self.ctx, (place.right - place.left, place.bottom - place.top), D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BITMAP_OPTIONS_NONE)?;
        let run = || unsafe {
            let effect = self.ctx.CreateEffect(&CLSID_D2D1GaussianBlur)?;
            effect.SetInput(0, &patch, true);
            let set = |p: u32, v: [u8; 4], kind| effect.SetValue(p, kind, &v);
            set(D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, deviation.to_le_bytes(), D2D1_PROPERTY_TYPE_FLOAT)?;
            // Nothing from outside the box gets in, and the box has no pale edges.
            set(D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_BORDER_MODE_HARD.0.to_le_bytes(), D2D1_PROPERTY_TYPE_ENUM)?;
            windows::core::Result::Ok(effect)
        };
        let effect = run().map_err(|e| format!("preparing Blur: {e}"))?;
        Ok(Blur { place, patch, effect })
    }

    /// Draws into `target`. Decoder and encoder use the same graphics card from other threads.
    fn on(&self, target: &ID2D1Bitmap1, draw: impl FnOnce(&ID2D1DeviceContext) -> windows::core::Result<()>) -> Res<()> {
        unsafe {
            self.threads.Enter();
            self.ctx.SetTarget(target);
            self.ctx.BeginDraw();
            let drawn = draw(&self.ctx);
            let ended = self.ctx.EndDraw(None, None);
            self.ctx.SetTarget(None);
            self.threads.Leave();
            // A mark may hide something: one that failed must stop the saving.
            drawn.and(ended).map_err(|e| format!("drawing the marks: {e}"))
        }
    }
}

impl Marks for VideoMarks {
    fn draw(&mut self, picture: &ID3D11Texture2D, when: When) -> Res<ID3D11Texture2D> {
        let doc = self.doc.of_moment(Some(moment(when)));
        let there: Vec<u64> = doc.items().iter().map(|i| i.id).collect();
        if there != self.there {
            self.prepare(&doc)?;
            self.there = there;
        }
        let Some(over) = self.over.as_ref().filter(|_| !self.there.is_empty()) else { return Ok(picture.clone()) };
        if self.frame.as_ref().is_none_or(|f| f.0 != *picture) {
            let b = of_texture(&self.ctx, picture, D2D1_ALPHA_MODE_IGNORE, D2D1_BITMAP_OPTIONS_NONE);
            self.frame = Some((picture.clone(), b.map_err(|e| format!("reading a picture for the marks: {e}"))?));
        }
        let frame = &self.frame.as_ref().expect("a frame").1;
        self.on(&self.result.1, |c| unsafe {
            c.DrawBitmap(frame, None, 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
            c.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            for (place, brush) in &self.solid {
                c.FillRectangle(place, brush);
            }
            for b in &self.blurs {
                c.Flush(None, None)?;
                b.patch.CopyFromRenderTarget(None, c, Some(&b.place))?;
                let to = floats(b.place);
                c.PushAxisAlignedClip(&to, D2D1_ANTIALIAS_MODE_ALIASED);
                let at = Vector2 { X: to.left, Y: to.top };
                c.DrawImage(&b.effect.GetOutput()?, Some(&at), None, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                c.PopAxisAlignedClip();
            }
            c.DrawBitmap(over, None, 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
            Ok(())
        })?;
        Ok(self.result.0.clone())
    }

    /// What hides is there in whole pictures, so it divides none.
    fn next_change(&self, after: i64) -> Option<i64> {
        let times = self.doc.items().iter().filter(|i| !i.hides()).filter_map(|i| i.shown);
        times.flat_map(|s| [s.from, s.to]).filter(|t| *t > after).min()
    }

    fn hides(&self) -> bool {
        self.doc.items().iter().any(|i| matches!(i.shape, AnnotationShape::Redact { mode: RedactMode::Opaque, .. }))
    }

    fn covers(&self) -> Option<Rc<Vec<Cover>>> {
        self.covers.clone()
    }
}

fn moment(when: When) -> Moment {
    Moment { at: when.at, picture: Span { from: when.picture.0, to: when.picture.1 } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stillpoint_annotate::PointF;
    use stillpoint_output::BgraImage;
    use stillpoint_record::{Export, Output, Source, export, sample};

    /// The same marks on one picture and in every frame of a recording.
    #[test]
    fn marks_look_the_same_as_on_a_picture_and_hide_in_every_frame() {
        let _mf = stillpoint_record::MediaFoundation::start().unwrap();
        let size = (640, 360);
        let dir = std::env::temp_dir().join(format!("stillpoint-marks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let times = sample::uneven(60);
        let Some(from) = sample::write(&dir, "original", size, &times, false).unwrap() else { return };
        let end = times[59].0 + times[59].1;
        let mut doc = AnnotationDocument::for_recording(end);
        let mut add = |shape, color, stroke_width| {
            doc.add_item(color, stroke_width, shape);
        };
        let red = ColorRgba { r: 230, g: 30, b: 40, a: 255 };
        let dark = ColorRgba { r: 9, g: 13, b: 20, a: 255 };
        let r = RectF::normalized;
        add(AnnotationShape::Rect { rect: r(20.0, 20.0, 200.0, 120.0), filled: true }, red, 6.0);
        add(AnnotationShape::Redact { rect: r(300.0, 100.0, 460.0, 260.0), mode: RedactMode::VisualBlur }, dark, 12.0);
        // Over half of the box and a part of the blur.
        add(AnnotationShape::Redact { rect: r(100.0, 60.0, 340.0, 200.0), mode: RedactMode::Opaque }, dark, 1.0);
        add(AnnotationShape::Arrow { start: PointF { x: 600.0, y: 330.0 }, end: PointF { x: 280.0, y: 150.0 } }, red, 8.0);
        add(AnnotationShape::Text { origin: PointF { x: 40.0, y: 260.0 }, text: "Same".into(), font_px: 40.0, with_pill: true }, red, 1.0);
        // For a time: an ellipse, and Solid from the middle of picture 30 to that of picture 45.
        let middle = |n: usize| times[n].0 + times[n].1 / 2;
        let time = |from, to| Some(Span { from: middle(from), to: middle(to) });
        // Grey: at the edges of red, the encoder changes much on its own.
        doc.add_item(ColorRgba { r: 150, g: 150, b: 150, a: 255 }, 6.0, AnnotationShape::Ellipse { rect: r(480.0, 20.0, 620.0, 120.0) });
        assert!(doc.set_selected_shown(time(10, 20), true));
        let (left, late) = (480, r(480.0, 200.0, 630.0, 300.0));
        doc.add_item(dark, 1.0, AnnotationShape::Redact { rect: late, mode: RedactMode::Opaque });
        assert!(doc.set_selected_shown(time(30, 45), true));

        let gpu = Gpu::for_monitor(Default::default()).unwrap();
        let job = Export { output: Output::Mp4, from, spans: vec![(0, end)], frame: (0, 0, 640, 360), percent: 100, unchanged: false, dir: dir.clone(), stem: "marked".into() };
        let done = export(&job, |gpu| VideoMarks::new(gpu, size, &doc), |_| true).unwrap();
        let mut s = Source::open(&done.path, &gpu.device).unwrap();
        for (n, t) in times.iter().enumerate() {
            // Late in the picture, where a mark that begins in its middle is there.
            let p = s.at(t.0 + t.1 * 3 / 4).unwrap();
            let got = s.pixels(&p).unwrap();
            let still = BgraImage { width: 640, height: 360, bgra: sample::numbered(size, n) };
            let at = Moment { at: t.0 + t.1 * 3 / 4, picture: Span { from: t.0, to: t.0 + t.1 } };
            let want = crate::d2d_draw::flatten_annotations_high_quality(&still, &doc.of_moment(Some(at))).bgra;
            let early = s.at(t.0 + t.1 / 5).unwrap();
            for px in [&got, &s.pixels(&early).unwrap()] {
                let hidden = px[(250 * 640 + left + 60) * 4..][..3].iter().zip([20, 13, 9]).all(|(p, c)| p.abs_diff(c) <= 8);
                assert_eq!(hidden, (30..=45).contains(&n), "picture {n}: hidden from its start to its end");
            }
            // The upper edge of the ellipse, on a black or white field.
            let grey = got[(20 * 640 + 550) * 4 + 1].abs_diff(150) < 40;
            assert_eq!(grey, (10..20).contains(&n), "picture {n}: the ellipse");
            let mut sum = 0u64;
            for y in 0..360usize {
                for x in 0..640usize {
                    let at = (y * 640 + x) * 4;
                    let off = (0..3).map(|k| got[at + k].abs_diff(want[at + k])).max().unwrap();
                    sum += off as u64;
                    // Hidden: nothing of the picture, except where the arrow lies on it.
                    let arrow = want[at..at + 3] != [dark.b, dark.g, dark.r];
                    if (102..338).contains(&x) && (62..198).contains(&y) && !arrow {
                        let beside_arrow = (0..81).any(|i| {
                            let (nx, ny) = (x + i % 9, y + i / 9);
                            let at = ((ny - 4) * 640 + nx - 4) * 4;
                            want[at..at + 3] != [dark.b, dark.g, dark.r]
                        });
                        assert!(off <= 8 || beside_arrow, "frame {n}, {x},{y}: something shows through ({off})");
                    }
                }
            }
            let mean = sum as f64 / (640.0 * 360.0);
            // What the encoder changes at the edges, without marks, is about as much.
            assert!(mean < 3.0, "frame {n} differs by {mean:.2} on average");
        }
        drop(s);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pixels_are_whole_and_inside() {
        let p = pixels(RectF::normalized(-5.0, 1.2, 3.1, 900.0), (10, 20)).unwrap();
        assert_eq!((p.left, p.top, p.right, p.bottom), (0, 1, 4, 20));
        assert!(pixels(RectF::normalized(11.0, 1.0, 30.0, 2.0), (10, 20)).is_none());
    }
}
