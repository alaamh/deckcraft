//! Paint: SVG fills and strokes (SVG 1.1 sections 11 and 13) as DrawingML fills and outlines
//! (ECMA-376 Part 1, 20.1.8).

use craft_svg::tree::usvg;
use deckcraft_model::style::{Dash, Gradient, GradientShape, GradientStop, LineCap, LineJoin};
use deckcraft_model::{ColorRef, ColorTransform, Fill, Line, Rgba};
use kurbo::{Affine, Point, Rect};

fn color(c: usvg::Color, alpha: f64) -> ColorRef {
    let base = ColorRef::rgb(Rgba::rgb(c.red, c.green, c.blue));
    let a = alpha.clamp(0.0, 1.0);
    if a < 0.999 { base.with(ColorTransform::Alpha((a * 100_000.0).round() as i32)) } else { base }
}

fn stops(stops: &[usvg::Stop], alpha: f64) -> Vec<GradientStop> {
    stops
        .iter()
        .take(64)
        .map(|s| GradientStop { pos: f64::from(s.offset().get()), color: color(s.color(), alpha * f64::from(s.opacity().get())) })
        .collect()
}

/// The fill for a paint, `alpha` the fill's and its groups' opacity together. `ts` takes the
/// paint's user space to the space `frame` is in, the frame the gradient is laid out in.
pub(crate) fn fill(paint: &usvg::Paint, alpha: f64, ts: Affine, frame: Rect) -> Fill {
    match paint {
        usvg::Paint::Color(c) => Fill::solid(color(*c, alpha)),
        usvg::Paint::LinearGradient(g) => linear(g, alpha, ts, frame),
        usvg::Paint::RadialGradient(g) => radial(g, alpha, ts, frame),
        // A pattern has no DrawingML counterpart that keeps it editable; its first colour stands in.
        usvg::Paint::Pattern(_) => Fill::None,
    }
}

pub(crate) fn affine(t: usvg::Transform) -> Affine {
    Affine::new([t.sx, t.ky, t.kx, t.sy, t.tx, t.ty].map(f64::from))
}

fn linear(g: &usvg::LinearGradient, alpha: f64, ts: Affine, frame: Rect) -> Fill {
    let m = ts * affine(g.transform());
    let a = m * Point::new(f64::from(g.x1()), f64::from(g.y1()));
    let b = m * Point::new(f64::from(g.x2()), f64::from(g.y2()));
    // The angle in the frame's own proportions: DrawingML scales it with the shape.
    let (w, h) = (frame.width().max(1e-6), frame.height().max(1e-6));
    let mut angle = ((b.y - a.y) / h).atan2((b.x - a.x) / w).to_degrees();
    if angle < 0.0 {
        angle += 360.0;
    }
    let shape = GradientShape::Linear { angle: (angle * 1000.0).round() / 1000.0, scaled: true };
    Fill::Gradient(Gradient { stops: stops(g.stops(), alpha), shape, flip: None, rotate_with_shape: true, tile: [0.0; 4] })
}

fn radial(g: &usvg::RadialGradient, alpha: f64, ts: Affine, frame: Rect) -> Fill {
    let m = ts * affine(g.transform());
    let c = m * Point::new(f64::from(g.cx()), f64::from(g.cy()));
    let (w, h) = (frame.width().max(1e-6), frame.height().max(1e-6));
    let fx = ((c.x - frame.x0) / w).clamp(0.0, 1.0);
    let fy = ((c.y - frame.y0) / h).clamp(0.0, 1.0);
    let shape = GradientShape::Path { path: "circle".into(), focus: [fx, fy, 1.0 - fx, 1.0 - fy] };
    Fill::Gradient(Gradient { stops: stops(g.stops(), alpha), shape, flip: None, rotate_with_shape: true, tile: [0.0; 4] })
}

/// The outline for a stroke, its width scaled by `scale` (page pixels to points along the
/// shape). `ts` and `frame` place a gradient stroke as for [`fill`].
pub(crate) fn line(stroke: Option<&usvg::Stroke>, alpha: f64, scale: f64, ts: Affine, frame: Rect) -> Line {
    let Some(s) = stroke else { return Line::none() };
    let width = f64::from(s.width().get()) * scale;
    let dash = s.dasharray().filter(|d| !d.is_empty()).map(|d| {
        let w = f64::from(s.width().get()).max(1e-6);
        let mut pattern: Vec<(f64, f64)> = d
            .chunks(2)
            .take(16)
            .filter_map(|c| {
                let on = f64::from(*c.first()?);
                let off = c.get(1).map_or(on, |v| f64::from(*v));
                Some((on / w, off / w))
            })
            .collect();
        pattern.retain(|(a, b)| a.is_finite() && b.is_finite());
        Dash::Custom { pattern }
    });
    Line {
        fill: Some(fill(s.paint(), alpha * f64::from(s.opacity().get()), ts, frame)),
        width: Some((width * 100.0).round() / 100.0),
        dash,
        cap: Some(match s.linecap() {
            usvg::LineCap::Butt => LineCap::Flat,
            usvg::LineCap::Round => LineCap::Round,
            usvg::LineCap::Square => LineCap::Square,
        }),
        join: Some(match s.linejoin() {
            usvg::LineJoin::Miter | usvg::LineJoin::MiterClip => LineJoin::Miter,
            usvg::LineJoin::Round => LineJoin::Round,
            usvg::LineJoin::Bevel => LineJoin::Bevel,
        }),
        ..Default::default()
    }
}

/// The shadow or glow of a group's filter (SVG 1.1 section 15: `feDropShadow`, or a blur, an
/// offset and a flood merged under the drawing), its lengths scaled by `scale`. An offset makes
/// an outer shadow, none a glow; any other filter has no DrawingML counterpart and is left out.
pub(crate) fn effects(filters: &[std::sync::Arc<usvg::filter::Filter>], scale: f64) -> Option<deckcraft_model::style::Effects> {
    use usvg::filter::Kind;
    let filter = filters.first()?;
    let (mut blur, mut offset, mut flood) = (None, (0.0, 0.0), None);
    for p in filter.primitives() {
        match p.kind() {
            Kind::DropShadow(d) => {
                blur = Some(f64::from(d.std_dev_x().get()));
                offset = (f64::from(d.dx()), f64::from(d.dy()));
                flood = Some((d.color(), f64::from(d.opacity().get())));
            }
            Kind::GaussianBlur(b) => blur = Some(f64::from(b.std_dev_x().get())),
            Kind::Offset(o) => offset = (f64::from(o.dx()), f64::from(o.dy())),
            Kind::Flood(f) => flood = Some((f.color(), f64::from(f.opacity().get()))),
            Kind::Composite(_) | Kind::Merge(_) => {}
            _ => return None,
        }
    }
    let sigma = blur? * scale;
    let (c, alpha) = flood.unwrap_or((usvg::Color::black(), 1.0));
    let (dx, dy) = (offset.0 * scale, offset.1 * scale);
    let dist = dx.hypot(dy);
    let mut fx = deckcraft_model::style::Effects::default();
    if dist < 0.01 {
        fx.glow = Some(deckcraft_model::style::Glow { color: color(c, alpha), radius: round2(sigma) });
    } else {
        let mut dir = dy.atan2(dx).to_degrees();
        if dir < 0.0 {
            dir += 360.0;
        }
        // A DrawingML shadow reads darker than the same SVG blur: three quarters of the opacity.
        fx.outer_shadow = Some(deckcraft_model::style::Shadow {
            color: color(c, alpha * 0.75),
            blur: round2(2.0 * sigma),
            dist: round2(dist),
            dir: round2(dir),
            inner: false,
            sx: 1.0,
            sy: 1.0,
            kx: 0.0,
            ky: 0.0,
            align: "ctr".into(),
            rotate_with_shape: false,
        });
    }
    Some(fx)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}
