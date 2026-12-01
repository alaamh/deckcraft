//! The view-only lock (`file.viewOnly`): a host that shows a presentation to someone who may only
//! read it turns the lock on once, right after it opens the presentation. From then on every
//! command that changes the presentation or writes its file is refused with
//! [`EngineError::Disabled`](crate::EngineError::Disabled) and [`VIEW_ONLY`], and the ribbon greys
//! those commands ([`Session::why_disabled`]). Reading, selecting, copying, finding, moving between
//! slides, the slide show, zoom, printing and exporting stay as they were; the ribbon stays.
//!
//! Where it holds, so that no way of editing is missed:
//!
//! - [`Session::execute`] asks [`refusal`] before a command runs: every command that is an undo
//!   step by kind (`CommandSpec::undoable`) except [`READS_THOUGH_UNDOABLE`], every command in
//!   [`EDITS_WITHOUT_UNDO`] (typing through an input method, undo and redo, Save, Revert, Compare),
//!   and a Save As, Save as Template or Export that would write over the presentation's own file.
//! - After a command that was let through, the presentation must be the one it started from: one
//!   that changed it anyway is put back and refused ([`Session::execute`]).
//! - [`Session::edit`], the one way commands and the pointer tools change a presentation, refuses
//!   while the lock is on, and [`Session::pointer`] puts back anything a gesture changed.
//!
//! Who may lift it: nobody. The lock belongs to the session, not to the file: there is no command
//! that turns it off (`file.viewOnly {"on": false}` is refused), nothing a presentation holds is
//! read for it, and it covers every presentation the session opens or creates after it. A host
//! that wants an editor starts a new session (in the browser, a new page load) without it. This
//! differs on purpose from Restrict Editing in WordCraft, which a password stops: the person in
//! front of a view-only viewer must not be able to lift it, so it has no password to know.

use serde_json::Value;

use crate::cmd::CommandSpec;
use crate::{DocState, Session};

/// Why a command is refused while the lock is on.
pub const VIEW_ONLY: &str = "the presentation is view only";

/// Undo steps by kind that only select: picking an object in the Selection Pane. (Picking a
/// hidden one would show it, a change, which the check after the command refuses.)
pub const READS_THOUGH_UNDOABLE: &[&str] = &["selection.select"];

/// Commands that change the presentation, or write it, without being undo steps of their own.
pub const EDITS_WITHOUT_UNDO: &[&str] = &[
    // An input method's text: its composition, its commit and the text it asks to remove.
    "text.compose",
    "text.commit",
    "text.deleteSurrounding",
    // Undo and redo of edits made before the lock.
    "edit.undo",
    "edit.redo",
    // Save writes the presentation's own file; Revert puts the saved one in its place.
    "file.save",
    "file.revert",
    // Compare brings another file's changes in to be accepted (Accept is an undo step).
    "review.compare",
    "review.reject",
];

/// Commands that write a file at `path`: refused when that file is the presentation's own.
const WRITES_A_FILE: &[&str] = &["file.saveAs", "file.saveTemplate", "file.export"];

/// Why the lock refuses command `spec` with `params` now, or `None` when it lets it run (or the
/// lock is off).
pub fn refusal(s: &Session, spec: &CommandSpec, params: &Value) -> Option<&'static str> {
    if !s.view_only() {
        return None;
    }
    let id = spec.id;
    if changes(spec) {
        return Some(VIEW_ONLY);
    }
    if WRITES_A_FILE.contains(&id)
        && let Some(target) = params.get("path").and_then(Value::as_str)
        && writes_locked_file(s, target)
    {
        return Some(VIEW_ONLY);
    }
    None
}

/// Whether writing `target` would write a file the lock keeps: the active presentation's own,
/// or any file a presentation of the session had under the lock ([`Session::view_only_files`]),
/// so a Save As copy, which moves the presentation's own path, never frees its original.
pub fn writes_locked_file(s: &Session, target: &str) -> bool {
    s.active().and_then(own_file).is_some_and(|own| crate::io::same_file(target, own))
        || s.view_only_files().iter().any(|locked| crate::io::same_file(target, locked))
}

/// The presentation's own file, if it has one.
fn own_file(st: &DocState) -> Option<&str> {
    st.path.as_deref()
}

/// Whether command `spec` changes the presentation by its kind, whatever its parameters: an undo
/// step (but [`READS_THOUGH_UNDOABLE`]) or one of [`EDITS_WITHOUT_UNDO`].
fn changes(spec: &CommandSpec) -> bool {
    (spec.undoable && !READS_THOUGH_UNDOABLE.contains(&spec.id)) || EDITS_WITHOUT_UNDO.contains(&spec.id)
}

/// Whether the lock refuses engine command `id` by its kind alone, without a session or
/// parameters: what a surface that only knows a command's id (the app's command gate, a menu
/// row) greys while the lock is on. A command that writes a file is refused only over the
/// presentation's own file, which [`refusal`] decides when it runs.
pub fn refuses_id(id: &str) -> bool {
    crate::find_command(id).is_some_and(changes)
}
