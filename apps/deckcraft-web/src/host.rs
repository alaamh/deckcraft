//! The host bridge, for pages that embed DeckCraft and keep its files (a Nextcloud app, a personal
//! file server). The messages and the two transports are `craft::web_host`'s
//! (storytold/craft-libs), the same contract as the other Craft apps' bridges, with the
//! `deckcraft:` prefix. This module is DeckCraft's part of it.
//!
//! - `?host=frame&origin=<origin>` (an `<iframe>` on a page of another origin, `crate::frame`)
//!   talks to that parent only, at that origin only.
//! - `?host=parent` (an `<iframe>`) talks to the same-origin parent over `postMessage`;
//!   `data-host="page"` on the canvas (the page's own document, no iframe) uses DOM
//!   `CustomEvent`s on the canvas instead. `?host=parent` wins when both are present. With no
//!   parent, or a parent on another origin, there is no bridge: the normal app with downloads.
//! - `deckcraft:ready` (to the host): sent once the app is running and listening; send a file now. DeckCraft
//!   reads bytes, so it says `file: false` and a host sends `bytes`.
//! - `deckcraft:open` (from the host): `{ name, bytes }`, bytes an `ArrayBuffer` or
//!   `Uint8Array`, name a bare file name. It opens like a file picked with File › Open on the
//!   desktop: a presentation sent with its name (.pptx, .potx, .ppsx, .deckcraft) has that name
//!   as its file, so Save goes back to it; an outline (.txt, .md, .rtf), a file without a name and
//!   a damaged file open untitled.
//! - `deckcraft:save` (to the host): `{ name, saveAs, bytes }` (with the bytes as a transferred `ArrayBuffer` over `postMessage`) for
//!   every file delivered through `Files::save` or `Files::write`. The host stores it and reports failures
//!   itself. `saveAs` says whether the file becomes the presentation's file:
//!   - Save: `false`. It writes the opened file under its own name and format (a .pptx stays a
//!     .pptx), as the desktop app does. A name the parent never sent (an untitled presentation, an
//!     outline, a file sent without a name, a repaired copy of a damaged file, a file the user
//!     picked or dropped) is a new file: `true`, as for Save As, named `<title>.deckcraft` as
//!     Save suggests on the desktop.
//!   - Save As (File › Save As as .pptx or .deckcraft, Ctrl+Shift+S): `true`. The presentation is
//!     now that file; the next Save sends its name with `false`.
//!   - Export (PDF, pictures, outline, GIF, handouts, a Save As type that isn't a presentation)
//!     and Print: `false`. They are copies; the presentation's file stays the same.
//! - `deckcraft:opened` (to the host): `{ name }` once a file the host sent is the presentation
//!   shown; `deckcraft:failed` `{ error, open: true }` when it did not open (2 GiB or larger, not
//!   a presentation), and what was shown before stays.
//! - `deckcraft:dirty` whenever unsaved changes appear or go away, `deckcraft:failed` when the
//!   app couldn't start.
//!
//! In host mode the app starts with an empty presentation instead of the sample, which gives way to
//! the first file the host sends; the host guards leaving the page, and `?author=` names the user
//! for comments.

use std::cell::RefCell;
use std::rc::Rc;

use craft::web_host::web::{FileData, Host, Message};
use deckcraft_ui_egui::SlideApp;

/// The app id in the host messages (`deckcraft:ready`).
const APP: &str = "deckcraft";

/// The largest file a host may send. File › Open on the desktop refuses anything over 2 GiB.
/// On wasm32 a `Vec` cannot hold 2 GiB (`isize::MAX` is one byte less), so a file of exactly
/// 2 GiB is refused too, before its bytes are copied.
const MAX_OPEN_BYTES: f64 = 2_147_483_648.0;

/// The longest user name taken from `?author=` (the preferences' own limit).
const MAX_AUTHOR_CHARS: usize = 256;

/// The embedding page's connection and files waiting for the app to open them.
#[derive(Clone)]
pub struct Bridge {
    host: Rc<Host>,
    /// Where page-mode messages go (and, framed by another origin, are carried from).
    canvas: web_sys::HtmlCanvasElement,
    /// Files the host sent (the name, if it sent one), waiting for the next frame.
    opened: Rc<RefCell<Vec<(Option<String>, Vec<u8>)>>>,
}

impl Bridge {
    /// The bridge for this page, or `None` when DeckCraft isn't hosted: no `?host=parent` and no
    /// `data-host="page"` on the canvas, an unframed `?host=parent` page (it stays the normal app
    /// with downloads), or a parent on another origin.
    pub fn detect(canvas: &web_sys::HtmlCanvasElement) -> Option<Self> {
        // A parent on another origin, named in the URL: page mode, carried to it (`frame`).
        if let Some(origin) = crate::frame::connect(APP, canvas) {
            log::info!("hosted by a framing page at {origin}");
        }
        Host::connect(APP, canvas).map(|host| Self { host: Rc::new(host), canvas: canvas.clone(), opened: Rc::default() })
    }

    /// `?author=`: the host's name for the user signs new comments.
    pub fn set_author(app: &mut SlideApp, author: &str) {
        let author: String = author.trim().chars().take(MAX_AUTHOR_CHARS).collect();
        if !author.is_empty() {
            app.session.prefs.author = author;
        }
    }

    /// Tell the embedding page it can send files after the runner has started.
    pub fn post_ready(&self) {
        let _ = self.host.post_ready(env!("CARGO_PKG_VERSION"), false);
    }

    /// The app couldn't start (no WebGPU or WebGL2, for example): let the host say so.
    pub fn post_failed(&self, error: &str) {
        let _ = self.host.post_failed(error, None);
    }

    /// Opens the files the page sent since the last call.
    pub fn open_files(&self, app: &mut SlideApp) {
        let opened = std::mem::take(&mut *self.opened.borrow_mut());
        for (name, bytes) in opened {
            let shown = name.clone().unwrap_or_default();
            match app.open_from_host(name.as_deref(), &bytes) {
                Ok(()) => self.post_opened(&shown),
                Err(e) => self.post_open_failed(&e),
            }
        }
    }

    /// The file the host sent is the presentation shown.
    fn post_opened(&self, name: &str) {
        crate::frame::post(APP, self.host.mode(), &self.canvas, "opened", &[("name", name.into())]);
    }

    /// The file the host sent did not open; what was shown before stays.
    fn post_open_failed(&self, error: &str) {
        crate::frame::post(APP, self.host.mode(), &self.canvas, "failed", &[("error", error.into()), ("open", true.into())]);
    }

    /// After each frame: tell the host when unsaved changes appear or go away (the crate does not
    /// repeat a state it already reported).
    pub fn report_dirty(&self, app: &SlideApp) {
        self.host.post_dirty(app.session.documents().iter().any(|d| d.is_dirty()));
    }

    /// Hear `deckcraft:open` and queue the file for the next frame.
    pub fn listen(&self, ctx: egui::Context) {
        let opened = self.opened.clone();
        let bridge = self.clone();
        self.host.listen(move |message| {
            let Message::Open { name, data } = message else { return };
            if data.size() >= MAX_OPEN_BYTES {
                let label = name.as_deref().unwrap_or("a file");
                log::warn!("host file {label} is 2 GiB or larger; not opened");
                bridge.post_open_failed(&format!("{label} is 2 GiB or larger, which DeckCraft's web build cannot open"));
                return;
            }
            let FileData::Bytes(array) = data else {
                let label = name.as_deref().unwrap_or("a file");
                log::warn!("host file {label} came as a File; DeckCraft reads bytes only; not opened");
                bridge.post_open_failed(&format!("{label} came as a File; DeckCraft reads bytes only"));
                return;
            };
            opened.borrow_mut().push((name, array.to_vec()));
            ctx.request_repaint();
        });
    }
}
