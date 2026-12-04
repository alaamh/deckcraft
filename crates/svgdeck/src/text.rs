//! `<text>` to text boxes (SVG 1.1 section 10; ECMA-376 Part 1, 21.1.2).
//!
//! The text is read from the page itself, with its inherited presentation attributes (and
//! `style` declarations, which win over them), and its place in the drawing comes back from the
//! marker left for it. The box does not wrap and fits its text; its edge is set from the text's
//! anchor so the anchor point stays put whatever the box's measured width.

use deckcraft_model::text::{Align, Anchor as BoxAnchor, AutoFit, BodyProps, ParaProps, Run, RunKind, RunProps, Spacing, Strike};
use deckcraft_model::{ColorRef, ColorTransform, Fill, Geom, Line, Presentation, Rgba, Shape, ShapeKind, TextBody, Xfrm};
use kurbo::Affine;

/// Where the first baseline sits below the top of a box with no insets, as a share of the font
/// size: the ascent of the common sans-serif faces.
const ASCENT: f64 = 0.85;
/// Height of one line, as a share of the font size, before the box is measured.
const LINE: f64 = 1.2;
/// Characters one text may hold.
const MAX_CHARS: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Anchor {
    Start,
    Middle,
    End,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Span {
    pub text: String,
    pub family: String,
    /// SVG pixels.
    pub size: f64,
    pub bold: bool,
    pub italic: bool,
    /// Colour and its opacity; `None` is not painted.
    pub fill: Option<(Rgba, f64)>,
    pub underline: bool,
    pub strike: bool,
    /// SVG pixels.
    pub letter_spacing: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TextLine {
    pub spans: Vec<Span>,
    /// Distance from the previous line's baseline, SVG pixels (0 on the first line).
    pub advance: f64,
    /// The line's own anchor `x`, when its `<tspan>` sets one.
    pub x: Option<f64>,
    /// Whether its `<tspan>` places it at a `y` of its own rather than below the last line.
    pub placed: bool,
}

/// One `<text>`, set aside from the page.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextItem {
    /// The first baseline's anchor point, in the text's own coordinates.
    pub x: f64,
    pub y: f64,
    pub anchor: Anchor,
    pub lines: Vec<TextLine>,
    /// The element's own `opacity`.
    pub opacity: f64,
    pub rtl: bool,
}

type Node<'a, 'i> = roxmltree::Node<'a, 'i>;

/// A property of `node`: its `style` declaration, else its attribute.
pub(crate) fn own<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    if let Some(style) = node.attribute("style") {
        for decl in style.split(';') {
            if let Some((k, v)) = decl.split_once(':')
                && k.trim() == name
            {
                return Some(v.trim().trim_end_matches("!important").trim());
            }
        }
    }
    node.attribute(name).map(str::trim)
}

/// An inherited property: from `node` or the nearest ancestor that sets it.
fn inherited<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.ancestors().filter(Node::is_element).find_map(|n| own(n, name).filter(|v| *v != "inherit"))
}

fn number(v: &str) -> Option<f64> {
    let v = v.trim();
    let end = v.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))).unwrap_or(v.len());
    let (num, unit) = v.split_at(end);
    let n: f64 = num.parse().ok()?;
    let k = match unit.trim() {
        "" | "px" => 1.0,
        "pt" => 4.0 / 3.0,
        "pc" => 16.0,
        "mm" => 96.0 / 25.4,
        "cm" => 96.0 / 2.54,
        "in" => 96.0,
        _ => return None,
    };
    Some(n * k).filter(|n| n.is_finite())
}

/// The first number of a list attribute (`x="10 20 30"`).
fn first_number(v: &str) -> Option<f64> {
    v.split([' ', ',']).find(|s| !s.is_empty()).and_then(number)
}

/// `font-size` in pixels, relative units against the parent's size.
fn font_size(node: Node<'_, '_>) -> f64 {
    let parent = || node.parent_element().map_or(16.0, font_size);
    let Some(v) = own(node, "font-size") else { return parent() };
    if let Some(p) = v.strip_suffix('%') {
        return p.trim().parse::<f64>().map_or_else(|_| parent(), |p| parent() * p / 100.0);
    }
    if let Some(e) = v.strip_suffix("em") {
        return e.trim().parse::<f64>().map_or_else(|_| parent(), |e| parent() * e);
    }
    number(v).filter(|n| *n > 0.0).map_or_else(parent, |n| n.min(4000.0))
}

fn family(node: Node<'_, '_>) -> String {
    let v = inherited(node, "font-family").unwrap_or("Arial");
    let first = v.split(',').map(|f| f.trim().trim_matches(['"', '\''])).find(|f| !f.is_empty()).unwrap_or("Arial");
    match first.to_ascii_lowercase().as_str() {
        "sans-serif" | "system-ui" | "ui-sans-serif" => "Arial".into(),
        "serif" | "ui-serif" => "Times New Roman".into(),
        "monospace" | "ui-monospace" => "Courier New".into(),
        _ => first.chars().take(64).collect(),
    }
}

fn bold(node: Node<'_, '_>) -> bool {
    match inherited(node, "font-weight") {
        Some("bold" | "bolder") => true,
        Some(w) => w.parse::<u32>().is_ok_and(|w| w >= 600),
        None => false,
    }
}

fn opacity(v: Option<&str>) -> f64 {
    v.and_then(|v| match v.strip_suffix('%') {
        Some(p) => p.trim().parse::<f64>().ok().map(|p| p / 100.0),
        None => v.parse().ok(),
    })
    .filter(|v: &f64| v.is_finite())
    .map_or(1.0, |v| v.clamp(0.0, 1.0))
}

/// The colour of a paint: a colour, `currentColor`, or a gradient's first stop.
fn paint(node: Node<'_, '_>, doc: &roxmltree::Document<'_>) -> Option<(Rgba, f64)> {
    let v = inherited(node, "fill").unwrap_or("black");
    let alpha = opacity(inherited(node, "fill-opacity"));
    let v = if v.eq_ignore_ascii_case("currentcolor") { inherited(node, "color").unwrap_or("black") } else { v };
    if v == "none" {
        return None;
    }
    if let Some(id) = v.strip_prefix("url(").and_then(|r| r.split(')').next()).map(|r| r.trim().trim_matches(['"', '\'']).trim_start_matches('#')) {
        let stop = doc.descendants().find(|n| n.attribute("id") == Some(id))?.children().find(|c| c.tag_name().name() == "stop")?;
        let c = craft_svg::color::parse_color_alpha(own(stop, "stop-color").unwrap_or("black")).ok()?;
        return Some((Rgba::rgb(c.0.r, c.0.g, c.0.b), alpha * f64::from(c.1) * opacity(own(stop, "stop-opacity"))));
    }
    let (c, a) = craft_svg::color::parse_color_alpha(v).ok()?;
    Some((Rgba::rgb(c.r, c.g, c.b), alpha * f64::from(a)))
}

fn span(node: Node<'_, '_>, doc: &roxmltree::Document<'_>, text: String) -> Span {
    let deco = inherited(node, "text-decoration").unwrap_or_default();
    Span {
        text,
        family: family(node),
        size: font_size(node),
        bold: bold(node),
        italic: matches!(inherited(node, "font-style"), Some("italic" | "oblique")),
        fill: paint(node, doc),
        underline: deco.contains("underline"),
        strike: deco.contains("line-through"),
        letter_spacing: inherited(node, "letter-spacing").and_then(number).unwrap_or(0.0),
    }
}

/// Collapse white space as `xml:space="default"` does.
fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c == '\n' || c == '\r' {
            continue;
        }
        if c == ' ' || c == '\t' {
            space = true;
            continue;
        }
        if space {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    if space {
        out.push(' ');
    }
    out
}

struct Reader<'d, 'i> {
    doc: &'d roxmltree::Document<'i>,
    lines: Vec<TextLine>,
    last_y: Option<f64>,
    /// The baseline of the first text, once there is some.
    first_y: Option<f64>,
    chars: usize,
}

impl<'i> Reader<'_, 'i> {
    /// Does this `<tspan>` start a new line, and how far below the last one?
    fn new_line(&mut self, node: Node<'_, 'i>) -> Option<TextLine> {
        let dy = node.attribute("dy").and_then(first_number).unwrap_or(0.0);
        let y = node.attribute("y").and_then(first_number).map(|y| y + dy);
        let x = node.attribute("x").and_then(first_number);
        let last = self.last_y.unwrap_or(0.0);
        let now = y.unwrap_or(last + dy);
        self.last_y = Some(now);
        let started = self.lines.last().is_some_and(|l| !l.spans.is_empty());
        (started && (x.is_some() || y.is_some() || dy.abs() > 0.01)).then_some(TextLine {
            spans: vec![],
            advance: now - last,
            x,
            placed: y.is_some(),
        })
    }

    fn walk(&mut self, node: Node<'_, 'i>) {
        for child in node.children() {
            if child.is_text() {
                let t = collapse(child.text().unwrap_or_default());
                self.push(node, t);
            } else if child.is_element() && matches!(child.tag_name().name(), "tspan" | "a" | "textPath") {
                if own(child, "display") == Some("none") {
                    continue;
                }
                if let Some(line) = self.new_line(child) {
                    self.lines.push(line);
                } else if child.attribute("dx").and_then(first_number).is_some_and(|dx| dx > 0.2 * font_size(child)) {
                    // A gap the span opens before itself, as a space that does not collapse.
                    self.push(child, "\u{a0}".to_string());
                }
                self.walk(child);
            }
        }
    }

    fn push(&mut self, node: Node<'_, 'i>, text: String) {
        // One space between words, however the spans split them.
        let after_space = self.lines.last().and_then(|l| l.spans.last()).is_none_or(|s| s.text.ends_with(' '));
        let text = if after_space { text.trim_start_matches(' ').to_string() } else { text };
        if text.is_empty() || self.chars >= MAX_CHARS {
            return;
        }
        self.chars += text.chars().count();
        if self.first_y.is_none() {
            self.first_y = self.last_y;
        }
        let s = span(node, self.doc, text);
        if let Some(line) = self.lines.last_mut() {
            line.spans.push(s);
        }
    }
}

/// Trim the white space at the ends of each line, and drop empty spans and lines.
fn tidy(lines: &mut Vec<TextLine>) {
    for line in lines.iter_mut() {
        if let Some(first) = line.spans.first_mut() {
            first.text = first.text.trim_start_matches(' ').to_string();
        }
        if let Some(last) = line.spans.last_mut() {
            last.text = last.text.trim_end_matches(' ').to_string();
        }
        line.spans.retain(|s| !s.text.is_empty());
    }
    let mut carried = 0.0;
    lines.retain_mut(|l| {
        if l.spans.is_empty() {
            carried += l.advance;
            return false;
        }
        l.advance += carried;
        carried = 0.0;
        true
    });
    if let Some(first) = lines.first_mut() {
        first.advance = 0.0;
    }
}

/// Read one `<text>`; `None` when it shows nothing.
pub(crate) fn read(node: Node<'_, '_>, doc: &roxmltree::Document<'_>) -> Option<TextItem> {
    if own(node, "display") == Some("none") {
        return None;
    }
    // A `<tspan>` before any text of its own places the first line itself.
    let lead = node.children().find(|c| c.is_element() || c.text().is_some_and(|t| !t.trim().is_empty())).filter(|c| c.tag_name().name() == "tspan");
    let pick = |name: &str| lead.and_then(|s| s.attribute(name)).or_else(|| node.attribute(name)).and_then(first_number);
    let x = pick("x").unwrap_or(0.0) + node.attribute("dx").and_then(first_number).unwrap_or(0.0);
    let y = pick("y").unwrap_or(0.0) + node.attribute("dy").and_then(first_number).unwrap_or(0.0);
    let anchor = match inherited(node, "text-anchor") {
        Some("middle") => Anchor::Middle,
        Some("end") => Anchor::End,
        _ => Anchor::Start,
    };
    let mut r = Reader { doc, lines: vec![TextLine::default()], last_y: Some(y), first_y: None, chars: 0 };
    r.walk(node);
    let y = r.first_y.unwrap_or(y);
    let mut lines = r.lines;
    tidy(&mut lines);
    if lines.is_empty() || lines.iter().all(|l| l.spans.iter().all(|s| s.fill.is_none())) {
        return None;
    }
    let text: String = lines.iter().flat_map(|l| l.spans.iter().map(|s| s.text.as_str())).collect();
    let rtl = inherited(node, "direction") == Some("rtl") || deckcraft_model::first_strong_is_rtl(&text);
    Some(TextItem { x, y, anchor, lines, opacity: opacity(own(node, "opacity")), rtl })
}

fn run_props(s: &Span, scale: f64, alpha: f64) -> RunProps {
    let fill = s.fill.map(|(c, a)| {
        let a = (a * alpha).clamp(0.0, 1.0);
        let color = ColorRef::rgb(c);
        Fill::solid(if a < 0.999 { color.with(ColorTransform::Alpha((a * 100_000.0).round() as i32)) } else { color })
    });
    RunProps {
        font: Some(s.family.clone()),
        font_ea: Some(s.family.clone()),
        font_cs: Some(s.family.clone()),
        size: Some(round2(s.size * scale)),
        bold: Some(s.bold),
        italic: Some(s.italic),
        underline: s.underline.then(|| "sng".to_string()),
        strike: s.strike.then_some(Strike::Single),
        spacing: (s.letter_spacing.abs() > 0.001).then(|| round2(s.letter_spacing * scale)),
        fill: Some(fill.unwrap_or(Fill::None)),
        ..Default::default()
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// The text boxes for an item drawn with `ts` (page to points), its opacity `alpha` from the
/// groups around it. Lines stay in one box while they share the anchor `x` and the spacing of
/// the box's second line; a line placed elsewhere (its own `x` or `y`) starts a box of its own.
pub(crate) fn shapes(item: &TextItem, ts: Affine, alpha: f64) -> Vec<Shape> {
    let mut out = Vec::new();
    let mut start = 0;
    let (mut x, mut y) = (item.x, item.y);
    let (mut box_x, mut box_y) = (x, y);
    for (i, line) in item.lines.iter().enumerate() {
        y += line.advance;
        x = line.x.unwrap_or(x);
        if i > start && ((x - box_x).abs() > 0.5 || line.placed) {
            out.push(text_box(item, item.lines.get(start..i).unwrap_or_default(), (box_x, box_y), ts, alpha));
            (start, box_x, box_y) = (i, x, y);
        }
    }
    out.push(text_box(item, item.lines.get(start..).unwrap_or_default(), (box_x, box_y), ts, alpha));
    out
}

/// The lines of one box as paragraphs: a line spaced differently from the lines before it
/// starts a paragraph, the extra space before it.
fn paragraphs(lines: &[TextLine]) -> Vec<&[TextLine]> {
    let mut out = Vec::new();
    let mut start = 0;
    for i in 2..lines.len() {
        let gap = lines.get(start + 1).map(|l| l.advance);
        let here = lines.get(i).map(|l| l.advance);
        if i > start + 1
            && let (Some(g), Some(h)) = (gap, here)
            && (h - g).abs() > 0.5
        {
            out.push(lines.get(start..i).unwrap_or_default());
            start = i;
        }
    }
    out.push(lines.get(start..).unwrap_or_default());
    out
}

fn paragraph(item: &TextItem, lines: &[TextLine], scale: f64, alpha: f64) -> deckcraft_model::text::Paragraph {
    let mut p = deckcraft_model::text::Paragraph { props: ParaProps { align: Some(align(item.anchor)), ..Default::default() }, ..Default::default() };
    for (i, line) in lines.iter().enumerate() {
        if i > 0
            && let Some(s) = line.spans.first()
        {
            p.runs.push(Run { text: String::new(), props: run_props(s, scale, alpha), kind: RunKind::Break });
        }
        for s in &line.spans {
            p.runs.push(Run::with(s.text.clone(), run_props(s, scale, alpha)));
        }
    }
    if item.rtl {
        p.props.rtl = Some(true);
    }
    bullet(&mut p, lines.first().and_then(|l| l.spans.first()).map_or(16.0, |s| s.size) * scale);
    p
}

/// A paragraph that starts with a bullet character and a space gets a real bullet, hung in
/// the margin where the character was.
fn bullet(p: &mut deckcraft_model::text::Paragraph, size: f64) {
    let Some(first) = p.runs.first_mut() else { return };
    let Some(rest) = first.text.strip_prefix('\u{2022}').filter(|r| r.starts_with([' ', '\u{a0}'])) else { return };
    first.text = rest.trim_start_matches([' ', '\u{a0}']).to_string();
    let hang = round2(0.85 * size);
    p.props.bullet = Some(deckcraft_model::text::Bullet::Char { char: "\u{2022}".into() });
    p.props.margin_left = Some(hang);
    p.props.indent = Some(-hang);
}

fn text_box(item: &TextItem, lines: &[TextLine], (x, y): (f64, f64), ts: Affine, alpha: f64) -> Shape {
    let [a, b, c, d, _, _] = ts.as_coeffs();
    let scale = (a * d - b * c).abs().sqrt();
    let rot = b.atan2(a).to_degrees();
    let first = lines.first().and_then(|l| l.spans.first()).map_or(16.0, |s| s.size);
    let alpha = alpha * item.opacity;
    let mut out = Vec::new();
    for (k, para) in paragraphs(lines).into_iter().enumerate() {
        let mut p = paragraph(item, para, scale, alpha);
        // Exact spacing between this paragraph's lines; the first line's distance from the last
        // paragraph is that spacing plus the space before.
        let gap = para.get(1).or(para.first()).map(|l| l.advance).filter(|g| *g > 0.0);
        if let Some(gap) = gap.filter(|_| para.len() > 1 || k > 0) {
            p.props.line_spacing = Some(Spacing::Pts(round2(gap * scale)));
        }
        if k > 0
            && let (Some(gap), Some(lead)) = (gap, para.first())
        {
            let before = lead.advance - gap;
            if before.abs() > 0.01 {
                p.props.space_before = Some(Spacing::Pts(round2(before * scale)));
            }
        }
        out.push(p);
    }
    let height: f64 = lines.iter().skip(1).map(|l| l.advance).sum();
    // The box in the text's own space, then its centre on the slide: a turned box turns about
    // its centre.
    let h = height + first * LINE;
    let w = estimate_width(lines);
    let left = match item.anchor {
        Anchor::Start => x,
        Anchor::Middle => x - w / 2.0,
        Anchor::End => x - w,
    };
    let centre = ts * kurbo::Point::new(left + w / 2.0, y - ASCENT * first + h / 2.0);
    let (w, h) = (w * scale, (h * scale).max(1.0));
    let body = BodyProps {
        inset_l: Some(0.0),
        inset_t: Some(0.0),
        inset_r: Some(0.0),
        inset_b: Some(0.0),
        anchor: Some(BoxAnchor::Top),
        anchor_ctr: Some(false),
        wrap: Some(false),
        autofit: Some(AutoFit::Shape),
        ..Default::default()
    };
    let rot = if rot < -0.01 {
        rot + 360.0
    } else if rot > 0.01 {
        rot
    } else {
        0.0
    };
    Shape {
        xfrm: Some(Xfrm { x: centre.x - w / 2.0, y: centre.y - h / 2.0, w, h, rot, ..Default::default() }),
        kind: ShapeKind::Shape,
        geom: Geom::preset("rect"),
        fill: Some(Fill::None),
        line: Some(Line::none()),
        text: Some(TextBody { body, paragraphs: out, ..Default::default() }),
        text_box: true,
        ..Default::default()
    }
}

fn align(anchor: Anchor) -> Align {
    match anchor {
        Anchor::Start => Align::Left,
        Anchor::Middle => Align::Center,
        Anchor::End => Align::Right,
    }
}

/// A first width from the character count, in SVG pixels; [`fit_boxes`] measures it.
fn estimate_width(lines: &[TextLine]) -> f64 {
    lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.text.chars().count() as f64 * s.size * if s.bold { 0.6 } else { 0.55 }).sum::<f64>())
        .fold(1.0, f64::max)
}

/// Measure every text box with DeckCraft's own text layout and set its width and height,
/// keeping the anchor point of its first line where the page put it.
pub(crate) fn fit_boxes(p: &mut Presentation) {
    let mut sizes: Vec<Vec<(f64, f64)>> = Vec::with_capacity(p.slides.len());
    for slide in &p.slides {
        let mut out = Vec::new();
        if let Some(ctx) = deckcraft_model::resolve::Ctx::for_slide(p, slide) {
            measure_all(&ctx, &slide.shapes, &mut out);
        }
        sizes.push(out);
    }
    for (slide, sizes) in p.slides.iter_mut().zip(sizes) {
        refit_all(&mut std::sync::Arc::make_mut(slide).shapes, &mut sizes.into_iter());
    }
}

fn measure_all(ctx: &deckcraft_model::resolve::Ctx<'_>, shapes: &[Shape], out: &mut Vec<(f64, f64)>) {
    for sh in shapes {
        out.push(measure(ctx, sh));
        if let ShapeKind::Group { children, .. } = &sh.kind {
            measure_all(ctx, children, out);
        }
    }
}

fn refit_all(shapes: &mut [Shape], sizes: &mut impl Iterator<Item = (f64, f64)>) {
    for sh in shapes {
        if let Some((w, h)) = sizes.next().filter(|(w, _)| *w > 0.0) {
            refit(sh, w, h);
        }
        if let ShapeKind::Group { children, .. } = &mut sh.kind {
            refit_all(children, sizes);
        }
    }
}

fn measure(ctx: &deckcraft_model::resolve::Ctx<'_>, sh: &Shape) -> (f64, f64) {
    let (Some(body), Some(x), true) = (sh.text.as_ref(), sh.xfrm, sh.text_box) else { return (0.0, 0.0) };
    let rect = deckcraft_geom::Rect::new(0.0, 0.0, x.w, x.h);
    let fields = deckcraft_text::NoFields;
    let w = deckcraft_text::fit_width(ctx, sh, body, rect, &fields) - 1.0;
    let h = deckcraft_text::fit_height(ctx, sh, body, deckcraft_geom::Rect::new(0.0, 0.0, w.max(1.0), x.h), &fields);
    (w, h)
}

fn refit(sh: &mut Shape, w: f64, h: f64) {
    let align = sh.text.as_ref().and_then(|t| t.paragraphs.first()).and_then(|p| p.props.align);
    let Some(x) = sh.xfrm.as_mut() else { return };
    let dx = match align {
        Some(Align::Center) => (x.w - w) / 2.0,
        Some(Align::Right) => x.w - w,
        _ => 0.0,
    };
    // Turned boxes turn about their centre: move along the box's own axis.
    let (s, c) = x.rot.to_radians().sin_cos();
    let (cx0, cy0) = (x.x + x.w / 2.0, x.y + x.h / 2.0);
    let (ox, oy) = (dx + w / 2.0 - x.w / 2.0, h / 2.0 - x.h / 2.0);
    let (cx, cy) = (cx0 + ox * c - oy * s, cy0 + ox * s + oy * c);
    x.w = w;
    x.h = h;
    x.x = cx - w / 2.0;
    x.y = cy - h / 2.0;
}
