//! What the renderer draws into: pixels (`vello_cpu`), or a recording of the drawing for a
//! vector back end (the PDF export keeps slide artwork as paths, gradients and pictures instead
//! of one picture per slide).
//!
//! Both offer the same drawing calls, so every part of the renderer draws either way. A
//! recording keeps each fill and stroke with the state it was drawn in, and the layers as pushes
//! and pops. Its size is bounded ([`MAX_RECORDING_BYTES`]); past that it stops recording and says
//! so ([`Recording::is_complete`]), and the caller draws the slide as pixels instead.
use kurbo::{Affine, BezPath, Rect, Shape as _, Stroke};
use vello_common::filter_effects::{Filter, FilterPrimitive};
use vello_cpu::peniko::{BlendMode, Compose, Extend, Fill};
use vello_cpu::{Mask, PaintType, PixmapMut, RenderContext, RenderSettings, Resources};

/// Most bytes of paths one recording keeps (about a million path elements).
pub const MAX_RECORDING_BYTES: usize = 48 << 20;

/// One drawing call, with the state it was made in.
#[derive(Clone, Debug)]
pub enum Command {
    /// A path filled (`stroke: None`) or stroked with a paint.
    Draw {
        path: BezPath,
        transform: Affine,
        paint: PaintType,
        paint_transform: Affine,
        rule: Fill,
        stroke: Option<Stroke>,
    },
    /// A layer: everything up to the matching [`Command::Pop`] is composited as one group.
    Push {
        clip: Option<BezPath>,
        transform: Affine,
        rule: Fill,
        blend: BlendMode,
        opacity: f32,
        filter: Option<Filter>,
    },
    Pop,
}

/// A recorded drawing, in the pixel space of the canvas it was recorded at.
#[derive(Clone, Debug, Default)]
pub struct Recording {
    pub width: u16,
    pub height: u16,
    pub commands: Vec<Command>,
    bytes: usize,
    full: bool,
    /// Layers pushed and not yet popped (the pops past a full recording are still kept).
    open: usize,
}

impl Recording {
    /// Whether everything drawn was recorded (nothing dropped at the size limit).
    pub fn is_complete(&self) -> bool {
        !self.full
    }

    /// The bytes of paths kept.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    fn keep(&mut self, command: Command, bytes: usize) {
        if self.full {
            return;
        }
        if self.bytes.saturating_add(bytes) > MAX_RECORDING_BYTES {
            self.full = true;
            // Close what is open so the layers stay balanced.
            self.commands.extend(std::iter::repeat_n(Command::Pop, self.open));
            self.open = 0;
            return;
        }
        self.bytes += bytes;
        self.commands.push(command);
    }

    /// Draws the recording into a pixel context under `pre` (recording space to that context).
    pub fn replay(commands: &[Command], ctx: &mut RenderContext, pre: Affine) {
        for command in commands {
            match command {
                Command::Draw { path, transform, paint, paint_transform, rule, stroke } => {
                    ctx.set_transform(pre * *transform);
                    ctx.set_paint(paint.clone());
                    ctx.set_paint_transform(*paint_transform);
                    ctx.set_fill_rule(*rule);
                    match stroke {
                        Some(stroke) => {
                            ctx.set_stroke(stroke.clone());
                            ctx.stroke_path(path);
                        }
                        None => ctx.fill_path(path),
                    }
                }
                Command::Push { clip, transform, rule, blend, opacity, filter } => {
                    ctx.set_transform(pre * *transform);
                    ctx.set_fill_rule(*rule);
                    ctx.push_layer(clip.as_ref(), Some(*blend), Some(*opacity), None, filter.clone());
                }
                Command::Pop => ctx.pop_layer(),
            }
        }
        ctx.reset_paint_transform();
    }
}

/// Bytes a path costs in a recording.
fn path_bytes(path: &BezPath) -> usize {
    path.elements().len().saturating_mul(std::mem::size_of::<kurbo::PathEl>()).saturating_add(64)
}

/// Whether a layer composites onto what is under it the way a PDF group can (source over, with
/// any separable or non-separable blend): other Porter-Duff operators need the pixels below.
pub fn plain_compose(blend: &BlendMode) -> bool {
    blend.compose == Compose::SrcOver
}

/// How far a filter can spread a layer's drawing, in the layer's space (three standard deviations
/// of its widest blur).
pub fn filter_reach(filter: &Filter) -> f64 {
    filter
        .graph
        .primitives
        .iter()
        .map(|p| match p {
            FilterPrimitive::GaussianBlur { std_deviation, .. } => f64::from(*std_deviation) * 3.0,
            _ => 0.0,
        })
        .fold(0.0, f64::max)
}

/// Whether a paint can be drawn as a PDF paint: colours, linear and radial gradients interpolated
/// in sRGB, and pictures that do not repeat.
pub fn vector_paint(paint: &PaintType) -> bool {
    use vello_cpu::peniko::color::ColorSpaceTag;
    match paint {
        PaintType::Solid(_) => true,
        // Sweeps (only in colour emoji) are drawn as pixels: their angles differ between the two.
        PaintType::Gradient(g) => g.interpolation_cs == ColorSpaceTag::Srgb && !matches!(g.kind, vello_cpu::peniko::GradientKind::Sweep(_)),
        PaintType::Image(i) => i.sampler.x_extend == Extend::Pad && i.sampler.y_extend == Extend::Pad,
    }
}

/// The device-space box a draw covers (the stroke's width included).
pub fn draw_bounds(path: &BezPath, transform: Affine, stroke: Option<&Stroke>) -> Rect {
    let b = path.bounding_box();
    let pad = stroke.map_or(0.0, |s| s.width.max(s.miter_limit * s.width).min(1e6) / 2.0);
    transform.transform_rect_bbox(b.inflate(pad, pad))
}

#[derive(Clone)]
struct State {
    paint: PaintType,
    paint_transform: Affine,
    transform: Affine,
    stroke: Stroke,
    rule: Fill,
}

impl Default for State {
    fn default() -> Self {
        State {
            paint: PaintType::Solid(vello_cpu::peniko::Color::BLACK),
            paint_transform: Affine::IDENTITY,
            transform: Affine::IDENTITY,
            stroke: Stroke::new(1.0),
            rule: Fill::NonZero,
        }
    }
}

enum Inner {
    Raster(Box<RenderContext>),
    Record(Box<(Recording, State)>),
}

/// Pixels or a recording, with `vello_cpu::RenderContext`'s drawing calls.
pub struct Canvas(Inner);

impl Canvas {
    pub fn new(width: u16, height: u16) -> Self {
        Canvas(Inner::Raster(Box::new(RenderContext::new(width, height))))
    }

    pub fn new_with(width: u16, height: u16, settings: RenderSettings) -> Self {
        Canvas(Inner::Raster(Box::new(RenderContext::new_with(width, height, settings))))
    }

    /// A canvas that records instead of drawing pixels.
    pub fn record(width: u16, height: u16) -> Self {
        Canvas(Inner::Record(Box::new((Recording { width, height, ..Default::default() }, State::default()))))
    }

    /// The recording, for a recording canvas.
    pub fn into_recording(self) -> Option<Recording> {
        match self.0 {
            Inner::Record(r) => Some(r.0),
            Inner::Raster(_) => None,
        }
    }

    pub fn width(&self) -> u16 {
        match &self.0 {
            Inner::Raster(c) => c.width(),
            Inner::Record(r) => r.0.width,
        }
    }

    pub fn height(&self) -> u16 {
        match &self.0 {
            Inner::Raster(c) => c.height(),
            Inner::Record(r) => r.0.height,
        }
    }

    pub fn set_paint(&mut self, paint: impl Into<PaintType>) {
        match &mut self.0 {
            Inner::Raster(c) => c.set_paint(paint),
            Inner::Record(r) => r.1.paint = paint.into(),
        }
    }

    pub fn set_paint_transform(&mut self, transform: Affine) {
        match &mut self.0 {
            Inner::Raster(c) => c.set_paint_transform(transform),
            Inner::Record(r) => r.1.paint_transform = transform,
        }
    }

    pub fn reset_paint_transform(&mut self) {
        match &mut self.0 {
            Inner::Raster(c) => c.reset_paint_transform(),
            Inner::Record(r) => r.1.paint_transform = Affine::IDENTITY,
        }
    }

    pub fn set_transform(&mut self, transform: Affine) {
        match &mut self.0 {
            Inner::Raster(c) => c.set_transform(transform),
            Inner::Record(r) => r.1.transform = transform,
        }
    }

    pub fn set_stroke(&mut self, stroke: Stroke) {
        match &mut self.0 {
            Inner::Raster(c) => c.set_stroke(stroke),
            Inner::Record(r) => r.1.stroke = stroke,
        }
    }

    pub fn set_fill_rule(&mut self, rule: Fill) {
        match &mut self.0 {
            Inner::Raster(c) => c.set_fill_rule(rule),
            Inner::Record(r) => r.1.rule = rule,
        }
    }

    fn draw(r: &mut (Recording, State), path: BezPath, stroke: bool) {
        let bytes = path_bytes(&path);
        let s = &r.1;
        let command = Command::Draw {
            path,
            transform: s.transform,
            paint: s.paint.clone(),
            paint_transform: s.paint_transform,
            rule: s.rule,
            stroke: stroke.then(|| s.stroke.clone()),
        };
        r.0.keep(command, bytes);
    }

    pub fn fill_path(&mut self, path: &BezPath) {
        match &mut self.0 {
            Inner::Raster(c) => c.fill_path(path),
            Inner::Record(r) => Self::draw(r, path.clone(), false),
        }
    }

    pub fn stroke_path(&mut self, path: &BezPath) {
        match &mut self.0 {
            Inner::Raster(c) => c.stroke_path(path),
            Inner::Record(r) => Self::draw(r, path.clone(), true),
        }
    }

    pub fn fill_rect(&mut self, rect: &Rect) {
        match &mut self.0 {
            Inner::Raster(c) => c.fill_rect(rect),
            Inner::Record(r) => Self::draw(r, rect.to_path(0.1), false),
        }
    }

    pub fn push_layer(&mut self, clip: Option<&BezPath>, blend: Option<BlendMode>, opacity: Option<f32>, mask: Option<Mask>, filter: Option<Filter>) {
        match &mut self.0 {
            Inner::Raster(c) => c.push_layer(clip, blend, opacity, mask, filter),
            Inner::Record(r) => {
                let bytes = clip.map_or(64, path_bytes);
                let command = Command::Push {
                    clip: clip.cloned(),
                    transform: r.1.transform,
                    rule: r.1.rule,
                    blend: blend.unwrap_or_default(),
                    opacity: opacity.unwrap_or(1.0),
                    filter,
                };
                let before = r.0.commands.len();
                r.0.keep(command, bytes);
                if r.0.commands.len() > before {
                    r.0.open += 1;
                }
            }
        }
    }

    pub fn push_clip_layer(&mut self, path: &BezPath) {
        self.push_layer(Some(path), None, None, None, None);
    }

    pub fn push_blend_layer(&mut self, blend: BlendMode) {
        self.push_layer(None, Some(blend), None, None, None);
    }

    pub fn pop_layer(&mut self) {
        match &mut self.0 {
            Inner::Raster(c) => c.pop_layer(),
            Inner::Record(r) => {
                // A pop with nothing open (its push dropped at the limit) is dropped with it.
                if r.0.open > 0 && !r.0.full {
                    r.0.open -= 1;
                    r.0.commands.push(Command::Pop);
                }
            }
        }
    }

    pub fn flush(&mut self) {
        if let Inner::Raster(c) = &mut self.0 {
            c.flush();
        }
    }

    pub fn render<'a>(&self, target: impl Into<PixmapMut<'a>>, resources: &mut Resources) {
        if let Inner::Raster(c) = &self.0 {
            c.render(target, resources);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_keeps_each_draw_with_its_state_and_balances_layers() {
        let mut c = Canvas::record(100, 50);
        c.set_transform(Affine::translate((5.0, 5.0)));
        c.set_paint(vello_cpu::peniko::Color::from_rgba8(255, 0, 0, 255));
        c.push_clip_layer(&Rect::new(0.0, 0.0, 10.0, 10.0).to_path(0.1));
        c.fill_rect(&Rect::new(0.0, 0.0, 20.0, 20.0));
        c.set_stroke(Stroke::new(3.0));
        c.stroke_path(&Rect::new(1.0, 1.0, 2.0, 2.0).to_path(0.1));
        c.pop_layer();
        c.pop_layer();
        let r = c.into_recording().unwrap();
        assert!(r.is_complete());
        assert_eq!(r.commands.len(), 4, "push, fill, stroke, pop; the extra pop is dropped");
        assert!(matches!(&r.commands[1], Command::Draw { stroke: None, transform, .. } if *transform == Affine::translate((5.0, 5.0))));
        assert!(matches!(&r.commands[2], Command::Draw { stroke: Some(s), .. } if s.width == 3.0));
    }

    #[test]
    fn a_recording_stops_at_its_size_limit_with_its_layers_closed() {
        let mut c = Canvas::record(10, 10);
        c.push_layer(None, None, Some(0.5), None, None);
        let mut big = BezPath::new();
        big.move_to((0.0, 0.0));
        for i in 0..100_000 {
            big.line_to((f64::from(i % 7), f64::from(i % 5)));
        }
        for _ in 0..(MAX_RECORDING_BYTES / path_bytes(&big) + 2) {
            c.fill_path(&big);
        }
        c.pop_layer();
        let r = c.into_recording().unwrap();
        assert!(!r.is_complete());
        assert!(r.bytes() <= MAX_RECORDING_BYTES);
        let pushes = r.commands.iter().filter(|c| matches!(c, Command::Push { .. })).count();
        let pops = r.commands.iter().filter(|c| matches!(c, Command::Pop)).count();
        assert_eq!(pushes, pops, "layers stay balanced");
    }
}
