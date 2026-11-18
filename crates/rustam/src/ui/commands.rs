//! Commands that come from another launch of `rustam` (and from this launch's own command line): choose a project,
//! start a session in it, resume a conversation in it.
//!
//! Who owns what:
//! - the transport (the bus name, the source in the loop) belongs to `rustam-instance`; its callback only puts each
//!   request into the `Inbox` and the loop wakes the window as it wakes it for any other news;
//! - the queue of commands belongs to `Ui`: `wake` moves the inbox into it and `run_commands` serves it from the front,
//!   in order. A command waits while the first load of the store is not done (the projects are not known yet) and a
//!   command that starts a session waits while an earlier start is unresolved ("waiting for its own"): it is served
//!   in the `wake` that sees the earlier session come up or fail, so nothing is lost and nothing is polled;
//! - the activation token of a request belongs to `Ui` until the window takes it (`take_activation`) to raise itself.
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use rustam_instance::{Command, Request};
use super::Ui;
use crate::app::Cx;

/// Requests that the transport has taken and the window has not yet looked at.
pub type Inbox = Rc<RefCell<Vec<Request>>>;

impl Ui {
    /// The window reads the requests of the transport from this box in `wake`.
    pub fn set_inbox(&mut self, inbox: Inbox) { self.inbox = Some(inbox); }
    /// One request: its commands join the queue (nothing is run here), its token waits for the window.
    pub fn submit(&mut self, request: Request) {
        self.commands.extend(request.commands);
        if request.activation_token.is_some() { self.activation = request.activation_token; }
    }
    pub(super) fn take_inbox(&mut self) {
        let Some(inbox) = &self.inbox else { return };
        let requests = std::mem::take(&mut *inbox.borrow_mut());
        for request in requests { self.submit(request); }
    }
    /// Serve the queue from its front, as far as it can go now. The window is rebuilt once at the end.
    pub fn run_commands(&mut self, cx: &mut Cx) {
        let mut changed = false;
        while !self.model.loading {
            let starts = match self.commands.front() { Some(Command::Select(_)) | None => false, Some(_) => true };
            if self.commands.is_empty() || (starts && self.state.launching) { break; }
            let Some(command) = self.commands.pop_front() else { break };
            changed |= self.run_command(command);
        }
        if changed { self.sync_pane(false); self.rebuild(cx); }
    }
    /// True when something changed on screen.
    fn run_command(&mut self, command: Command) -> bool {
        let (path, start) = match command {
            Command::Select(path) => (path, None),
            Command::OpenNew(path) => (path, Some(None)),
            Command::OpenResume(path, id) => (path, Some(Some(id))),
        };
        let before = self.state.note.clone();
        let path: PathBuf = path.canonicalize().unwrap_or(path);
        let Some((id, name)) = self.model.projects.iter().find(|p| p.dir == path).map(|p| (p.id, p.name.clone())) else {
            self.set_command_note(Some(format!("проект не найден: {}", path.display())));
            return true;
        };
        self.set_command_note(None);
        self.link.cancel_restore();
        let mut changed = self.select_project(id);
        if changed { self.persist_project(); }
        if let Some(resume) = start { changed |= self.begin(path, id, &name, None, resume, None); }
        changed || self.state.note != before
    }
}
