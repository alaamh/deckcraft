//! The page contract: what a page must be before it is drawn, and the page made ready for the
//! SVG parser (its text set aside and a marker left in its place, so text keeps its place in
//! the drawing order and its transform).

use std::collections::HashMap;

use deckcraft_model::style::LineEnd;

use crate::text::{self, TextItem};
use crate::{
    MAX_ELEMENTS, MAX_MARKER_RULES, MAX_MARKER_VALUES, MAX_PAGE_BYTES, MAX_SELECTOR_STEPS, MAX_SHAPES, MAX_STYLE_COPIES, MAX_STYLE_DECLARATIONS,
    MAX_STYLE_RULES, MAX_STYLE_TEXT_WORK, MAX_STYLE_WORK, PageError, StyleCost,
};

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
    let options = roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: 4_000_000, ..Default::default() };
    let doc = match roxmltree::Document::parse_with_options(svg, options) {
        Ok(doc) => doc,
        // Not XML: the SVG check names what is wrong first, as before.
        Err(e) => {
            craft_svg::tree::text(svg.as_bytes(), &limits()).map_err(|e| PageError::NotSvg(e.to_string()))?;
            return Err(PageError::NotSvg(e.to_string()));
        }
    };
    style_bound(&doc)?;
    craft_svg::tree::text(svg.as_bytes(), &limits()).map_err(|e| PageError::NotSvg(e.to_string()))?;
    Ok(doc)
}

/// Refuse a page whose style would cost more to parse and apply than its bounds, before the SVG
/// check parses and matches it. In this order, each check bounding the cost of the next:
///
/// - Rules, counted from above: each `{` and each `,` of a `<style>` text (a selector list is
///   one rule a selector). More than [`MAX_STYLE_RULES`], or more than [`MAX_STYLE_WORK`] divided
///   by the elements, is refused (review RV1331-7: 200,000 rules over 19,000 elements took more
///   than 180 s).
/// - Text: the style parser finds each declaration's line from the start of its text, so each
///   `<style>` text's and `style` attribute's places that can find one times its length are
///   summed ([`MAX_STYLE_TEXT_WORK`], [`TextCost`]; one rule or one attribute of 450,000
///   declarations took more than 180 s). A long text of few declarations (an embedded font) is
///   cheap and passes.
/// - Declarations the parser copies ([`MAX_STYLE_DECLARATIONS`], [`TextCost`]): a rule's
///   declarations for each selector of its list.
/// - Selectors: the sheets are parsed with the parser the SVG parser uses and every selector is
///   matched against every element as it matches them, each step counted
///   ([`MAX_SELECTOR_STEPS`]): a compound checks each of its parts and each descendant step
///   tries every ancestor, backtracking (one compound of 1.9 million parts over 19,000
///   elements, or nine descendant steps over 250 nested groups, took more than 180 s). Past the
///   bound every step fails, so the matching ends at once.
/// - Then the declarations copied to the elements matched ([`MAX_STYLE_COPIES`]).
fn style_bound(doc: &roxmltree::Document<'_>) -> Result<(), PageError> {
    let mut rules = 0u64;
    let mut cost = TextCost::default();
    let mut elements = 0usize;
    let mut sheets = Vec::new();
    for node in doc.descendants().filter(roxmltree::Node::is_element) {
        elements += 1;
        if let Some(style) = node.attribute("style") {
            cost.add(style);
        }
        if node.tag_name().name() == "style" {
            for text in node.children().filter(roxmltree::Node::is_text).filter_map(|t| t.text()) {
                rules = rules.saturating_add(text.bytes().filter(|b| matches!(b, b'{' | b',')).count() as u64);
                cost.add(text);
                sheets.push(text);
            }
        }
    }
    let most = MAX_STYLE_RULES.min(MAX_STYLE_WORK / elements.max(1));
    if rules > most as u64 {
        return Err(PageError::TooManyStyleRules(most));
    }
    if cost.work > MAX_STYLE_TEXT_WORK {
        return Err(PageError::StyleTooCostly(StyleCost::Text));
    }
    if cost.declarations > MAX_STYLE_DECLARATIONS {
        return Err(PageError::StyleTooCostly(StyleCost::Copies));
    }
    if sheets.is_empty() {
        return Ok(());
    }
    // Each text as its own sheet: every rule the SVG parser reads (the first text of a sheet
    // whose `type` is absent or `text/css`), and more.
    let mut sheet = simplecss::StyleSheet::new();
    for text in sheets {
        sheet.parse_more(text);
    }
    let steps = std::cell::Cell::new(0u64);
    let mut copies = 0u64;
    for rule in &sheet.rules {
        let declarations = rule.declarations.len() as u64;
        for node in doc.descendants().filter(roxmltree::Node::is_element) {
            if rule.selector.matches(&Counted { node, steps: &steps }) {
                copies = copies.saturating_add(declarations);
            }
        }
        if steps.get() > MAX_SELECTOR_STEPS {
            return Err(PageError::StyleTooCostly(StyleCost::Selectors));
        }
    }
    if copies > MAX_STYLE_COPIES {
        return Err(PageError::StyleTooCostly(StyleCost::Copies));
    }
    Ok(())
}

/// What the style parser's own work on a page's style texts costs, counted from above in one scan
/// of each text (the parser reads each `<style>` text and each `style` attribute on its own).
///
/// - `work`: the places that can find a line from the start of the text (an identifier, a byte
///   or a value not found, a value left empty), times the text's length. A declaration has at
///   most two (the term after its value, an empty value) and needs a `:`; a `#` may add one, an
///   `@` one, a number whose unit is not found one ([`unit_may_fail`]: one declaration may hold
///   any number of them), and a rule set or a failed declaration three, each set opened by a `{`
///   or ended by the text.
/// - `declarations`: the declarations copied, a rule set's for each selector of its list. Each
///   declaration needs its own `:`, a set's declarations come after the `{` that ends its
///   selectors, and each selector past the first needs a `,` before that `{`. Whatever the
///   parser takes for strings, comments or blocks, each (comma, colon) pair of one set has a `{`
///   between them and no pair is counted for two sets, so the colons plus the (comma, colon)
///   pairs with a `{` between them bound it, grammar aside.
#[derive(Debug, Default)]
struct TextCost {
    work: u64,
    declarations: u64,
}

impl TextCost {
    fn add(&mut self, text: &str) {
        let mut places = 3u64;
        let mut commas = 0u64;
        // The commas before the last `{` seen.
        let mut before_open = 0u64;
        let mut declarations = 0u64;
        let bytes = text.as_bytes();
        for (at, &b) in bytes.iter().enumerate() {
            if unit_may_fail(bytes, at) {
                places = places.saturating_add(1);
            }
            match b {
                b',' => commas += 1,
                b'{' => {
                    before_open = commas;
                    places = places.saturating_add(3);
                }
                b':' => {
                    declarations = declarations.saturating_add(1).saturating_add(before_open);
                    places = places.saturating_add(2);
                }
                b'#' | b'@' => places = places.saturating_add(1),
                _ => {}
            }
        }
        self.work = self.work.saturating_add(places.saturating_mul(text.len() as u64));
        self.declarations = self.declarations.saturating_add(declarations);
    }
}

/// Whether a number term of a value may end at `at` and its unit not be found (review RV1341-1):
/// simplecss reads a number (`0-9 . + -` then digits, a `.` and digits) and then asks for a unit
/// identifier, and when none follows it finds the line of that place from the start of the text
/// and drops it. A term ends where its digits stop, so the byte after it is not a digit; the unit
/// is found when a `%`, a name start (an ASCII letter, `_` or `\`) or a `-` and a name start
/// follow. Every other ending is counted: from above, as a byte that is not ASCII or a `.` before
/// digits counts though the parser may read on.
fn unit_may_fail(bytes: &[u8], at: usize) -> bool {
    let name_start = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'\\'));
    if !matches!(bytes[at], b'0'..=b'9' | b'.' | b'+' | b'-') {
        return false;
    }
    match bytes.get(at + 1) {
        Some(b'0'..=b'9' | b'%') => false,
        Some(b'-') => !name_start(bytes.get(at + 2)),
        next => !name_start(next),
    }
}

/// A page element as `simplecss` matches selectors against it, as the SVG parser does, each
/// step counted in `steps` (an attribute check by the bytes it reads); past
/// [`MAX_SELECTOR_STEPS`] every step fails.
struct Counted<'s, 'a, 'i> {
    node: Node<'a, 'i>,
    steps: &'s std::cell::Cell<u64>,
}

impl Counted<'_, '_, '_> {
    /// Count `n` steps; whether the bound still holds.
    fn step(&self, n: u64) -> bool {
        let steps = self.steps.get().saturating_add(n);
        self.steps.set(steps);
        steps <= MAX_SELECTOR_STEPS
    }
}

impl simplecss::Element for Counted<'_, '_, '_> {
    fn parent_element(&self) -> Option<Self> {
        let parent = self.node.parent_element().filter(|_| self.step(1))?;
        Some(Counted { node: parent, steps: self.steps })
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        let sibling = self.node.prev_sibling_element().filter(|_| self.step(1))?;
        Some(Counted { node: sibling, steps: self.steps })
    }
    fn has_local_name(&self, name: &str) -> bool {
        self.step(1) && self.node.tag_name().name() == name
    }
    fn attribute_matches(&self, local_name: &str, operator: simplecss::AttributeOperator) -> bool {
        let value = self.node.attribute(local_name);
        self.step(1 + value.map_or(0, |v| v.len() as u64 / 16)) && value.is_some_and(|v| operator.matches(v))
    }
    fn pseudo_class_matches(&self, class: simplecss::PseudoClass) -> bool {
        self.step(1) && matches!(class, simplecss::PseudoClass::FirstChild) && self.node.prev_sibling_element().is_none()
    }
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

/// The markers each of start, middle and end may take on an element: its id nodes (one for each
/// marker id), sorted and without repeats.
type Given = [Vec<usize>; 3];

/// The style sheet rules that set a marker property, read from the page's `<style>` elements as
/// the parser reads them (one `simplecss` sheet, `type` absent or `text/css`).
/// More than [`MAX_MARKER_RULES`] are refused: each is matched against every element.
fn marker_rules<'a>(elements: &[Node<'a, '_>]) -> Result<Vec<simplecss::Rule<'a>>, PageError> {
    let mut sheet = simplecss::StyleSheet::new();
    for node in elements.iter().filter(|n| n.tag_name().name() == "style") {
        if node.attribute("type").is_some_and(|t| t != "text/css") {
            continue;
        }
        if let Some(text) = node.text() {
            // Each marker rule names a marker property, so a sheet naming more than the bound is
            // refused before it is parsed (parsing a large sheet is itself slow).
            if text.as_bytes().windows(6).filter(|w| w.eq_ignore_ascii_case(b"marker")).count() > MAX_MARKER_RULES * 3 {
                return Err(PageError::TooManyMarkerRules(MAX_MARKER_RULES));
            }
            sheet.parse_more(text);
        }
    }
    let rules: Vec<_> = sheet.rules.into_iter().filter(|r| r.declarations.iter().any(|d| kind_of(d.name).is_some())).collect();
    if rules.len() > MAX_MARKER_RULES {
        return Err(PageError::TooManyMarkerRules(MAX_MARKER_RULES));
    }
    Ok(rules)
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

/// The markers an element may take: for each kind it sets itself (its attributes, the style sheet
/// rules it matches, its `style`), every marker it names there, not only the one the cascade
/// picks, so the count is never short; for each kind it does not set, what it inherits. An
/// element naming more than [`MAX_MARKER_VALUES`] markers for one kind is refused.
fn set_markers<'a>(
    node: Node<'a, '_>,
    rules: &[simplecss::Rule<'a>],
    resolve: &dyn Fn(&str) -> Option<usize>,
    given: &mut Given,
) -> Result<(), PageError> {
    let mut own: Given = Default::default();
    let mut set_here = [false; 3];
    let mut set = |name: &str, value: &str| {
        for &k in kind_of(name).unwrap_or_default() {
            if let (Some(v), Some(h)) = (own.get_mut(k), set_here.get_mut(k)) {
                *h = true;
                v.extend(resolve(value.trim()));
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
    for ((g, mut o), here) in given.iter_mut().zip(own).zip(set_here) {
        if here {
            o.sort_unstable();
            o.dedup();
            if o.len() > MAX_MARKER_VALUES {
                return Err(PageError::TooManyMarkerValues(MAX_MARKER_VALUES));
            }
            *g = o;
        }
    }
    Ok(())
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
    // Past the elements: three nodes for the markers any `<use>` gives start, middle and end (a
    // drawing a `<use>` copies may take them), then one node for each marker id, counted as the
    // largest marker with the id (the parser takes one of them).
    let from_uses = |k: usize| n + k;
    let first_id = n + 3;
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
    // The id node of each marker id, the markers with it, and the id itself.
    let mut id_node: HashMap<&str, usize> = HashMap::new();
    let mut id_markers: Vec<Vec<usize>> = Vec::new();
    let mut id_names: Vec<&str> = Vec::new();
    // The id node of each marker element.
    let mut node_of: HashMap<usize, usize> = HashMap::new();
    for &m in &markers {
        let Some(id) = elements.get(m).and_then(|e| e.attribute("id")) else { continue };
        let x = *id_node.entry(id).or_insert_with(|| {
            id_markers.push(Vec::new());
            id_names.push(id);
            first_id + id_markers.len() - 1
        });
        if let Some(list) = id_markers.get_mut(x - first_id) {
            list.push(m);
        }
        node_of.insert(m, x);
    }
    let total = first_id + id_markers.len();
    // What each element may draw, worked out in document order, so its parent is read first.
    let mut given: Vec<Given> = vec![Default::default(); n];
    let mut in_copy = vec![false; n];
    // The nearest marker holding each element.
    let mut inside: Vec<Option<usize>> = vec![None; n];
    // The id nodes any `<use>` gives start, middle and end.
    let mut use_marks: [Vec<usize>; 3] = Default::default();
    if !id_markers.is_empty() {
        let resolve = |value: &str| -> Option<usize> { id_node.get(svgtypes::FuncIRI::from_str(value).ok()?.0).copied() };
        let rules = marker_rules(elements)?;
        for node in elements {
            if let Some(c) = target(*node).and_then(|j| in_copy.get_mut(j)) {
                *c = true;
            }
        }
        for (i, node) in elements.iter().enumerate() {
            let parent = node.parent_element().and_then(|p| index.get(&p.id()).copied());
            let mut mine = parent.and_then(|p| given.get(p).cloned()).unwrap_or_default();
            set_markers(*node, &rules, &resolve, &mut mine)?;
            let cp = in_copy.get(i).copied().unwrap_or(false) || parent.and_then(|p| in_copy.get(p).copied()).unwrap_or(false);
            let holder = parent.and_then(|p| if markers.binary_search(&p).is_ok() { Some(p) } else { inside.get(p).copied().flatten() });
            if node.tag_name().name() == "use" {
                for (u, g) in use_marks.iter_mut().zip(&mine) {
                    u.extend_from_slice(g);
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
    }
    // The markers holding element `i`, nearest first: the parser does not draw a marker inside
    // itself.
    let holders = |i: usize| std::iter::successors(inside.get(i).copied().flatten(), |&h| inside.get(h).copied().flatten());
    // An edge to id node `x`, `times` times, from element `i`: to the node, or, where a marker
    // with the id holds `i`, to each other marker with the id.
    let to_id = |i: usize, x: usize, times: usize, out: &mut Vec<(usize, usize)>| {
        if holders(i).any(|h| node_of.get(&h) == Some(&x)) {
            let others = id_markers.get(x - first_id).into_iter().flatten().filter(|&&m| !holders(i).any(|h| h == m));
            out.extend(others.map(|&m| (m, times)));
        } else {
            out.push((x, times));
        }
    };
    // What each node copies or holds, and how many times.
    let edges = |i: usize| -> Vec<(usize, usize)> {
        if i >= first_id {
            return id_markers.get(i - first_id).map(|ms| ms.iter().map(|&m| (m, 1)).collect()).unwrap_or_default();
        }
        if i >= n {
            return use_marks.get(i - n).map(|u| u.iter().map(|&x| (x, 1)).collect()).unwrap_or_default();
        }
        let Some(&node) = elements.get(i) else { return Vec::new() };
        let mut out: Vec<(usize, usize)> = node.children().filter_map(|c| index.get(&c.id()).map(|&j| (j, 1))).collect();
        out.extend(target(node).map(|j| (j, 1)));
        let cp = in_copy.get(i).copied().unwrap_or(false);
        let g = given.get(i);
        let any = g.is_some_and(|g| g.iter().any(|k| !k.is_empty())) || (cp && use_marks.iter().any(|u| !u.is_empty()));
        if !any || !MARKABLE.contains(&node.tag_name().name()) {
            return out;
        }
        let mid = vertices(node);
        for (k, times) in [(0, 1), (1, mid), (2, 1)] {
            for &x in g.and_then(|g| g.get(k)).into_iter().flatten() {
                to_id(i, x, times, &mut out);
            }
            let Some(u) = use_marks.get(k).filter(|u| cp && !u.is_empty()) else { continue };
            if holders(i).any(|h| node_of.get(&h).is_some_and(|x| u.binary_search(x).is_ok())) {
                for &x in u {
                    to_id(i, x, times, &mut out);
                }
            } else {
                out.push((from_uses(k), times));
            }
        }
        out
    };
    let mut state = vec![State::New; total];
    // (elements, shapes) of each node with what it holds and copies.
    let mut count = vec![(0usize, 0usize); total];
    // (node, its edges already counted)
    let mut stack: Vec<(usize, bool)> = elements.first().map(|_| (0, false)).into_iter().collect();
    while let Some((i, after)) = stack.pop() {
        if after {
            // An element counts itself; a node standing for markers does not.
            let (base, own) = match elements.get(i) {
                Some(&node) => (1usize, usize::from(node.tag_name().name() == "text" || arrow_ends(node, refs).is_some())),
                None => (0, 0),
            };
            let counts = edges(i).into_iter().map(|(j, times)| {
                let (ce, cs) = count.get(j).copied().unwrap_or_default();
                (ce.saturating_mul(times), cs.saturating_mul(times))
            });
            // An id node is the largest of its markers; any other node adds up what it holds.
            let sum = if i >= first_id {
                counts.fold((0, 0), |a, c| (a.0.max(c.0), a.1.max(c.1)))
            } else {
                counts.fold((base, own), |a, c| (a.0.saturating_add(c.0), a.1.saturating_add(c.1)))
            };
            if let (Some(c), Some(st)) = (count.get_mut(i), state.get_mut(i)) {
                *c = sum;
                *st = State::Done;
            }
            continue;
        }
        match state.get(i) {
            Some(State::New) => {}
            Some(State::Open) => {
                let id = if i >= first_id { id_names.get(i - first_id).copied() } else { elements.get(i).and_then(|e| e.attribute("id")) };
                let what = match id {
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
