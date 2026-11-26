//! Slide artwork as PDF vectors: a slide's recorded drawing ([`deckcraft_render::Recording`])
//! replayed as PDF paths, gradients, pictures, clips, opacity and blend groups.
//!
//! What a PDF cannot draw is drawn as pixels, as small as it can be: a blurred layer (shadow,
//! glow, soft edge, reflection) or a group whose layers composite with Porter-Duff operators
//! other than source-over is drawn into a picture of just its own area, and a repeating picture
//! or a sweep gradient into a picture of just that fill. Each such picture is at most
//! [`MAX_PIECE_PIXELS`], and all of one export's together at most [`MAX_EXPORT_PIECE_PIXELS`]:
//! past it a slide's pieces are drawn at a lower resolution. A slide whose drawing a PDF group
//! cannot hold at all (a top-level layer that erases what is under it) is reported, and the
//! caller draws the slide as pixels.
use std::collections::HashMap;
use std::sync::Arc;

use craft_pdf::write::backend as krilla;
use deckcraft_render::{Command, Recording, draw_bounds, filter_reach, plain_compose, vector_paint};
use krilla::geom::Size;
use krilla::image::Image;
use krilla::num::NormalizedF32;
use krilla::paint::{Fill, FillRule, LineCap, LineJoin, SpreadMethod, Stop, Stroke, StrokeDash};
use krilla::surface::Surface;
use kurbo::{Affine, Rect};
use vello_cpu::peniko::{self, Extend, GradientKind, Mix};
use vello_cpu::{PaintType, RenderContext, RenderSettings};

use crate::{tf, to_path};

/// Most pixels one piece drawn as pixels may have (a quarter of an A4 page at 600 dpi); a larger
/// area is drawn at a lower resolution.
pub(crate) const MAX_PIECE_PIXELS: f64 = 4_000_000.0;

/// Most pixels the pieces of one export may have together (RVW-752): 128 MB of pixels. A slide
/// whose pieces would pass what is left draws them at a lower resolution, into what is left or at
/// least [`MIN_SLIDE_PIECE_PIXELS`]. (Drawing such a slide whole as pixels instead took 1 GB for
/// a hostile slide: its blurred layers are then drawn at the slide's size.)
pub(crate) const MAX_EXPORT_PIECE_PIXELS: f64 = 32_000_000.0;

/// The pixels a slide's pieces may always have together, once the export's budget is spent: as
/// much as one piece.
pub(crate) const MIN_SLIDE_PIECE_PIXELS: f64 = MAX_PIECE_PIXELS;

/// The slide cannot be drawn as vectors; draw it as pixels.
#[derive(Debug)]
pub(crate) struct NotVector;

/// Pictures already handed to the writer, by their pixels' address and the part of them shown: a
/// logo drawn on every slide is stored once. The pixmap is kept so its address cannot be reused
/// by another picture.
#[derive(Default)]
pub(crate) struct Pictures(HashMap<(usize, [u16; 4]), (Arc<vello_cpu::Pixmap>, Image)>);

/// What the replay measured, for the tests' memory and size budgets.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Stats {
    /// Pieces drawn as pixels.
    pub pieces: usize,
    /// The largest pixel buffer one piece used, in bytes.
    pub largest_piece_bytes: usize,
    /// Every piece's pixels together, for the whole export.
    pub piece_pixels: f64,
    /// Slides drawn whole as pixels, and the largest of their two pixel buffers, in bytes.
    pub slide_rasters: usize,
    pub largest_slide_raster_bytes: usize,
    /// The largest recording replayed, in bytes of paths.
    pub largest_recording_bytes: usize,
}

pub(crate) struct Replay<'a> {
    pub pictures: &'a mut Pictures,
    pub stats: &'a mut Stats,
    /// Recording space (pixels) to page space (points).
    pub to_page: Affine,
    /// The recorded canvas, in recording space: nothing outside it is drawn.
    pub canvas: Rect,
    /// The box of the clips around what is drawn now, in recording space (`None`: no clip).
    pub clip: Option<Rect>,
    /// What each piece's pixels are scaled by on this slide, at most 1 ([`MAX_EXPORT_PIECE_PIXELS`]).
    pub piece_scale: f64,
}

/// Index of the [`Command::Pop`] that closes the layer pushed at `i` (or the end).
fn closing(commands: &[Command], i: usize) -> usize {
    let mut depth = 0usize;
    for (j, c) in commands.iter().enumerate().skip(i) {
        match c {
            Command::Push { .. } => depth += 1,
            Command::Pop => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return j;
                }
            }
            Command::Draw { .. } => {}
        }
    }
    commands.len().saturating_sub(1)
}

/// The commands directly inside a layer `inner` (not inside its sub-layers).
fn direct(inner: &[Command]) -> impl Iterator<Item = &Command> {
    let mut depth = 0usize;
    inner.iter().filter(move |c| {
        let top = depth == 0;
        match c {
            Command::Push { .. } => depth += 1,
            Command::Pop => depth = depth.saturating_sub(1),
            Command::Draw { .. } => {}
        }
        top
    })
}

/// Whether a draw can be a PDF draw.
fn vector_draw(c: &Command) -> bool {
    match c {
        Command::Draw { paint, stroke, .. } => vector_paint(paint) && !(stroke.is_some() && matches!(paint, PaintType::Image(_))),
        _ => true,
    }
}

/// Whether a layer must be drawn as pixels: it filters, or a layer directly inside it composites
/// with an operator a PDF group lacks (that operator needs this layer's pixels).
fn raster_layer(commands: &[Command], i: usize, end: usize) -> bool {
    let Some(Command::Push { filter, .. }) = commands.get(i) else { return false };
    if filter.is_some() {
        return true;
    }
    let inner = commands.get(i + 1..end).unwrap_or_default();
    direct(inner).any(|c| matches!(c, Command::Push { blend, .. } if !plain_compose(blend)))
}

/// The recording-space box a run of commands draws into.
fn bounds(commands: &[Command]) -> Option<Rect> {
    let mut out: Option<Rect> = None;
    let mut reach = Vec::new();
    for c in commands {
        let b = match c {
            Command::Draw { path, transform, stroke, .. } => draw_bounds(path, *transform, stroke.as_ref()),
            Command::Push { filter, transform, .. } => {
                // A blur spreads everything inside it: grow the box by its reach once it closes.
                let k = transform.as_coeffs().iter().take(4).map(|v| v.abs()).fold(0.0, f64::max).max(1e-6);
                reach.push(filter.as_ref().map_or(0.0, |f| filter_reach(f) * k));
                continue;
            }
            Command::Pop => {
                if let (Some(r), Some(b)) = (reach.pop(), out.as_mut()) {
                    *b = b.inflate(r, r);
                }
                continue;
            }
        };
        if b.is_finite() {
            out = Some(out.map_or(b, |o| o.union(b)));
        }
    }
    let grow: f64 = reach.iter().sum();
    out.map(|b| b.inflate(grow, grow))
}

impl Replay<'_> {
    /// Draws a whole recording. Top-level layers that composite with what is under them cannot be
    /// a PDF group: [`NotVector`].
    pub(crate) fn draw(&mut self, s: &mut Surface, recording: &Recording) -> Result<(), NotVector> {
        let commands = &recording.commands;
        self.stats.largest_recording_bytes = self.stats.largest_recording_bytes.max(recording.bytes());
        if direct(commands).any(|c| matches!(c, Command::Push { blend, .. } if !plain_compose(blend))) {
            return Err(NotVector);
        }
        // The export's pieces share one budget (RVW-752): a slide that would pass it draws its
        // pieces smaller, into what is left (a little under it, for each side's rounding up).
        self.piece_scale = 1.0;
        let cost = self.cost(commands);
        let allowance = (MAX_EXPORT_PIECE_PIXELS - self.stats.piece_pixels).max(MIN_SLIDE_PIECE_PIXELS) * 0.95;
        if cost > allowance {
            self.piece_scale = allowance / cost;
        }
        self.run(s, commands);
        Ok(())
    }

    /// The pixels [`Self::run`] would draw as pieces for `commands` at the current
    /// [`Self::piece_scale`], without drawing them.
    fn cost(&self, commands: &[Command]) -> f64 {
        let mut total = 0.0;
        let mut i = 0;
        while let Some(c) = commands.get(i) {
            match c {
                Command::Draw { .. } => {
                    if !vector_draw(c) {
                        total += self.piece(std::slice::from_ref(c)).map_or(0.0, |(_, _, w, h)| f64::from(w) * f64::from(h));
                    }
                    i += 1;
                }
                Command::Push { .. } => {
                    let end = closing(commands, i);
                    if raster_layer(commands, i, end) {
                        let layer = commands.get(i..=end).unwrap_or_default();
                        total += self.piece(layer).map_or(0.0, |(_, _, w, h)| f64::from(w) * f64::from(h));
                    } else {
                        total += self.cost(commands.get(i + 1..end).unwrap_or_default());
                    }
                    i = end + 1;
                }
                Command::Pop => i += 1,
            }
        }
        total
    }

    /// The area a piece of `commands` covers, its scale and its size in pixels.
    fn piece(&self, commands: &[Command]) -> Option<(Rect, f64, u16, u16)> {
        let area = bounds(commands).map(|b| b.intersect(self.canvas))?;
        if !(area.width() >= 0.5 && area.height() >= 0.5) {
            return None;
        }
        let area = Rect::new(area.x0.floor(), area.y0.floor(), area.x1.ceil(), area.y1.ceil());
        let k = ((MAX_PIECE_PIXELS / (area.width() * area.height())).min(1.0) * self.piece_scale.clamp(0.0, 1.0)).sqrt();
        let (w, h) = (((area.width() * k).ceil() as u16).max(1), ((area.height() * k).ceil() as u16).max(1));
        Some((area, k, w, h))
    }

    fn run(&mut self, s: &mut Surface, commands: &[Command]) {
        let mut i = 0;
        while let Some(c) = commands.get(i) {
            match c {
                Command::Draw { .. } => {
                    if vector_draw(c) {
                        self.vector(s, c);
                    } else {
                        self.pixels(s, std::slice::from_ref(c));
                    }
                    i += 1;
                }
                Command::Push { clip, transform, rule, blend, opacity, .. } => {
                    let end = closing(commands, i);
                    let layer = commands.get(i..=end).unwrap_or_default();
                    if raster_layer(commands, i, end) {
                        self.pixels(s, layer);
                    } else {
                        let mut pushed = 0;
                        if let Some(path) = clip.as_ref().and_then(|c| to_path(&((self.to_page * *transform) * c.clone()))) {
                            s.push_clip_path(&path, &rule_of(*rule));
                            pushed += 1;
                        }
                        if blend.mix != Mix::Normal {
                            s.push_blend_mode(blend_of(blend.mix));
                            pushed += 1;
                        }
                        if *opacity < 0.999 {
                            s.push_opacity(NormalizedF32::new(opacity.clamp(0.0, 1.0)).unwrap_or(NormalizedF32::ONE));
                            pushed += 1;
                        }
                        let outer = self.clip;
                        if let Some(c) = clip {
                            let b = transform.transform_rect_bbox(kurbo::Shape::bounding_box(c));
                            self.clip = Some(outer.map_or(b, |o| o.intersect(b)));
                        }
                        self.run(s, commands.get(i + 1..end).unwrap_or_default());
                        self.clip = outer;
                        for _ in 0..pushed {
                            s.pop();
                        }
                    }
                    i = end + 1;
                }
                Command::Pop => i += 1,
            }
        }
    }

    /// One fill or stroke as PDF drawing.
    fn vector(&mut self, s: &mut Surface, c: &Command) {
        let Command::Draw { path, transform, paint, paint_transform, rule, stroke } = c else { return };
        let Some(kpath) = to_path(path) else { return };
        s.push_transform(&tf(self.to_page * *transform));
        if let PaintType::Image(brush) = paint {
            let vello_cpu::ImageSource::Pixmap(pixmap) = &brush.image else {
                s.pop();
                return;
            };
            // Only the part of the picture the shape shows is stored (RVW-753): a cropped
            // photo's hidden pixels stay out of the PDF, as in the pixel export.
            let seen = transform.transform_rect_bbox(kurbo::Shape::bounding_box(path)).intersect(self.canvas);
            let seen = self.clip.map_or(seen, |c| seen.intersect(c));
            let shown = shown_part(pixmap, seen, *transform * *paint_transform);
            let image = self.picture(pixmap, shown);
            let [x, y, w, h] = shown;
            s.push_clip_path(&kpath, &rule_of(*rule));
            s.push_transform(&tf(*paint_transform * Affine::translate((f64::from(x), f64::from(y)))));
            let alpha = brush.sampler.alpha;
            if alpha < 0.999 {
                s.push_opacity(NormalizedF32::new(alpha.clamp(0.0, 1.0)).unwrap_or(NormalizedF32::ONE));
            }
            if let Some(size) = Size::from_wh(f32::from(w), f32::from(h)) {
                s.draw_image(image, size);
            }
            if alpha < 0.999 {
                s.pop();
            }
            s.pop();
            s.pop();
            s.pop();
            return;
        }
        let Some((kpaint, opacity)) = paint_of(paint, *paint_transform) else {
            s.pop();
            return;
        };
        match stroke {
            Some(st) => {
                s.set_fill(None);
                s.set_stroke(Some(Stroke {
                    paint: kpaint,
                    width: st.width as f32,
                    miter_limit: st.miter_limit as f32,
                    line_cap: cap_of(st.start_cap),
                    line_join: join_of(st.join),
                    opacity,
                    dash: (!st.dash_pattern.is_empty())
                        .then(|| StrokeDash { array: st.dash_pattern.iter().map(|v| *v as f32).collect(), offset: st.dash_offset as f32 }),
                }));
                s.draw_path(&kpath);
                s.set_stroke(None);
            }
            None => {
                s.set_stroke(None);
                s.set_fill(Some(Fill { paint: kpaint, opacity, rule: rule_of(*rule) }));
                s.draw_path(&kpath);
                s.set_fill(None);
            }
        }
        s.pop();
    }

    /// The part `shown` (x, y, width, height in the pixmap's pixels) of a picture as the writer
    /// stores it.
    fn picture(&mut self, pixmap: &Arc<vello_cpu::Pixmap>, shown: [u16; 4]) -> Image {
        let key = (Arc::as_ptr(pixmap) as usize, shown);
        if let Some((_, image)) = self.pictures.0.get(&key) {
            return image.clone();
        }
        let whole = shown == [0, 0, pixmap.width(), pixmap.height()];
        // The file's own JPEG (without its metadata) or PNG when the whole picture is drawn as
        // decoded: a photo stays a JPEG. A cropped one is stored as the pixels shown.
        let source = if whole { deckcraft_render::picture_source(pixmap).and_then(|bytes| encoded(&bytes)) } else { None };
        let image = source.unwrap_or_else(|| {
            let mut rgba = part(pixmap, shown);
            crate::straight(&mut rgba);
            Image::from_rgba8(rgba, u32::from(shown[2]), u32::from(shown[3]))
        });
        self.pictures.0.insert(key, (pixmap.clone(), image.clone()));
        image
    }

    /// Commands drawn into a picture of just the area they cover.
    fn pixels(&mut self, s: &mut Surface, commands: &[Command]) {
        let Some((area, k, w, h)) = self.piece(commands) else { return };
        let mut ctx = RenderContext::new_with(w, h, RenderSettings { num_threads: 0, ..Default::default() });
        Recording::replay(commands, &mut ctx, Affine::scale(k) * Affine::translate((-area.x0, -area.y0)));
        ctx.flush();
        let mut rgba = vec![0u8; usize::from(w) * usize::from(h) * 4];
        self.stats.pieces += 1;
        self.stats.piece_pixels += f64::from(w) * f64::from(h);
        self.stats.largest_piece_bytes = self.stats.largest_piece_bytes.max(rgba.len());
        let Some(pm) = vello_cpu::PixmapMut::new(w, h, &mut rgba) else { return };
        ctx.render(pm, &mut vello_cpu::Resources::new());
        drop(ctx);
        if !rgba.as_chunks::<4>().0.iter().any(|px| px[3] != 0) {
            return;
        }
        crate::straight(&mut rgba);
        let image = Image::from_rgba8(rgba, u32::from(w), u32::from(h));
        let Some(size) = Size::from_wh(area.width() as f32, area.height() as f32) else { return };
        s.push_transform(&tf(self.to_page * Affine::translate((area.x0, area.y0))));
        s.draw_image(image, size);
        s.pop();
    }
}

/// The pixels of `pixmap` drawn through `to_recording` (its pixels to recording space) that the
/// box `seen` (recording space: the shape, its clips and the canvas) shows: x, y, width and
/// height, the whole pixmap when it shows all of it (to within half a pixel).
fn shown_part(pixmap: &vello_cpu::Pixmap, seen: Rect, to_recording: Affine) -> [u16; 4] {
    let (w, h) = (pixmap.width(), pixmap.height());
    let whole = [0, 0, w, h];
    if to_recording.determinant().abs() <= 1e-12 || seen.is_zero_area() || !seen.is_finite() {
        return whole;
    }
    let seen = to_recording.inverse().transform_rect_bbox(seen);
    let x0 = (seen.x0 + 0.5).floor().clamp(0.0, f64::from(w));
    let y0 = (seen.y0 + 0.5).floor().clamp(0.0, f64::from(h));
    let x1 = (seen.x1 - 0.5).ceil().clamp(0.0, f64::from(w));
    let y1 = (seen.y1 - 0.5).ceil().clamp(0.0, f64::from(h));
    if !(x1 > x0 && y1 > y0) || (x0 <= 0.0 && y0 <= 0.0 && x1 >= f64::from(w) && y1 >= f64::from(h)) {
        return whole;
    }
    // In 0..=w and 0..=h, so each fits a u16.
    [x0 as u16, y0 as u16, (x1 - x0) as u16, (y1 - y0) as u16]
}

/// The premultiplied RGBA bytes of one part of a pixmap.
fn part(pixmap: &vello_cpu::Pixmap, [x, y, w, h]: [u16; 4]) -> Vec<u8> {
    let data = pixmap.data_as_u8_slice();
    let stride = usize::from(pixmap.width()) * 4;
    let mut out = Vec::with_capacity(usize::from(w) * usize::from(h) * 4);
    for row in usize::from(y)..usize::from(y) + usize::from(h) {
        let start = row * stride + usize::from(x) * 4;
        out.extend_from_slice(data.get(start..start + usize::from(w) * 4).unwrap_or_default());
    }
    out
}

/// A JPEG or PNG as the writer stores it (the JPEG's own picture data, without its metadata),
/// `None` for another format or one it cannot read.
fn encoded(bytes: &Arc<Vec<u8>>) -> Option<Image> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let stripped: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(without_metadata(bytes)?);
        Image::from_jpeg(krilla::Data::from(stripped), true).ok()
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Image::from_png(krilla::Data::from(bytes.clone() as Arc<dyn AsRef<[u8]> + Send + Sync>), true).ok()
    } else {
        None
    }
}

/// A JPEG without the segments that describe rather than draw it (RVW-753): EXIF and XMP (APP1),
/// IPTC (APP13), comments and every other application segment are left out; JFIF (APP0), the
/// colour profile (APP2 `ICC_PROFILE`) and Adobe's colour transform (APP14) are kept, and so is
/// everything from the start of the scan on. `None` for a JPEG whose segments do not parse.
fn without_metadata(jpeg: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(jpeg.len());
    out.extend_from_slice(jpeg.get(..2)?);
    let mut at = 2;
    loop {
        let [0xFF, marker] = *jpeg.get(at..at + 2)? else { return None };
        let rest = jpeg.get(at + 2..)?;
        if marker == 0xFF {
            // Fill bytes before a marker.
            at += 1;
            continue;
        }
        if marker == 0xDA {
            // The scan and everything after it are the picture.
            out.extend_from_slice(jpeg.get(at..)?);
            return Some(out);
        }
        if (0xD0..=0xD9).contains(&marker) || marker == 0x01 {
            out.extend_from_slice(&[0xFF, marker]);
            at += 2;
            continue;
        }
        let len = usize::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?));
        let segment = jpeg.get(at..at + 2 + len)?;
        let body = segment.get(4..).unwrap_or_default();
        let keep = match marker {
            0xE0 | 0xEE => true,
            0xE2 => body.starts_with(b"ICC_PROFILE\0"),
            0xE1 | 0xE3..=0xED | 0xEF | 0xFE => false,
            _ => true,
        };
        if keep {
            out.extend_from_slice(segment);
        }
        at += 2 + len;
    }
}

fn unit(v: f32) -> NormalizedF32 {
    NormalizedF32::new(if v.is_finite() { v.clamp(0.0, 1.0) } else { 1.0 }).unwrap_or(NormalizedF32::ONE)
}

fn rgb(c: peniko::Color) -> (krilla::color::rgb::Color, NormalizedF32) {
    let [r, g, b, a] = c.to_rgba8().to_u8_array();
    (krilla::color::rgb::Color::new(r, g, b), unit(f32::from(a) / 255.0))
}

/// A colour or gradient paint and its opacity (a gradient's opacity is in its stops).
fn paint_of(paint: &PaintType, paint_transform: Affine) -> Option<(krilla::paint::Paint, NormalizedF32)> {
    match paint {
        PaintType::Solid(c) => {
            let (color, opacity) = rgb(*c);
            Some((color.into(), opacity))
        }
        PaintType::Gradient(g) => {
            let stops: Vec<Stop> = g
                .stops
                .iter()
                .map(|stop| {
                    let (color, opacity) = rgb(stop.color.to_alpha_color());
                    Stop { offset: unit(stop.offset), color: color.into(), opacity }
                })
                .collect();
            let spread_method = match g.extend {
                Extend::Pad => SpreadMethod::Pad,
                Extend::Repeat => SpreadMethod::Repeat,
                Extend::Reflect => SpreadMethod::Reflect,
            };
            let transform = tf(paint_transform);
            let paint: krilla::paint::Paint = match g.kind {
                GradientKind::Linear(p) => krilla::paint::LinearGradient {
                    x1: p.start.x as f32,
                    y1: p.start.y as f32,
                    x2: p.end.x as f32,
                    y2: p.end.y as f32,
                    transform,
                    spread_method,
                    stops,
                    anti_alias: false,
                }
                .into(),
                GradientKind::Radial(p) => krilla::paint::RadialGradient {
                    fx: p.start_center.x as f32,
                    fy: p.start_center.y as f32,
                    fr: p.start_radius,
                    cx: p.end_center.x as f32,
                    cy: p.end_center.y as f32,
                    cr: p.end_radius,
                    transform,
                    spread_method,
                    stops,
                    anti_alias: false,
                }
                .into(),
                GradientKind::Sweep(_) => return None,
            };
            Some((paint, NormalizedF32::ONE))
        }
        PaintType::Image(_) => None,
    }
}

fn rule_of(rule: peniko::Fill) -> FillRule {
    match rule {
        peniko::Fill::NonZero => FillRule::NonZero,
        peniko::Fill::EvenOdd => FillRule::EvenOdd,
    }
}

fn cap_of(cap: kurbo::Cap) -> LineCap {
    match cap {
        kurbo::Cap::Butt => LineCap::Butt,
        kurbo::Cap::Round => LineCap::Round,
        kurbo::Cap::Square => LineCap::Square,
    }
}

fn join_of(join: kurbo::Join) -> LineJoin {
    match join {
        kurbo::Join::Bevel => LineJoin::Bevel,
        kurbo::Join::Miter => LineJoin::Miter,
        kurbo::Join::Round => LineJoin::Round,
    }
}

fn blend_of(mix: Mix) -> krilla::blend::BlendMode {
    use krilla::blend::BlendMode as B;
    match mix {
        Mix::Normal => B::Normal,
        Mix::Multiply => B::Multiply,
        Mix::Screen => B::Screen,
        Mix::Overlay => B::Overlay,
        Mix::Darken => B::Darken,
        Mix::Lighten => B::Lighten,
        Mix::ColorDodge => B::ColorDodge,
        Mix::ColorBurn => B::ColorBurn,
        Mix::HardLight => B::HardLight,
        Mix::SoftLight => B::SoftLight,
        Mix::Difference => B::Difference,
        Mix::Exclusion => B::Exclusion,
        Mix::Hue => B::Hue,
        Mix::Saturation => B::Saturation,
        Mix::Color => B::Color,
        Mix::Luminosity => B::Luminosity,
    }
}
