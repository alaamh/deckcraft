//! The view-only lock in the app (`file.viewOnly`, `deckcraft_engine::view_only`): the ribbon
//! stays and greys every change through the framework's command gate; typing, paste, undo and a
//! dropped file through egui change nothing; Save and a Save As or export over the presentation
//! never reach the page that keeps the files; the File tab and the command search are not there.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use craft::host::ScriptedFiles;
use craft::ui::runtime::commands::{CommandRef, resolve};
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

use super::{Services, SlideApp};
use crate::Session;

type Harness = egui_kittest::Harness<'static, SlideApp>;

/// The sample deck on its first slide.
fn sample() -> Session {
    let mut s = Session::new();
    deckcraft_engine::sample::open_sample(&mut s).unwrap();
    s.execute("slide.go", &json!({"index": 0})).unwrap();
    s
}

/// The sample deck in the app, locked as a host locks it after opening.
fn locked() -> Harness {
    let mut h = crate::test_harness::harness(sample(), Services::default());
    assert_eq!(h.state_mut().run("file.viewOnly", json!({})).unwrap(), json!({"viewOnly": true}));
    h.run_steps(3);
    h
}

fn presentation(app: &SlideApp) -> deckcraft_model::Presentation {
    (*app.session.active().unwrap().doc).clone()
}

/// Whether the framework resolves `id` enabled: the app's states ANDed with its command gate,
/// what every ribbon button, menu row, key and toolbar item shows and fires by.
fn enabled(h: &Harness, id: &str) -> bool {
    resolve(&h.ctx, CommandRef::new(id)).enabled
}

/// Commands the ribbon shows that change the presentation, and ones that only read it.
const CHANGES: &[&str] = &[
    "format.bold",
    "format.italic",
    "format.size",
    "slide.new",
    "slide.layout",
    "section.add",
    "shape.insert",
    "insert.textBox",
    "insert.table",
    "edit.paste",
    "edit.cut",
    "edit.undo",
    "edit.redo",
    "design.theme",
    "transition.set",
    "animation.set",
    "comment.add",
    "app.insertPictureDialog",
    "app.pasteSpecial",
    "app.replace",
];
const READS: &[&str] =
    &["edit.copy", "slide.next", "view.zoomIn", "view.fit", "view.reading", "view.sorter", "view.tab", "show.start", "app.find", "app.exportDialog"];

#[test]
fn the_ribbon_greys_every_change_and_keeps_the_rest() {
    let mut h = locked();
    let title = h.state().session.active().unwrap().doc.slides[0].shapes[0].id.0;
    h.state_mut().session.execute("edit.select", &json!({"ids": [title]})).unwrap();
    h.run_steps(2);
    for id in CHANGES {
        assert!(!enabled(&h, id), "{id} must be greyed while view only");
    }
    for id in READS {
        assert!(enabled(&h, id), "{id} must stay");
    }
    assert!(!crate::ribbon::qat::is_enabled(h.state(), "file.save"), "Save on the Quick Access Toolbar");
    assert!(!crate::ribbon::qat::is_enabled(h.state(), "edit.undo"), "Undo on the Quick Access Toolbar");
    assert!(!crate::ribbon::qat::is_enabled(h.state(), "app.pasteSpecial"), "a picker for an edit on the Quick Access Toolbar");
    // The same presentation unlocked has them all, so the greying is the lock's.
    let mut open = crate::test_harness::harness(sample(), Services::default());
    open.state_mut().session.execute("edit.select", &json!({"ids": [title]})).unwrap();
    open.run_steps(3);
    for id in CHANGES.iter().filter(|id| !matches!(**id, "edit.undo" | "edit.redo" | "edit.paste")) {
        assert!(enabled(&open, id), "{id} unlocked");
    }
}

#[test]
fn the_ribbon_stays_drawn_with_its_tabs_and_its_editing_buttons_greyed() {
    let mut h = locked();
    for tab in ["Home", "Insert", "Design", "Transitions", "Animations", "Slide Show", "Review", "View"] {
        assert!(h.query_all_by_label(tab).next().is_some(), "the {tab} tab is still there");
    }
    let bold: Vec<_> = h.query_all_by_label_contains("Bold").collect();
    assert!(!bold.is_empty(), "Bold is on the Home tab");
    assert!(bold.iter().all(|n| n.accesskit_node().is_disabled()), "Bold is greyed");
    assert!(h.query_all_by_label("Paste").all(|n| n.accesskit_node().is_disabled()), "Paste is greyed");
    assert!(h.query_all_by_label("Copy").any(|n| !n.accesskit_node().is_disabled()), "Copy stays");
    // Collapsed as the host leaves it, one click on a tab opens it again.
    h.state_mut().run("view.collapseRibbon", json!({})).unwrap();
    h.run_steps(2);
    assert!(h.state().ui.ribbon_collapsed);
    h.get_all_by_label("Insert").next().unwrap().click();
    h.run_steps(3);
    assert_eq!(h.state().ui.tab, "Insert", "one click on a tab shows it");
}

#[test]
fn typing_paste_undo_and_a_dropped_picture_through_egui_change_nothing() {
    let mut h = locked();
    let before = presentation(h.state());
    let title = h.state().session.active().unwrap().doc.slides[0].shapes[0].id.0;
    // In the title's text, where the caret can go.
    h.state_mut().session.execute("text.edit", &json!({"id": title})).unwrap();
    h.run_steps(2);
    h.event(egui::Event::Text("typed".into()));
    h.key_press(egui::Key::Backspace);
    h.key_press(egui::Key::Enter);
    h.event(egui::Event::Paste("pasted".into()));
    h.run_steps(2);
    // On the slide with a shape selected: delete, nudge, paste, undo, redo, duplicate.
    h.state_mut().session.execute("text.exit", &json!({})).unwrap();
    h.state_mut().session.execute("edit.select", &json!({"ids": [title]})).unwrap();
    h.run_steps(1);
    h.key_press(egui::Key::Delete);
    h.key_press(egui::Key::ArrowRight);
    h.event(egui::Event::Text("x".into()));
    h.event(egui::Event::Paste("pasted".into()));
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    h.key_press_modifiers(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, egui::Key::Z);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::D);
    h.run_steps(2);
    // A picture dropped on the window.
    let png = deckcraft_render::Image { width: 2, height: 2, pixels: [255, 0, 0, 255].repeat(4) }.to_png();
    h.state_mut().open_or_insert_bytes("dropped.png", png);
    h.run_steps(2);
    assert!(presentation(h.state()) == before, "egui input changed the locked presentation");
    assert!(!h.state().session.active().unwrap().is_dirty());
}

/// The page that keeps the files, and an app it hosts with `name` open in it.
fn hosted(name: &str) -> (Harness, Arc<ScriptedFiles>) {
    let files = Arc::new(ScriptedFiles::new().in_browser().hosted().saving_suggested());
    let installed = files.clone();
    let mut h = crate::test_harness::harness_with(Session::new(), Services::default(), egui_kittest::Harness::builder(), move |platform| {
        platform.host = platform.host.with_files(installed)
    });
    h.state_mut().start_for_host().unwrap();
    let mut s = Session::with_new();
    s.execute("slide.new", &json!({})).unwrap();
    let pptx = deckcraft_engine::cmd::file::save_bytes(&s.doc().unwrap().doc, "pptx").unwrap();
    h.state_mut().open_from_host(Some(name), &pptx).unwrap();
    (h, files)
}

/// What the page was handed: (name, Save As).
fn handed(files: &ScriptedFiles) -> Vec<(String, bool)> {
    files.requests().into_iter().map(|r| (r.file_name.unwrap_or_default(), r.save_as)).collect()
}

#[test]
fn save_and_a_save_as_or_export_under_its_own_name_never_reach_the_page() {
    let (mut h, files) = hosted("Lecture 3.pptx");
    let app = h.state_mut();
    app.run("file.viewOnly", json!({})).unwrap();
    // Ctrl+S, the Save command, a Save As as PowerPoint and an export as PowerPoint, which are
    // the same name.
    app.save();
    assert!(app.run("file.save", json!({})).is_err());
    app.save_as_dialog("pptx");
    assert!(!app.export_as("pptx", json!({})));
    assert!(handed(&files).is_empty(), "the page was handed the presentation's file: {:?}", handed(&files));
    // A Save As under a new name is a copy, as an export is.
    app.save_as_dialog("deckcraft");
    assert!(app.export_as("pdf", json!({})));
    assert_eq!(handed(&files), [("Lecture 3.deckcraft".to_string(), true), ("Lecture 3.pdf".to_string(), false)]);
    assert!(app.run("slide.new", json!({})).is_err(), "still view only after the copy");
    // The copy is the presentation's file now, but the name the page sent stays locked: a Save
    // As or an export under it never reaches the page.
    app.save_as_dialog("pptx");
    assert!(!app.export_as("pptx", json!({})));
    let handed = handed(&files);
    assert!(!handed.iter().any(|(name, _)| name == "Lecture 3.pptx"), "the page was handed the original's name: {handed:?}");
}

/// The page sent its name in capitals: a Save As as PowerPoint names the copy with a lower-case
/// extension, which a host that stores names without regard to case would put in its place.
#[test]
fn a_save_as_under_the_pages_name_in_another_case_never_reaches_the_page() {
    for opened in ["Lecture 3.PPTX", "LECTURE 3.pptx"] {
        let (mut h, files) = hosted(opened);
        let app = h.state_mut();
        app.run("file.viewOnly", json!({})).unwrap();
        app.save_as_dialog("pptx");
        app.save_as_dialog("deckcraft");
        app.save_as_dialog("pptx");
        assert!(!app.export_as("pptx", json!({})));
        let handed = handed(&files);
        assert!(!handed.iter().any(|(name, _)| name.eq_ignore_ascii_case(opened)), "{opened}: the page was handed {handed:?}");
    }
}

/// Two spellings of one accented name (composed `é`, and `e` with a combining accent), in
/// either case, are the same file to a host's store: the lock's name check says so.
#[test]
fn the_save_name_check_folds_case_and_unicode_normalisation() {
    let composed = "Caf\u{e9} r\u{e9}sum\u{e9}.pptx";
    let decomposed = "Cafe\u{301} re\u{301}sume\u{301}.pptx";
    assert_ne!(composed, decomposed);
    assert!(crate::app::files::same_file_name(composed, decomposed));
    assert!(crate::app::files::same_file_name(composed, &decomposed.to_uppercase()));
    assert!(crate::app::files::same_file_name("Lecture 3.PPTX", "lecture 3.pptx"));
    assert!(!crate::app::files::same_file_name("Caf\u{e9}.pptx", "Cafe.pptx"), "an accent still counts");
    assert!(!crate::app::files::same_file_name("Lecture 3.pptx", "Lecture 3.deckcraft"));
}

/// The same saves unlocked reach the page, so their absence above is the lock's.
#[test]
fn unlocked_save_and_save_as_reach_the_page() {
    let (mut h, files) = hosted("Lecture 3.pptx");
    let app = h.state_mut();
    app.session.execute("slide.new", &json!({})).unwrap();
    app.save();
    app.save_as_dialog("pptx");
    assert_eq!(handed(&files), [("Lecture 3.pptx".to_string(), false), ("Lecture 3.pptx".to_string(), true)]);
}

/// Under the lock there is no File tab, no command search and no Close or Open, and no key
/// brings them back: not Alt+F, not the palette's Cmd+Shift+P, not Escape out of the reading
/// view the host may leave it in.
#[test]
fn the_file_tab_and_the_command_search_are_not_there_and_no_key_brings_them_back() {
    let mut h = locked();
    let gone = |h: &Harness| {
        assert!(h.query_all_by_label("File").next().is_none(), "the File tab is drawn");
        assert!(h.query_all_by_label_contains("Search commands").next().is_none(), "the command search is drawn");
        assert!(h.state().backstage.is_none(), "the File tab's view is open");
        assert!(!h.state().palette_open, "the command search is open");
    };
    gone(&h);
    for id in crate::app::catalog::VIEW_ONLY_HIDES {
        assert!(!enabled(&h, id), "{id} is offered");
        assert!(h.state_mut().run(id, json!({})).is_err(), "{id} ran");
        h.run_steps(2);
        gone(&h);
    }
    h.key_press_modifiers(egui::Modifiers::ALT, egui::Key::F);
    h.key_press_modifiers(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, egui::Key::P);
    h.run_steps(2);
    gone(&h);
    // The reading view, then Escape back to the slides: the ribbon, still without them.
    h.state_mut().run("view.reading", json!({})).unwrap();
    h.run_steps(2);
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(h.state().show.is_none(), "Escape leaves the reading view");
    gone(&h);
    // Even a File view or a search opened from inside goes away.
    let key = h.state().docs_key();
    h.state_mut().backstage = Some(crate::backstage::Backstage::new(crate::backstage::Page::Home, key));
    h.state_mut().palette_open = true;
    h.run_steps(2);
    gone(&h);
}

/// The same app unlocked has both, so their absence is the lock's.
#[test]
fn unlocked_the_file_tab_and_the_command_search_are_there() {
    let mut h = crate::test_harness::harness(sample(), Services::default());
    h.run_steps(3);
    assert!(h.query_all_by_label("File").next().is_some());
    assert!(h.query_all_by_label_contains("Search commands").next().is_some());
}

/// The page hears whether its file opened. A presentation is `Ok`, bytes that are no
/// presentation at all are an `Err`, and the presentation shown before stays.
#[test]
fn a_file_from_the_page_says_whether_it_opened() {
    let (mut h, _) = hosted("deck.pptx");
    let app = h.state_mut();
    let shown = app.session.active().unwrap().uid;
    let refused = app.open_from_host(Some("junk.pptx"), b"PK\x03\x04 not a presentation");
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(app.session.active().unwrap().uid, shown, "the presentation shown before stays");
}
