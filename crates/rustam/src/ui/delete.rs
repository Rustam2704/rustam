//! Deleting a project, deleting the conversation of an open session, and "Stop background job" (the old hub's
//! `project_page.rs:185` `delete_project_dialog`, `workspace.rs:657` `delete_dialog` with `trash_closed`,
//! `workspace.rs:602` `stop_background`).
//!
//! Who owns what:
//! - the right: the registry's one owner (`Ui.registry`, `registry.rs`); the menu items and the page's button are
//!   dimmed and say why without it, the dialogs' answers ask it again, and `rustam_data::write::Registry` checks it a
//!   third time at the call itself (a project needs a home folder that is a copy too);
//! - the rules (what blocks a project, which conversation a background agent holds, what is moved where): the old hub's
//!   store, called through `Registry`; the window gives it its list of the background jobs alive now (`Data::running_bg`),
//!   the store loaded inside `Registry` has none of its own;
//! - "when session S has ended, move its conversation C to the trash": `Deleting.after_close`, here and nowhere else.
//!   It is set only when the polite close of S was asked (the same path as the menu's "Close"); it goes when the end of
//!   S comes (the program's state `Exited` or the session gone — the news that brings the strip "Session ended"), when
//!   the close is refused (the choice's "Cancel", a close that could not be sent) and with the window (it is never saved);
//!   the news of another session never touches it;
//! - a stop of a background job in flight: `Stops`, the command runs on a worker and its result comes back as an event
//!   into the window's loop.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use calloop::{LoopHandle, channel};
use rustam_client::sessions::SessionEvent;
use rustam_data::store::BgSession;
use rustam_proto::ProgramState;
use super::Ui;
use super::dialog::{Button, Dialog, DialogAct};
use super::menu::Target;
use super::view::ended;
use crate::app::Cx;
use crate::i18n::{tr, tr_key, trf};
use crate::wl::Win;

/// The original's texts.
pub const CLOSE_FIRST: &str = tr_key("Close its sessions first");
pub const BACKGROUND: &str = tr_key("This session runs as a background agent; stop it first");
pub const NOT_NOW: &str = tr_key("The session is still starting or already closing; try again in a moment");

/// The waiting of a stop command, run on a worker; `Err` says why it failed.
pub type Wait = Box<dyn FnOnce() -> Result<(), String> + Send>;
/// How a stop command is run: the default waits for the program's exit; a test records the command.
pub type RunFn = Box<dyn FnMut(Command) -> Wait>;
fn run_and_wait(mut command: Command) -> Wait {
    Box::new(move || {
        let out = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| e.to_string())?;
        if out.status.success() { return Ok(()); }
        let said = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if said.is_empty() { format!("the program {}", out.status) } else { said })
    })
}

/// A finished stop: the job and how it went.
type Done = (String, Result<(), String>);
/// The stops of background jobs in flight: the result of each comes back into the window's loop.
pub struct Stops {
    inbox: Rc<RefCell<VecDeque<Done>>>,
    tx: Option<channel::Sender<Done>>,
    pub run: RunFn,
}
impl Default for Stops {
    fn default() -> Self { Self { inbox: Rc::default(), tx: None, run: Box::new(run_and_wait) } }
}
impl Stops {
    pub fn attach(&mut self, handle: &LoopHandle<'static, Win>) { self.tx = super::account::pipe(handle, self.inbox.clone(), "stop"); }
    /// Run `command` for the job `job`. With the loop the waiting is on a worker; without one (a test) it is done here.
    fn ask(&mut self, job: String, command: Command) {
        let wait = (self.run)(command);
        match self.tx.clone() {
            Some(tx) => { std::thread::spawn(move || { let _ = tx.send((job, wait())); }); }
            None => self.inbox.borrow_mut().push_back((job, wait())),
        }
    }
    fn take(&self) -> Option<Done> { self.inbox.borrow_mut().pop_front() }
}

/// After the session `session` has ended, its conversation `conversation` goes to the hub's trash.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AfterClose {
    session: String,
    conversation: String,
    /// One of several rows deleted together: its end says nothing when it moved well (`Ui::delete_rows` said it).
    quiet: bool,
}
/// A row deleted: its conversation is in the trash now (where), or it will go when its session has closed.
enum Gone { Now(PathBuf), Waits }

#[derive(Default)]
pub struct Deleting {
    after_close: Vec<AfterClose>,
    pub stops: Stops,
    /// The background jobs a test says are alive (the window's own list comes from its data).
    #[cfg(test)]
    pub bg: Vec<BgSession>,
}
impl Deleting {
    /// The session whose end is waited for to delete this conversation, if any.
    #[cfg(test)]
    pub fn waits_for(&self, session: &str) -> Option<&str> { self.after_close.iter().find(|a| a.session == session).map(|a| a.conversation.as_str()) }
}

/// The news that `session` has ended: the program's state `Exited`, or the session gone.
/// The most letters of a name in a dialog's title: a longer name ends in "…", so the quote and the "?" after it stay in view.
const TITLE_NAME_LETTERS: usize = 22;
/// `name` for a dialog's title: up to `TITLE_NAME_LETTERS` letters, then "…".
pub(super) fn shorten_name(name: &str) -> String {
    if name.chars().count() <= TITLE_NAME_LETTERS { return name.to_string(); }
    let mut cut: String = name.chars().take(TITLE_NAME_LETTERS - 1).collect();
    cut.push('…'); cut
}
fn ended_by(event: &SessionEvent) -> Option<&str> {
    let exited = |s: Option<&ProgramState>| matches!(s, Some(ProgramState::Exited { .. }));
    match event {
        SessionEvent::Added(id, welcome) if exited(welcome.state.as_ref()) => Some(id),
        SessionEvent::Changed(id, info) if exited(info.program_state.as_ref()) => Some(id),
        SessionEvent::Removed(id, _) => Some(id),
        _ => None,
    }
}

impl Ui {
    /// The background jobs alive now, as the window knows them (the original's `store.bg`).
    pub(super) fn running_bg(&self) -> Vec<BgSession> {
        #[cfg(test)]
        if self.data.is_none() { return self.deleting.bg.clone(); }
        self.data.as_ref().map(super::data::Data::running_bg).unwrap_or_default()
    }
    fn held_by_background(&self, conversation: &str) -> bool { self.running_bg().iter().any(|b| b.session_id.as_deref() == Some(conversation)) }

    // ---- a session's conversation ----

    /// "Delete…" of a session row (an open session or a saved conversation): the question of the original
    /// (`workspace.rs:657`); Enter and Esc are Cancel. The right is asked by the answer (the item is dimmed without it).
    pub(super) fn ask_delete(&mut self, target: Target, cx: &mut Cx) {
        let Target::Session(id) = target else { return };
        let Some(row) = self.model.sessions.iter().find(|s| s.id == id) else { return };
        let live = row.terminal.is_some() && !ended(row);
        let trash = rustam_data::store::sessions_fs::trash_root(&self.places).display().to_string();
        let body = if live { trf("It is closed (the running claude stops), moved to {0} and disappears from /resume.", &[&trash]) } else { trf("It is moved to {0} and disappears from /resume.", &[&trash]) };
        let title = trf("Delete session “{0}”?", &[&shorten_name(&row.name)]);
        let buttons = vec![
            Button { label: tr("Cancel").into_owned(), act: DialogAct::Close, danger: false },
            Button { label: tr("Delete").into_owned(), act: DialogAct::DeleteSession(target), danger: true },
        ];
        self.open_dialog(Dialog::alert(title, body, buttons), cx);
    }
    /// The «Delete» button. A conversation a background agent holds is refused; a running session is closed by the path
    /// of "Close" (no second question) and its conversation goes to the trash only when its end comes; a session whose
    /// program ended and a saved conversation go now. The right is checked here and again by the registry.
    pub(super) fn delete_conversation(&mut self, target: Target, cx: &mut Cx) {
        let Target::Session(id) = target else { return };
        if !self.model.sessions.iter().any(|s| s.id == id) { return; }
        match self.delete_row(id, false, cx) {
            Ok(Gone::Now(moved)) => self.toast(trf("Moved to {0}", &[&moved.display()]), cx),
            Ok(Gone::Waits) => {}
            Err(why) => self.toast_error(why, cx),
        }
    }
    /// The deletion of one row, for the «Delete» button and for the ticked rows (`delete_rows`): what it refuses is its
    /// `Err`, in the words the single deletion shows. `quiet`: the row is one of several, so the deletion that waits for
    /// its session's end does not say "Moved to" by itself when it comes (`delete_rows` has said it).
    fn delete_row(&mut self, id: u64, quiet: bool, cx: &mut Cx) -> Result<Gone, String> {
        if let Some(why) = self.registry.why_delete_off().map(|why| crate::i18n::tr_known(why).into_owned()) { return Err(why); }
        let Some(row) = self.model.sessions.iter().find(|s| s.id == id) else { return Err(tr("the session is gone").into_owned()) };
        let (terminal, running) = (row.terminal.clone(), !ended(row));
        let Some(conversation) = self.conversation_of(id) else { return Err(tr("The session has no conversation to delete").into_owned()) };
        if self.held_by_background(&conversation) { return Err(tr(BACKGROUND).into_owned()); }
        match terminal {
            Some(session) if running => if self.close_then_delete(&session, &conversation, quiet, cx) { Ok(Gone::Waits) } else { Err(tr(NOT_NOW).into_owned()) },
            Some(session) => self.trash_closed(&session, &conversation, cx).map(Gone::Now).map_err(|why| trf("Session closed, not deleted: {0}", &[&why])),
            None => {
                let bg = self.running_bg();
                let deleted = match self.registry.sink() { Ok(sink) => sink.delete_session(&conversation, false, &bg).map_err(|e| e.to_string()), Err(why) => Err(why) };
                match deleted {
                    Ok(moved) => {
                        // Its questions go with it (`ask/kept.rs`).
                        self.ask_conversation_gone(&conversation, None);
                        self.close_nonlive(Some(&conversation), None, cx);
                        if let Some(data) = self.data.as_mut() { data.transcripts_changed(); }
                        Ok(Gone::Now(moved))
                    }
                    Err(why) => Err(format!("{}: {}", tr("Could not delete"), crate::i18n::tr_known(&why))),
                }
            }
        }
    }
    /// «Delete N» of the ticked rows (`multisel.rs`): each is deleted as its single «Delete» does it, with its checks and what
    /// it refuses; the result is one message — how many went, how many wait for their session to close, and which were
    /// not deleted, each with its reason.
    pub(super) fn delete_rows(&mut self, rows: &[u64], cx: &mut Cx) {
        if let Some(why) = self.registry.why_delete_off().map(|why| crate::i18n::tr_known(why).into_owned()) { self.toast_error(why, cx); return; }
        let (mut now, mut waits, mut refused) = (0, 0, Vec::new());
        for &id in rows {
            let Some(row) = self.model.sessions.iter().find(|s| s.id == id) else { continue };
            let name = row.name.clone();
            // The menu dims «Delete…» of a saved conversation whose file is not known; it is refused here for the same reason.
            if row.terminal.is_none() && row.card.is_none() && row.transcript.is_none() {
                refused.push(format!("{name}: {}", tr("its conversation file is not known")));
                continue;
            }
            match self.delete_row(id, true, cx) {
                Ok(Gone::Now(_)) => now += 1,
                Ok(Gone::Waits) => waits += 1,
                Err(why) => refused.push(format!("{name}: {why}")),
            }
        }
        let mut told = Vec::new();
        if now > 0 { told.push(trf("Deleted {0}.", &[&now])); }
        if waits > 0 { told.push(trf("{0} will be deleted once closed.", &[&waits])); }
        if !refused.is_empty() { told.push(trf("{0} not deleted: {1}", &[&refused.len(), &refused.join("; ")])); }
        if told.is_empty() { return; }
        if refused.is_empty() { self.toast(told.join(" "), cx); } else { self.toast_error(told.join(" "), cx); }
    }
    /// Ask the session to close, as "Close" does; true when the question went out, and then (only then) the conversation
    /// waits for the session's end. False when the session cannot be asked now (starting, closing, a question in flight).
    fn close_then_delete(&mut self, session: &str, conversation: &str, quiet: bool, cx: &mut Cx) -> bool {
        if !self.bar_do_on_reporting(session, super::bar::Act::Close, false, cx) { return false; }
        // A question that could not be sent is dropped by the bar at once: nothing waits then.
        if !self.state.bars.get(session).is_some_and(|e| e.inflight) { return false; }
        self.deleting.after_close.retain(|a| a.session != session);
        self.deleting.after_close.push(AfterClose { session: session.to_owned(), conversation: conversation.to_owned(), quiet });
        true
    }
    /// The close of `session` was refused or could not be asked: nothing is deleted, nothing waits.
    pub(super) fn after_close_dropped(&mut self, session: &str) { self.deleting.after_close.retain(|a| a.session != session); }
    pub(super) fn after_close_pending(&self, session: &str) -> bool { self.deleting.after_close.iter().any(|a| a.session == session) }
    /// The session news: the end of a session whose conversation waits for it moves the conversation to the trash.
    pub(super) fn after_close_news(&mut self, events: &[SessionEvent], cx: &mut Cx) {
        for session in events.iter().filter_map(ended_by) {
            let Some(at) = self.deleting.after_close.iter().position(|a| a.session == session) else { continue };
            let wait = self.deleting.after_close.remove(at);
            match self.trash_closed(&wait.session, &wait.conversation, cx) {
                Ok(path) => if !wait.quiet { self.toast(trf("Moved to {0}", &[&path.display()]), cx); },
                Err(why) => self.toast_error(trf("Session closed, not deleted: {0}", &[&why]), cx),
            }
        }
    }
    /// The session `session` is closed and its program has exited: its conversation goes to the hub's trash (the
    /// original's `trash_closed`) and its tab goes; on success the other tabs of the conversation that run nothing go too.
    /// Where it went, or why not (the tab goes either way); the caller says it.
    fn trash_closed(&mut self, session: &str, conversation: &str, cx: &mut Cx) -> Result<PathBuf, String> {
        let bg = self.running_bg();
        let deleted = match self.registry.sink() { Ok(sink) => sink.delete_session(conversation, true, &bg).map_err(|e| e.to_string()), Err(why) => Err(why) };
        // Its questions go with it, those its session asked in it too (none is kept when the session goes, `ask/kept.rs`).
        if deleted.is_ok() { self.ask_conversation_gone(conversation, Some(session)); }
        self.close_nonlive(deleted.is_ok().then_some(conversation), Some(session), cx);
        // Deleted or not, the lists say what is on disk now (the old hub reloads in both cases).
        if let Some(data) = self.data.as_mut() { data.transcripts_changed(); }
        self.rebuild(cx);
        deleted
    }

    // ---- a project ----

    /// The project has tabs in this window (`Model::project_tabs`).
    fn project_has_tabs(&self, id: u64) -> bool { self.model.project_tabs(id).next().is_some() }
    /// "Delete…" of a project (its menu, the page's button): without the right, why; with open tabs, "Close its sessions
    /// first"; a project the store will not delete, its reason (no question, as the original); otherwise the question.
    /// `look`: the script opens the question to be seen, without the checks (the answer checks everything again).
    /// True when something changed on screen.
    pub(super) fn ask_delete_project(&mut self, id: u64, look: bool, cx: &mut Cx) -> bool {
        let Some(p) = self.model.projects.iter().find(|p| p.id == id) else { return false };
        // The question to be seen names the row's shown path when the folder is not known (the sample's projects).
        let (dir, name, shown) = (p.dir.clone(), p.name.clone(), if p.dir.as_os_str().is_empty() { p.path.clone() } else { p.dir.display().to_string() });
        if !look {
            if let Some(why) = self.registry.why_delete_off().map(|why| crate::i18n::tr_known(why).into_owned()) { self.toast(why, cx); return true; }
            if dir.as_os_str().is_empty() { return false; }
            if self.project_has_tabs(id) { self.toast_error(tr(CLOSE_FIRST), cx); return true; }
            let bg = self.running_bg();
            let blocker = match self.registry.sink() { Ok(sink) => sink.project_delete_blocker(&dir, &bg), Err(why) => Some(why) };
            if let Some(reason) = blocker { self.toast_error(reason, cx); return true; }
        }
        let body = trf("The folder {0} is moved to the Trash and its Claude session history to {1}.", &[&shown, &rustam_data::store::sessions_fs::trash_root(&self.places).display()]);
        let buttons = vec![
            Button { label: tr("Cancel").into_owned(), act: DialogAct::Close, danger: false },
            Button { label: tr("Delete").into_owned(), act: DialogAct::DeleteProject(id), danger: true },
        ];
        self.open_dialog(Dialog::alert(trf("Delete project {0}?", &[&shorten_name(&name)]), body, buttons), cx);
        true
    }
    /// The «Delete» of the project's question: the right and the open tabs again, then the store's `delete_project` through
    /// the registry. Done: the original's message, and the home folder's project is shown when the deleted one was.
    pub(super) fn delete_project_now(&mut self, id: u64, cx: &mut Cx) {
        if let Some(why) = self.registry.why_delete_off().map(|why| crate::i18n::tr_known(why).into_owned()) { self.toast_error(why, cx); return; }
        let Some(dir) = self.project_dir(id) else { return };
        // tabs may have opened while the question was on screen
        if self.project_has_tabs(id) { self.toast_error(tr(CLOSE_FIRST), cx); return; }
        let bg = self.running_bg();
        let mut moved = 0;
        if !self.registry_call(&tr("Could not delete the project"), cx, |sink| sink.delete_project(&dir, &bg).map(|n| moved = n)) { return; }
        self.toast(if moved == 1 { trf("Project deleted ({0} session moved to the hub trash)", &[&moved]) } else { trf("Project deleted ({0} sessions moved to the hub trash)", &[&moved]) }, cx);
        self.overview_deleted(&dir, cx);
        if self.state.selected_project != id { return; }
        // The original goes to the home folder's project (`dirs::home_dir`, which is `$HOME`); without one in the list, to
        // the first other project.
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let next = self.model.projects.iter().find(|p| p.id != id && home.as_ref().is_some_and(|h| *h == p.dir))
            .or_else(|| self.model.projects.iter().find(|p| p.id != id)).map(|p| p.id);
        if let Some(next) = next && self.select_project(next, cx) { self.persist_project(); self.persist_tab(); self.sync_pane(false); }
    }

    // ---- a background job ----

    /// "Stop background job": `claude stop <job>` with the program of the settings, waited for on a worker.
    pub(super) fn stop_background(&mut self, id: u64, cx: &mut Cx) {
        let Some(job) = self.model.background.iter().find(|b| b.id == id).map(|b| b.job.clone()).filter(|j| !j.is_empty()) else { return };
        let mut command = Command::new(&self.settings.claude_bin);
        command.arg("stop").arg(&job);
        self.deleting.stops.ask(job, command);
        self.take_stops(cx);
    }
    /// The finished stops: a stopped job leaves the list at once (the original's `bg.retain`); a failure is said.
    pub(super) fn take_stops(&mut self, cx: &mut Cx) {
        while let Some((job, result)) = self.deleting.stops.take() {
            match result {
                Ok(()) => {
                    let before = self.model.background.len();
                    self.model.background.retain(|b| b.job != job);
                    self.model.background_total = self.model.background_total.saturating_sub(before - self.model.background.len());
                    self.rebuild(cx);
                }
                Err(why) => self.toast_error(trf("Could not stop {0}: {1}", &[&job, &why]), cx),
            }
        }
    }
}

/// A step of the script.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// `overview-delete`: the page's "Delete" button, with every check.
    Overview,
    /// `delete-open project`: the question of the selected project opens to be seen, without the checks before it.
    OpenProject,
    /// `delete-open session N`: the question of the row N of the selected project's sessions (the menu's "Delete…").
    OpenSession(usize),
    /// `delete-open marked`: the question of «Delete N…» for the ticked rows opens to be seen (`multisel.rs`).
    OpenMarked,
}
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let words: Vec<&str> = part.split_whitespace().collect();
    Some(match words.as_slice() {
        ["overview-delete"] => Ok(Step::Overview),
        ["delete-open", "project"] => Ok(Step::OpenProject),
        ["delete-open", "marked"] => Ok(Step::OpenMarked),
        ["delete-open", "session", n] => n.parse().map(Step::OpenSession).map_err(|_| format!("invalid session number: {n}")),
        ["delete-open", ..] => Err(format!("delete-open project | session N | marked: {part}")),
        _ => return None,
    })
}
impl Ui {
    pub(super) fn script_delete(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let project = self.state.selected_project;
        let changed = match step {
            Step::Overview => self.ask_delete_project(project, false, cx),
            Step::OpenProject => self.ask_delete_project(project, true, cx),
            Step::OpenMarked => { self.ask_delete_marked(cx); true }
            Step::OpenSession(n) => match self.model.sessions.iter().filter(|s| s.project_id == project).nth(n).map(|s| s.id) {
                Some(row) => { self.ask_delete(Target::Session(row), cx); true }
                None => false,
            },
        };
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
}

#[cfg(test)]
mod tests;
