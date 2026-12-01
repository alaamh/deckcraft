//! The view-only lock (`file.viewOnly`, `view_only.rs`): with it on, every way of changing the
//! presentation is refused and the presentation stays exactly as it was; reading, selecting,
//! copying, finding, moving between slides, the show and exporting still work; and nothing can
//! lift it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::{Value, json};

use crate::{EngineError, Mods, PointerEvent, PointerKind, Session, command_specs, sample};

const LOCKED: &str = "the presentation is view only";

/// Every command the lock lets run: they read, select, move between slides and presentations,
/// play, copy, export or open. Any other command must be refused while the lock is on, so a
/// command added to the registry is either refused or added here on purpose.
const LET_THROUGH: &[&str] = &[
    // Selecting and copying.
    "edit.copy",
    "edit.deselect",
    "edit.select",
    "edit.selectAll",
    "selection.select",
    "slide.selectRange",
    "slide.selectSlides",
    "table.selectCells",
    "text.edit",
    "text.exit",
    "text.move",
    "text.select",
    "text.selectAll",
    "text.selectParagraph",
    "text.selectWord",
    "format.painter",
    "animation.painter",
    // Moving between slides, comments, views and presentations.
    "slide.first",
    "slide.go",
    "slide.last",
    "slide.next",
    "slide.previous",
    "comment.next",
    "comment.prev",
    "view.slideMaster",
    "view.closeMaster",
    "window.next",
    // The show and media playback.
    "show.fromStart",
    "show.fromCurrent",
    "media.play",
    "media.pause",
    "media.toggle",
    "media.stop",
    "media.seek",
    "media.gifPlay",
    // Files: open, close, export, a copy under another name (never over the presentation's file).
    "file.new",
    "file.open",
    "file.openBytes",
    "file.adopt",
    "file.close",
    "file.export",
    "file.saveAs",
    "file.saveTemplate",
    "file.recovery.save",
    "file.recovery.open",
    "file.recovery.discard",
    "file.viewOnly",
    // The app's own settings, not the presentation's.
    "font.add",
    "font.rescan",
    "text.autocorrect",
    "review.addToDictionary",
    "review.endCompare",
    // Questions.
    "animation.get",
    "animation.list",
    "commands.list",
    "comment.list",
    "design.ideas",
    "design.themes",
    "design.variants",
    "document.inspect",
    "file.info",
    "file.recovery.list",
    "file.render",
    "file.saveBytes",
    "file.templates",
    "font.used",
    "format.ruler",
    "format.state",
    "guide.list",
    "insert.icons",
    "media.info",
    "picture.recolors",
    "picture.styles",
    "review.accessibility",
    "review.dictionary",
    "review.revisions",
    "review.spelling",
    "review.thesaurus",
    "shape.inspect",
    "shape.points",
    "shape.presets",
    "shape.sites",
    "slide.actions",
    "slide.colorAt",
    "slide.inspect",
    "slide.reuseList",
    "smartArt.nodes",
    "text.find",
    "text.get",
    "transition.list",
];

/// The sample deck with a text box added and a slide added then undone (so there is an edit to
/// undo and one to redo), locked as a host locks it after opening. Returns the box's id.
fn locked() -> (Session, u64) {
    let mut s = Session::new();
    sample::open_sample(&mut s).unwrap();
    s.execute("slide.go", &json!({"index": 0})).unwrap();
    let id = s.execute("shape.insert", &json!({"preset": "rect", "rect": [100, 100, 200, 100], "text": "Box"})).unwrap()["id"].as_u64().unwrap();
    s.execute("slide.new", &json!({"layout": "titleOnly", "title": "Undone"})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("slide.go", &json!({"index": 0})).unwrap();
    let answer = s.execute("file.viewOnly", &json!({})).unwrap();
    assert_eq!(answer, json!({"viewOnly": true}), "the answer the host's set-up reads");
    (s, id)
}

fn presentation(s: &Session) -> deckcraft_model::Presentation {
    (*s.doc().unwrap().doc).clone()
}

/// `id` with `p` is refused as view only, and the presentation is as it was.
fn refused(s: &mut Session, id: &str, p: Value) {
    let before = presentation(s);
    match s.execute(id, &p) {
        Err(EngineError::Disabled(cmd, why)) => {
            assert_eq!(cmd, id);
            assert_eq!(why, LOCKED, "{id} {p}");
        }
        other => panic!("{id} {p} must be refused as view only, got {other:?}"),
    }
    assert!(presentation(s) == before, "{id} {p} changed the presentation");
}

/// Why the ribbon greys command `id` (`commands.list`, what every host reads).
fn reason(s: &Session, id: &str) -> Option<String> {
    s.commands().into_iter().find(|c| c.id == id).and_then(|c| c.disabled_reason)
}

fn shape_box(s: &Session, id: u64) -> [f64; 4] {
    let st = s.doc().unwrap();
    let sh = st.shape(deckcraft_model::ShapeId(id as u32)).unwrap();
    let x = sh.xfrm.unwrap();
    [x.x, x.y, x.w, x.h]
}

fn press(s: &mut Session, kind: PointerKind, x: f64, y: f64) -> crate::Result<Value> {
    s.pointer(PointerEvent { kind, x, y, mods: Mods::default(), tol: 4.0, pressure: None })
}

#[test]
fn the_host_turns_it_on_and_nothing_turns_it_off() {
    let (mut s, _) = locked();
    // Asked again (a second set-up), the answer is the same.
    assert_eq!(s.execute("file.viewOnly", &json!({})).unwrap(), json!({"viewOnly": true}));
    // No parameter lifts it.
    for p in [json!({"on": false}), json!({"off": true}), json!({"on": false, "password": ""})] {
        assert!(s.execute("file.viewOnly", &p).is_err(), "{p} must not lift the lock");
    }
    refused(&mut s, "text.set", json!({"text": "still locked"}));
    // Not by closing the presentation and opening another, nor a new one: the lock is the
    // session's, whatever the file says.
    let bytes = s.execute("file.saveBytes", &json!({"format": "pptx"})).unwrap()["data"].as_str().unwrap().to_string();
    s.execute("file.close", &json!({})).unwrap();
    s.execute("file.openBytes", &json!({"name": "Again.pptx", "data": bytes})).unwrap();
    refused(&mut s, "slide.new", json!({}));
    s.execute("file.new", &json!({})).unwrap();
    refused(&mut s, "slide.new", json!({}));
    refused(&mut s, "shape.insert", json!({"preset": "rect", "rect": [0, 0, 10, 10]}));
}

#[test]
fn every_command_that_changes_the_presentation_is_refused() {
    let (mut s, id) = locked();
    s.execute("edit.select", &json!({"ids": [id]})).unwrap();
    let mut checked = 0;
    for spec in command_specs() {
        if LET_THROUGH.contains(&spec.id) {
            continue;
        }
        // Refused before it looks at its parameters: no parameters can get it through.
        for p in [json!({}), json!({"ids": [id], "id": id, "text": "x", "index": 0, "from": 1, "to": 0, "path": "x.pptx"})] {
            refused(&mut s, spec.id, p);
        }
        checked += 1;
    }
    assert!(checked > 200, "only {checked} commands checked");
}

#[test]
fn the_registry_is_classified_and_the_ribbon_is_told_why() {
    let (s, _) = locked();
    let mut unclassified = vec![];
    for info in s.commands() {
        let let_through = LET_THROUGH.contains(&info.id);
        let greyed = info.disabled_reason.as_deref() == Some(LOCKED);
        if let_through == greyed {
            unclassified.push(info.id);
        }
        if greyed {
            assert!(!info.enabled, "{} must be greyed", info.id);
        }
    }
    assert!(unclassified.is_empty(), "neither refused nor let through on purpose: {unclassified:?}");
    for id in LET_THROUGH {
        assert!(command_specs().iter().any(|c| c.id == *id), "{id} is not a command");
    }
}

#[test]
fn typing_paste_and_the_keys_change_nothing() {
    let (mut s, id) = locked();
    s.execute("edit.select", &json!({"ids": [id]})).unwrap();
    let before = presentation(&s);
    // Typing on a selected shape, the keys that delete or nudge it, the input method.
    assert!(s.type_text("typed").is_err());
    s.execute("text.exit", &json!({})).unwrap();
    s.execute("edit.select", &json!({"ids": [id]})).unwrap();
    for key in ["Delete", "Backspace", "ArrowRight", "ArrowDown"] {
        assert!(s.key(key, Mods::default()).is_err(), "{key} on a selected shape");
    }
    for (key, mods) in [("d", Mods { cmd: true, ..Default::default() }), ("x", Mods { cmd: true, ..Default::default() })] {
        let _ = s.key(key, mods);
    }
    // In the text, where the caret can go but nothing can be typed.
    s.execute("text.edit", &json!({"id": id})).unwrap();
    s.execute("text.selectAll", &json!({})).unwrap();
    assert!(s.type_text("over").is_err());
    for key in ["Enter", "Backspace", "Delete", "Tab"] {
        assert!(s.key(key, Mods::default()).is_err(), "{key} in text");
    }
    assert!(s.compose_text("か", None).is_err());
    assert!(s.commit_text("漢").is_err());
    assert!(s.delete_surrounding(1, 0, false).is_err());
    // Copy works; every paste is refused.
    let copied = s.execute("edit.copy", &json!({})).unwrap();
    assert_eq!(copied["text"], "Box", "copying the selected text still works");
    refused(&mut s, "edit.paste", json!({}));
    refused(&mut s, "edit.pasteText", json!({"text": "pasted"}));
    refused(&mut s, "edit.pasteSpecial", json!({"as": "text"}));
    refused(&mut s, "edit.cut", json!({}));
    s.execute("text.exit", &json!({})).unwrap();
    refused(&mut s, "edit.paste", json!({}));
    refused(&mut s, "edit.duplicate", json!({}));
    assert!(presentation(&s) == before, "typing, keys or paste changed the presentation");
}

#[test]
fn dragging_with_the_pointer_moves_and_sizes_nothing() {
    let (mut s, id) = locked();
    let before = presentation(&s);
    let start = shape_box(&s, id);
    // A press selects the shape: selecting still works.
    press(&mut s, PointerKind::Down, 200.0, 150.0).unwrap();
    assert_eq!(s.doc().unwrap().selection.shapes.iter().map(|x| u64::from(x.0)).collect::<Vec<_>>(), vec![id]);
    let _ = press(&mut s, PointerKind::Drag, 230.0, 170.0);
    let _ = press(&mut s, PointerKind::Drag, 260.0, 190.0);
    let _ = press(&mut s, PointerKind::Up, 260.0, 190.0);
    assert_eq!(shape_box(&s, id), start, "the drag moved the shape");
    // The corner handle.
    let _ = press(&mut s, PointerKind::Down, 300.0, 200.0);
    let _ = press(&mut s, PointerKind::Drag, 350.0, 260.0);
    let _ = press(&mut s, PointerKind::Up, 350.0, 260.0);
    assert_eq!(shape_box(&s, id), start, "the handle sized the shape");
    // A shape tool draws nothing.
    s.set_tool(crate::ToolKind::Shape { preset: "rect".into() });
    let _ = press(&mut s, PointerKind::Down, 500.0, 300.0);
    let _ = press(&mut s, PointerKind::Drag, 600.0, 380.0);
    let _ = press(&mut s, PointerKind::Up, 600.0, 380.0);
    assert!(presentation(&s) == before, "a pointer gesture changed the presentation");
    assert!(s.doc().unwrap().history.undo.len() == 1, "a refused gesture left an undo step");
}

#[test]
fn slide_reorder_text_edits_and_undo_of_earlier_edits_are_refused() {
    let (mut s, id) = locked();
    refused(&mut s, "slide.move", json!({"from": 1, "to": 0}));
    refused(&mut s, "slide.delete", json!({"index": 1}));
    refused(&mut s, "slide.duplicate", json!({"index": 1}));
    refused(&mut s, "slide.hide", json!({}));
    refused(&mut s, "section.add", json!({"name": "A", "at": 0}));
    refused(&mut s, "text.set", json!({"id": id, "text": "Changed"}));
    refused(&mut s, "text.replace", json!({"find": "Box", "replace": "Bin", "all": true}));
    refused(&mut s, "slide.notes", json!({"text": "notes"}));
    refused(&mut s, "comment.add", json!({"text": "a comment"}));
    refused(&mut s, "file.properties", json!({"title": "Renamed"}));
    // The edits made before the lock stay as they are.
    let undo = s.doc().unwrap().history.undo.len();
    let redo = s.doc().unwrap().history.redo.len();
    assert!(undo > 0 && redo > 0, "the set-up left an edit to undo and one to redo");
    refused(&mut s, "edit.undo", json!({}));
    refused(&mut s, "edit.redo", json!({}));
    assert_eq!((s.doc().unwrap().history.undo.len(), s.doc().unwrap().history.redo.len()), (undo, redo));
}

#[test]
fn save_and_a_save_as_over_the_presentation_are_refused_a_copy_is_not() {
    let dir = std::env::temp_dir().join(format!("deckcraft-view-only-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let own = dir.join("Deck.pptx");
    let own_s = own.to_string_lossy().to_string();
    let mut s = Session::new();
    sample::open_sample(&mut s).unwrap();
    s.execute("file.saveAs", &json!({"path": own_s})).unwrap();
    let on_disk = std::fs::read(&own).unwrap();
    s.execute("file.viewOnly", &json!({})).unwrap();
    refused(&mut s, "file.save", json!({}));
    refused(&mut s, "file.save", json!({"path": own_s}));
    refused(&mut s, "file.saveAs", json!({"path": own_s}));
    refused(&mut s, "file.saveAs", json!({"path": own_s, "format": "deckcraft"}));
    // The same file under another spelling.
    let other_spelling = dir.join(".").join("Deck.pptx").to_string_lossy().to_string();
    refused(&mut s, "file.saveAs", json!({"path": other_spelling}));
    refused(&mut s, "file.saveTemplate", json!({"path": own_s}));
    refused(&mut s, "file.export", json!({"path": own_s, "format": "pdf"}));
    refused(&mut s, "file.revert", json!({}));
    assert_eq!(std::fs::read(&own).unwrap(), on_disk, "the presentation's file was written");
    // Export and a copy under a new name still work, and the lock stays on the copy.
    let pdf = dir.join("Deck.pdf");
    s.execute("file.export", &json!({"path": pdf.to_string_lossy(), "format": "pdf"})).unwrap();
    assert!(std::fs::metadata(&pdf).unwrap().len() > 0);
    let copy = dir.join("Copy.pptx");
    s.execute("file.saveAs", &json!({"path": copy.to_string_lossy()})).unwrap();
    assert!(std::fs::metadata(&copy).is_ok());
    refused(&mut s, "file.save", json!({}));
    refused(&mut s, "slide.new", json!({}));
    // The copy moved the presentation's path; its original file stays locked by every route.
    refused(&mut s, "file.export", json!({"path": own_s, "format": "pdf"}));
    refused(&mut s, "file.export", json!({"path": own_s, "format": "pptx"}));
    refused(&mut s, "file.saveAs", json!({"path": own_s}));
    refused(&mut s, "file.saveTemplate", json!({"path": own_s}));
    refused(&mut s, "file.saveAs", json!({"path": other_spelling}));
    assert_eq!(std::fs::read(&own).unwrap(), on_disk, "the original file was written after a Save As copy");
    // And a file opened after the lock is locked from the start.
    let later = dir.join("Later.pptx");
    let mut writer = Session::new();
    sample::open_sample(&mut writer).unwrap();
    writer.execute("file.saveAs", &json!({"path": later.to_string_lossy()})).unwrap();
    let later_bytes = std::fs::read(&later).unwrap();
    s.execute("file.open", &json!({"path": later.to_string_lossy()})).unwrap();
    s.execute("file.saveAs", &json!({"path": dir.join("Later copy.pptx").to_string_lossy()})).unwrap();
    refused(&mut s, "file.export", json!({"path": later.to_string_lossy(), "format": "pdf"}));
    assert_eq!(std::fs::read(&later).unwrap(), later_bytes);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The working-directory test below, run in a process of its own: it changes the process's
/// working directory, which tests running beside it in the same process would see.
#[test]
fn a_file_opened_by_a_relative_path_stays_locked_after_the_working_directory_moves() {
    let name = "tests_view_only::relative_path_lock_in_its_own_process";
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--ignored", "--test-threads", "1"])
        .env("DECKCRAFT_CWD_TEST", "1")
        .output()
        .unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{said}");
    assert!(said.contains("1 passed"), "the child process ran no test: {said}");
}

/// A presentation opened by a relative path, locked, then copied with Save As: a later change of
/// the working directory must not free its original file (the lock keeps the resolved path).
/// Run only by the test above, in its own process.
#[test]
#[ignore = "changes the process's working directory; run in its own process by a_file_opened_by_a_relative_path_stays_locked_after_the_working_directory_moves"]
fn relative_path_lock_in_its_own_process() {
    assert!(std::env::var_os("DECKCRAFT_CWD_TEST").is_some(), "run only in its own process");
    let dir = std::env::temp_dir().join(format!("deckcraft-view-only-rel-{}", std::process::id()));
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let own = dir.join("Deck.pptx");
    let mut writer = Session::new();
    sample::open_sample(&mut writer).unwrap();
    writer.execute("file.saveAs", &json!({"path": own.to_string_lossy()})).unwrap();
    let on_disk = std::fs::read(&own).unwrap();
    let was = std::env::current_dir().unwrap();
    std::env::set_current_dir(&dir).unwrap();
    let mut s = Session::new();
    s.execute("file.open", &json!({"path": "Deck.pptx"})).unwrap();
    s.execute("file.viewOnly", &json!({})).unwrap();
    s.execute("file.saveAs", &json!({"path": elsewhere.join("Copy.pptx").to_string_lossy()})).unwrap();
    std::env::set_current_dir(&elsewhere).unwrap();
    let export = s.execute("file.export", &json!({"path": own.to_string_lossy(), "format": "pdf"}));
    std::env::set_current_dir(was).unwrap();
    assert!(matches!(export, Err(EngineError::Disabled(..))), "the original was written after the working directory moved: {export:?}");
    assert_eq!(std::fs::read(&own).unwrap(), on_disk);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reading_selecting_copying_finding_navigation_and_export_still_work() {
    let (mut s, id) = locked();
    let before = presentation(&s);
    let slides = before.slides.len();
    s.execute("slide.next", &json!({})).unwrap();
    assert_eq!(s.doc().unwrap().selection.slide, 1);
    s.execute("slide.last", &json!({})).unwrap();
    assert_eq!(s.doc().unwrap().selection.slide, slides - 1);
    s.execute("slide.go", &json!({"index": 0})).unwrap();
    s.execute("slide.selectSlides", &json!({"indices": [0, 1]})).unwrap();
    s.execute("slide.go", &json!({"index": 0})).unwrap();
    s.execute("edit.selectAll", &json!({})).unwrap();
    assert!(!s.doc().unwrap().selection.shapes.is_empty());
    s.execute("selection.select", &json!({"id": id})).unwrap();
    assert_eq!(s.execute("edit.copy", &json!({})).unwrap()["text"], "Box");
    s.execute("text.edit", &json!({"id": id})).unwrap();
    s.execute("text.selectWord", &json!({})).unwrap();
    s.execute("text.move", &json!({"to": "end"})).unwrap();
    s.execute("text.exit", &json!({})).unwrap();
    let found = s.execute("text.find", &json!({"text": "aurora"})).unwrap();
    assert!(found.as_array().is_some_and(|a| !a.is_empty()) || found.get("matches").is_some(), "find: {found}");
    s.execute("text.get", &json!({"id": id})).unwrap();
    s.execute("slide.inspect", &json!({})).unwrap();
    s.execute("document.inspect", &json!({})).unwrap();
    s.execute("file.info", &json!({})).unwrap();
    s.execute("review.spelling", &json!({})).unwrap();
    assert!(s.execute("file.render", &json!({"slide": 0})).unwrap()["png"].as_str().is_some_and(|p| !p.is_empty()));
    assert!(s.execute("file.saveBytes", &json!({"format": "pptx"})).unwrap()["bytes"].as_u64().is_some_and(|n| n > 0));
    s.execute("show.fromStart", &json!({})).unwrap();
    s.execute("view.slideMaster", &json!({})).unwrap();
    s.execute("view.closeMaster", &json!({})).unwrap();
    assert!(presentation(&s) == before, "reading changed the presentation");
    assert!(reason(&s, "edit.copy").is_none() && reason(&s, "slide.next").is_none());
    assert_eq!(reason(&s, "format.bold").as_deref(), Some(LOCKED));
}

/// A command the lock lets through that would still change something (picking a hidden object
/// in the Selection Pane shows it; editing a shape with no text gives it a text body) is put
/// back and refused after it ran.
#[test]
fn a_let_through_command_that_would_change_the_presentation_is_put_back() {
    let mut s = Session::with_new();
    s.execute("slide.new", &json!({"layout": "blank"})).unwrap();
    let hidden = s.execute("shape.insert", &json!({"preset": "rect", "rect": [10, 10, 50, 50]})).unwrap()["id"].as_u64().unwrap();
    s.execute("shape.visible", &json!({"id": hidden, "visible": false})).unwrap();
    let bare = s.execute("shape.insert", &json!({"preset": "rect", "rect": [100, 10, 50, 50]})).unwrap()["id"].as_u64().unwrap();
    // A shape with no text body at all, as one read from a file can be.
    s.edit(|doc, sel| {
        let shapes = crate::shapes_mut(doc, sel).unwrap();
        deckcraft_model::find_shape_mut(shapes, deckcraft_model::ShapeId(bare as u32)).unwrap().text = None;
        Ok(())
    })
    .unwrap();
    s.execute("file.viewOnly", &json!({})).unwrap();
    let undo = s.doc().unwrap().history.undo.len();
    refused(&mut s, "selection.select", json!({"id": hidden}));
    refused(&mut s, "text.edit", json!({"id": bare}));
    assert_eq!(s.doc().unwrap().history.undo.len(), undo, "a refused command left an undo step");
    // Picking a visible one still selects it.
    s.execute("selection.select", &json!({"id": bare})).unwrap();
    assert_eq!(s.doc().unwrap().selection.shapes.len(), 1);
}

/// The text host types, pastes, composes and deletes through `Session::replace_text_range`, not
/// through a command: every kind of replacement is refused under the lock and changes nothing.
#[test]
fn the_text_hosts_replacements_change_nothing() {
    let (mut s, id) = locked();
    s.execute("text.edit", &json!({"id": id})).unwrap();
    let before = presentation(&s);
    for kind in [
        crate::TextReplaceKind::Typed,
        crate::TextReplaceKind::Pasted,
        crate::TextReplaceKind::Composing,
        crate::TextReplaceKind::Committed,
        crate::TextReplaceKind::Deleted,
    ] {
        let history = s.doc().unwrap().history.undo.len();
        // Refused by the text host's own guard, before any edit is tried (not only by
        // `Session::edit` underneath, which would answer for "edit").
        match s.replace_text_range(0..1, "x", kind) {
            Err(EngineError::Disabled(at, why)) => {
                assert_eq!(at, "text.replaceRange", "{kind:?}");
                assert_eq!(why, LOCKED, "{kind:?}");
            }
            other => panic!("{kind:?} must be refused as view only, got {other:?}"),
        }
        assert!(presentation(&s) == before, "{kind:?} changed the presentation");
        assert_eq!(s.doc().unwrap().history.undo.len(), history, "{kind:?} left an undo step");
        assert!(s.doc().unwrap().composition.is_none(), "{kind:?} left a composition");
    }
}

/// Text edited before the lock and cancelled after it: a cancel puts the text back as it was when
/// the editing began, which would undo an edit, so under the lock it puts nothing back.
#[test]
fn cancelling_an_edit_begun_before_the_lock_changes_nothing() {
    let mut s = Session::new();
    sample::open_sample(&mut s).unwrap();
    s.execute("slide.go", &json!({"index": 0})).unwrap();
    let id = s.execute("shape.insert", &json!({"preset": "rect", "rect": [100, 100, 200, 100], "text": "Box"})).unwrap()["id"].as_u64().unwrap();
    s.execute("text.edit", &json!({"id": id})).unwrap();
    s.replace_text_range(0..0, "typed ", crate::TextReplaceKind::Typed).unwrap();
    s.execute("file.viewOnly", &json!({})).unwrap();
    let before = presentation(&s);
    s.finish_text_edit_session(true).unwrap();
    assert!(presentation(&s) == before, "the cancel put back text under the lock");
}

/// A pointer event with the hit the canvas already found (`Session::pointer_with_hit`) is held to
/// the lock as `Session::pointer` is: a drag moves nothing.
#[test]
fn a_drag_with_a_given_hit_moves_nothing() {
    let (mut s, id) = locked();
    s.execute("edit.select", &json!({"ids": [id]})).unwrap();
    let at = shape_box(&s, id);
    let before = presentation(&s);
    let (x, y) = (at[0] + at[2] / 2.0, at[1] + at[3] / 2.0);
    let hit = s.hit_test(deckcraft_geom::Point::new(x, y), 4.0);
    for (kind, dx) in [(PointerKind::Down, 0.0), (PointerKind::Move, 40.0), (PointerKind::Move, 80.0), (PointerKind::Up, 80.0)] {
        let _ = s.pointer_with_hit(PointerEvent { kind, x: x + dx, y, mods: Mods::default(), tol: 4.0, pressure: None }, hit.clone());
    }
    assert_eq!(shape_box(&s, id), at, "the shape moved");
    assert!(presentation(&s) == before, "the drag changed the presentation");
}

/// One slide of a view-only presentation saved as a presentation of its own (`file.saveBytes`
/// with `slide`): a host's "Download this slide" for a perfect paste into PowerPoint. The copy
/// holds that slide alone, with its look; the presentation shown is not changed.
#[test]
fn one_slide_saves_as_a_presentation_of_its_own() {
    let (mut s, _) = locked();
    let before = presentation(&s);
    let count = before.slides.len();
    assert!(count > 1, "the sample has several slides");
    s.execute("slide.go", &json!({"index": 1})).unwrap();
    let wanted = s.execute("slide.inspect", &json!({})).unwrap();
    // The current slide ("current"), and any slide by its index.
    for p in [json!({"format": "pptx", "slide": "current"}), json!({"format": "pptx", "slide": 1})] {
        let out = s.execute("file.saveBytes", &p).unwrap();
        assert_eq!(out["slides"], json!(1), "{p}: {out}");
        let data = out["data"].as_str().unwrap().to_string();
        let mut copy = Session::new();
        copy.execute("file.openBytes", &json!({"name": "One.pptx", "data": data})).unwrap();
        let doc = presentation(&copy);
        assert_eq!(doc.slides.len(), 1, "{p}");
        assert_eq!(doc.slide_size, before.slide_size);
        let got = copy.execute("slide.inspect", &json!({})).unwrap();
        assert_eq!(got["shapes"].as_array().map(Vec::len), wanted["shapes"].as_array().map(Vec::len), "{p}");
    }
    // Out of range, or not a slide: refused, never the whole presentation.
    assert!(s.execute("file.saveBytes", &json!({"format": "pptx", "slide": count})).is_err());
    assert!(s.execute("file.saveBytes", &json!({"format": "pptx", "slide": "all"})).is_err());
    // Without `slide`, the whole presentation as before, with no `slides` count.
    let whole = s.execute("file.saveBytes", &json!({"format": "pptx"})).unwrap();
    assert!(whole.get("slides").is_none());
    assert!(presentation(&s) == before, "saving one slide changed the presentation");
}
