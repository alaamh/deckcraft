//! The page contract: what a page must be before it is drawn, and the page made ready for the
//! SVG parser (its text set aside and a marker left in its place, so text keeps its place in
//! the drawing order and its transform).

use std::collections::HashMap;

use deckcraft_model::style::LineEnd;

use crate::text::{self, TextItem};
use crate::{MAX_ELEMENTS, MAX_PAGE_BYTES, MAX_SHAPES, PageError};

type Node<'a, 'i> = roxmltree::Node<'a, 'i>;

/// Elements a slide cannot hold; a page using one is refused rather than drawn without it.
const FORBIDDEN: &[&str] = &["script", "foreignObject", "iframe", "video", "audio", "canvas"];

/// Prefix of the marker id left where a `<text>` was.
pub(crate) const TEXT_MARK: &str = "__deckcraft_text_";

/// The root `viewBox` of a page: its canvas in SVG pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Canvas {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Canvas {
    fn same_size(&self, other: &Canvas) -> bool {
        (self.w - other.w).abs() < 0.5 && (self.h - other.h).abs() < 0.5
    }
    fn label(&self) -> String {
        format!("{} by {}", self.w, self.h)
    }
}

/// A page that passed the contract.
pub(crate) struct Checked {
    /// The page with every `<text>` replaced by a marker.
    pub svg: String,
    /// The texts set aside, by marker number.
    pub texts: Vec<TextItem>,
    /// The arrowheads of drawings with `marker-start` or `marker-end`, by the drawing's id.
    pub arrows: HashMap<String, Arrows>,
    /// The elements the page has once each `<use>` is copied out, as the parser draws it.
    pub elements: usize,
}

/// What a page's `url(#id)` references name, read in one walk of the page, so each reference
/// is one lookup rather than a walk of its own (a walk each made a page of references cost
/// time in the square of its size).
#[derive(Default)]
pub(crate) struct Refs<'a, 'i> {
    /// The first `<stop>` of the first element with each id: the colour a text painted with
    /// `url(#id)` takes.
    stops: HashMap<&'a str, Node<'a, 'i>>,
    /// The line end of the first element with each id, when that element is a `<marker>`.
    ends: HashMap<&'a str, LineEnd>,
}

impl<'a, 'i> Refs<'a, 'i> {
    /// Index the elements with ids, refusing an id the compiler keeps for its own markers.
    fn of(elements: &[Node<'a, 'i>]) -> Result<Self, PageError> {
        let mut first: HashMap<&'a str, Node<'a, 'i>> = HashMap::new();
        for node in elements {
            let Some(id) = node.attribute("id") else { continue };
            if id.starts_with(TEXT_MARK) || id.starts_with(ARROW_MARK) {
                return Err(PageError::ReservedId(id.chars().take(80).collect()));
            }
            first.entry(id).or_insert(*node);
        }
        let mut refs = Refs::default();
        for (id, node) in first {
            if let Some(stop) = node.children().find(|c| c.tag_name().name() == "stop") {
                refs.stops.insert(id, stop);
            }
            if node.tag_name().name() == "marker" {
                refs.ends.insert(id, line_end(node));
            }
        }
        Ok(refs)
    }

    /// The first `<stop>` of the element `id` names.
    pub(crate) fn stop(&self, id: &str) -> Option<Node<'a, 'i>> {
        self.stops.get(id).copied()
    }
}

/// The ends a drawing's markers give its outline (ECMA-376 Part 1, 20.1.8.38 and 20.1.8.57).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Arrows {
    pub head: Option<LineEnd>,
    pub tail: Option<LineEnd>,
}

/// Prefix of the id given to a drawing with markers that has none.
const ARROW_MARK: &str = "__deckcraft_arrow_";

fn limits() -> craft_svg::tree::Limits {
    craft_svg::tree::Limits { bytes: MAX_PAGE_BYTES, allow_dtd: false, ..Default::default() }
}

fn parse(svg: &str) -> Result<roxmltree::Document<'_>, PageError> {
    if svg.len() > MAX_PAGE_BYTES {
        return Err(PageError::TooLarge(MAX_PAGE_BYTES));
    }
    craft_svg::tree::text(svg.as_bytes(), &limits()).map_err(|e| PageError::NotSvg(e.to_string()))?;
    let options = roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: 4_000_000, ..Default::default() };
    roxmltree::Document::parse_with_options(svg, options).map_err(|e| PageError::NotSvg(e.to_string()))
}

/// The canvas of the first page.
pub(crate) fn canvas(svg: &str) -> Result<Canvas, PageError> {
    let doc = parse(svg)?;
    root_canvas(doc.root_element())
}

fn root_canvas(root: roxmltree::Node<'_, '_>) -> Result<Canvas, PageError> {
    if root.tag_name().name() != "svg" {
        return Err(PageError::NotSvg(format!("its root element is <{}>", root.tag_name().name())));
    }
    let vb = root.attribute("viewBox").ok_or(PageError::NoViewBox)?;
    let n: Vec<f64> = vb.split([' ', ',', '\t', '\n', '\r']).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
    match n.as_slice() {
        [x, y, w, h] if [x, y, w, h].iter().all(|v| v.is_finite()) && *w > 0.0 && *h > 0.0 && *w < 1.0e6 && *h < 1.0e6 => {
            Ok(Canvas { x: *x, y: *y, w: *w, h: *h })
        }
        _ => Err(PageError::BadViewBox(vb.chars().take(60).collect())),
    }
}

/// Check a page against the contract and the deck's canvas, and set its text aside.
pub(crate) fn check(svg: &str, first: &Canvas) -> Result<Checked, PageError> {
    let doc = parse(svg)?;
    let root = doc.root_element();
    let canvas = root_canvas(root)?;
    if !canvas.same_size(first) {
        return Err(PageError::CanvasDiffers { found: canvas.label(), first: first.label() });
    }
    if root.attribute("transform").is_some_and(|t| !t.trim().is_empty()) {
        return Err(PageError::RootTransform);
    }
    let mut elements = Vec::new();
    for node in root.descendants().filter(roxmltree::Node::is_element) {
        if elements.len() >= MAX_ELEMENTS {
            return Err(PageError::TooManyElements(MAX_ELEMENTS));
        }
        elements.push(node);
        let name = node.tag_name().name();
        if FORBIDDEN.contains(&name) {
            return Err(PageError::Forbidden(name.to_string()));
        }
        if name == "image" {
            check_image(node)?;
        }
    }
    let refs = Refs::of(&elements)?;
    let copied = as_drawn(&elements, &refs)?;
    let mut checked = rewrite(svg, &elements, &refs)?;
    checked.elements = copied;
    Ok(checked)
}

/// The `href` a `<use>` follows: the plain attribute before `xlink:href`, as the parser reads it.
fn use_href<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    let plain = node.attributes().find(|a| a.name() == "href" && a.namespace().is_none());
    plain.or_else(|| node.attributes().find(|a| a.name() == "href" && a.namespace() == Some("http://www.w3.org/1999/xlink"))).map(|a| a.value())
}

/// The elements and shapes (texts and marked drawings) the page has once the parser has copied
/// out what each `<use>` names, counted without copying anything: each element's count is its
/// own, its children's and, for a `<use>`, its target's, every element visited once. A page past
/// either bound is refused before it is parsed for drawing (review RV1206A2-22: a 260 KB page of
/// one group used 190 times cost 610 MB there), and so is a `<use>` that copies itself.
fn as_drawn(elements: &[Node<'_, '_>], refs: &Refs<'_, '_>) -> Result<usize, PageError> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        New,
        Open,
        Done,
    }
    let index: HashMap<roxmltree::NodeId, usize> = elements.iter().enumerate().map(|(i, n)| (n.id(), i)).collect();
    // The first element with each id, as the parser resolves a `<use>`.
    let mut ids: HashMap<&str, usize> = HashMap::new();
    for (i, node) in elements.iter().enumerate() {
        if let Some(id) = node.attribute("id") {
            ids.entry(id).or_insert(i);
        }
    }
    let target = |node: &Node<'_, '_>| -> Option<usize> {
        if node.tag_name().name() != "use" {
            return None;
        }
        let id = use_href(*node)?.trim().strip_prefix('#')?;
        ids.get(id).copied()
    };
    let mut state = vec![State::New; elements.len()];
    // (elements, shapes) of each element with what it holds and copies.
    let mut count = vec![(0usize, 0usize); elements.len()];
    // (element, its children and target already counted)
    let mut stack: Vec<(usize, bool)> = elements.first().map(|_| (0, false)).into_iter().collect();
    while let Some((i, after)) = stack.pop() {
        let Some(&node) = elements.get(i) else { continue };
        let holds = node.children().filter_map(|c| index.get(&c.id()).copied());
        if after {
            let own = usize::from(node.tag_name().name() == "text" || arrow_ends(node, refs).is_some());
            let (mut e, mut s) = (1usize, own);
            for j in holds.chain(target(&node)) {
                let (ce, cs) = count.get(j).copied().unwrap_or_default();
                e = e.saturating_add(ce);
                s = s.saturating_add(cs);
            }
            if let (Some(c), Some(st)) = (count.get_mut(i), state.get_mut(i)) {
                *c = (e, s);
                *st = State::Done;
            }
            continue;
        }
        match state.get(i) {
            Some(State::New) => {}
            Some(State::Open) => {
                let id = node.attribute("id").unwrap_or_default();
                return Err(PageError::UseCycle(id.chars().take(80).collect()));
            }
            _ => continue,
        }
        if let Some(st) = state.get_mut(i) {
            *st = State::Open;
        }
        stack.push((i, true));
        let next: Vec<usize> = holds.chain(target(&node)).collect();
        stack.extend(next.into_iter().rev().map(|j| (j, false)));
    }
    let (copied, shapes) = count.first().copied().unwrap_or_default();
    if copied > MAX_ELEMENTS {
        return Err(PageError::TooManyElements(MAX_ELEMENTS));
    }
    if shapes > MAX_SHAPES {
        return Err(PageError::TooManyShapes(MAX_SHAPES));
    }
    Ok(copied)
}

fn href<'a>(node: roxmltree::Node<'a, '_>) -> Option<&'a str> {
    node.attribute("href").or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")))
}

fn check_image(node: roxmltree::Node<'_, '_>) -> Result<(), PageError> {
    let Some(link) = href(node).map(str::trim) else { return Ok(()) };
    if link.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
        return Ok(());
    }
    Err(PageError::ExternalImage(link.chars().take(80).collect()))
}

/// The page with every outermost `<text>` replaced by a marker path carrying its transform, and
/// an id on every drawing with markers that has none; the texts read out in marker order and
/// the arrowheads by id. A page with more texts and marked drawings than a page may draw is
/// refused before they are read.
fn rewrite(svg: &str, elements: &[Node<'_, '_>], refs: &Refs<'_, '_>) -> Result<Checked, PageError> {
    // (start, end, replacement), in document order.
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut texts = Vec::new();
    let mut arrows = HashMap::new();
    let mut seen = 0usize;
    for &node in elements {
        let range = node.range();
        if edits.last().is_some_and(|e| range.start < e.1) {
            continue;
        }
        let ends = arrow_ends(node, refs);
        if node.tag_name().name() == "text" || ends.is_some() {
            seen += 1;
            if seen > MAX_SHAPES {
                return Err(PageError::TooManyShapes(MAX_SHAPES));
            }
        }
        if node.tag_name().name() == "text" {
            let mark = text::read(node, refs).map(|item| {
                texts.push(item);
                marker(texts.len() - 1, node)
            });
            edits.push((range.start, range.end, mark.unwrap_or_default()));
            continue;
        }
        let Some(ends) = ends else { continue };
        let id = match node.attribute("id") {
            Some(id) => id.to_string(),
            None => {
                let id = format!("{ARROW_MARK}{}", arrows.len());
                let at = range.start
                    + 1
                    + svg.get(range.start + 1..).and_then(|r| r.find(|c: char| c.is_whitespace() || c == '/' || c == '>')).unwrap_or(0);
                edits.push((at, at, format!(r#" id="{id}""#)));
                id
            }
        };
        arrows.insert(id, ends);
    }
    let mut out = String::with_capacity(svg.len() + edits.len() * 64);
    let mut at = 0;
    for (start, end, with) in edits {
        out.push_str(svg.get(at..start).unwrap_or_default());
        out.push_str(&with);
        at = end;
    }
    out.push_str(svg.get(at..).unwrap_or_default());
    Ok(Checked { svg: out, texts, arrows, elements: elements.len() })
}

/// The line end of the `<marker>` a property names, by `url(#id)`.
fn marker_of(node: Node<'_, '_>, refs: &Refs<'_, '_>, name: &str) -> Option<LineEnd> {
    let v = text::own(node, name)?;
    let id = v.strip_prefix("url(")?.split(')').next()?.trim().trim_matches(['"', '\'']).strip_prefix('#')?;
    refs.ends.get(id).cloned()
}

fn arrow_ends(node: Node<'_, '_>, refs: &Refs<'_, '_>) -> Option<Arrows> {
    if !matches!(node.tag_name().name(), "line" | "path" | "polyline") {
        return None;
    }
    let head = marker_of(node, refs, "marker-start");
    let tail = marker_of(node, refs, "marker-end");
    (head.is_some() || tail.is_some()).then_some(Arrows { head, tail })
}

/// The DrawingML end that looks most like a marker's drawing, sized by the marker's width in
/// outline widths.
fn line_end(marker: Node<'_, '_>) -> LineEnd {
    let shape =
        marker.descendants().find(|n| matches!(n.tag_name().name(), "path" | "polygon" | "polyline" | "circle" | "ellipse" | "rect" | "line"));
    let filled = shape.is_some_and(|s| text::own(s, "fill") != Some("none"));
    let kind = match shape.map(|s| s.tag_name().name()) {
        Some("circle" | "ellipse") => "oval",
        Some("rect") => "diamond",
        Some("polyline" | "line") => "arrow",
        _ if !filled => "arrow",
        _ => "triangle",
    };
    let width = marker.attribute("markerWidth").and_then(|w| w.trim().parse::<f64>().ok()).unwrap_or(3.0);
    let size = if width <= 2.5 {
        "sm"
    } else if width <= 4.5 {
        "med"
    } else {
        "lg"
    };
    LineEnd { kind: kind.into(), w: size.into(), len: size.into() }
}

/// A path the parser keeps (it is painted, faintly) whose transform is the text's own.
fn marker(index: usize, node: roxmltree::Node<'_, '_>) -> String {
    let mut m = format!(r##"<path id="{TEXT_MARK}{index}" d="M0 0L1 0L1 1Z" fill="#000000" fill-opacity="0.01""##);
    for name in ["transform", "display", "visibility", "filter"] {
        if let Some(v) = node.attribute(name) {
            m.push_str(&format!(r#" {name}="{}""#, escape(v)));
        }
    }
    m.push_str("/>");
    m
}

fn escape(v: &str) -> String {
    v.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}
