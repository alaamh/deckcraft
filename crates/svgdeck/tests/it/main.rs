//! Drawn pages compiled into a presentation: what each kind of drawing becomes, the page
//! contract, and the deck surviving a save to `.pptx` and back.

use deckcraft_model::style::GradientShape;
use deckcraft_model::text::{Align, RunKind, Spacing};
use deckcraft_model::{Background, Fill, Geom, Presentation, Shape, ShapeKind, TextBody};
use deckcraft_svgdeck::{Error, Page, PageError, compile};

fn page(body: &str) -> String {
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1280 720" font-family="Arial">{body}</svg>"#)
}

fn one(body: &str) -> Presentation {
    let svg = page(body);
    match compile(&[Page { svg: &svg, notes: None }]) {
        Ok(p) => p,
        Err(e) => panic!("compile: {e}"),
    }
}

fn shapes(p: &Presentation) -> &[Shape] {
    p.slides.first().map(|s| s.shapes.as_slice()).unwrap_or_default()
}

fn texts(p: &Presentation) -> Vec<&Shape> {
    let mut out = vec![];
    deckcraft_model::walk(shapes(p), &mut |s, _| {
        if s.text_box {
            out.push(s);
        }
    });
    out
}

fn refused(pages: &[&str]) -> Error {
    let owned: Vec<String> = pages.iter().map(|b| b.to_string()).collect();
    let list: Vec<Page<'_>> = owned.iter().map(|svg| Page { svg, notes: None }).collect();
    match compile(&list) {
        Ok(_) => panic!("compiled a page that breaks the contract"),
        Err(e) => e,
    }
}

#[test]
fn the_canvas_sets_the_slide_size_at_three_quarters_of_a_point_per_pixel() {
    let p = one(r##"<rect x="10" y="10" width="100" height="50" fill="#FF0000"/>"##);
    assert!((p.slide_size.width - 960.0).abs() < 0.01 && (p.slide_size.height - 540.0).abs() < 0.01);
    let x = shapes(&p).first().and_then(|s| s.xfrm).unwrap_or_default();
    assert!((x.x - 7.5).abs() < 0.01 && (x.w - 75.0).abs() < 0.01, "{x:?}");
}

#[test]
fn a_full_page_rectangle_drawn_first_becomes_the_background() {
    let p = one(r##"<rect width="1280" height="720" fill="#102030"/><rect x="10" y="10" width="20" height="20" fill="#FFFFFF"/>"##);
    let slide = p.slides.first().map(|s| (s.background.clone(), s.shapes.len()));
    assert!(matches!(slide, Some((Some(Background::Fill { fill: Fill::Solid { .. } }), 1))), "{slide:?}");
    // Drawn later, it stays a shape: it covers what is under it.
    let p =
        one(r##"<rect x="10" y="10" width="20" height="20" fill="#FFFFFF"/><rect width="1280" height="720" fill="#102030" fill-opacity="0.5"/>"##);
    assert_eq!(shapes(&p).len(), 2);
}

#[test]
fn rectangles_rounded_rectangles_and_circles_stay_presets_and_other_drawings_become_freeforms() {
    let p = one(r##"<rect x="0" y="0" width="100" height="50" fill="#111111"/>
        <rect x="200" y="0" width="300" height="200" rx="20" fill="#222222"/>
        <circle cx="700" cy="100" r="40" fill="#333333"/>
        <polygon points="900,10 950,90 850,90" fill="#444444"/>"##);
    let geoms: Vec<&Geom> = shapes(&p).iter().map(|s| &s.geom).collect();
    assert!(matches!(geoms.as_slice(), [Geom::Preset { .. }, Geom::Preset { .. }, Geom::Preset { .. }, Geom::Custom { .. }]), "{geoms:?}");
    let names: Vec<Option<&str>> = geoms.iter().map(|g| g.preset_name()).collect();
    assert_eq!(names, [Some("rect"), Some("roundRect"), Some("ellipse"), None]);
    // The corner is a small share of the short side, not none and not the most there is.
    let adj = match geoms.get(1) {
        Some(Geom::Preset { adj, .. }) => adj.first().copied().unwrap_or_default(),
        _ => 0.0,
    };
    assert!(adj > 0.0 && adj < 50_000.0, "{adj}");
}

#[test]
fn a_turned_rectangle_keeps_its_size_and_turns_its_frame() {
    let p = one(r##"<rect x="100" y="100" width="200" height="60" fill="#123456" transform="rotate(-10 200 130)"/>"##);
    let x = shapes(&p).first().and_then(|s| s.xfrm).unwrap_or_default();
    assert!((x.w - 150.0).abs() < 0.01 && (x.h - 45.0).abs() < 0.01, "{x:?}");
    assert!((x.rot - 350.0).abs() < 0.01, "{x:?}");
}

#[test]
fn text_becomes_a_text_box_whose_anchor_stays_where_the_page_put_it() {
    let p = one(r##"<text x="100" y="200" font-size="40" font-weight="bold" fill="#1F3864">Left</text>
        <text x="640" y="400" font-size="40" text-anchor="middle">Centred title</text>
        <text x="1200" y="600" font-size="40" text-anchor="end" font-style="italic">Right</text>"##);
    let boxes = texts(&p);
    assert_eq!(boxes.len(), 3);
    let frames: Vec<_> = boxes.iter().filter_map(|b| b.xfrm).collect();
    let (left, mid, right) = (frames[0], frames[1], frames[2]);
    assert!((left.x - 75.0).abs() < 1.0, "{left:?}");
    assert!((mid.x + mid.w / 2.0 - 480.0).abs() < 1.0, "{mid:?}");
    assert!((right.x + right.w - 900.0).abs() < 1.0, "{right:?}");
    // The first baseline is below the box's top and above its bottom.
    assert!(left.y < 150.0 && left.y + left.h > 150.0, "{left:?}");
    let aligns: Vec<Option<Align>> = boxes.iter().map(|b| b.text.as_ref().and_then(|t| t.paragraphs.first()).and_then(|p| p.props.align)).collect();
    assert_eq!(aligns, [Some(Align::Left), Some(Align::Center), Some(Align::Right)]);
    let run =
        boxes[0].text.as_ref().and_then(|t| t.paragraphs.first()).and_then(|p| p.runs.first()).map(|r| (r.text.clone(), r.props.size, r.props.bold));
    assert_eq!(run, Some(("Left".to_string(), Some(30.0), Some(true))));
}

#[test]
fn tspans_on_new_lines_become_line_breaks_spaced_as_drawn() {
    let p =
        one(r##"<text x="100" y="100" font-size="20"><tspan x="100" dy="0">First line</tspan><tspan x="100" dy="30">second line</tspan></text>"##);
    let body = texts(&p).first().and_then(|b| b.text.clone()).unwrap_or_default();
    let para = body.paragraphs.first().cloned().unwrap_or_default();
    let kinds: Vec<RunKind> = para.runs.iter().map(|r| r.kind.clone()).collect();
    assert_eq!(kinds, [RunKind::Text, RunKind::Break, RunKind::Text]);
    assert_eq!(para.props.line_spacing, Some(Spacing::Pts(22.5)));
    assert_eq!(body.text().replace('\u{b}', "|"), "First line|second line");
}

#[test]
fn a_group_of_drawings_is_a_group_and_its_opacity_reaches_what_it_holds() {
    let p = one(
        r##"<g opacity="0.5"><rect x="0" y="0" width="10" height="10" fill="#FF0000"/><rect x="20" y="0" width="10" height="10" fill="#00FF00"/></g>"##,
    );
    let Some(ShapeKind::Group { children, .. }) = shapes(&p).first().map(|s| &s.kind) else { panic!("no group") };
    assert_eq!(children.len(), 2);
    let alpha = match children.first().and_then(|c| c.fill.as_ref()) {
        Some(Fill::Solid { color }) => color.alpha(),
        _ => 1.0,
    };
    assert!((alpha - 0.5).abs() < 0.01, "{alpha}");
}

#[test]
fn gradients_stay_gradients_in_the_direction_drawn() {
    let p = one(
        r##"<defs><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#000000"/><stop offset="1" stop-color="#FFFFFF"/></linearGradient>
        <radialGradient id="r"><stop offset="0" stop-color="#FFFFFF"/><stop offset="1" stop-color="#0000FF"/></radialGradient></defs>
        <rect x="10" y="10" width="200" height="100" fill="url(#g)"/><circle cx="500" cy="300" r="50" fill="url(#r)"/>"##,
    );
    let shapes = shapes(&p);
    let lin = match shapes.first().and_then(|s| s.fill.as_ref()) {
        Some(Fill::Gradient(g)) => Some((g.stops.len(), g.shape.clone())),
        _ => None,
    };
    // Top to bottom: a quarter turn clockwise.
    assert!(matches!(lin, Some((2, GradientShape::Linear { angle, .. })) if (angle - 90.0).abs() < 0.01), "{lin:?}");
    let radial = shapes.get(1).and_then(|s| s.fill.as_ref());
    assert!(matches!(radial, Some(Fill::Gradient(g)) if matches!(g.shape, GradientShape::Path { .. })), "{radial:?}");
}

#[test]
fn a_dashed_round_capped_outline_keeps_its_dashes_and_caps() {
    let p = one(
        r##"<path d="M10 10 C 100 100, 200 0, 300 50" stroke="#C00000" stroke-width="4" stroke-dasharray="8 4" stroke-linecap="round" fill="none"/>"##,
    );
    let sh = shapes(&p).first().cloned().unwrap_or_default();
    assert!(matches!(sh.geom, Geom::Custom { .. }));
    assert!(matches!(sh.fill, Some(Fill::None)));
    let line = sh.line.unwrap_or_default();
    assert_eq!(line.width, Some(3.0));
    assert_eq!(line.cap, Some(deckcraft_model::style::LineCap::Round));
    assert!(
        matches!(line.dash, Some(deckcraft_model::style::Dash::Custom { ref pattern }) if pattern.first() == Some(&(2.0, 1.0))),
        "{:?}",
        line.dash
    );
}

/// A 2 by 2 PNG made here (no fixture).
fn png() -> String {
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 0x90, 0x77,
        0x53, 0xde, 0, 0, 0, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0, 0, 0x03, 0x01, 0x01, 0, 0x18, 0xdd, 0x8d, 0xb0, 0,
        0, 0, 0, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in PNG.chunks(3) {
        let n = c.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= c.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[test]
fn an_embedded_picture_becomes_a_picture_in_the_frame_its_aspect_gives_it() {
    let p = one(&format!(r#"<image x="100" y="100" width="200" height="100" href="data:image/png;base64,{}"/>"#, png()));
    let sh = shapes(&p).first().cloned().unwrap_or_default();
    assert!(matches!(sh.kind, ShapeKind::Picture { .. }), "{:?}", sh.kind);
    // A square picture in a 2:1 box is drawn square, centred.
    let x = sh.xfrm.unwrap_or_default();
    assert!((x.w - x.h).abs() < 0.01 && (x.x + x.w / 2.0 - 150.0).abs() < 0.01, "{x:?}");
    assert_eq!(p.media.len(), 1);
}

#[test]
fn speaker_notes_go_with_their_page() {
    let a = page(r##"<rect x="0" y="0" width="10" height="10" fill="#000000"/>"##);
    let p = compile(&[Page { svg: &a, notes: Some("Say hello.") }, Page { svg: &a, notes: None }]).unwrap_or_else(|e| panic!("{e}"));
    let notes: Vec<String> = p.slides.iter().map(|s| s.notes_text()).collect();
    assert_eq!(notes, ["Say hello.", ""]);
}

#[test]
fn pages_that_break_the_contract_are_refused_with_their_number_and_reason() {
    let good = page(r##"<rect width="10" height="10" fill="#000000"/>"##);
    let cases: [(&[&str], usize, PageError); 6] = [
        (&[r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="1" height="1"/></svg>"#], 1, PageError::NoViewBox),
        (
            &[&good, r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 600"><rect width="1" height="1"/></svg>"#],
            2,
            PageError::CanvasDiffers { found: "800 by 600".into(), first: "1280 by 720".into() },
        ),
        (&[&page(r#"<foreignObject width="10" height="10"/>"#)], 1, PageError::Forbidden("foreignObject".into())),
        (
            &[&page(r#"<image width="10" height="10" href="https://example.com/a.png"/>"#)],
            1,
            PageError::ExternalImage("https://example.com/a.png".into()),
        ),
        (
            &[r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1280 720" transform="scale(2)"><rect width="1" height="1"/></svg>"#],
            1,
            PageError::RootTransform,
        ),
        (&[&page("")], 1, PageError::Empty),
    ];
    for (pages, at, reason) in cases {
        assert_eq!(refused(pages), Error::Page { page: at, reason });
    }
    assert_eq!(refused(&[]), Error::NoPages);
}

#[test]
fn hostile_pages_are_refused_or_compiled_and_never_panic() {
    let deep = format!("{}{}", "<g>".repeat(5000), "</g>".repeat(5000));
    let inputs = [
        String::new(),
        "not svg".into(),
        "<svg".into(),
        page(&deep),
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1e300 1e300"><rect width="1" height="1"/></svg>"#.into(),
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 -5 10"/>"#.into(),
        page(r#"<text x="NaN" y="1e400" font-size="-3">x</text>"#),
        page(r#"<rect width="1e308" height="1e308" fill="red" stroke="red" stroke-width="1e308" stroke-dasharray="0 0"/>"#),
        page(r#"<!DOCTYPE svg [<!ENTITY a "aaaaaaaaaa">]><text>&a;</text>"#),
    ];
    for svg in &inputs {
        let _ = compile(&[Page { svg, notes: None }]);
    }
}

#[test]
fn a_compiled_deck_survives_a_save_to_pptx_and_back() {
    let a = page(
        r##"<rect width="1280" height="720" fill="#F7F9FC"/><g><rect x="80" y="160" width="340" height="420" rx="16" fill="#FFFFFF" stroke="#D0D7E2" stroke-width="2"/>
        <text x="110" y="300" font-size="26" font-weight="bold" fill="#1F3864">Faster service</text></g>
        <path d="M900 600 L960 520 L1020 600 Z" fill="#A9D18E"/>"##,
    );
    let p = compile(&[Page { svg: &a, notes: Some("Notes.") }]).unwrap_or_else(|e| panic!("{e}"));
    let bytes = deckcraft_pptx::export(&p).unwrap_or_else(|e| panic!("{e}"));
    let back = deckcraft_pptx::import(&bytes).unwrap_or_else(|e| panic!("{e}"));
    let count = |p: &Presentation| {
        let mut n = 0;
        deckcraft_model::walk(shapes(p), &mut |_, _| n += 1);
        n
    };
    assert_eq!(back.slides.len(), 1);
    assert_eq!(count(&back), count(&p));
    assert_eq!(back.slides.first().map(|s| s.notes_text()), Some("Notes.".to_string()));
    assert!(back.slides.first().is_some_and(|s| s.background.is_some()));
}

#[test]
fn a_drop_shadow_becomes_an_outer_shadow_and_an_unshifted_blur_a_glow() {
    let p = one(r##"<defs><filter id="s"><feDropShadow dx="0" dy="6" stdDeviation="8" flood-color="#000000" flood-opacity="0.2"/></filter>
        <filter id="g"><feGaussianBlur in="SourceAlpha" stdDeviation="6" result="b"/><feFlood flood-color="#38BDF8" flood-opacity="0.45" result="c"/>
        <feComposite in="c" in2="b" operator="in" result="o"/><feMerge><feMergeNode in="o"/><feMergeNode in="SourceGraphic"/></feMerge></filter></defs>
        <rect x="80" y="120" width="320" height="200" fill="#FFFFFF" filter="url(#s)"/>
        <text x="900" y="200" font-size="48" fill="#0B2545" filter="url(#g)">92</text>"##);
    let fx: Vec<_> = shapes(&p).iter().map(|s| s.effects.clone().unwrap_or_default()).collect();
    let shadow = fx.first().and_then(|f| f.outer_shadow.clone());
    // Straight down, as far as the page moved it, blurred wider than it moved.
    assert!(shadow.as_ref().is_some_and(|s| (s.dir - 90.0).abs() < 0.01 && (s.dist - 4.5).abs() < 0.01 && s.blur > s.dist), "{shadow:?}");
    assert!(fx.get(1).is_some_and(|f| f.glow.is_some() && f.outer_shadow.is_none()), "{fx:?}");
}

#[test]
fn an_arrowhead_marker_becomes_the_lines_own_end_and_no_extra_shape() {
    let p = one(
        r##"<defs><marker id="a" markerWidth="10" markerHeight="10" refX="9" refY="5" orient="auto"><path d="M0 0 L10 5 L0 10 Z" fill="#404040"/></marker></defs>
        <line x1="600" y1="424" x2="300" y2="424" stroke="#404040" stroke-width="3" marker-end="url(#a)"/>"##,
    );
    assert_eq!(shapes(&p).len(), 1);
    let sh = shapes(&p).first().cloned().unwrap_or_default();
    assert_eq!(sh.geom.preset_name(), Some("line"));
    // Drawn right to left: the frame is flipped, not turned.
    assert!(sh.xfrm.is_some_and(|x| x.flip_h && !x.flip_v && x.rot == 0.0), "{:?}", sh.xfrm);
    let line = sh.line.unwrap_or_default();
    assert_eq!(line.tail.map(|e| e.kind), Some("triangle".to_string()));
    assert!(line.head.is_none());
}

#[test]
fn spans_keep_one_space_between_words_and_a_line_placed_elsewhere_is_a_box_of_its_own() {
    let p = one(
        r##"<text x="700" y="430" font-size="20">Plain <tspan font-weight="bold">bold</tspan> and <tspan font-style="italic">italic</tspan> words</text>
        <text x="200" y="440" font-size="16" text-anchor="middle"><tspan x="200" dy="0">Design</tspan><tspan x="520" dy="22">Build</tspan></text>"##,
    );
    let boxes = texts(&p);
    let all: Vec<String> = boxes.iter().map(|b| b.text.as_ref().map(TextBody::text).unwrap_or_default()).collect();
    assert_eq!(all, ["Plain bold and italic words", "Design", "Build"]);
    let centres: Vec<f64> = boxes.iter().skip(1).filter_map(|b| b.xfrm).map(|x| x.x + x.w / 2.0).collect();
    assert!((centres[0] - 150.0).abs() < 1.0 && (centres[1] - 390.0).abs() < 1.0, "{centres:?}");
}

#[test]
fn a_pill_is_a_rounded_rectangle_even_when_its_radius_overshoots_half_its_height() {
    let p = one(r##"<rect x="-68" y="142" width="136" height="35" rx="18" fill="#D1FAE5" transform="translate(640 380)"/>"##);
    let g = shapes(&p).first().map(|s| s.geom.clone());
    assert!(matches!(g, Some(Geom::Preset { ref name, ref adj }) if name == "roundRect" && adj.first().is_some_and(|a| *a > 45_000.0)), "{g:?}");
}

#[test]
fn a_few_long_dashes_around_a_ring_are_drawn_where_the_page_starts_them() {
    // A donut quarter: one dash a quarter of the circumference, from twelve o'clock clockwise.
    let c = 2.0 * std::f64::consts::PI * 100.0;
    let p = one(&format!(
        r##"<circle cx="500" cy="300" r="100" fill="none" stroke="#2563EB" stroke-width="40" stroke-dasharray="{} {c}" transform="rotate(-90 500 300)"/>"##,
        c / 4.0
    ));
    let sh = shapes(&p).first().cloned().unwrap_or_default();
    assert!(matches!(sh.geom, Geom::Custom { .. }) && matches!(sh.fill, Some(Fill::Solid { .. })), "{sh:?}");
    // The quarter from twelve to three o'clock: right of and above the centre (in points).
    let x = sh.xfrm.unwrap_or_default();
    assert!(x.x >= 375.0 - 1.0 && x.y + x.h <= 225.0 + 16.0, "{x:?}");
    // A fine dash pattern around a card stays a dashed outline on the preset.
    let p =
        one(r##"<rect x="80" y="160" width="340" height="420" rx="16" fill="#FFFFFF" stroke="#D0D7E2" stroke-width="2" stroke-dasharray="8 4"/>"##);
    assert_eq!(shapes(&p).first().and_then(|s| s.geom.preset_name()), Some("roundRect"));
}

#[test]
fn a_bullet_character_becomes_a_bullet_and_a_span_gap_a_fixed_space() {
    let p = one(r##"<text x="100" y="100" font-size="12">• Peak activity</text>
        <text x="100" y="200" font-size="14">Key:<tspan dx="8">finding</tspan></text>"##);
    let boxes = texts(&p);
    let para = boxes.first().and_then(|b| b.text.as_ref()).and_then(|t| t.paragraphs.first()).cloned().unwrap_or_default();
    assert!(matches!(para.props.bullet, Some(deckcraft_model::text::Bullet::Char { ref char }) if char == "\u{2022}"));
    assert_eq!(para.text(), "Peak activity");
    assert_eq!(boxes.get(1).and_then(|b| b.text.as_ref()).map(TextBody::text), Some("Key:\u{a0}finding".to_string()));
}

#[test]
fn lines_spaced_differently_start_a_paragraph_with_the_extra_space_before_it() {
    let p = one(
        r##"<text x="15" y="50" font-size="12">One<tspan x="15" dy="20">Two</tspan><tspan x="15" dy="25">Three</tspan><tspan x="15" dy="20">Four</tspan></text>"##,
    );
    let boxes = texts(&p);
    assert_eq!(boxes.len(), 1);
    let paras = boxes.first().and_then(|b| b.text.clone()).map(|t| t.paragraphs).unwrap_or_default();
    let spacing: Vec<_> = paras.iter().map(|p| (p.props.line_spacing, p.props.space_before)).collect();
    assert_eq!(spacing, [(Some(Spacing::Pts(15.0)), None), (Some(Spacing::Pts(15.0)), Some(Spacing::Pts(3.75)))]);
}

/// A 4 MiB page whose every span is painted with `url(#g)` and whose lines end with `url(#m)`,
/// as many as the element bound allows with each arrowhead's copy counted (RV1331-2), then empty comments up to the size bound, and the
/// gradient and the marker defined last (review RV1206A-R-15: each lookup walked the page).
fn url_page() -> String {
    let mut body = String::with_capacity(deckcraft_svgdeck::MAX_PAGE_BYTES);
    for t in 0..3 {
        body.push_str(&format!(r#"<text x="10" y="{}" font-size="4">"#, 100 + t * 100));
        body.push_str(&r#"<tspan fill="url(#g)">a</tspan>"#.repeat(5_500));
        body.push_str("</text>");
    }
    for i in 0..1000 {
        body.push_str(&format!(r#"<line x1="0" y1="{i}" x2="900" y2="{i}" stroke="black" marker-end="url(#m)"/>"#));
    }
    let defs = r##"<defs><linearGradient id="g"><stop offset="0" stop-color="#FF0000"/></linearGradient><marker id="m" markerWidth="4"><path d="M0 0L4 2L0 4Z"/></marker></defs>"##;
    let room = deckcraft_svgdeck::MAX_PAGE_BYTES - page("").len() - body.len() - defs.len();
    body.push_str(&"<!---->".repeat(room / 7));
    body.push_str(defs);
    page(&body)
}

#[test]
fn a_page_of_url_paints_at_every_bound_compiles_in_linear_time() {
    let svg = url_page();
    assert!(svg.len() > deckcraft_svgdeck::MAX_PAGE_BYTES - 64 && svg.len() <= deckcraft_svgdeck::MAX_PAGE_BYTES);
    let started = std::time::Instant::now();
    let p = compile(&[Page { svg: &svg, notes: None }]);
    let took = started.elapsed();
    let Ok(p) = p else { panic!("compile: {:?}", p.err()) };
    assert_eq!(texts(&p).len(), 3);
    assert_eq!(shapes(&p).len(), 1003);
    // One id lookup each: half a second in a test build, one and a half on a loaded machine. A
    // walk of the page each took sixteen (review RV1206A2-22: a 3 s bound sat too near).
    assert!(took < std::time::Duration::from_secs(5), "took {took:?}");
}

#[test]
fn pages_beyond_the_element_and_shape_bounds_are_refused() {
    let many = page(&"<g/>".repeat(deckcraft_svgdeck::MAX_ELEMENTS));
    assert!(many.len() < deckcraft_svgdeck::MAX_PAGE_BYTES);
    assert_eq!(refused(&[&many]), Error::Page { page: 1, reason: PageError::TooManyElements(deckcraft_svgdeck::MAX_ELEMENTS) });
    let texts = page(&r#"<text x="1" y="1">t</text>"#.repeat(deckcraft_svgdeck::MAX_SHAPES + 1));
    assert_eq!(refused(&[&texts]), Error::Page { page: 1, reason: PageError::TooManyShapes(deckcraft_svgdeck::MAX_SHAPES) });
    let rects = page(&r#"<rect width="1" height="1"/>"#.repeat(deckcraft_svgdeck::MAX_SHAPES + 1));
    assert_eq!(refused(&[&rects]), Error::Page { page: 1, reason: PageError::TooManyShapes(deckcraft_svgdeck::MAX_SHAPES) });
    // The deck as a whole: pages each within the element bound, more than the deck's in all.
    let full = page(&format!(r#"{}<rect width="1" height="1"/>"#, "<g/>".repeat(deckcraft_svgdeck::MAX_ELEMENTS - 2)));
    let per_page = deckcraft_svgdeck::MAX_ELEMENTS;
    let over = deckcraft_svgdeck::MAX_DECK_ELEMENTS / per_page + 1;
    assert_eq!(refused(&vec![full.as_str(); over]), Error::TooManyElements { page: over });
    // And its bytes, refused before any page is read.
    let mut big = page(r#"<rect width="1" height="1"/>"#);
    big.push_str(&" ".repeat(deckcraft_svgdeck::MAX_PAGE_BYTES - big.len()));
    let pages = vec![Page { svg: &big, notes: None }; deckcraft_svgdeck::MAX_DECK_BYTES / deckcraft_svgdeck::MAX_PAGE_BYTES + 1];
    assert_eq!(compile(&pages).err(), Some(Error::TooLarge));
}

#[test]
fn a_page_using_an_id_reserved_for_the_compiler_is_refused() {
    for id in ["__deckcraft_text_0", "__deckcraft_arrow_0"] {
        let svg = page(&format!(r##"<text x="1" y="10">Hi</text><path id="{id}" d="M0 0L9 0L9 9Z" fill="#000000"/>"##));
        assert_eq!(refused(&[&svg]), Error::Page { page: 1, reason: PageError::ReservedId(id.into()) });
    }
}

/// The parser copies what each `<use>` names before the page is drawn, so the bounds count every
/// copy (review RV1206A2-22: a 260 KB page of one group used 190 times cost 610 MB).
#[test]
fn each_copy_a_use_makes_counts_against_the_element_and_shape_bounds() {
    let max = deckcraft_svgdeck::MAX_ELEMENTS;
    // 401 elements copied 50 times: within the bound as written, past it as drawn.
    let groups =
        page(&format!(r##"<defs><g id="a">{}</g></defs>{}<rect width="9" height="9"/>"##, "<g/>".repeat(400), r##"<use href="#a"/>"##.repeat(50)));
    assert_eq!(refused(&[&groups]), Error::Page { page: 1, reason: PageError::TooManyElements(max) });
    // A use of a use: 3 copied 3,000 times, 3,000 more, and the uses themselves.
    let nested = page(&format!(
        r##"<defs><g id="a"><g/><g/></g><g id="b">{}</g></defs><use xlink:href="#b" xmlns:xlink="http://www.w3.org/1999/xlink"/><use href="#b"/><use href="#b"/><rect width="9" height="9"/>"##,
        r##"<use href="#a"/>"##.repeat(3_000)
    ));
    assert_eq!(refused(&[&nested]), Error::Page { page: 1, reason: PageError::TooManyElements(max) });
    // 100 texts copied 60 times: past the shape bound before the page is parsed for drawing.
    let texts =
        page(&format!(r##"<defs><g id="t">{}</g></defs>{}"##, r#"<text x="1" y="9">t</text>"#.repeat(100), r##"<use href="#t"/>"##.repeat(60)));
    assert_eq!(refused(&[&texts]), Error::Page { page: 1, reason: PageError::TooManyShapes(deckcraft_svgdeck::MAX_SHAPES) });
    // An id ending in a tab or a no-break space: the parser keeps it whole (RV1331-1).
    for end in ["&#9;", "&#xA0;"] {
        let odd = page(&format!(
            r##"<defs><g id="a{end}">{}</g></defs>{}<rect width="9" height="9"/>"##,
            "<g/>".repeat(400),
            format!(r##"<use href="#a{end}"/>"##).repeat(50)
        ));
        assert_eq!(refused(&[&odd]), Error::Page { page: 1, reason: PageError::TooManyElements(max) }, "{end}");
    }
    // A use that copies itself, through others.
    let cycle = page(r##"<g id="a"><use href="#b"/></g><g id="b"><use href="#c"/></g><g id="c"><use href="#a"/></g><rect width="9" height="9"/>"##);
    assert_eq!(refused(&[&cycle]), Error::Page { page: 1, reason: PageError::CopiesItself("#a".into()) });
    // Copies within the bounds still draw, one shape each.
    let fine = one(
        r##"<defs><rect id="r" width="10" height="10" fill="#FF0000"/></defs><use href="#r" x="20"/><use href="#r" x="40"/><use href="#r" x="60"/>"##,
    );
    assert_eq!(shapes(&fine).len(), 3);
    // And the deck counts the copies: pages each within the bound as written, past the deck's.
    let copied =
        page(&format!(r##"<defs><g id="a">{}</g></defs>{}<rect width="9" height="9"/>"##, "<g/>".repeat(999), r##"<use href="#a"/>"##.repeat(18)));
    let over = deckcraft_svgdeck::MAX_DECK_ELEMENTS / 19_000 + 1;
    assert_eq!(refused(&vec![copied.as_str(); over]), Error::TooManyElements { page: over });
}

/// The parser draws a marker's content once at each vertex it lands on, so the bounds count it
/// that many times (review RV1331-2: one path of 3,000 vertices with `marker-mid` naming a marker
/// of 6,000 rects took 8.4 GB).
#[test]
fn marker_content_counts_once_for_each_vertex_it_is_drawn_at() {
    let max = deckcraft_svgdeck::MAX_ELEMENTS;
    let points: String = (0..100).map(|i| format!(" L{i} {}", i % 7)).collect();
    // 301 elements drawn at 99 middle vertices.
    let mid = page(&format!(
        r##"<defs><marker id="m">{}</marker></defs><path d="M0 0{points}" stroke="#000000" marker-mid="url(#m)"/>"##,
        "<g/>".repeat(300)
    ));
    assert_eq!(refused(&[&mid]), Error::Page { page: 1, reason: PageError::TooManyElements(max) });
    // The same through the shorthand and through a style sheet, on a polyline.
    let pts: String = (0..100).map(|i| format!("{i},{} ", i % 7)).collect();
    let shorthand = page(&format!(
        r##"<defs><marker id="m">{}</marker></defs><polyline points="{pts}" stroke="#000000" marker="url(#m)"/>"##,
        "<g/>".repeat(300)
    ));
    assert_eq!(refused(&[&shorthand]), Error::Page { page: 1, reason: PageError::TooManyElements(max) });
    let sheet = page(&format!(
        r##"<style>polyline {{ marker-mid: url(#m) }}</style><defs><marker id="m">{}</marker></defs><polyline points="{pts}" stroke="#000000"/>"##,
        "<g/>".repeat(300)
    ));
    assert_eq!(refused(&[&sheet]), Error::Page { page: 1, reason: PageError::TooManyElements(max) });
    // Inherited from the <use> that copies the drawing.
    let inherited = page(&format!(
        r##"<defs><marker id="m">{}</marker><path id="p" d="M0 0{points}" stroke="#000000"/></defs><use href="#p" marker-mid="url(#m)"/>"##,
        "<g/>".repeat(300)
    ));
    assert_eq!(refused(&[&inherited]), Error::Page { page: 1, reason: PageError::TooManyElements(max) });
    // A marker whose content draws markers of its own, multiplied.
    let nested = page(&format!(
        r##"<defs><marker id="b">{}</marker><marker id="a"><path d="M0 0{points}" marker-mid="url(#b)"/></marker></defs><path d="M0 0 L1 1 L2 0 L3 1" stroke="#000000" marker-mid="url(#a)"/>"##,
        "<g/>".repeat(60)
    ));
    assert_eq!(refused(&[&nested]), Error::Page { page: 1, reason: PageError::TooManyElements(max) });
    // An arrowhead at each end of a long line still compiles: start and end are drawn once.
    let long: String = (0..3000).map(|i| format!(" L{} {}", i % 1200, i % 9)).collect();
    let arrow = one(&format!(
        r##"<defs><marker id="h" markerWidth="4"><path d="M0 0L4 2L0 4Z"/></marker></defs><path d="M0 0{long}" stroke="#000000" fill="none" marker-end="url(#h)"/>"##
    ));
    assert_eq!(shapes(&arrow).len(), 1);
}

/// The parser never draws a marker inside itself, so an arrowhead set by a style sheet class or
/// by a group around the arrows compiles, one arrowhead each (review RV1331-4); a loop between
/// two markers named by their content is still refused.
#[test]
fn an_arrowhead_set_by_a_style_sheet_or_a_group_is_not_counted_inside_itself() {
    let head = r##"<marker id="ah" markerWidth="4" markerHeight="4"><path d="M0 0L4 2L0 4Z" fill="#000000"/></marker>"##;
    let css = one(&format!(
        r##"<style>.flow {{ marker-end: url(#ah) }}</style><defs>{head}</defs><line class="flow" x1="0" y1="10" x2="200" y2="10" stroke="#000000"/><line class="flow" x1="0" y1="50" x2="200" y2="50" stroke="#000000"/>"##
    ));
    // Each line and, after it, its arrowhead (a style sheet's markers are drawn, not made line ends).
    assert_eq!(shapes(&css).len(), 4);
    let group = one(&format!(
        r##"<g marker-end="url(#ah)"><defs>{head}</defs><line x1="0" y1="10" x2="200" y2="10" stroke="#000000"/><line x1="0" y1="50" x2="200" y2="50" stroke="#000000"/></g>"##
    ));
    // One group holding the lines and their arrowheads.
    assert_eq!(shapes(&group).len(), 1);
    // Two style sheet markers, each on the other's class: not a loop the parser draws.
    let two = one(
        r##"<style>.a { marker-end: url(#ma) } .b { marker-start: url(#mb) } path { marker-mid: url(#ma) }</style><defs><marker id="ma"><path d="M0 0L4 2L0 4Z"/></marker><marker id="mb"><circle r="2"/></marker></defs><line class="a b" x1="0" y1="10" x2="200" y2="10" stroke="#000000"/>"##,
    );
    // The line and its two ends' markers.
    assert_eq!(shapes(&two).len(), 2);
    // Markers whose content names each other: refused.
    let looped = page(
        r##"<defs><marker id="a"><path d="M0 0 L1 1 L2 0" marker-mid="url(#b)"/></marker><marker id="b"><path d="M0 0 L1 1 L2 0" marker-mid="url(#a)"/></marker></defs><path d="M0 0 L5 5 L9 0" stroke="#000000" marker-mid="url(#a)"/>"##,
    );
    assert!(matches!(refused(&[&looped]), Error::Page { page: 1, reason: PageError::CopiesItself(_) }));
}

/// Resolving markers stays linear in the page (review RV1331-5): markers sharing an id are one
/// lookup, and the marker rules and the markers one element names are bounded.
#[test]
fn marker_rules_and_the_markers_one_element_names_are_bounded() {
    use deckcraft_svgdeck::{MAX_MARKER_RULES, MAX_MARKER_VALUES};
    let rules: String = (0..=MAX_MARKER_RULES).map(|i| format!(".c{i} {{ marker-end: url(#m) }} ")).collect();
    let sheet = page(&format!(
        r##"<style>{rules}</style><defs><marker id="m"><path d="M0 0L4 2L0 4Z"/></marker></defs><line x1="0" y1="9" x2="99" y2="9" stroke="#000000"/>"##
    ));
    assert_eq!(refused(&[&sheet]), Error::Page { page: 1, reason: PageError::TooManyMarkerRules(MAX_MARKER_RULES) });
    let markers: String = (0..=MAX_MARKER_VALUES).map(|i| format!(r#"<marker id="m{i}"><path d="M0 0L4 2L0 4Z"/></marker>"#)).collect();
    let style: String = (0..=MAX_MARKER_VALUES).map(|i| format!("marker-end: url(#m{i}); ")).collect();
    let named = page(&format!(r##"<defs>{markers}</defs><line x1="0" y1="9" x2="99" y2="9" stroke="#000000" style="{style}"/>"##));
    assert_eq!(refused(&[&named]), Error::Page { page: 1, reason: PageError::TooManyMarkerValues(MAX_MARKER_VALUES) });
    // Markers sharing an id: whichever the parser takes, the larger is counted.
    let points: String = (0..100).map(|i| format!(" L{i} {}", i % 7)).collect();
    let big = format!(r#"<marker id="m">{}</marker>"#, "<g/>".repeat(300));
    let small = r#"<marker id="m"><g/></marker>"#;
    for defs in [format!("{small}{big}"), format!("{big}{small}")] {
        let shared = page(&format!(r##"<defs>{defs}</defs><path d="M0 0{points}" stroke="#000000" marker-mid="url(#m)"/>"##));
        assert_eq!(refused(&[&shared]), Error::Page { page: 1, reason: PageError::TooManyElements(deckcraft_svgdeck::MAX_ELEMENTS) });
    }
}

/// The SVG parsers match every style rule against every element before the page's own checks,
/// so the rules, and the rules times the elements, are bounded first (review RV1331-7: 200,000
/// rules over 19,000 elements took more than 180 s).
#[test]
fn style_sheets_past_the_rule_bounds_are_refused_before_they_are_matched() {
    use deckcraft_svgdeck::{MAX_STYLE_RULES, MAX_STYLE_WORK};
    let rules = |n: usize| -> String { (0..n).map(|i| format!(".c{i}{{fill:#FF0000}}")).collect() };
    let many = page(&format!(r#"<style>{}</style><rect class="c1" width="9" height="9"/>"#, rules(MAX_STYLE_RULES + 1)));
    assert_eq!(refused(&[&many]), Error::Page { page: 1, reason: PageError::TooManyStyleRules(MAX_STYLE_RULES) });
    // A selector list is one rule for each selector.
    let list: Vec<String> = (0..=MAX_STYLE_RULES).map(|i| format!(".c{i}")).collect();
    let listed = page(&format!(r#"<style>{} {{fill:#FF0000}}</style><rect class="c1" width="9" height="9"/>"#, list.join(",")));
    assert_eq!(refused(&[&listed]), Error::Page { page: 1, reason: PageError::TooManyStyleRules(MAX_STYLE_RULES) });
    // 300 rules are too many on a page of 15,000 elements.
    let big = page(&format!(r#"<style>{}</style>{}<rect width="9" height="9"/>"#, rules(300), "<g/>".repeat(15_000)));
    let Error::Page { reason: PageError::TooManyStyleRules(at), .. } = refused(&[&big]) else { panic!("not refused for its rules") };
    assert!(at * 15_000 <= MAX_STYLE_WORK && at < 300, "{at}");
    // An ordinary styled page compiles: 40 rules, 2,000 elements.
    let styled = one(&format!(r#"<style>{}</style>{}<rect class="c1" width="9" height="9"/>"#, rules(40), "<g/>".repeat(2_000)));
    assert_eq!(shapes(&styled).len(), 1);
}

/// One rule can cost far more than its count: a long compound selector is checked part by part
/// on every element, a chain of descendant steps is tried along every set of ancestors, each
/// declaration is copied to every element its rule matches, and the style parser finds each
/// declaration's line from the start of its text. So the style text, the declarations copied and
/// the selector work are bounded before any of it is parsed or matched (review of PR 1335).
#[test]
fn style_rules_that_cost_more_than_their_count_are_refused_before_they_are_matched() {
    use deckcraft_svgdeck::StyleCost;
    let costly = |body: &str, cost: StyleCost| {
        assert_eq!(refused(&[&page(body)]), Error::Page { page: 1, reason: PageError::StyleTooCostly(cost) }, "{}", &body[..body.len().min(80)]);
    };
    let rect = r#"<rect class="x" width="9" height="9"/>"#;
    // Five descendant steps over 120 nested groups: every set of five ancestors is tried.
    let deep = format!("{}{rect}{}", "<g>".repeat(120), "</g>".repeat(120));
    costly(&format!("<style>y g g g g .x{{fill:#FF0000}}</style>{deep}"), StyleCost::Selectors);
    // One compound of 30,000 classes, checked on each of 5,000 elements.
    costly(&format!(r#"<style>{}{{fill:#FF0000}}</style>{}{rect}"#, ".a".repeat(30_000), r#"<g class="a"/>"#.repeat(5_000)), StyleCost::Selectors);
    // 2,000 declarations copied to each of 10,000 elements.
    costly(&format!("<style>*{{{}}}</style>{}{rect}", "fill:red;".repeat(2_000), "<g/>".repeat(10_000)), StyleCost::Copies);
    // A style attribute of 8,000 declarations: each one's line is found from the start.
    costly(&format!(r#"<rect style="{}" width="9" height="9"/>"#, "fill:red;".repeat(8_000)), StyleCost::Text);
    costly(&format!("<style>.x{{{}}}</style>{rect}", "fill:red;".repeat(8_000)), StyleCost::Text);
    // A real drawn page compiles: 40 rules, some with descendant and child steps, over 2,000
    // elements five deep.
    let rules: String = (0..40)
        .map(|i| match i % 3 {
            0 => format!(".c{i}{{fill:#FF0000;stroke:#000000}}"),
            1 => format!(".flow g.c{i}{{stroke-width:2}}"),
            _ => format!("g > rect.c{i}, .n{i} rect{{opacity:0.5}}"),
        })
        .collect();
    let groups = format!("<g><g><g><g>{}</g></g></g></g>", r#"<g class="flow"><rect class="c1" width="9" height="9"/></g>"#.repeat(990));
    let styled = one(&format!("<style>{rules}</style>{groups}"));
    assert!(!shapes(&styled).is_empty());
}

/// The declarations bound counts what the style parser copies, a rule's declarations for each
/// selector of its own list, not every rule times every declaration of the page (review RV1210F-5:
/// 1,100 rules of one declaration and 600 of three were refused though they cost nothing), and the
/// text bound counts the declarations whose line the parser finds, not the text's length alone
/// (a 90 KB embedded font in one `<style>` was refused).
#[test]
fn ordinary_style_sheets_compile_whatever_their_rule_count_or_length() {
    use deckcraft_svgdeck::StyleCost;
    let rect = r#"<rect class="c1" width="9" height="9"/>"#;
    let one_each: String = (0..1_100).map(|i| format!(".c{i}{{fill:#F00}}")).collect();
    assert_eq!(shapes(&one(&format!("<style>{one_each}</style>{rect}"))).len(), 1);
    let three_each: String = (0..600).map(|i| format!(".c{i}{{fill:#F00;stroke:#000;opacity:1}}")).collect();
    assert_eq!(shapes(&one(&format!("<style>{three_each}</style>{rect}"))).len(), 1);
    // An embedded font: one rule over 64 KiB, cheap to parse.
    let font = format!("@font-face{{font-family:Brand;src:url(data:font/woff2;base64,{})}}", "QUJD".repeat(22_500));
    assert!(font.len() > 90_000);
    assert_eq!(shapes(&one(&format!("<style>{font} .c1{{fill:#F00}}</style>{rect}"))).len(), 1);
    // One declaration of many unitless numbers: the parser finds a line for each number whose
    // unit it looks for and does not find (review RV1341-1: 200,000 ran 45.6 s), in a sheet and
    // in a style attribute.
    let numbers = "1 ".repeat(200_000);
    let sheet = page(&format!("<style>.c1{{stroke-dasharray:{numbers}}}</style>{rect}"));
    assert_eq!(refused(&[&sheet]), Error::Page { page: 1, reason: PageError::StyleTooCostly(StyleCost::Text) });
    let attribute = page(&format!(r#"<rect style="stroke-dasharray:{numbers}" width="9" height="9"/>"#));
    assert_eq!(refused(&[&attribute]), Error::Page { page: 1, reason: PageError::StyleTooCostly(StyleCost::Text) });
    // Numbers with their units, and an ordinary dash array, are cheap and compile.
    assert_eq!(shapes(&one(&format!("<style>.c1{{stroke-dasharray:4 2;stroke-width:2px;opacity:50%}}</style>{rect}"))).len(), 1);
    // A selector list sharing many declarations is still refused: each is copied for each selector.
    let list: Vec<String> = (0..990).map(|i| format!(".c{i}")).collect();
    let shared = page(&format!("<style>{}{{{}}}</style>{rect}", list.join(","), "fill:red;".repeat(2_000)));
    assert_eq!(refused(&[&shared]), Error::Page { page: 1, reason: PageError::StyleTooCostly(StyleCost::Copies) });
}
