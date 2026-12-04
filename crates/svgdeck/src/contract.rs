//! The page contract: what a page must be before it is drawn, and the page made ready for the
//! SVG parser (its text set aside and a marker left in its place, so text keeps its place in
//! the drawing order and its transform).

use crate::text::{self, TextItem};
use crate::{MAX_PAGE_BYTES, PageError};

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
}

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
    for node in root.descendants().filter(roxmltree::Node::is_element) {
        let name = node.tag_name().name();
        if FORBIDDEN.contains(&name) {
            return Err(PageError::Forbidden(name.to_string()));
        }
        if name == "image" {
            check_image(node)?;
        }
    }
    let (svg, texts) = set_text_aside(svg, &doc);
    Ok(Checked { svg, texts })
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
/// the texts read out in marker order.
fn set_text_aside(svg: &str, doc: &roxmltree::Document<'_>) -> (String, Vec<TextItem>) {
    let mut out = String::with_capacity(svg.len());
    let mut texts = Vec::new();
    let mut at = 0;
    let outermost = doc
        .root_element()
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "text" && !n.ancestors().skip(1).any(|a| a.tag_name().name() == "text"));
    for node in outermost {
        let range = node.range();
        let (Some(before), true) = (svg.get(at..range.start), range.start >= at) else { continue };
        out.push_str(before);
        if let Some(item) = text::read(node, doc) {
            out.push_str(&marker(texts.len(), node));
            texts.push(item);
        }
        at = range.end;
    }
    out.push_str(svg.get(at..).unwrap_or_default());
    (out, texts)
}

/// A path the parser keeps (it is painted, faintly) whose transform is the text's own.
fn marker(index: usize, node: roxmltree::Node<'_, '_>) -> String {
    let mut m = format!(r##"<path id="{TEXT_MARK}{index}" d="M0 0L1 0L1 1Z" fill="#000000" fill-opacity="0.01""##);
    for name in ["transform", "display", "visibility"] {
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
