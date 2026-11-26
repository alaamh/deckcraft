//! The view-only lock in the app (`file.viewOnly`, `deckcraft_engine::view_only`): the ribbon
//! stays and greys every change; typing, paste, undo and a dropped file through egui change
//! nothing; Save and a Save As over the presentation never reach the page that keeps the files.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::cell::RefCell;
use std::rc::Rc;

use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

use super::*;

/// The sample deck in the app, locked as a host locks it after opening.
fn locked_app(services: Services) -> SlideApp {
    let mut s = Session::new();
    deckcraft_engine::sample::open_sample(&mut s).unwrap();
    s.execute("slide.go", &json!({"index": 0})).unwrap();
    let mut app = SlideApp::new(s, services);
    assert_eq!(app.run("file.viewOnly", json!({})).unwrap(), json!({"viewOnly": true}));
    app
}

fn presentation(app: &SlideApp) -> deckcraft_model::Presentation {
    (*app.session.active().unwrap().doc).clone()
}

fn harness(app: SlideApp) -> egui_kittest::Harness<'static, SlideApp> {
    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_ui_state(
        |ui, app: &mut SlideApp| {
            app.logic(ui.ctx());
            app.ui(ui);
        },
        app,
    );
    h.run_steps(3);
    h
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
const READS: &[&str] = &[
    "edit.copy",
    "slide.next",
    "view.zoomIn",
    "view.fit",
    "view.reading",
    "view.sorter",
    "view.tab",
    "show.start",
    "app.find",
    "app.exportDialog",
    "app.print",
];

#[test]
fn the_ribbon_greys_every_change_and_keeps_the_rest() {
    let mut app = locked_app(Services::default());
    let title = app.session.active().unwrap().doc.slides[0].shapes[0].id.0;
    app.session.execute("edit.select", &json!({"ids": [title]})).unwrap();
    for id in CHANGES {
        assert!(!ribbon::enabled(&app, id), "{id} must be greyed while view only");
    }
    for id in READS {
        assert!(ribbon::enabled(&app, id), "{id} must stay");
    }
    assert!(!ribbon::qat::is_enabled(&app, "file.save"), "Save on the Quick Access Toolbar");
    assert!(!ribbon::qat::is_enabled(&app, "edit.undo"), "Undo on the Quick Access Toolbar");
    // The same presentation unlocked has them all, so the greying is the lock's.
    let mut s = Session::new();
    deckcraft_engine::sample::open_sample(&mut s).unwrap();
    s.execute("slide.go", &json!({"index": 0})).unwrap();
    s.execute("edit.select", &json!({"ids": [title]})).unwrap();
    let open = SlideApp::new(s, Services::default());
    for id in CHANGES.iter().filter(|id| !matches!(**id, "edit.undo" | "edit.redo" | "edit.paste")) {
        assert!(ribbon::enabled(&open, id), "{id} unlocked");
    }
}

#[test]
fn the_ribbon_stays_drawn_with_its_tabs_and_its_editing_buttons_greyed() {
    let mut h = harness(locked_app(Services::default()));
    for tab in ["Home", "Insert", "Design", "Transitions", "Animations", "Slide Show", "Review", "View"] {
        assert!(h.query_all_by_label(tab).next().is_some(), "the {tab} tab is still there");
    }
    let bold: Vec<_> = h.query_all_by_label_contains("Bold").collect();
    assert!(!bold.is_empty(), "Bold is on the Home tab");
    assert!(bold.iter().all(|n| n.accesskit_node().is_disabled()), "Bold is greyed");
    assert!(h.get_by_label("Paste").accesskit_node().is_disabled(), "Paste is greyed");
    assert!(!h.get_by_label("Copy").accesskit_node().is_disabled(), "Copy stays");
    // Collapsed as the host leaves it, one click on a tab opens it again.
    h.state_mut().run("view.collapseRibbon", json!({})).unwrap();
    h.run_steps(2);
    assert!(h.state().ui.ribbon_collapsed);
    h.get_all_by_label("Insert").next().unwrap().click();
    h.run_steps(2);
    assert!(!h.state().ui.ribbon_collapsed, "one click on a tab opens the ribbon");
}

#[test]
fn typing_paste_undo_and_a_dropped_picture_through_egui_change_nothing() {
    let app = locked_app(Services::default());
    let before = presentation(&app);
    let mut h = harness(app);
    let title = h.state().session.active().unwrap().doc.slides[0].shapes[0].id.0;
    // In the title's text, where the caret can go.
    h.state_mut().session.execute("text.edit", &json!({"id": title})).unwrap();
    h.run_steps(1);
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
    h.state_mut().open_or_insert_bytes("dropped.png", &png);
    h.run_steps(2);
    assert!(presentation(h.state()) == before, "egui input changed the locked presentation");
    assert!(!h.state().session.active().unwrap().is_dirty());
}

/// What the page that keeps the files was handed: (name, Save As).
type Got = Rc<RefCell<Vec<(String, bool)>>>;

#[test]
fn save_and_a_save_as_under_its_own_name_never_reach_the_page() {
    let got: Got = Rc::default();
    let saves = got.clone();
    let services = Services {
        host_save: Some(Box::new(move |name: &str, _: &[u8], save_as: bool| {
            saves.borrow_mut().push((name.to_string(), save_as));
            Ok(())
        })),
        ..Default::default()
    };
    let mut app = SlideApp::new(Session::new(), services);
    app.start_for_host().unwrap();
    let mut s = Session::with_new();
    s.execute("slide.new", &json!({})).unwrap();
    let pptx = deckcraft_engine::cmd::file::save_bytes(&s.doc().unwrap().doc, "pptx").unwrap();
    app.open_from_host(Some("Lecture 3.pptx"), &pptx).unwrap();
    app.run("file.viewOnly", json!({})).unwrap();
    // Ctrl+S, the Save command, and a Save As as PowerPoint, which is the same name.
    app.save();
    assert!(app.run("file.save", json!({})).is_err());
    app.save_as_dialog("pptx");
    assert!(got.borrow().is_empty(), "the page was handed the presentation's file: {:?}", got.borrow());
    // A Save As under a new name is a copy, as an export is.
    app.save_as_dialog("deckcraft");
    assert_eq!(*got.borrow(), vec![("Lecture 3.deckcraft".to_string(), true)]);
    assert!(app.run("slide.new", json!({})).is_err(), "still view only after the copy");
}

/// UPS-12 (Ask AI): under the lock there is no File tab, no command search and no Close or Open,
/// and no key brings them back: not Alt+F, not the palette's Cmd+Shift+P, not Escape out of the
/// reading view the host may leave it in.
#[test]
fn the_file_tab_and_the_command_search_are_not_there_and_no_key_brings_them_back() {
    let mut h = harness(locked_app(Services::default()));
    let gone = |h: &egui_kittest::Harness<'static, SlideApp>| {
        assert!(h.query_all_by_label("File").next().is_none(), "the File tab is drawn");
        assert!(h.query_all_by_label_contains("Search commands").next().is_none(), "the command search is drawn");
        assert!(h.state().backstage.is_none(), "the File tab's view is open");
        assert!(h.state().palette.is_none(), "the command search is open");
    };
    gone(&h);
    for id in crate::ribbon::VIEW_ONLY_HIDES {
        assert!(!ribbon::enabled(h.state(), id), "{id} is offered");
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
    // Even a File view opened from inside goes away.
    h.state_mut().backstage = Some(crate::backstage::Backstage::new(crate::backstage::Page::Home, h.state().docs_key()));
    h.run_steps(2);
    gone(&h);
}

/// The same app unlocked has both, so their absence is the lock's.
#[test]
fn unlocked_the_file_tab_and_the_command_search_are_there() {
    let mut s = Session::new();
    deckcraft_engine::sample::open_sample(&mut s).unwrap();
    let h = harness(SlideApp::new(s, Services::default()));
    assert!(h.query_all_by_label("File").next().is_some());
    assert!(h.query_all_by_label_contains("Search commands").next().is_some());
}

/// UPS-14 (Ask AI): the page hears whether its file opened. A presentation is `Ok`, bytes that
/// are no presentation at all are an `Err`, and the presentation shown before stays.
#[test]
fn a_file_from_the_page_says_whether_it_opened() {
    let mut app = SlideApp::new(Session::new(), Services::default());
    app.start_for_host().unwrap();
    let mut s = Session::with_new();
    s.execute("slide.new", &json!({})).unwrap();
    let pptx = deckcraft_engine::cmd::file::save_bytes(&s.doc().unwrap().doc, "pptx").unwrap();
    assert_eq!(app.open_from_host(Some("deck.pptx"), &pptx), Ok(()));
    let shown = app.session.active().unwrap().uid;
    let refused = app.open_from_host(Some("junk.pptx"), b"PK\x03\x04 not a presentation");
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(app.session.active().unwrap().uid, shown, "the presentation shown before stays");
}
