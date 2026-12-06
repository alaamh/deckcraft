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

/// The id a `<use>` copies: its plain `href` before `xlink:href`, read as the parser reads it
/// (an IRI by `svgtypes`, so an id ending in a tab or a no-break space is kept whole).
fn use_target<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    let plain = node.attributes().find(|a| a.name() == "href" && a.namespace().is_none());
    let link = plain.or_else(|| node.attributes().find(|a| a.name() == "href" && a.namespace() == Some("http://www.w3.org/1999/xlink")))?;
    svgtypes::IRI::from_str(link.value()).ok().map(|iri| iri.0)
}

/// The drawings the parser may put markers on.
const MARKABLE: &[&str] = &["path", "line", "polyline", "polygon", "rect", "circle", "ellipse"];

/// The marker values each of start, middle and end may take on an element.
type Given<'a> = [Vec<&'a str>; 3];

/// The style sheet rules that set a marker property, read from the page's `<style>` elements as
/// the parser reads them (one `simplecss` sheet, `type` absent or `text/css`).
fn marker_rules<'a>(elements: &[Node<'a, '_>]) -> Vec<simplecss::Rule<'a>> {
    let mut sheet = simplecss::StyleSheet::new();
    for node in elements.iter().filter(|n| n.tag_name().name() == "style") {
        if node.attribute("type").is_some_and(|t| t != "text/css") {
            continue;
        }
        if let Some(text) = node.text() {
            sheet.parse_more(text);
        }
    }
    sheet.rules.into_iter().filter(|r| r.declarations.iter().any(|d| kind_of(d.name).is_some())).collect()
}

/// The kinds (0 start, 1 middle, 2 end) a property sets.
fn kind_of(name: &str) -> Option<&'static [usize]> {
    match name {
        "marker" => Some(&[0, 1, 2]),
        "marker-start" => Some(&[0]),
        "marker-mid" => Some(&[1]),
        "marker-end" => Some(&[2]),
        _ => None,
    }
}

/// A page element as `simplecss` matches selectors against it, as the parser does.
struct Css<'a, 'i>(Node<'a, 'i>);

impl simplecss::Element for Css<'_, '_> {
    fn parent_element(&self) -> Option<Self> {
        self.0.parent_element().map(Css)
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        self.0.prev_sibling_element().map(Css)
    }
    fn has_local_name(&self, local_name: &str) -> bool {
        self.0.tag_name().name() == local_name
    }
    fn attribute_matches(&self, local_name: &str, operator: simplecss::AttributeOperator) -> bool {
        self.0.attribute(local_name).is_some_and(|v| operator.matches(v))
    }
    fn pseudo_class_matches(&self, class: simplecss::PseudoClass) -> bool {
        matches!(class, simplecss::PseudoClass::FirstChild) && self.0.prev_sibling_element().is_none()
    }
}

/// The marker values an element may take: every value it sets itself (its attributes, the style
/// sheet rules it matches, its `style`), kind by kind, else what it inherits. Every value set is
/// kept, not only the one the cascade picks, so the count is never short.
fn set_markers<'a>(node: Node<'a, '_>, rules: &[simplecss::Rule<'a>], given: &mut Given<'a>) {
    let mut own: Given<'a> = Default::default();
    let mut set = |name: &str, value: &'a str| {
        for &k in kind_of(name).unwrap_or_default() {
            if let Some(v) = own.get_mut(k) {
                v.push(value.trim());
            }
        }
    };
    for a in node.attributes() {
        set(a.name(), a.value());
    }
    for rule in rules.iter().filter(|r| r.selector.matches(&Css(node))) {
        for d in &rule.declarations {
            set(d.name, d.value);
        }
    }
    if let Some(style) = node.attribute("style") {
        for d in simplecss::DeclarationTokenizer::from(style) {
            set(d.name, d.value);
        }
    }
    for (g, o) in given.iter_mut().zip(own) {
        if !o.is_empty() {
            *g = o;
        }
    }
}

/// The most vertices a drawing's outline can have once the parser has made it a path: each path
/// segment one (an arc up to four curves), each point of a polyline or polygon one and its close
/// one, a rounded rectangle, circle or ellipse at most twenty.
fn vertices(node: Node<'_, '_>) -> usize {
    match node.tag_name().name() {
        "path" => svgtypes::PathParser::from(node.attribute("d").unwrap_or_default())
            .map_while(Result::ok)
            .map(|seg| if matches!(seg, svgtypes::PathSegment::EllipticalArc { .. }) { 4 } else { 1 })
            .fold(0usize, usize::saturating_add),
        "polyline" | "polygon" => svgtypes::PointsParser::from(node.attribute("points").unwrap_or_default()).count().saturating_add(1),
        "line" => 2,
        _ => 20,
    }
}

/// The elements and shapes (texts and marked drawings) the page has once the parser has copied
/// out what each `<use>` names and drawn each marker at the vertices it lands on, counted without
/// copying anything: each element's count is its own, its children's, for a `<use>` its
/// target's, and for a drawing with markers each marker's content times the times it is drawn
/// (once at the start, once at the end, once at each vertex between), every element visited
/// once. A drawing's markers are those its attributes, the style sheet rules it matches and its
/// `style` name, or it inherits; a drawing a `<use>` copies may also take those of any `<use>`.
/// As in the parser, a drawing inside a marker never draws that marker (RV1331-4). A page past
/// either bound is refused before it is parsed for drawing (review RV1206A2-22, RV1331-1,
/// RV1331-2: 610 MB and 8.4 GB there), and so is an element copied into itself, by a `<use>` or
/// by markers that draw each other.
fn as_drawn(elements: &[Node<'_, '_>], refs: &Refs<'_, '_>) -> Result<usize, PageError> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        New,
        Open,
        Done,
    }
    let n = elements.len();
    // The three nodes past the elements stand for the markers any `<use>` gives start, middle
    // and end: a drawing a `<use>` copies may take them.
    let from_uses = |k: usize| n + k;
    let index: HashMap<roxmltree::NodeId, usize> = elements.iter().enumerate().map(|(i, e)| (e.id(), i)).collect();
    // The first element with each id, as the parser resolves a `<use>`.
    let mut ids: HashMap<&str, usize> = HashMap::new();
    for (i, node) in elements.iter().enumerate() {
        if let Some(id) = node.attribute("id") {
            ids.entry(id).or_insert(i);
        }
    }
    let target = |node: Node<'_, '_>| -> Option<usize> {
        if node.tag_name().name() != "use" {
            return None;
        }
        ids.get(use_target(node)?).copied()
    };
    let markers: Vec<usize> = elements.iter().enumerate().filter(|(_, e)| e.tag_name().name() == "marker").map(|(i, _)| i).collect();
    // The markers each drawing draws and how many times, worked out in document order, so an
    // element's parent is read before it.
    let mut marks: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    let mut use_marks: [Vec<usize>; 3] = Default::default();
    if !markers.is_empty() {
        let mut by_id: HashMap<&str, Vec<usize>> = HashMap::new();
        for &m in &markers {
            if let Some(id) = elements.get(m).and_then(|e| e.attribute("id")) {
                by_id.entry(id).or_default().push(m);
            }
        }
        let resolve = |value: &str| -> &[usize] { svgtypes::FuncIRI::from_str(value).ok().and_then(|f| by_id.get(f.0)).map_or(&[], Vec::as_slice) };
        let rules = marker_rules(elements);
        let mut copied = vec![false; n];
        for node in elements {
            if let Some(c) = target(*node).and_then(|j| copied.get_mut(j)) {
                *c = true;
            }
        }
        let mut given: Vec<Given<'_>> = vec![Default::default(); n];
        let mut in_copy = vec![false; n];
        // The nearest marker holding each element.
        let mut inside: Vec<Option<usize>> = vec![None; n];
        for (i, node) in elements.iter().enumerate() {
            let parent = node.parent_element().and_then(|p| index.get(&p.id()).copied());
            let mut mine = parent.and_then(|p| given.get(p).cloned()).unwrap_or_default();
            set_markers(*node, &rules, &mut mine);
            let cp = copied.get(i).copied().unwrap_or(false) || parent.and_then(|p| in_copy.get(p).copied()).unwrap_or(false);
            let holder = parent.and_then(|p| if markers.binary_search(&p).is_ok() { Some(p) } else { inside.get(p).copied().flatten() });
            if node.tag_name().name() == "use" {
                for (u, g) in use_marks.iter_mut().zip(&mine) {
                    u.extend(g.iter().flat_map(|v| resolve(v)));
                }
            }
            if let (Some(g), Some(c), Some(h)) = (given.get_mut(i), in_copy.get_mut(i), inside.get_mut(i)) {
                *g = mine;
                *c = cp;
                *h = holder;
            }
        }
        for u in &mut use_marks {
            u.sort_unstable();
            u.dedup();
        }
        // Whether marker `m` holds element `i`: the parser does not draw a marker inside itself.
        let holds = |m: usize, i: usize| {
            let mut at = inside.get(i).copied().flatten();
            while let Some(h) = at {
                if h == m {
                    return true;
                }
                at = inside.get(h).copied().flatten();
            }
            false
        };
        for (i, node) in elements.iter().enumerate() {
            if !MARKABLE.contains(&node.tag_name().name()) {
                continue;
            }
            let mid = vertices(*node);
            let mut list = Vec::new();
            for (k, times) in [(0, 1), (1, mid), (2, 1)] {
                for v in given.get(i).and_then(|g| g.get(k)).into_iter().flatten() {
                    list.extend(resolve(v).iter().filter(|&&m| !holds(m, i)).map(|&m| (m, times)));
                }
                let Some(u) = use_marks.get(k).filter(|u| !u.is_empty() && in_copy.get(i).copied().unwrap_or(false)) else { continue };
                if u.iter().any(|&m| holds(m, i)) {
                    list.extend(u.iter().filter(|&&m| !holds(m, i)).map(|&m| (m, times)));
                } else {
                    list.push((from_uses(k), times));
                }
            }
            if let Some(l) = marks.get_mut(i) {
                *l = list;
            }
        }
    }
    // What each node copies or holds, and how many times.
    let edges = |i: usize| -> Vec<(usize, usize)> {
        if i >= n {
            return use_marks.get(i - n).map(|u| u.iter().map(|&m| (m, 1)).collect()).unwrap_or_default();
        }
        let Some(&node) = elements.get(i) else { return Vec::new() };
        let mut out: Vec<(usize, usize)> = node.children().filter_map(|c| index.get(&c.id()).map(|&j| (j, 1))).collect();
        out.extend(target(node).map(|j| (j, 1)));
        out.extend(marks.get(i).into_iter().flatten().copied());
        out
    };
    let mut state = vec![State::New; n + 3];
    // (elements, shapes) of each node with what it holds and copies.
    let mut count = vec![(0usize, 0usize); n + 3];
    // (node, its edges already counted)
    let mut stack: Vec<(usize, bool)> = elements.first().map(|_| (0, false)).into_iter().collect();
    while let Some((i, after)) = stack.pop() {
        if after {
            // An element counts itself; a node standing for markers does not.
            let (base, own) = match elements.get(i) {
                Some(&node) => (1usize, usize::from(node.tag_name().name() == "text" || arrow_ends(node, refs).is_some())),
                None => (0, 0),
            };
            let total = edges(i).into_iter().fold((base, own), |(e, s), (j, times)| {
                let (ce, cs) = count.get(j).copied().unwrap_or_default();
                (e.saturating_add(ce.saturating_mul(times)), s.saturating_add(cs.saturating_mul(times)))
            });
            if let (Some(c), Some(st)) = (count.get_mut(i), state.get_mut(i)) {
                *c = total;
                *st = State::Done;
            }
            continue;
        }
        match state.get(i) {
            Some(State::New) => {}
            Some(State::Open) => {
                let what = match elements.get(i).and_then(|e| e.attribute("id")) {
                    Some(id) => format!("#{}", id.chars().take(80).collect::<String>()),
                    None => "a marker".to_string(),
                };
                return Err(PageError::CopiesItself(what));
            }
            _ => continue,
        }
        if let Some(st) = state.get_mut(i) {
            *st = State::Open;
        }
        stack.push((i, true));
        stack.extend(edges(i).into_iter().rev().map(|(j, _)| (j, false)));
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
