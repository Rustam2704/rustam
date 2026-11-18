//! What the menus do with a project's or a conversation's own facts: the reference text, the fork, the folder of the
//! transcript, the name and the deletion.
//!
//! Who owns what:
//! - the reference text: the old hub's own functions (`reference_text`, `session_reference_text`), fed with a read-only
//!   load of the store (`reference_lookup`); the window keeps no copy of it. The lookup is a hook of `Link`, so a test
//!   puts its own in;
//! - the right to rename and to delete: `overview::Gate` (made once from `write::access` / `write::delete_access`). Deleting
//!   is asked again by the registry itself (`Registry::delete_session`), so this file is not the only guard;
//! - the answers: toasts (`toast.rs`); the question before a deletion: a dialog (`dialog.rs`), whose default button is Cancel.
use std::path::Path;
use rustam_data::load::{Paths, load_readonly};
use rustam_data::store::registry::{reference_text, session_reference_text};
use super::Ui;
use super::dialog::{Button, Dialog, DialogAct};
use super::menu::Target;
use crate::app::{Board, Cx};

/// What a reference is asked for.
#[derive(Clone, Copy, Debug)]
pub enum Subject<'a> { Project(&'a Path), Session(&'a str) }
/// The reference text of a project (by its folder) or of a conversation (by Claude Code's id), or why there is none.
pub type ReferenceFn = Box<dyn FnMut(Subject<'_>) -> Result<String, String>>;

/// The lookup of a running window: a fresh read-only load of the store, taken when the owner asks.
pub fn reference_lookup(paths: Paths) -> ReferenceFn {
    Box::new(move |subject| {
        let loaded = load_readonly(&paths);
        match subject {
            Subject::Project(dir) => loaded.projects.iter().find(|p| p.path == dir).map(reference_text).ok_or_else(|| "the project is not in the list".to_owned()),
            Subject::Session(id) => loaded.projects.iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == id).map(session_reference_text).ok_or_else(|| "the conversation is not in the list".to_owned()),
        }
    })
}

impl Ui {
    /// The conversation id of a row of the session column (an open session knows it once Claude Code has told it).
    fn conversation_of(&self, id: u64) -> Option<String> { self.model.sessions.iter().find(|s| s.id == id).and_then(|s| s.claude.clone()) }
    fn reference_of(&mut self, target: Target) -> Result<String, String> {
        match target {
            Target::Project(id) => {
                let dir = self.model.projects.iter().find(|p| p.id == id).map(|p| p.dir.clone()).filter(|d| !d.as_os_str().is_empty()).ok_or("the project has no folder")?;
                (self.link.hooks.reference)(Subject::Project(&dir))
            }
            Target::Session(id) => {
                let conversation = self.conversation_of(id).ok_or("the session has no conversation yet")?;
                (self.link.hooks.reference)(Subject::Session(&conversation))
            }
            Target::Background(_) => Err("a background job has no reference".to_owned()),
        }
    }
    /// "Copy reference": the text goes to the clipboard.
    pub(super) fn copy_reference(&mut self, target: Target, cx: &mut Cx) {
        match self.reference_of(target) {
            Ok(text) => { cx.copy(Board::Clipboard, text); self.toast("Reference copied", cx); }
            Err(why) => self.toast_error(format!("No reference: {why}"), cx),
        }
    }
    /// "Send reference to current session": the text waits for the input box of the tab that is open.
    pub(super) fn send_reference(&mut self, target: Target, cx: &mut Cx) {
        if self.pane.is_none() { self.toast_error("No live session tabs", cx); return; }
        match self.reference_of(target) {
            Ok(text) => { self.with_pane(cx, |pane, cx| pane.paste_when_ready(text, cx)); self.toast("Reference sent", cx); }
            Err(why) => self.toast_error(format!("No reference: {why}"), cx),
        }
    }
    /// "Fork": a new session that continues a copy of the conversation (`claude --resume <id> --fork-session`).
    pub(super) fn fork_conversation(&mut self, id: u64) {
        let Some((project_id, conversation)) = self.model.sessions.iter().find(|s| s.id == id).and_then(|s| s.claude.clone().map(|c| (s.project_id, c))) else { return };
        let Some(project) = self.model.projects.iter().find(|p| p.id == project_id).filter(|p| !p.dir.as_os_str().is_empty()) else { return };
        let (dir, name) = (project.dir.clone(), project.name.clone());
        self.launch_program(vec![self.settings.claude_bin.clone()], dir, project_id, &name, None, Some(conversation), None, true, None);
    }
    /// "Show location": the folder of the transcript opens in the file manager.
    pub(super) fn show_location(&mut self, id: u64) {
        let Some(folder) = self.model.sessions.iter().find(|s| s.id == id).and_then(|s| s.transcript.as_deref().and_then(Path::parent).map(Path::to_path_buf)) else { return };
        let mut command = std::process::Command::new("xdg-open");
        command.arg(folder);
        let result = (self.link.hooks.spawn)(self.handle.as_ref(), command);
        self.set_command_note(result.err().map(|e| format!("папка не открыта: {e}")));
    }
    /// The answer of the rename dialog: the name goes to the registry when this window may write it.
    pub(super) fn rename_conversation(&mut self, target: Target, name: String, cx: &mut Cx) {
        let Target::Session(id) = target else { return };
        if !self.registry_writable() { self.toast_error("Renaming is not available yet: the old hub owns the registry", cx); return; }
        let Some(conversation) = self.conversation_of(id) else { self.toast_error("The session has no conversation to name yet", cx); return };
        if self.registry_write("name", cx, |sink| sink.set_session_name(&conversation, name)) { self.toast("Renamed", cx); }
    }
    /// "Delete…" of a saved conversation: the question first. Enter and Esc are Cancel.
    pub(super) fn ask_delete(&mut self, target: Target, cx: &mut Cx) {
        let Target::Session(id) = target else { return };
        let Some(name) = self.model.sessions.iter().find(|s| s.id == id).map(|s| s.name.clone()) else { return };
        let buttons = vec![
            Button { label: "Cancel".into(), act: DialogAct::Close, danger: false },
            Button { label: "Delete".into(), act: DialogAct::DeleteSession(target), danger: true },
        ];
        self.open_dialog(Dialog::alert("Delete conversation?", format!("“{name}” will be moved to the hub's trash. Claude Code will no longer list it."), buttons), cx);
    }
    /// The «Delete» button: the right is checked here and again by the registry; an error is a message.
    pub(super) fn delete_conversation(&mut self, target: Target, cx: &mut Cx) {
        let Target::Session(id) = target else { return };
        if let Some(why) = self.overview.gate.why_delete_off().map(str::to_owned) { self.toast_error(why, cx); return; }
        let Some(conversation) = self.conversation_of(id) else { self.toast_error("The session has no conversation to delete", cx); return };
        if self.registry_write("deletion", cx, |sink| sink.delete_session(&conversation, false).map(|_| ())) { self.toast("Moved to the trash", cx); }
    }
}
