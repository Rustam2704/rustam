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
            changed |= self.run_command(command, cx);
        }
        if changed { self.sync_pane(false); self.rebuild(cx); }
    }
    /// True when something changed on screen.
    /// As the old hub's `apply_actions`: `--select` empties the search of projects first, whether the project is known or
    /// not; `--open-new` makes its folder (with the folders above it) when there is none, and a folder that is no project
    /// yet becomes one (the registry's owner registers it, as the dialog of a new project does) before its session starts.
    /// Making the folder and registering it are one act under the one right to write: without it nothing is made.
    fn run_command(&mut self, command: Command, cx: &mut Cx) -> bool {
        let mut cleared = false;
        let new = matches!(command, Command::OpenNew(_));
        let (path, start) = match command {
            Command::Select(path) => { cleared = self.search_clear(); (path, None) }
            Command::OpenNew(path) => (path, Some(None)),
            Command::OpenResume(path, id) => (path, Some(Some(id))),
        };
        let before = self.state.note.clone();
        let path: PathBuf = path.canonicalize().unwrap_or(path);
        let known = self.model.projects.iter().find(|p| p.dir == path).map(|p| (p.id, p.name.clone()));
        let (id, name, registered) = match known {
            Some((id, name)) => {
                // A project of the registry whose folder is gone: as the old hub, the folder is made and the start goes on
                // whatever came of it (its failure is the start's to tell) — but only under the right to write.
                if new && !path.is_dir() && self.registry_writable() && let Err(error) = std::fs::create_dir_all(&path) { eprintln!("rustam: --open-new {}: {error}", path.display()); }
                (id, name, false)
            }
            None if new => match self.register_folder(&path) {
                Ok(id) => (id, path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned()), true),
                // Without the right (or a folder the store refuses) the reason is told and no session starts.
                Err(why) => { self.toast_error(why, cx); return true; }
            },
            None => {
                self.set_command_note(Some(format!("Project not found: {}", path.display())));
                return true;
            }
        };
        // A folder just made has its canonical path only now.
        let path: PathBuf = path.canonicalize().unwrap_or(path);
        self.set_command_note(None);
        self.link.cancel_restore();
        let mut changed = cleared;
        if registered {
            // The model holds the project once the watch brings the registry's change: it is chosen then.
            self.new_project.want = Some(super::new_project::Want { dir: path.clone(), from: self.state.selected_project });
            self.resolve_new_project(cx);
        } else {
            changed |= self.select_project(id, cx);
            if changed { self.persist_project(); }
        }
        if let Some(resume) = start { changed |= self.begin(path, id, &name, None, resume, None, cx); }
        changed || self.state.note != before
    }
    /// Register the folder of `--open-new` with the window's one registry owner, as the dialog of a new project does (its
    /// texts); the id the project gets in the model (`data::stable_id` of the canonical path), or why it cannot be one.
    /// Making a missing folder (with the folders above it, as the old hub's `create_dir_all`) is part of the same act and
    /// of the same right: without the right, or for a folder that cannot be a project, nothing is made.
    fn register_folder(&mut self, path: &std::path::Path) -> Result<u64, String> {
        let registry = self.registry.sink().map_err(|e| format!("Could not register project: {e}"))?;
        if let Some(reason) = registry.registration_blocker(path) { return Err(format!("Cannot be a project: {reason}")); }
        std::fs::create_dir_all(path).map_err(|e| format!("Could not create folder: {e}"))?;
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        registry.register_project(&path).map_err(|e| format!("Could not register project: {e}"))?;
        Ok(super::data::stable_id(&path.display().to_string()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use rustam_instance::{Command, Request};
    use crate::app::{Content, Cx, Size};
    use super::super::{ScriptAction, Ui, UiStats};
    use super::super::model::Model;
    use super::super::foreign::tests::rig;
    use super::super::registry::{Gate, Sink};
    use std::cell::RefCell;
    use std::io;
    use std::path::{Path, PathBuf};

    fn window() -> (Ui, Cx) {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        (ui, cx)
    }
    fn run(ui: &mut Ui, cx: &mut Cx, command: Command) {
        ui.submit(Request { commands: vec![command], activation_token: None });
        ui.run_commands(cx);
    }
    #[test]
    fn select_empties_the_search_of_projects_whether_the_project_is_known_or_not() {
        let (mut ui, mut cx) = window();
        let known = ui.model.projects[1].dir.clone();
        ui.run_script(ScriptAction::Search("zz".into()), &mut cx);
        assert_eq!(ui.search.editor.text(), "zz");
        run(&mut ui, &mut cx, Command::Select(known.clone()));
        assert_eq!(ui.state.note, None);
        assert_eq!(ui.model.projects.iter().find(|p| p.id == ui.state.selected_project).map(|p| &p.dir), Some(&known));
        assert!(ui.search.editor.text().is_empty());
        ui.run_script(ScriptAction::Search("zz".into()), &mut cx);
        run(&mut ui, &mut cx, Command::Select(std::env::temp_dir().join("rustam-u-k1-no-such-project")));
        assert!(ui.search.editor.text().is_empty() && ui.state.note.as_deref().is_some_and(|n| n.contains("Project not found")));
        // Only `--select` does it.
        ui.run_script(ScriptAction::Search("zz".into()), &mut cx);
        run(&mut ui, &mut cx, Command::OpenResume(std::env::temp_dir().join("rustam-u-k1-no-such-project"), "id".into()));
        assert_eq!(ui.search.editor.text(), "zz");
    }
    #[test]
    fn open_new_makes_its_folder_when_there_is_none() {
        // Without the right to write (the window on sample data): nothing is made, the toast says why.
        let (mut ui, mut cx) = window();
        let root = super::super::test_dir::TestDir::new("u-k1", "open-new");
        let dir = root.join("a").join("b");
        assert!(!root.join("a").exists());
        run(&mut ui, &mut cx, Command::OpenNew(dir.clone()));
        assert!(!root.join("a").exists(), "no folder without the right to register it");
        assert_eq!(ui.toasts.current(), Some(("Could not register project: sample data", true)));
        // With the right: made with the folders above it, as the old hub's create_dir_all, and registered.
        let registered = Registered::default();
        let log = registered.clone();
        ui.registry = Gate::granted(Box::new(move || Ok(Box::new(Rec(log.clone())) as Box<dyn Sink>)));
        run(&mut ui, &mut cx, Command::OpenNew(dir.clone()));
        assert!(dir.is_dir(), "made with the folders above it");
        assert_eq!(*registered.borrow(), vec![dir.canonicalize().unwrap()]);
    }

    type Registered = std::rc::Rc<RefCell<Vec<PathBuf>>>;
    struct Rec(Registered);
    impl Sink for Rec {
        fn set_pinned(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_archived(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_title(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn set_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn move_pinned(&mut self, _: &Path, _: usize) -> io::Result<()> { Ok(()) }
        fn set_session_name(&mut self, _: &str, _: String) -> io::Result<()> { Ok(()) }
        fn delete_session(&mut self, _: &str, _: bool, _: &[rustam_data::store::BgSession]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn project_delete_blocker(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> Option<String> { None }
        fn delete_project(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> io::Result<usize> { Ok(0) }
        fn move_session(&mut self, _: &str, _: &Path, _: &[String]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn apply_generated_summary(&mut self, _: &Path, _: &str, _: &str) -> io::Result<bool> { Ok(false) }
        fn set_claude_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>> { Ok(Vec::new()) }
        fn registration_blocker(&mut self, _: &Path) -> Option<String> { None }
        fn register_project(&mut self, p: &Path) -> io::Result<()> { self.0.borrow_mut().push(p.to_path_buf()); Ok(()) }
        fn set_icon(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn touch_opened(&mut self, p: &Path) -> io::Result<()> { self.0.borrow_mut().push(p.to_path_buf()); Ok(()) }
    }
    #[test]
    fn open_new_in_a_folder_that_is_no_project_registers_it_and_starts_the_session_or_says_why_not() {
        let mut r = rig("u-f3-open-new");
        let dir = r.dir.join("fresh");
        let registered = Registered::default();
        let log = registered.clone();
        r.ui.registry = Gate::granted(Box::new(move || Ok(Box::new(Rec(log.clone())) as Box<dyn Sink>)));
        run(&mut r.ui, &mut r.cx, Command::OpenNew(dir.clone()));
        let made = dir.canonicalize().expect("the folder was made");
        assert_eq!(*registered.borrow(), vec![made.clone()], "registered by the one owner of the registry");
        assert_eq!(r.started.borrow().iter().map(|s| s.project_dir.clone()).collect::<Vec<_>>(), vec![made.clone()], "its session starts");
        assert!(r.ui.state.note.is_none() && !r.ui.toasts.is_shown());
        // Without the right: the reason, no session.
        let mut r = rig("u-f3-open-new-off");
        r.ui.registry = Gate::off("the one reason");
        run(&mut r.ui, &mut r.cx, Command::OpenNew(r.dir.join("fresh")));
        assert!(r.started.borrow().is_empty(), "no session without a project");
        assert_eq!(r.ui.toasts.current(), Some(("Could not register project: the one reason", true)));
    }
}
