//! Slide artwork as PDF vectors: a slide's recorded drawing ([`deckcraft_render::Recording`])
//! replayed as PDF paths, gradients, pictures, clips, opacity and blend groups.
//!
//! What a PDF cannot draw is drawn as pixels, as small as it can be: a blurred layer (shadow,
//! glow, soft edge, reflection) or a group whose layers composite with Porter-Duff operators
//! other than source-over is drawn into a picture of just its own area, and a repeating picture
//! or a sweep gradient into a picture of just that fill. Each such picture is at most
//! [`MAX_PIECE_PIXELS`]. A slide whose drawing a PDF group cannot hold at all (a top-level layer
//! that erases what is under it) is reported, and the caller draws the slide as pixels.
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

/// The slide cannot be drawn as vectors; draw it as pixels.
#[derive(Debug)]
pub(crate) struct NotVector;

/// Pictures already handed to the writer, by their pixels' address: a logo drawn on every slide
/// is stored once. The pixmap is kept so its address cannot be reused by another picture.
#[derive(Default)]
pub(crate) struct Pictures(HashMap<usize, (Arc<vello_cpu::Pixmap>, Image)>);

/// What the replay measured, for the tests' memory and size budgets.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Stats {
    /// Pieces drawn as pixels.
    pub pieces: usize,
    /// The largest pixel buffer one piece used, in bytes.
    pub largest_piece_bytes: usize,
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
        self.run(s, commands);
        Ok(())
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
                        self.run(s, commands.get(i + 1..end).unwrap_or_default());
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
            let (w, h) = (pixmap.width(), pixmap.height());
            let image = self.picture(pixmap);
            s.push_clip_path(&kpath, &rule_of(*rule));
            s.push_transform(&tf(*paint_transform));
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

    fn picture(&mut self, pixmap: &Arc<vello_cpu::Pixmap>) -> Image {
        let key = Arc::as_ptr(pixmap) as usize;
        if let Some((_, image)) = self.pictures.0.get(&key) {
            return image.clone();
        }
        // The file's own JPEG or PNG when the picture is drawn as decoded: a photo stays a JPEG.
        let image = deckcraft_render::picture_source(pixmap).and_then(|bytes| encoded(&bytes)).unwrap_or_else(|| {
            let mut rgba = pixmap.data_as_u8_slice().to_vec();
            crate::straight(&mut rgba);
            Image::from_rgba8(rgba, u32::from(pixmap.width()), u32::from(pixmap.height()))
        });
        self.pictures.0.insert(key, (pixmap.clone(), image.clone()));
        image
    }

    /// Commands drawn into a picture of just the area they cover.
    fn pixels(&mut self, s: &mut Surface, commands: &[Command]) {
        let Some(area) = bounds(commands).map(|b| b.intersect(self.canvas)) else { return };
        if !(area.width() >= 0.5 && area.height() >= 0.5) {
            return;
        }
        let area = Rect::new(area.x0.floor(), area.y0.floor(), area.x1.ceil(), area.y1.ceil());
        let k = (MAX_PIECE_PIXELS / (area.width() * area.height())).sqrt().min(1.0);
        let (w, h) = (((area.width() * k).ceil() as u16).max(1), ((area.height() * k).ceil() as u16).max(1));
        let mut ctx = RenderContext::new_with(w, h, RenderSettings { num_threads: 0, ..Default::default() });
        Recording::replay(commands, &mut ctx, Affine::scale(k) * Affine::translate((-area.x0, -area.y0)));
        ctx.flush();
        let mut rgba = vec![0u8; usize::from(w) * usize::from(h) * 4];
        self.stats.pieces += 1;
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

/// A JPEG or PNG as the writer stores it (the JPEG unchanged), `None` for another format or one
/// it cannot read.
fn encoded(bytes: &Arc<Vec<u8>>) -> Option<Image> {
    let data = || krilla::Data::from(bytes.clone() as Arc<dyn AsRef<[u8]> + Send + Sync>);
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Image::from_jpeg(data(), true).ok()
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Image::from_png(data(), true).ok()
    } else {
        None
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
