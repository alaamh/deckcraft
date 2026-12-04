//! Geometry: a drawing's own path recognised as a preset shape where it is one (SVG 1.1 9.2 to
//! 9.4 give the paths of `<rect>`, `<circle>` and `<ellipse>`; ECMA-376 Part 1, 20.1.9.18 the
//! `rect`, `roundRect` and `ellipse` presets), else kept as a freeform path.

use craft_svg::tree::usvg::tiny_skia_path::{Path as SkPath, PathSegment};
use deckcraft_geom::preset::FillMode;
use deckcraft_model::{CustomPath, Geom, Xfrm};
use kurbo::{Affine, BezPath, Point, Rect, Shape as _};

/// How close two coordinates must be to count as equal, in the path's own units.
const EPS: f64 = 0.05;

/// A path recognised as a preset, in the path's own coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Prim {
    Rect(Rect),
    /// The corner radius.
    RoundRect(Rect, f64),
    Ellipse(Rect),
}

fn pt(p: craft_svg::tree::usvg::tiny_skia_path::Point) -> Point {
    Point::new(f64::from(p.x), f64::from(p.y))
}

/// The path as kurbo segments.
pub(crate) fn bez(path: &SkPath) -> BezPath {
    let mut b = BezPath::new();
    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(p) => b.move_to(pt(p)),
            PathSegment::LineTo(p) => b.line_to(pt(p)),
            PathSegment::QuadTo(a, p) => b.quad_to(pt(a), pt(p)),
            PathSegment::CubicTo(a, c, p) => b.curve_to(pt(a), pt(c), pt(p)),
            PathSegment::Close => b.close_path(),
        }
    }
    b
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() <= EPS
}

/// Recognise a rectangle, a rounded rectangle or an ellipse.
pub(crate) fn classify(path: &BezPath) -> Option<Prim> {
    let els = path.elements();
    let moves = els.iter().filter(|e| matches!(e, kurbo::PathEl::MoveTo(_))).count();
    if moves != 1 {
        return None;
    }
    let bbox = path.bounding_box();
    if bbox.width() <= EPS || bbox.height() <= EPS {
        return None;
    }
    let ends: Vec<Point> = els.iter().filter_map(end_point).collect();
    let lines = els.iter().filter(|e| matches!(e, kurbo::PathEl::LineTo(_))).count();
    let curves = els.iter().filter(|e| matches!(e, kurbo::PathEl::CurveTo(..) | kurbo::PathEl::QuadTo(..))).count();
    if curves == 0 && is_rect(&ends, bbox) {
        return Some(Prim::Rect(bbox));
    }
    if lines <= 1 && curves == 4 && is_ellipse(&ends, bbox) {
        return Some(Prim::Ellipse(bbox));
    }
    // A pill's straight sides may be missing: its corners meet.
    if curves == 4 && (2..=5).contains(&lines) {
        return round_rect(els, bbox).map(|r| Prim::RoundRect(bbox, r));
    }
    None
}

fn end_point(e: &kurbo::PathEl) -> Option<Point> {
    match *e {
        kurbo::PathEl::MoveTo(p) | kurbo::PathEl::LineTo(p) | kurbo::PathEl::QuadTo(_, p) | kurbo::PathEl::CurveTo(_, _, p) => Some(p),
        kurbo::PathEl::ClosePath => None,
    }
}

fn on_corner(p: Point, r: Rect) -> bool {
    (near(p.x, r.x0) || near(p.x, r.x1)) && (near(p.y, r.y0) || near(p.y, r.y1))
}

fn is_rect(ends: &[Point], bbox: Rect) -> bool {
    let corners = ends.iter().filter(|p| on_corner(**p, bbox)).count();
    (4..=5).contains(&ends.len()) && corners == ends.len()
}

fn is_ellipse(ends: &[Point], bbox: Rect) -> bool {
    let c = bbox.center();
    let mid =
        |p: &Point| (near(p.x, c.x) && (near(p.y, bbox.y0) || near(p.y, bbox.y1))) || (near(p.y, c.y) && (near(p.x, bbox.x0) || near(p.x, bbox.x1)));
    ends.iter().all(mid)
}

/// The corner radius of a rectangle whose four corners are equal quarter curves.
fn round_rect(els: &[kurbo::PathEl], bbox: Rect) -> Option<f64> {
    let mut last = None;
    let mut radius: Option<f64> = None;
    for e in els {
        match *e {
            kurbo::PathEl::CurveTo(_, _, p) | kurbo::PathEl::QuadTo(_, p) => {
                let from: Point = last?;
                // Corners a little out of round (an `rx` past half the height is cut down on
                // that side only) still read as one radius, the smaller.
                let (dx, dy) = ((p.x - from.x).abs(), (p.y - from.y).abs());
                let r = dx.min(dy);
                let close = |a: f64, b: f64| (a - b).abs() <= EPS.max(0.05 * a.max(b));
                if !close(dx, dy) || radius.is_some_and(|q| !close(q, r)) {
                    return None;
                }
                radius = Some(radius.map_or(r, |q: f64| q.min(r)));
            }
            kurbo::PathEl::LineTo(p) => {
                let from: Point = last?;
                if !(near(p.x, from.x) || near(p.y, from.y)) {
                    return None;
                }
            }
            _ => {}
        }
        last = end_point(e).or(last);
    }
    let edge = |p: &Point| near(p.x, bbox.x0) || near(p.x, bbox.x1) || near(p.y, bbox.y0) || near(p.y, bbox.y1);
    let ends: Vec<Point> = els.iter().filter_map(end_point).collect();
    radius.filter(|r| *r > EPS && ends.iter().all(edge))
}

/// Whether the path encloses any area: a straight line, or one drawn there and back, does not.
/// Every sub-path counts as closed, as a fill closes it.
pub(crate) fn encloses(path: &BezPath) -> bool {
    let mut closed = BezPath::new();
    let mut open = false;
    for el in path.elements() {
        if matches!(el, kurbo::PathEl::MoveTo(_)) && open {
            closed.close_path();
        }
        open = !matches!(el, kurbo::PathEl::ClosePath);
        closed.push(*el);
    }
    if open {
        closed.close_path();
    }
    closed.area().abs() > 1e-6 || closed.segments().any(|s| matches!(s, kurbo::PathSeg::Cubic(_) | kurbo::PathSeg::Quad(_)))
}

/// A transform split into turn, scale and flip, when it has no shear.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Parts {
    pub sx: f64,
    pub sy: f64,
    /// Degrees clockwise.
    pub rot: f64,
    pub flip_v: bool,
}

pub(crate) fn decompose(ts: Affine) -> Option<Parts> {
    let [a, b, c, d, _, _] = ts.as_coeffs();
    let sx = a.hypot(b);
    if sx <= 1e-9 {
        return None;
    }
    let det = a * d - b * c;
    let sy = det / sx;
    // The second axis must be perpendicular to the first.
    let shear = (a * c + b * d) / (sx * sx.max(sy.abs()));
    if shear.abs() > 1e-3 || sy.abs() <= 1e-9 {
        return None;
    }
    let mut rot = b.atan2(a).to_degrees();
    if rot.abs() < 0.01 {
        rot = 0.0;
    }
    Some(Parts { sx, sy: sy.abs(), rot, flip_v: sy < 0.0 })
}

/// The frame of a local rectangle drawn with `ts`.
pub(crate) fn frame(local: Rect, ts: Affine, parts: &Parts) -> Xfrm {
    let c = ts * local.center();
    let (w, h) = (local.width() * parts.sx, local.height() * parts.sy);
    let rot = if parts.rot < 0.0 { parts.rot + 360.0 } else { parts.rot };
    Xfrm { x: c.x - w / 2.0, y: c.y - h / 2.0, w, h, rot: if rot >= 359.995 { 0.0 } else { rot }, flip_h: false, flip_v: parts.flip_v }
}

/// The preset geometry of a recognised primitive.
pub(crate) fn preset(prim: &Prim, parts: &Parts) -> Geom {
    match *prim {
        Prim::Rect(_) => Geom::preset("rect"),
        Prim::Ellipse(_) => Geom::preset("ellipse"),
        Prim::RoundRect(r, radius) => {
            let short = (r.width() * parts.sx).min(r.height() * parts.sy);
            let adj = if short > 0.0 { (radius * parts.sx.min(parts.sy) / short * 100_000.0).round().clamp(0.0, 50_000.0) } else { 0.0 };
            Geom::Preset { name: "roundRect".into(), adj: vec![adj] }
        }
    }
}

/// Dashes one closed outline may be cut into before it stays a dashed outline.
const MAX_DASHES: f64 = 2000.0;
/// Repeats of a dash pattern around a closed outline up to which the dashes are drawn as shapes.
const FEW_DASHES: f64 = 4.0;

/// The dashed stroke of a closed path as the outline of its dashes, in the path's own space;
/// `None` for an open path, no dashes, a pattern repeated more than [`FEW_DASHES`] times, or
/// more dashes than [`MAX_DASHES`].
pub(crate) fn dashed_outline(path: &BezPath, stroke: &craft_svg::tree::usvg::Stroke) -> Option<BezPath> {
    let dashes: Vec<f64> = stroke.dasharray()?.iter().map(|d| f64::from(*d)).collect();
    let period: f64 = dashes.iter().sum();
    let closed = path.elements().last().is_some_and(|e| matches!(e, kurbo::PathEl::ClosePath));
    let length: f64 = path.segments().map(|s| kurbo::ParamCurveArclen::arclen(&s, 0.5)).sum();
    // A fine pattern reads the same from any start: only a few long dashes (a donut's or a
    // gauge's arcs) need drawing where the page put them.
    if !closed
        || dashes.is_empty()
        || !period.is_finite()
        || period <= 0.0
        || !length.is_finite()
        || length / period > FEW_DASHES
        || length / period * dashes.len() as f64 > MAX_DASHES
    {
        return None;
    }
    use craft_svg::tree::usvg::{LineCap, LineJoin};
    let mut style = kurbo::Stroke::new(f64::from(stroke.width().get())).with_dashes(f64::from(stroke.dashoffset()), dashes);
    style.join = match stroke.linejoin() {
        LineJoin::Round => kurbo::Join::Round,
        LineJoin::Bevel => kurbo::Join::Bevel,
        LineJoin::Miter | LineJoin::MiterClip => kurbo::Join::Miter,
    };
    let cap = match stroke.linecap() {
        LineCap::Butt => kurbo::Cap::Butt,
        LineCap::Round => kurbo::Cap::Round,
        LineCap::Square => kurbo::Cap::Square,
    };
    (style.start_cap, style.end_cap) = (cap, cap);
    let out = kurbo::stroke(path.elements().iter().copied(), &style, &kurbo::StrokeOpts::default(), 0.05);
    (!out.elements().is_empty()).then_some(out)
}

/// A single straight segment as the `line` preset, its direction kept by flips.
pub(crate) fn straight(path: &BezPath, ts: Affine) -> Option<(Xfrm, Geom)> {
    let [kurbo::PathEl::MoveTo(a), kurbo::PathEl::LineTo(b)] = path.elements() else { return None };
    let (a, b) = (ts * *a, ts * *b);
    let x = Xfrm { x: a.x.min(b.x), y: a.y.min(b.y), w: (b.x - a.x).abs(), h: (b.y - a.y).abs(), rot: 0.0, flip_h: b.x < a.x, flip_v: b.y < a.y };
    (x.w > 0.0 || x.h > 0.0).then(|| (x, Geom::preset("line")))
}

/// A freeform: the path drawn with `ts`, framed by its bounds. Lines with no width or height
/// get one point of it so the frame is never empty.
pub(crate) fn freeform(path: &BezPath, ts: Affine, filled: bool, stroked: bool) -> Option<(Xfrm, Geom)> {
    let mut abs = path.clone();
    abs.apply_affine(ts);
    let b = abs.bounding_box();
    if !(b.x0.is_finite() && b.y0.is_finite() && b.x1.is_finite() && b.y1.is_finite()) {
        return None;
    }
    abs.apply_affine(Affine::translate((-b.x0, -b.y0)));
    let (w, h) = (b.width().max(0.75), b.height().max(0.75));
    let p = craft_drawingml::custgeom::CustomPath::from_bez(&abs, w, h, filled);
    let path = CustomPath { w: p.w, h: p.h, d: p.d, fill: if filled { FillMode::Norm } else { FillMode::None }, stroke: stroked };
    Some((Xfrm::new(b.x0, b.y0, w, h), Geom::Custom { paths: vec![path] }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_path(r: Rect) -> BezPath {
        let mut b = BezPath::new();
        b.move_to((r.x0, r.y0));
        b.line_to((r.x1, r.y0));
        b.line_to((r.x1, r.y1));
        b.line_to((r.x0, r.y1));
        b.close_path();
        b
    }

    #[test]
    fn a_rectangle_and_a_circle_are_presets_and_a_triangle_is_not() {
        let r = Rect::new(10.0, 20.0, 110.0, 70.0);
        assert_eq!(classify(&rect_path(r)), Some(Prim::Rect(r)));
        let circle = kurbo::Circle::new((50.0, 50.0), 20.0).to_path(0.01);
        assert!(matches!(classify(&circle), Some(Prim::Ellipse(_))));
        let mut tri = BezPath::new();
        tri.move_to((0.0, 0.0));
        tri.line_to((10.0, 0.0));
        tri.line_to((5.0, 8.0));
        tri.close_path();
        assert_eq!(classify(&tri), None);
    }

    #[test]
    fn a_straight_line_encloses_nothing_and_an_open_triangle_does() {
        let mut line = BezPath::new();
        line.move_to((80.0, 640.0));
        line.line_to((1200.0, 640.0));
        assert!(!encloses(&line));
        line.line_to((600.0, 100.0));
        assert!(encloses(&line));
    }

    #[test]
    fn a_turned_and_mirrored_transform_splits_and_a_sheared_one_does_not() {
        let p = decompose(Affine::rotate(0.3) * Affine::scale_non_uniform(2.0, -3.0)).map(|p| (p.sx, p.sy, p.flip_v));
        assert!(p.is_some_and(|(sx, sy, flip)| near(sx, 2.0) && near(sy, 3.0) && flip));
        assert!(decompose(Affine::skew(0.5, 0.0)).is_none());
    }
}
