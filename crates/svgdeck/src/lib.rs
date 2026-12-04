//! Drawn pages: a presentation compiled from one SVG page per slide.
//!
//! A page is an SVG document whose root `viewBox` is the slide's canvas; one SVG pixel is
//! three quarters of a point (9,525 EMU), so a `0 0 1280 720` page makes a 13.333 by 7.5 inch
//! slide. Every page of one deck shares the first page's canvas.
//!
//! What a page becomes, element by element (SVG 1.1, sections 8 to 14; ECMA-376 Part 1,
//! sections 20.1 and 19.3):
//!
//! - `<rect>`, `<circle>` and `<ellipse>` become preset shapes (`rect`, `roundRect`,
//!   `ellipse`), turned and flipped as their transform says; any other drawing becomes a
//!   freeform shape with the path's own segments. A shape keeps its fill (a colour, a linear or
//!   a radial gradient), its outline (width, colour, dashes, caps and joins) and its opacity.
//! - A full-page rectangle drawn first, with no outline, becomes the slide's background.
//! - `<text>` becomes a text box that does not wrap and fits its text, placed so the first
//!   line's baseline and its `text-anchor` point stay where the page put them. Each `<tspan>`
//!   that starts a new line (its own `x`, `y` or a non-zero `dy`) becomes a line break, its
//!   `dy` the line spacing; the font, size, weight, slant, colour and decoration of every span
//!   are kept as runs.
//! - `<image>` with a PNG, JPEG, GIF or WebP data URL becomes a picture in the frame the
//!   page's `preserveAspectRatio` gives it.
//! - `<g>` becomes a group when it holds more than one drawing; a group's opacity is carried
//!   into the fills and outlines of what it holds.
//! - Speaker notes come beside the page, not from it.
//!
//! A page that cannot be compiled faithfully is refused with the page's number and the reason
//! ([`Error::Page`]), so the author can fix that page: no `viewBox`, a canvas different from
//! the first page's, a transform on the root, `<script>`, `<foreignObject>`, a picture linked
//! from outside the page, or no drawing at all.
//!
//! Input is untrusted: the SVG text passes craft-svg's checks (size, nesting, entities,
//! attributes) before any parser sees it, and the page count and page size are bounded.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![forbid(unsafe_code)]

mod contract;
mod draw;
mod paint;
mod shapes;
mod text;

use deckcraft_model::{LayoutType, Presentation, TextBody, defaults};

/// Pages one deck may have.
pub const MAX_PAGES: usize = 300;
/// Bytes one page may have.
pub const MAX_PAGE_BYTES: usize = 4 << 20;
/// Bytes one page's speaker notes may have.
pub const MAX_NOTES_BYTES: usize = 64 << 10;
/// Points per SVG pixel (96 pixels to the inch, 72 points to the inch).
pub const PT_PER_PX: f64 = 0.75;

/// One drawn page and the speaker notes that go with it.
#[derive(Clone, Copy, Debug)]
pub struct Page<'a> {
    pub svg: &'a str,
    pub notes: Option<&'a str>,
}

/// Why a page cannot be compiled.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PageError {
    #[error("the page is not SVG: {0}")]
    NotSvg(String),
    #[error("the page has no viewBox on its root <svg>; give it one, such as viewBox=\"0 0 1280 720\"")]
    NoViewBox,
    #[error("the page's viewBox {0} is not four numbers with a positive width and height")]
    BadViewBox(String),
    #[error("the page's canvas {found} differs from the first page's {first}; every page of a deck shares one canvas")]
    CanvasDiffers { found: String, first: String },
    #[error("the root <svg> has a transform; draw in the viewBox's own coordinates instead")]
    RootTransform,
    #[error("the page uses <{0}>, which a slide cannot hold")]
    Forbidden(String),
    #[error("the page links a picture from outside it ({0}); embed it as a data: URL")]
    ExternalImage(String),
    #[error("the page is larger than {0} bytes")]
    TooLarge(usize),
    #[error("the page draws nothing")]
    Empty,
}

/// Why a deck cannot be compiled.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("a presentation needs at least one page")]
    NoPages,
    #[error("a presentation may have at most {MAX_PAGES} pages")]
    TooManyPages,
    /// `page` counts from 1.
    #[error("page {page}: {reason}")]
    Page { page: usize, reason: PageError },
    #[error("the presentation ran out of object ids")]
    NoIds,
}

/// Compile the pages into a presentation, one slide per page, in order.
pub fn compile(pages: &[Page<'_>]) -> Result<Presentation, Error> {
    if pages.is_empty() {
        return Err(Error::NoPages);
    }
    if pages.len() > MAX_PAGES {
        return Err(Error::TooManyPages);
    }
    let at = |page: usize| move |reason: PageError| Error::Page { page: page + 1, reason };
    let first = pages.first().ok_or(Error::NoPages)?;
    let canvas = contract::canvas(first.svg).map_err(at(0))?;
    let size = deckcraft_geom::Size::new(canvas.w * PT_PER_PX, canvas.h * PT_PER_PX);
    let mut p = defaults::blank_presentation(size, Default::default(), false);
    let layout = defaults::layout_of_kind(&p, LayoutType::Blank).ok_or(Error::NoIds)?;
    for (i, page) in pages.iter().enumerate() {
        let checked = contract::check(page.svg, &canvas).map_err(at(i))?;
        let mut slide = defaults::new_slide(&mut p, layout).ok_or(Error::NoIds)?;
        let drawn = draw::page(&mut p, &checked, PT_PER_PX).map_err(at(i))?;
        slide.shapes = drawn.shapes;
        slide.background = drawn.background;
        if let Some(notes) = page.notes.map(str::trim).filter(|n| !n.is_empty()) {
            let notes = truncate(notes, MAX_NOTES_BYTES);
            slide.notes = TextBody::from_text(notes);
            slide.has_notes_slide = true;
        }
        p.slides.push(std::sync::Arc::new(slide));
    }
    text::fit_boxes(&mut p);
    Ok(p)
}

/// The longest prefix of `s` within `max` bytes that ends on a character boundary.
fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or_default()
}
