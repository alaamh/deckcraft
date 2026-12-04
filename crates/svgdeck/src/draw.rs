//! A checked page drawn into slide shapes: the parsed SVG tree walked in drawing order.

use craft_svg::tree::usvg;
use deckcraft_model::style::PictureFill;
use deckcraft_model::{Background, Fill, Geom, Presentation, Shape, ShapeId, ShapeKind, Xfrm};
use kurbo::{Affine, Rect};

use crate::contract::{Checked, TEXT_MARK};
use crate::paint::{self, affine as to_affine};
use crate::shapes::{self, Prim};
use crate::{MAX_PAGE_BYTES, MAX_SHAPES, PageError, text};

pub(crate) struct Drawn {
    pub shapes: Vec<Shape>,
    pub background: Option<Background>,
}

struct Walk<'a> {
    p: &'a mut Presentation,
    checked: &'a Checked,
    /// Page user space to points.
    page: Affine,
    count: usize,
}

fn options() -> usvg::Options<'static> {
    let limits = craft_svg::tree::Limits { bytes: MAX_PAGE_BYTES, allow_dtd: false, ..Default::default() };
    usvg::Options { image_href_resolver: craft_svg::tree::image_resolver(limits), ..Default::default() }
}

/// Draw a page. `pt` is points per page pixel at the page's own size.
pub(crate) fn page(p: &mut Presentation, checked: &Checked, pt: f64) -> Result<Drawn, PageError> {
    let limits = craft_svg::tree::Limits { bytes: MAX_PAGE_BYTES * 2, allow_dtd: false, ..Default::default() };
    let tree = craft_svg::tree::parse_text(&checked.svg, &limits, &options()).map_err(|e| PageError::NotSvg(e.to_string()))?;
    let slide_w = p.slide_size.width;
    let size = tree.size();
    let k = if size.width() > 0.0 { slide_w / f64::from(size.width()) } else { pt };
    let mut walk = Walk { p, checked, page: Affine::scale(k), count: 0 };
    let mut shapes = walk.group(tree.root(), 1.0);
    if walk.count > MAX_SHAPES {
        return Err(PageError::TooManyShapes(MAX_SHAPES));
    }
    let background = take_background(&mut shapes, walk.p.slide_size);
    if shapes.is_empty() && background.is_none() {
        return Err(PageError::Empty);
    }
    name_all(walk.p, &mut shapes, &mut Counter::default());
    Ok(Drawn { shapes, background })
}

impl Walk<'_> {
    fn group(&mut self, g: &usvg::Group, alpha: f64) -> Vec<Shape> {
        let mut out = Vec::new();
        // The markers of a drawing whose arrowheads are its outline's own ends come right after
        // it, as a group of their own.
        let mut skip_markers = false;
        for node in g.children() {
            // Past the bound the page is refused: stop drawing it.
            if self.count > MAX_SHAPES {
                break;
            }
            let after_arrow = std::mem::take(&mut skip_markers);
            match node {
                usvg::Node::Group(child) if after_arrow && child.id().is_empty() => {}
                usvg::Node::Path(path) if self.checked.arrows.contains_key(path.id()) => {
                    skip_markers = true;
                    out.extend(self.path(path, alpha).into_iter().flatten());
                }
                usvg::Node::Group(child) => out.extend(self.child_group(child, alpha)),
                usvg::Node::Path(path) => out.extend(self.path(path, alpha).into_iter().flatten()),
                usvg::Node::Image(image) => out.extend(self.image(image, alpha, &[])),
                usvg::Node::Text(_) => {}
            }
        }
        out
    }

    fn child_group(&mut self, g: &usvg::Group, alpha: f64) -> Option<Shape> {
        let alpha = alpha * f64::from(g.opacity().get());
        if let Some((image, clips, alpha)) = clipped_image(g, alpha) {
            return self.image(image, alpha, &clips);
        }
        let mut children = self.group(g, alpha);
        if !g.filters().is_empty() {
            let scale = scale_of(self.page * to_affine(g.abs_transform()));
            if let Some(fx) = paint::effects(g.filters(), scale) {
                for c in &mut children {
                    c.effects = Some(fx.clone());
                }
            }
        }
        match children.len() {
            0 => None,
            1 => children.pop(),
            _ => Some(group_of(children)),
        }
    }

    fn path(&mut self, path: &usvg::Path, alpha: f64) -> Option<Vec<Shape>> {
        if !path.is_visible() {
            return None;
        }
        let ts = self.page * to_affine(path.abs_transform());
        if let Some(index) = path.id().strip_prefix(TEXT_MARK).and_then(|i| i.parse::<usize>().ok()) {
            let item = self.checked.texts.get(index)?;
            let boxes = text::shapes(item, ts, alpha);
            self.count += boxes.len();
            return Some(boxes);
        }
        // A path that encloses nothing (a line) has no fill to paint, whatever `fill` says.
        let local = shapes::bez(path.data());
        let fill = path.fill().filter(|_| shapes::encloses(&local));
        let stroke = path.stroke();
        if fill.is_none() && stroke.is_none() {
            return None;
        }
        // Dashes around a closed outline start where the page's path starts, which a preset's
        // outline does not: the dashes are drawn as shapes of their own (donut and gauge arcs).
        if let Some(dashes) = stroke.and_then(|s| shapes::dashed_outline(&local, s)) {
            let mut out: Vec<Shape> = fill.and_then(|f| self.drawing(&local, ts, Some(f), None, alpha, path.id())).into_iter().collect();
            if let (Some(s), Some((xfrm, geom))) = (stroke, shapes::freeform(&dashes, ts, true, false)) {
                let frame = Rect::new(xfrm.x, xfrm.y, xfrm.x + xfrm.w, xfrm.y + xfrm.h);
                let fill = paint::fill(s.paint(), alpha * f64::from(s.opacity().get()), ts, frame);
                self.count += 1;
                out.push(Shape {
                    xfrm: Some(xfrm),
                    kind: ShapeKind::Shape,
                    geom,
                    fill: Some(fill),
                    line: Some(deckcraft_model::Line::none()),
                    ..Default::default()
                });
            }
            return Some(out);
        }
        self.drawing(&local, ts, fill, stroke, alpha, path.id()).map(|s| vec![s])
    }

    /// One drawing: a preset where the path is one, else a freeform, with its paint.
    fn drawing(
        &mut self,
        local: &kurbo::BezPath,
        ts: Affine,
        fill: Option<&usvg::Fill>,
        stroke: Option<&usvg::Stroke>,
        alpha: f64,
        id: &str,
    ) -> Option<Shape> {
        self.count += 1;
        let parts = shapes::decompose(ts);
        let straight = shapes::straight(local, ts);
        let (xfrm, geom, frame_ts, frame) = match (shapes::classify(local), parts) {
            _ if straight.is_some() => {
                let (x, g) = straight?;
                (x, g, ts, Rect::new(x.x, x.y, x.x + x.w, x.y + x.h))
            }
            (Some(prim), Some(parts)) => {
                let r = prim_rect(&prim);
                (shapes::frame(r, ts, &parts), shapes::preset(&prim, &parts), Affine::IDENTITY, r)
            }
            _ => {
                let (x, g) = shapes::freeform(local, ts, fill.is_some(), stroke.is_some())?;
                (x, g, ts, Rect::new(x.x, x.y, x.x + x.w, x.y + x.h))
            }
        };
        let fill = fill.map_or(Fill::None, |f| paint::fill(f.paint(), alpha * f64::from(f.opacity().get()), frame_ts, frame));
        let scale = parts.map_or_else(|| scale_of(ts), |p| (p.sx * p.sy).sqrt());
        let mut line = paint::line(stroke, alpha, scale, frame_ts, frame);
        if let Some(ends) = self.checked.arrows.get(id) {
            line.head = ends.head.clone();
            line.tail = ends.tail.clone();
        }
        Some(Shape { xfrm: Some(xfrm), kind: ShapeKind::Shape, geom, fill: Some(fill), line: Some(line), ..Default::default() })
    }

    fn image(&mut self, image: &usvg::Image, alpha: f64, clips: &[Clip<'_>]) -> Option<Shape> {
        if !image.is_visible() {
            return None;
        }
        let (bytes, mime, ext) = match image.kind() {
            usvg::ImageKind::PNG(d) => (d, "image/png", "png"),
            usvg::ImageKind::JPEG(d) => (d, "image/jpeg", "jpeg"),
            usvg::ImageKind::GIF(d) => (d, "image/gif", "gif"),
            usvg::ImageKind::WEBP(d) => (d, "image/webp", "webp"),
            usvg::ImageKind::SVG(_) => return None,
        };
        let own = to_affine(image.abs_transform());
        let ts = self.page * own;
        let parts = shapes::decompose(ts)?;
        let size = image.size();
        let whole = Rect::new(0.0, 0.0, f64::from(size.width()), f64::from(size.height()));
        let (visible, outline) = clip_parts(clips, own, whole);
        if visible.width() <= 0.0 || visible.height() <= 0.0 {
            return None;
        }
        let xfrm = shapes::frame(visible, ts, &parts);
        let name = format!("image{}.{ext}", self.count + 1);
        let media = self.p.add_media(&name, mime, bytes.as_ref().clone())?;
        self.count += 1;
        let crop = [
            (visible.x0 - whole.x0) / whole.width(),
            (visible.y0 - whole.y0) / whole.height(),
            (whole.x1 - visible.x1) / whole.width(),
            (whole.y1 - visible.y1) / whole.height(),
        ];
        let geom = outline.and_then(|o| outline_geom(&o, visible)).unwrap_or_default();
        let fill = PictureFill { media, crop, alpha: (alpha < 0.999).then_some(alpha), ..Default::default() };
        Some(Shape { xfrm: Some(xfrm), kind: ShapeKind::Picture { fill }, geom, ..Default::default() })
    }
}

/// A clip on the way down to a picture, with the transform of the group it clips.
type Clip<'a> = (&'a usvg::ClipPath, Affine);

/// A picture under groups that each hold only the next, with the clips those groups set and
/// their opacity.
fn clipped_image(g: &usvg::Group, alpha: f64) -> Option<(&usvg::Image, Vec<Clip<'_>>, f64)> {
    let mut clips = Vec::new();
    let mut alpha = alpha;
    let mut at = g;
    loop {
        if let Some(c) = at.clip_path() {
            clips.push((c, to_affine(at.abs_transform())));
        }
        match at.children() {
            [usvg::Node::Group(next)] => {
                alpha *= f64::from(next.opacity().get());
                at = next;
            }
            [usvg::Node::Image(image)] if !clips.is_empty() => return Some((image, clips, alpha)),
            _ => return None,
        }
    }
}

/// What the clips leave of a picture: the part of it inside every rectangular clip, in the
/// picture's own space, and the one clip of another shape (a circle, a rounded corner, a
/// path) as a path in that space.
fn clip_parts(clips: &[Clip<'_>], image_abs: Affine, whole: Rect) -> (Rect, Option<kurbo::BezPath>) {
    let mut visible = whole;
    let mut outline = None;
    for (clip, group) in clips {
        let [usvg::Node::Path(path)] = clip.root().children() else { continue };
        let to_local = image_abs.inverse() * *group * to_affine(clip.transform()) * to_affine(path.abs_transform());
        let mut local = shapes::bez(path.data());
        local.apply_affine(to_local);
        match shapes::classify(&local) {
            Some(Prim::Rect(r)) => visible = visible.intersect(r),
            _ => outline = Some(local),
        }
    }
    (visible, outline)
}

/// The picture's outline from a clip shape: a preset when the shape covers the picture's
/// frame, else its path inside the frame.
fn outline_geom(local: &kurbo::BezPath, frame: Rect) -> Option<Geom> {
    let fits =
        |r: Rect| (r.x0 - frame.x0).abs() < 1.0 && (r.y0 - frame.y0).abs() < 1.0 && (r.x1 - frame.x1).abs() < 1.0 && (r.y1 - frame.y1).abs() < 1.0;
    let unit = shapes::Parts { sx: 1.0, sy: 1.0, rot: 0.0, flip_v: false };
    match shapes::classify(local) {
        Some(prim) if fits(prim_rect(&prim)) => Some(shapes::preset(&prim, &unit)),
        _ => {
            let mut path = local.clone();
            path.apply_affine(Affine::translate((-frame.x0, -frame.y0)));
            let p = craft_drawingml::custgeom::CustomPath::from_bez(&path, frame.width(), frame.height(), true);
            let path = deckcraft_model::CustomPath { w: p.w, h: p.h, d: p.d, fill: deckcraft_geom::preset::FillMode::Norm, stroke: false };
            Some(Geom::Custom { paths: vec![path] })
        }
    }
}

fn prim_rect(prim: &Prim) -> Rect {
    match *prim {
        Prim::Rect(r) | Prim::RoundRect(r, _) | Prim::Ellipse(r) => r,
    }
}

fn scale_of(ts: Affine) -> f64 {
    ts.determinant().abs().sqrt()
}

fn bounds(x: &Xfrm) -> Rect {
    if x.rot == 0.0 {
        return Rect::new(x.x, x.y, x.x + x.w, x.y + x.h);
    }
    let c = kurbo::Point::new(x.x + x.w / 2.0, x.y + x.h / 2.0);
    let r = Affine::rotate_about(x.rot.to_radians(), c);
    let corners = [(x.x, x.y), (x.x + x.w, x.y), (x.x, x.y + x.h), (x.x + x.w, x.y + x.h)].map(|p| r * kurbo::Point::from(p));
    corners.iter().skip(1).fold(Rect::from_points(corners[0], corners[0]), |acc, p| acc.union_pt(*p))
}

/// A group whose child space is the slide's own, so its children keep their frames.
fn group_of(children: Vec<Shape>) -> Shape {
    let r = children.iter().filter_map(|c| c.xfrm.as_ref()).map(bounds).reduce(|a, b| a.union(b)).unwrap_or_default();
    let x = Xfrm::new(r.x0, r.y0, r.width(), r.height());
    Shape { xfrm: Some(x), kind: ShapeKind::Group { children, child: x }, ..Default::default() }
}

/// A first full-slide rectangle with no outline is the slide's background.
fn take_background(shapes: &mut Vec<Shape>, size: deckcraft_model::Size) -> Option<Background> {
    let first = shapes.first()?;
    let x = first.xfrm?;
    let full = x.rot == 0.0 && x.x <= 0.5 && x.y <= 0.5 && x.x + x.w >= size.width - 0.5 && x.y + x.h >= size.height - 0.5;
    let plain = matches!(first.kind, ShapeKind::Shape) && first.geom.preset_name() == Some("rect") && first.text.is_none();
    let unlined = first.line.as_ref().is_none_or(|l| l.fill.as_ref().is_none_or(Fill::is_none));
    let fill = first.fill.clone().filter(|f| matches!(f, Fill::Solid { .. } | Fill::Gradient(_)))?;
    if !(full && plain && unlined) {
        return None;
    }
    shapes.remove(0);
    Some(Background::Fill { fill })
}

#[derive(Default)]
struct Counter {
    n: u32,
}

/// Give every shape an id and the name PowerPoint's own kind of shape would have.
fn name_all(p: &mut Presentation, shapes: &mut [Shape], counter: &mut Counter) {
    for sh in shapes {
        if let Some(id) = p.alloc_id() {
            sh.id = ShapeId(id);
        }
        counter.n += 1;
        let kind = match (&sh.kind, sh.geom.preset_name(), sh.text_box) {
            (ShapeKind::Group { .. }, ..) => "Group",
            (ShapeKind::Picture { .. }, ..) => "Picture",
            (_, _, true) => "TextBox",
            (_, Some("rect" | "roundRect"), _) => "Rectangle",
            (_, Some("ellipse"), _) => "Ellipse",
            _ => "Freeform",
        };
        sh.name = format!("{kind} {}", counter.n);
        if let ShapeKind::Group { children, .. } = &mut sh.kind {
            name_all(p, children, counter);
        }
    }
}
