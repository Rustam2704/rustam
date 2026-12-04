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
//! - the activation token of a request belongs to `Ui` until the window takes it (`take_activation`) to raise itself;
//! - the outcome a launch waits for belongs to `Waiting`: every request is told "taken" by the transport as the loop gets
//!   it (within the launch's limit); a request with a `--close-tab` is then told its outcome when its commands are served,
//!   with the reason the window refused a close (the launch exits with that error, RU-81), however long it waited its turn.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use rustam_instance::{Answer, Command, Request};
use super::Ui;
use crate::app::{Cx, HandOverAsk};
use crate::i18n::{tr, tr_key, trf};
use super::dialog::{Dialog, DialogAct};

/// How the commands look up the environment (the install's folders): the process's own, or a test's.
pub(super) type Env = Box<dyn Fn(&str) -> Option<std::ffi::OsString>>;
pub(super) fn process_env() -> Env { Box::new(|name| std::env::var_os(name)) }

/// Requests that the transport has taken and the window has not yet looked at, each with the answer its launch waits for.
pub type Inbox = Rc<RefCell<Vec<(Request, Answer)>>>;

/// The launches whose answer waits until their commands are served. Commands are counted as they join the queue
/// (`queued`) and as they leave it, served or dropped (`served`); a held answer is given once every command of its
/// request has left (`until`), with the first refusal one of them met.
#[derive(Default)]
pub(super) struct Waiting { queued: u64, served: u64, held: VecDeque<Held> }
/// A held answer and its commands: the ones counted after `from` up to `until`.
struct Held { from: u64, until: u64, refusal: Option<String>, answer: Answer }
impl Waiting {
    /// The command that leaves the queue now was refused: the request it came with is told why.
    fn refused(&mut self, why: String) {
        let command = self.served + 1;
        // only the request this command came with: a command of a request nobody waits for (the window's own, an older
        // launch's `Run`) stands in the same count, and its refusal is not the next waiting launch's
        if let Some(held) = self.held.iter_mut().find(|held| held.from < command && command <= held.until) { held.refusal.get_or_insert(why); }
    }
    /// The answer held for the request that carried the command at place `place` of the queue (0 = the front), taken out: it
    /// is not given here, it travels with the hand-over. `None`: nobody waits for that request.
    fn take_of(&mut self, place: usize) -> Option<Answer> {
        let command = self.served + place as u64 + 1;
        let at = self.held.iter().position(|held| held.from < command && command <= held.until)?;
        self.held.remove(at).map(|held| held.answer)
    }
    /// The command at place `place` of the queue leaves it without being served: the answer held for its request is taken
    /// out (as `take_of`), and the places of every command behind it move up by one. `None`: nobody waits for that request.
    fn remove(&mut self, place: usize) -> Option<Answer> {
        let answer = self.take_of(place);
        let command = self.served + place as u64 + 1;
        self.queued -= 1;
        for held in &mut self.held {
            if held.from >= command { held.from -= 1; held.until -= 1; } else if held.until >= command { held.until -= 1; }
        }
        answer
    }
    /// `count` commands left the queue: the answers whose commands are all gone are given.
    fn left(&mut self, count: usize) {
        self.served += count as u64;
        while self.held.front().is_some_and(|held| held.until <= self.served) {
            let Some(held) = self.held.pop_front() else { break };
            held.answer.give(held.refusal.map_or(Ok(()), Err));
        }
    }
}

impl Ui {
    /// The window reads the requests of the transport from this box in `wake`.
    pub fn set_inbox(&mut self, inbox: Inbox) { self.inbox = Some(inbox); }
    /// One request: its commands join the queue (nothing is run here), its token waits for the window.
    #[cfg(test)]
    pub fn submit(&mut self, request: Request) { self.submit_answered(request, Answer::none()); }
    /// `submit` for a request whose launch waits for `answer`: it is let go here ("taken"), or held until the commands
    /// are served when one of them is a `--close-tab` or a `--hand-over`.
    pub fn submit_answered(&mut self, request: Request, answer: Answer) {
        let from = self.waiting.queued;
        self.waiting.queued += request.commands.len() as u64;
        let holds = request.commands.iter().any(|c| matches!(c, Command::CloseTab(_) | Command::HandOver(_)));
        self.commands.extend(request.commands);
        if holds && answer.is_awaited() { self.waiting.held.push_back(Held { from, until: self.waiting.queued, refusal: None, answer }); }
        if request.activation_token.is_some() { self.activation = request.activation_token; }
    }
    pub(super) fn take_inbox(&mut self) {
        let Some(inbox) = &self.inbox else { return };
        let requests = std::mem::take(&mut *inbox.borrow_mut());
        for (request, answer) in requests { self.submit_answered(request, answer); }
    }
    /// Serve the queue from its front, as far as it can go now. The window is rebuilt once at the end.
    pub fn run_commands(&mut self, cx: &mut Cx) {
        if self.run_hand_overs(cx) { return; }
        // A `Quit` anywhere in the queue is served at once, before the first load and before any unresolved start: the
        // window leaves (`cx.quit()`, as Ctrl+Q) and the rest of the queue is dropped, nobody is left to serve it.
        if self.commands.iter().any(|c| matches!(c, Command::Quit)) {
            let dropped = self.commands.len();
            self.commands.clear();
            self.waiting.left(dropped);
            cx.quit();
            return;
        }
        let mut changed = false;
        while !self.model.loading {
            let starts = matches!(self.commands.front(), Some(Command::OpenNew(_) | Command::OpenResume(..)));
            if self.commands.is_empty() || (starts && self.state.launching) { break; }
            let Some(command) = self.commands.pop_front() else { break };
            changed |= self.run_command(command, cx);
            self.waiting.left(1);
        }
        if changed { self.sync_pane(false); self.rebuild(cx); }
    }
    /// A `HandOver` is served at once, like a `Quit`, before the first load and before any unresolved start. A `Quit` in the
    /// queue wins: the window leaves without a hand-over and the ask is answered so. A build that is not installed and a
    /// window that is busy (`busy`) are the launch's error: the command leaves the queue, the window stays and the rest of the
    /// queue is served as usual. Otherwise the window leaves for the hand-over: the answer of the request that carried it is
    /// not given here, it goes with the ask (`Cx::hand_over`) and is given when the hand-over is over, and the other commands
    /// of the queue travel with it (`HandOverAsk::rest`) to be served by the window that has the name; their own answers are
    /// given as the queue leaves ("taken"). True when the window is leaving.
    fn run_hand_overs(&mut self, cx: &mut Cx) -> bool {
        while let Some(place) = self.commands.iter().position(|c| matches!(c, Command::HandOver(_))) {
            let Some(Command::HandOver(id)) = self.commands.get(place).cloned() else { return false };
            let refusal = if self.commands.iter().any(|c| matches!(c, Command::Quit)) {
                Some("the window was asked to quit".to_owned())
            } else {
                self.installed(&id).err().or_else(|| self.can_take_over(&id).err()).or_else(|| self.busy().map(|why| format!("{}{why}", rustam_instance::BUSY)))
            };
            if let Some(why) = refusal {
                self.commands.remove(place);
                if let Some(answer) = self.waiting.remove(place) { answer.give(Err(why)); }
                continue;
            }
            let answer = self.waiting.take_of(place);
            let all = std::mem::take(&mut self.commands);
            let dropped = all.len();
            let mut rest = Vec::with_capacity(dropped);
            for (at, command) in all.into_iter().enumerate() {
                match command {
                    Command::HandOver(_) if at == place => {}
                    // One hand-over at a time: a second ask is refused, as the window refuses one while the first is under way.
                    Command::HandOver(_) => if let Some(other) = self.waiting.take_of(at) { other.give(Err("a hand-over is already under way".into())); },
                    command => rest.push(command),
                }
            }
            self.waiting.left(dropped);
            cx.hand_over(HandOverAsk { id, answer, rest });
            return true;
        }
        false
    }
    /// Why the window must not leave under the owner's hands now, or `None`: a dialog holds text he typed, a dictation is
    /// running, summaries are being generated. A dialog with no text typed is closed by a hand-over like any other state of
    /// the window. The one place that tells it (a hand-over asks it, so will the Update row).
    pub fn busy(&self) -> Option<&'static str> {
        let saved = super::settings_dialog::PromptFields::new(&self.settings);
        if self.dialog.as_ref().is_some_and(|dialog| dialog.holds_typed_text(&saved)) { return Some(tr_key("a dialog with unsent text is open")); }
        if self.questions.dictating() { return Some(tr_key("a dictation is running")); }
        // the batch, or one summary asked for a single project: a generator's answer comes back to this window only
        if self.batch.is_some() || self.overview.summaries.any_running() { return Some(tr_key("summaries are being generated")); }
        None
    }
    /// Whether `id` is an installed build: the folder `versions/<id>` of the install holds its `rustam`. `Err`: the text the
    /// launch is told.
    fn installed(&self, id: &str) -> Result<(), String> {
        let dirs = rustam_update::layout::Dirs::from_env(&rustam_update::app::RUSTAM, &*self.env).map_err(|e| e.to_string())?;
        let program = dirs.version(id).join("rustam");
        if rustam_update::layout::valid_id(id) && program.is_file() { Ok(()) } else { Err(format!("build {id} is not installed")) }
    }
    /// Whether build `id` can be handed the window: one made before the hand-over existed would open as an ordinary launch
    /// and leave the screen empty until the deadline. `Err`: the text the launch is told.
    pub(super) fn can_take_over(&self, id: &str) -> Result<(), String> {
        if self.update.takes_over(id) { Ok(()) } else { Err(format!("build {id} cannot take the window over (it is older than the hand-over)")) }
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
            Command::CloseTab(id) => {
                if let Err(why) = self.try_close_tab(&id, cx) { self.waiting.refused(why); }
                return true;
            }
            // Served in `run_commands`, before any command waits; no queue of this window holds it here.
            Command::Quit => { cx.quit(); return false; }
            // Served in `run_commands`, before any command waits; no queue of this window holds it here.
            Command::HandOver(_) => { return false; }
        };
        let before = self.state.note.clone();
        let path: PathBuf = path.canonicalize().unwrap_or(path);
        let known = self.model.projects.iter().find(|p| p.dir == path).map(|p| p.id);
        let (id, registered) = match known {
            Some(id) => {
                // A project of the registry whose folder is gone: as the old hub, the folder is made and the start goes on
                // whatever came of it (its failure is the start's to tell) — but only under the right to write.
                if new && !path.is_dir() && self.registry.why_off().is_none() && let Err(error) = std::fs::create_dir_all(&path) { eprintln!("rustam: --open-new {}: {error}", path.display()); }
                (id, false)
            }
            None if new => match self.register_folder(&path) {
                Ok(id) => (id, true),
                // Without the right (or a folder the store refuses) the reason is told and no session starts.
                Err(why) => { self.toast_error(why, cx); return true; }
            },
            None => {
                self.set_command_note(Some(trf("Project not found: {0}", &[&path.display()])));
                return true;
            }
        };
        // A folder just made has its canonical path only now.
        let path: PathBuf = path.canonicalize().unwrap_or(path);
        self.set_command_note(None);
        self.owner_chose();
        let mut changed = cleared;
        if registered {
            // The model holds the project once the watch brings the registry's change: it is chosen then.
            self.new_project.want = Some(super::new_project::Want { dir: path.clone(), from: self.state.selected_project });
            self.resolve_new_project(cx);
        } else {
            let from = self.selection();
            // A command that only opens the project lands it as the owner's opening does (`open_project`); one that starts
            // a session in it moves to its page alone, and the start's tab is chosen next (no other tab is shown on the way).
            let opened = if start.is_some() { self.select_project(id, cx).then_some(false) } else { self.open_project(id, cx) };
            changed |= opened.is_some();
            if opened.is_some() { self.persist_project(); self.persist_tab(); self.tell_moved(from, &self.model, "a command of another launch chose the project"); }        }
        if let Some(resume) = start { changed |= self.begin(path, id, None, resume, None, cx); }
        changed || self.state.note != before
    }
    /// `--close-tab ID` (and the script's `close-tab ID`): the tab of a session id (its terminal's, as in the unit name
    /// `rustam-s-<id>`) or of a conversation id closes as its own close control closes it, nothing is killed silently.
    /// A running session of this window: its row is selected and its "Close" asks who is alive (`bar_do_on`, as the
    /// button); a tab that runs nothing (a card, a held last screen, an ended session): `close_nonlive`; a reader tab:
    /// `close_reader`. No such tab: an error toast and nothing else changes. True when something changed on screen.
    pub(super) fn close_tab(&mut self, id: &str, cx: &mut Cx) -> bool {
        let _ = self.try_close_tab(id, cx);
        true
    }
    /// `close_tab` with its outcome: `Err` is the refusal, the text the window's toast shows (and the launch's error).
    fn try_close_tab(&mut self, id: &str, cx: &mut Cx) -> Result<(), String> {
        let named = |s: &&super::model::SessionRow| s.terminal.as_deref() == Some(id) || s.card.as_ref().is_some_and(|c| c.session == id);
        let mut rows: Vec<&super::model::SessionRow> = self.model.sessions.iter().filter(named).collect();
        if rows.is_empty() { rows = self.model.sessions.iter().filter(|s| s.claude.as_deref() == Some(id)).collect(); }
        // A tab that runs wins over the ones that only remember the same conversation.
        let row = rows.iter().find(|r| r.terminal.is_some() && !super::view::ended(r)).or_else(|| rows.first()).copied();
        let Some(row) = row else { return self.no_such_tab(id, cx) };
        let (row_id, project_id, terminal, card) = (row.id, row.project_id, row.terminal.clone(), row.card.as_ref().map(|c| c.session.clone()));
        let running = !super::view::ended(row);
        match (terminal, card) {
            (Some(terminal), _) if running => {
                // A close that cannot start is told (as an unknown tab is), and nothing else changes.
                if let Some(why) = self.close_refusal(&terminal) {
                    self.toast_error(trf("The tab {0} cannot be closed now: {1}", &[&id, &why]), cx);
                    return Err(format!("The tab {id} cannot be closed now: {why}"));
                }
                if self.state.selected_project != project_id && self.select_project(project_id, cx) { self.persist_project(); }
                self.select_session(row_id, cx);
                self.bar_do_on(&terminal, super::bar::Act::Close, cx);
                Ok(())
            }
            (Some(session), _) | (None, Some(session)) => if self.close_nonlive(None, Some(&session), cx) { Ok(()) } else { self.no_such_tab(id, cx) },
            (None, None) => if self.close_reader(row_id, cx) { Ok(()) } else { self.no_such_tab(id, cx) },
        }
    }
    /// "Close all sessions" of a project's menu. With a session that runs, one question first (closing them stops their
    /// programs; the conversations stay and can be resumed); with only ended tabs, cards and readers, at once.
    pub(super) fn ask_close_project(&mut self, id: u64, cx: &mut Cx) {
        let running = self.model.project_tabs(id).filter(|s| s.terminal.is_some() && !super::view::ended(s)).count();
        if running == 0 { self.close_project_tabs(id, cx); return; }
        let Some(name) = self.model.projects.iter().find(|p| p.id == id).map(|p| p.name.clone()) else { return };
        let body = if running == 1 { tr("1 session runs in it. Its program stops; the conversation stays and can be resumed.").into_owned() }
            else { trf("{0} sessions run in it. Their programs stop; the conversations stay and can be resumed.", &[&running]) };
        let buttons = vec![
            super::dialog::Button { label: tr("Cancel").into_owned(), act: DialogAct::Close, danger: false },
            super::dialog::Button { label: tr("Close all").into_owned(), act: DialogAct::CloseProject(id), danger: true },
        ];
        self.open_dialog(Dialog::alert(trf("Close all sessions of {0}?", &[&super::delete::shorten_name(&name)]), body, buttons), cx);
    }
    /// Every tab of the project `id` in this window closes as its own "Close" does (`try_close_tab`, without moving the
    /// selection): a running session is asked who is alive and closes, or shows its choice under its bar when other
    /// processes live; an ended session, a dead tab's card and a reader tab go. Sessions that cannot be asked now are
    /// counted in one toast with the first reason.
    pub(super) fn close_project_tabs(&mut self, id: u64, cx: &mut Cx) {
        let rows: Vec<(u64, Option<String>, Option<String>, bool)> = self.model.project_tabs(id)
            .map(|s| (s.id, s.terminal.clone(), s.card.as_ref().map(|c| c.session.clone()), !super::view::ended(s))).collect();
        let mut refused: Vec<String> = Vec::new();
        for (row, terminal, card, running) in rows {
            match (terminal, card) {
                (Some(terminal), _) if running => match self.close_refusal(&terminal) {
                    Some(why) => refused.push(why),
                    None => { self.bar_do_on(&terminal, super::bar::Act::Close, cx); }
                },
                (Some(session), _) | (None, Some(session)) => { self.close_nonlive(None, Some(&session), cx); }
                (None, None) => { self.close_reader(row, cx); }
            }
        }
        if let Some(first) = refused.first() {
            self.toast_error(trf("Sessions that cannot be closed now: {0} ({1})", &[&refused.len(), first]), cx);
        }
        self.rebuild(cx);
    }
    fn no_such_tab(&mut self, id: &str, cx: &mut Cx) -> Result<(), String> {
        self.toast_error(trf("No tab with id {0}", &[&id]), cx);
        Err(format!("No tab with id {id}"))
    }
    /// Register the folder of `--open-new` with the window's one registry owner, as the dialog of a new project does (its
    /// texts); the id the project gets in the model (`data::stable_id` of the canonical path), or why it cannot be one.
    /// Making a missing folder (with the folders above it, as the old hub's `create_dir_all`) is part of the same act and
    /// of the same right: without the right, or for a folder that cannot be a project, nothing is made.
    fn register_folder(&mut self, path: &std::path::Path) -> Result<u64, String> {
        let registry = self.registry.sink().map_err(|e| trf("Could not register project: {0}", &[&e]))?;
        if let Some(reason) = registry.registration_blocker(path) { return Err(trf("Cannot be a project: {0}", &[&reason])); }
        std::fs::create_dir_all(path).map_err(|e| trf("Could not create folder: {0}", &[&e]))?;
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        registry.register_project(&path).map_err(|e| trf("Could not register project: {0}", &[&e]))?;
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
    use std::rc::Rc;
    use rustam_proto::frame::Message;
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
    fn quit_is_served_at_once_while_the_first_load_is_not_done_and_the_rest_of_the_queue_is_dropped() {
        let (mut ui, mut cx) = window();
        ui.model.loading = true;
        let dir = std::env::temp_dir().join("rustam-life-no-such-project");
        ui.submit(Request { commands: vec![Command::Select(dir.clone()), Command::Quit, Command::OpenNew(dir)], activation_token: None });
        ui.run_commands(&mut cx);
        assert!(cx.take_quit(), "the window leaves by the door of Ctrl+Q");
        assert!(ui.commands.is_empty(), "the rest is dropped");
        // Without `Quit` the same load keeps the queue waiting.
        let (mut ui, mut cx) = window();
        ui.model.loading = true;
        ui.submit(Request { commands: vec![Command::CloseTab("x".into())], activation_token: None });
        ui.run_commands(&mut cx);
        assert!(!cx.take_quit() && ui.commands.len() == 1 && !ui.toasts.is_shown());
    }
    /// The install's folders of a test: `versions/<id>/rustam` for each id in `installed`, found through `Ui::env`.
    fn install_in(ui: &mut Ui, tag: &str, installed: &[&str]) -> super::super::test_dir::TestDir {
        let root = super::super::test_dir::TestDir::new("u-s3c1", tag);
        let (home, data, bin) = (root.to_path_buf(), root.join("share"), root.join("bin"));
        for id in installed {
            let dir = data.join("rustam/versions").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("rustam"), "program").unwrap();
        }
        ui.env = Box::new(move |name| match name {
            "HOME" => Some(home.clone().into_os_string()),
            "XDG_DATA_HOME" => Some(data.clone().into_os_string()),
            "XDG_BIN_HOME" => Some(bin.clone().into_os_string()),
            _ => None,
        });
        root
    }
    #[test]
    fn a_hand_over_is_served_at_once_and_its_answer_goes_with_it() {
        use rustam_instance::Answer;
        let mut r = rig("life-hand-over");
        r.ui.link.hooks.send = Some(Box::new(|_, _| Ok(())));
        let _root = install_in(&mut r.ui, "hand-over", &["b-1"]);
        let inbox: super::Inbox = Rc::default();
        r.ui.set_inbox(inbox.clone());
        let (before, before_told) = Answer::watched();
        let (ask, ask_told) = Answer::watched();
        let (after, after_told) = Answer::watched();
        let request = |commands: Vec<Command>| Request { commands, activation_token: None };
        let dir = r.ui.model.projects[0].dir.clone();
        inbox.borrow_mut().push((request(vec![Command::CloseTab("nope".into())]), before));
        inbox.borrow_mut().push((request(vec![Command::Select(dir.clone()), Command::HandOver("b-1".into())]), ask));
        inbox.borrow_mut().push((request(vec![Command::CloseTab("s1".into())]), after));
        // Before the first load: like a `Quit`, it does not wait.
        r.ui.model.loading = true;
        r.ui.take_inbox();
        r.ui.run_commands(&mut r.cx);
        assert!(r.ui.commands.is_empty(), "the queue has left");
        assert!(!r.cx.take_quit(), "the window leaves by the hand-over, not as for a quit");
        let ask_held = r.cx.take_hand_over().expect("the hand-over is asked");
        assert_eq!(ask_held.id, "b-1");
        assert_eq!(ask_held.rest, vec![Command::CloseTab("nope".into()), Command::Select(dir), Command::CloseTab("s1".into())], "the other commands travel with it, in queue order");
        let answer = ask_held.answer.expect("the answer travels with the ask");
        assert!(answer.is_awaited());
        assert_eq!(ask_told.get(), None, "nobody has answered it yet");
        assert_eq!(before_told.get(), Some(Ok(())), "the other requests are answered as the queue leaves: they are taken");
        assert_eq!(after_told.get(), Some(Ok(())));
        answer.give(Err("did not come up".into()));
        assert_eq!(ask_told.get(), Some(Err("did not come up".to_owned())));
        assert!(r.cx.take_hand_over().is_none(), "taken once");
    }
    #[test]
    fn what_was_queued_beside_a_hand_over_travels_with_it_and_a_quit_beside_it_wins() {
        use rustam_instance::Answer;
        let mut r = rig("life-hand-over-rest");
        let _root = install_in(&mut r.ui, "hand-over-rest", &["b-1"]);
        let inbox: super::Inbox = Rc::default();
        r.ui.set_inbox(inbox.clone());
        let (first, first_told) = Answer::watched();
        let (ask, ask_told) = Answer::watched();
        let (last, last_told) = Answer::watched();
        let (a, b) = (PathBuf::from("/a"), PathBuf::from("/b"));
        let request = |commands: Vec<Command>| Request { commands, activation_token: None };
        inbox.borrow_mut().push((request(vec![Command::Select(a.clone())]), first));
        inbox.borrow_mut().push((request(vec![Command::HandOver("b-1".into())]), ask));
        inbox.borrow_mut().push((request(vec![Command::OpenNew(b.clone())]), last));
        r.ui.take_inbox();
        r.ui.run_commands(&mut r.cx);
        let held = r.cx.take_hand_over().expect("asked");
        assert_eq!(held.rest, vec![Command::Select(a), Command::OpenNew(b)]);
        assert_eq!((first_told.get(), last_told.get()), (Some(Ok(())), Some(Ok(()))), "both launches are told they are taken");
        assert_eq!(ask_told.get(), None, "the hand-over's own answer is still open");
        assert!(held.answer.is_some_and(|answer| answer.is_awaited()));
        // A second hand-over in the queue is refused at once: one at a time.
        let mut r = rig("life-hand-over-twice");
        let _root = install_in(&mut r.ui, "hand-over-twice", &["b-1"]);
        let (one, one_told) = Answer::watched();
        let (two, two_told) = Answer::watched();
        r.ui.submit_answered(request(vec![Command::HandOver("b-1".into())]), one);
        r.ui.submit_answered(request(vec![Command::HandOver("b-1".into())]), two);
        r.ui.run_commands(&mut r.cx);
        let held = r.cx.take_hand_over().expect("asked");
        assert!(held.rest.is_empty());
        assert_eq!((one_told.get(), two_told.get()), (None, Some(Err("a hand-over is already under way".to_owned()))));
        // A `Quit` in the queue wins: no hand-over, the ask is told so, the window leaves as for Ctrl+Q.
        let mut r = rig("life-hand-over-quit");
        let _root = install_in(&mut r.ui, "hand-over-quit", &["b-1"]);
        let (ask, ask_told) = Answer::watched();
        r.ui.submit_answered(request(vec![Command::HandOver("b-1".into()), Command::Quit]), ask);
        r.ui.run_commands(&mut r.cx);
        assert!(r.cx.take_hand_over().is_none());
        assert!(r.cx.take_quit(), "the window quits");
        assert_eq!(ask_told.get(), Some(Err("the window was asked to quit".to_owned())));
        assert!(r.ui.commands.is_empty());
    }
    #[test]
    fn a_busy_window_refuses_a_hand_over_stays_and_serves_the_rest_of_its_queue() {
        use rustam_instance::{Answer, BUSY};
        use super::super::dialog::{Dialog, DialogAct};
        type Setup = fn(&mut Ui);
        let cases: [(&str, &str, Setup); 3] = [
            ("dialog", "a dialog with unsent text is open", |ui| ui.dialog = Some(Dialog::prompt("Rename", "Name", "typed", "OK", DialogAct::Close))),
            ("dictation", "a dictation is running", |ui| ui.questions.pretend_dictating()),
            ("batch", "summaries are being generated", |ui| ui.batch = Some(super::super::header_menu::Batch::waiting())),
        ];
        for (name, why, setup) in cases {
            let mut r = rig(&format!("life-hand-over-busy-{name}"));
            r.ui.link.hooks.send = Some(Box::new(|_, _| Ok(())));
            let _root = install_in(&mut r.ui, &format!("hand-over-busy-{name}"), &["b-1"]);
            setup(&mut r.ui);
            assert_eq!(r.ui.busy(), Some(why), "{name}");
            let (ask, ask_told) = Answer::watched();
            let (behind, behind_told) = Answer::watched();
            let missing = std::env::temp_dir().join("rustam-hand-over-busy-no-such-project");
            r.ui.submit_answered(Request { commands: vec![Command::HandOver("b-1".into())], activation_token: None }, ask);
            r.ui.submit(Request { commands: vec![Command::Select(missing)], activation_token: None });
            r.ui.submit_answered(Request { commands: vec![Command::CloseTab("s1".into())], activation_token: None }, behind);
            r.ui.run_commands(&mut r.cx);
            assert_eq!(ask_told.get(), Some(Err(format!("{BUSY}{why}"))), "{name}");
            assert!(r.cx.take_hand_over().is_none() && !r.cx.take_quit(), "{name}: the window stays");
            assert!(r.ui.commands.is_empty(), "{name}: the queue behind it is served");
            assert!(r.ui.state.note.as_deref().is_some_and(|note| note.contains("Project not found")), "{name}: the select was served");
            assert_eq!(behind_told.get(), Some(Ok(())), "{name}: the held answer behind it is given when its own command is served");
        }
    }
    #[test]
    fn busy_is_the_one_place_that_knows_and_an_idle_window_or_an_empty_dialog_is_not_busy() {
        use super::super::dialog::{Button, Dialog, DialogAct};
        let (mut ui, _cx) = window();
        assert_eq!(ui.busy(), None);
        ui.dialog = Some(Dialog::alert("Sure?", "body", vec![Button { label: "OK".into(), act: DialogAct::Close, danger: false }]));
        assert_eq!(ui.busy(), None, "an alert holds no text");
        ui.dialog = Some(Dialog::prompt("Rename", "Name", "", "OK", DialogAct::Close));
        assert_eq!(ui.busy(), None, "nothing typed: the hand-over closes it like any other state");
        ui.dialog = Some(Dialog::prompt("Rename", "Name", "x", "OK", DialogAct::Close));
        assert_eq!(ui.busy(), Some("a dialog with unsent text is open"));
        ui.dialog = None;
        ui.batch = Some(super::super::header_menu::Batch::waiting());
        assert_eq!(ui.busy(), Some("summaries are being generated"));
        ui.questions.pretend_dictating();
        assert_eq!(ui.busy(), Some("a dictation is running"), "the dialog, then the dictation, then the batch: the first that holds");
    }
    #[test]
    fn a_hand_over_to_a_build_that_is_not_installed_is_refused_and_the_window_stays() {
        use rustam_instance::Answer;
        for id in ["nope", "../b-1", ""] {
            let mut r = rig("life-hand-over-unknown");
            let _root = install_in(&mut r.ui, "hand-over-unknown", &["b-1"]);
            let inbox: super::Inbox = Rc::default();
            r.ui.set_inbox(inbox.clone());
            let (ask, told) = Answer::watched();
            inbox.borrow_mut().push((Request { commands: vec![Command::HandOver(id.into())], activation_token: None }, ask));
            r.ui.take_inbox();
            r.ui.run_commands(&mut r.cx);
            assert_eq!(told.get(), Some(Err(format!("build {id} is not installed"))));
            assert!(r.cx.take_hand_over().is_none() && !r.cx.take_quit(), "the window stays");
            assert!(r.ui.commands.is_empty());
        }
        // The folders cannot be told: that is the answer.
        let mut r = rig("life-hand-over-no-home");
        r.ui.env = Box::new(|_| None);
        let (ask, told) = Answer::watched();
        r.ui.submit_answered(Request { commands: vec![Command::HandOver("b-1".into())], activation_token: None }, ask);
        r.ui.run_commands(&mut r.cx);
        assert!(told.get().is_some_and(|told| told.is_err_and(|why| why.contains("HOME"))));
        assert!(r.cx.take_hand_over().is_none());
    }
    #[test]
    fn close_tab_of_a_running_session_asks_who_is_alive_and_an_unknown_id_only_says_so() {
        let mut r = rig("life-close-tab");
        let sent: Rc<RefCell<Vec<(String, bool)>>> = Rc::default();
        let log = sent.clone();
        r.ui.link.hooks.send = Some(Box::new(move |id, message| { log.borrow_mut().push((id.to_string(), matches!(message, Message::WhoIsAlive))); Ok(()) }));
        run(&mut r.ui, &mut r.cx, Command::CloseTab("s1".into()));
        assert_eq!(*sent.borrow(), [("s1".to_string(), true)], "the question is asked, nothing is ended");
        assert_eq!(r.ui.state.selected_session, Some(1), "the row of the tab is selected");
        assert!(!r.ui.toasts.is_shown() && !r.cx.take_quit());
        // By the conversation id the same tab is meant.
        let mut by_conversation = rig("life-close-tab-c");
        let log = sent.clone();
        sent.borrow_mut().clear();
        by_conversation.ui.link.hooks.send = Some(Box::new(move |id, message| { log.borrow_mut().push((id.to_string(), matches!(message, Message::WhoIsAlive))); Ok(()) }));
        run(&mut by_conversation.ui, &mut by_conversation.cx, Command::CloseTab("c1".into()));
        assert_eq!(*sent.borrow(), [("s1".to_string(), true)]);
        assert_eq!(by_conversation.ui.state.selected_session, Some(1));
        let tabs = r.ui.model.sessions.iter().map(|s| (s.id, s.terminal.clone())).collect::<Vec<_>>();
        sent.borrow_mut().clear();
        run(&mut r.ui, &mut r.cx, Command::CloseTab("nope".into()));
        assert_eq!(r.ui.toasts.current(), Some(("No tab with id nope", true)));
        assert!(sent.borrow().is_empty());
        assert_eq!(r.ui.model.sessions.iter().map(|s| (s.id, s.terminal.clone())).collect::<Vec<_>>(), tabs, "the tabs stay as they were");
    }
    #[test]
    fn a_launch_is_told_taken_when_the_window_takes_its_request_and_a_close_tab_waits_for_its_outcome() {
        use rustam_instance::Answer;
        let mut r = rig("life-close-tab-answer");
        r.ui.link.hooks.send = Some(Box::new(|_, _| Ok(())));
        let inbox: super::Inbox = Rc::default();
        r.ui.set_inbox(inbox.clone());
        let (select, select_told) = Answer::watched();
        let (unknown, unknown_told) = Answer::watched();
        let (known, known_told) = Answer::watched();
        let (both, both_told) = Answer::watched();
        let known_dir = r.ui.model.projects[0].dir.clone();
        let request = |commands: Vec<Command>| Request { commands, activation_token: None };
        inbox.borrow_mut().push((request(vec![Command::Select(known_dir)]), select));
        inbox.borrow_mut().push((request(vec![Command::CloseTab("nope".into())]), unknown));
        inbox.borrow_mut().push((request(vec![Command::CloseTab("s1".into())]), known));
        inbox.borrow_mut().push((request(vec![Command::CloseTab("s1".into()), Command::CloseTab("gone".into())]), both));
        // Taken by the window's pass: the plain request is answered now, the closes wait for their turn.
        r.ui.model.loading = true;
        r.ui.take_inbox();
        r.ui.run_commands(&mut r.cx);
        assert_eq!(select_told.get(), Some(Ok(())), "taken when the window took it");
        assert_eq!((unknown_told.get(), known_told.get()), (None, None), "a close is answered when it is served");
        r.ui.model.loading = false;
        r.ui.run_commands(&mut r.cx);
        assert_eq!(unknown_told.get(), Some(Err("No tab with id nope".to_owned())), "the refusal goes back to its launch");
        assert_eq!(known_told.get(), Some(Ok(())), "a close that was asked is answered as done");
        assert_eq!(both_told.get(), Some(Err("The tab s1 cannot be closed now: the question who is alive is already on its way".to_owned())), "the first refusal of the request");
    }
    /// A refused close of a request nobody waits for (the window's own, an older launch's `Run`) stands in the same count
    /// as the launches' commands: its refusal is not given to the next launch that waits, whose own close was done.
    #[test]
    fn a_refusal_of_a_request_nobody_waits_for_is_not_the_next_launchs() {
        use rustam_instance::Answer;
        let mut r = rig("life-close-tab-foreign-refusal");
        r.ui.link.hooks.send = Some(Box::new(|_, _| Ok(())));
        let inbox: super::Inbox = Rc::default();
        r.ui.set_inbox(inbox.clone());
        let (known, known_told) = Answer::watched();
        let request = |commands: Vec<Command>| Request { commands, activation_token: None };
        inbox.borrow_mut().push((request(vec![Command::CloseTab("nope".into())]), Answer::none()));
        inbox.borrow_mut().push((request(vec![Command::CloseTab("s1".into())]), known));
        r.ui.take_inbox();
        r.ui.run_commands(&mut r.cx);
        assert_eq!(known_told.get(), Some(Ok(())), "its own close was asked: the other request's refusal is not its outcome");
    }
    /// "Close all sessions" of a project's menu: with a running session, one question; its "Close all" asks every
    /// running tab of the project who is alive (as each tab's own Close), and no tab of another project.
    #[test]
    fn close_all_sessions_of_a_project_asks_once_then_closes_each_tab_as_its_own_close() {
        let mut r = rig("close-all-project");
        let sent: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = sent.clone();
        r.ui.link.hooks.send = Some(Box::new(move |id, message| { if matches!(message, Message::WhoIsAlive) { log.borrow_mut().push(id.to_string()); } Ok(()) }));
        let project = r.ui.model.sessions.iter().find(|s| s.terminal.as_deref() == Some("s1")).unwrap().project_id;
        let mut running: Vec<String> = r.ui.model.project_tabs(project).filter(|s| !super::super::view::ended(s)).filter_map(|s| s.terminal.clone()).collect();
        running.sort();
        assert!(!running.is_empty());
        r.ui.run_act(super::super::menu::Act::CloseAll, super::super::menu::Target::Project(project), &mut r.cx);
        assert!(r.ui.dialog.is_some() && sent.borrow().is_empty(), "a question first, nothing closed yet");
        r.ui.dialog = None;
        r.ui.close_project_tabs(project, &mut r.cx);
        let mut asked = sent.borrow().clone();
        asked.sort();
        assert_eq!(asked, running, "every running tab of the project, and only those");
        // a menu of a project without tabs has the item off
        let other = r.ui.model.projects.iter().map(|p| p.id).find(|p| r.ui.model.project_tabs(*p).next().is_none());
        if let Some(other) = other {
            let items = super::super::menu::items_of(&r.ui.model, super::super::menu::Target::Project(other), super::super::menu::Rights { write: true, delete: true }).unwrap();
            assert!(items.iter().any(|i| i.label == "Close all sessions" && i.act.is_none()));
        }
    }
    #[test]
    fn close_tab_of_a_running_session_that_cannot_be_asked_says_why_in_every_case() {
        use rustam_proto::ProgramState;
        use super::super::model::OwnState;
        /// The state of the program of the row of `s1`; `None`: the window knows nothing of it.
        fn own(ui: &mut Ui, state: Option<ProgramState>) {
            for row in ui.model.sessions.iter_mut().filter(|s| s.terminal.as_deref() == Some("s1")) {
                row.own = state.clone().map(|state| OwnState { state: Some(state), agents: 0, tasks: 0, shell: None });
            }
        }
        type Setup = fn(&mut Ui);
        let cases: [(&str, &str, Setup); 3] = [
            ("cut", "this window is cut off from the session (socket closed)", |ui| ui.state.bars.lost("s1", "socket closed")),
            ("requested", "a close of its program is already requested", |ui| own(ui, Some(ProgramState::CloseRequested))),
            ("unknown", "the state of its program is not known yet", |ui| own(ui, None)),
        ];
        for (name, why, setup) in cases {
            let mut r = rig(&format!("life-close-refused-{name}"));
            let sent: Rc<RefCell<Vec<String>>> = Rc::default();
            let log = sent.clone();
            r.ui.link.hooks.send = Some(Box::new(move |id, _| { log.borrow_mut().push(id.to_string()); Ok(()) }));
            setup(&mut r.ui);
            run(&mut r.ui, &mut r.cx, Command::CloseTab("s1".into()));
            let shown = r.ui.toasts.current().map(|(text, error)| (text.to_string(), error));
            assert_eq!(shown, Some((format!("The tab s1 cannot be closed now: {why}"), true)), "{name}");
            assert!(sent.borrow().is_empty(), "{name}: nothing is sent");
        }
        // A program that ended and left processes behind runs nothing: its tab closes, and the session is told to end
        // them (`Remove` alone is refused while they run).
        let mut r = rig("life-close-leftover");
        let ends: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
        let log = ends.clone();
        r.ui.link.hooks.send = Some(Box::new(move |id, message| { log.borrow_mut().push((id.to_string(), format!("{message:?}"))); Ok(()) }));
        own(&mut r.ui, Some(ProgramState::Leftover));
        run(&mut r.ui, &mut r.cx, Command::CloseTab("s1".into()));
        assert!(!r.ui.toasts.current().is_some_and(|(_, error)| error), "no refusal");
        assert_eq!(ends.borrow().len(), 1);
        assert_eq!(ends.borrow()[0].0, "s1");
        assert!(ends.borrow()[0].1.contains("All"), "end all: {:?}", ends.borrow());
        // The question that is already on its way: the second close is refused, the first asked.
        let mut r = rig("life-close-refused-inflight");
        let sent: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = sent.clone();
        r.ui.link.hooks.send = Some(Box::new(move |id, _| { log.borrow_mut().push(id.to_string()); Ok(()) }));
        run(&mut r.ui, &mut r.cx, Command::CloseTab("s1".into()));
        assert!(!r.ui.toasts.is_shown());
        run(&mut r.ui, &mut r.cx, Command::CloseTab("s1".into()));
        assert_eq!(r.ui.toasts.current(), Some(("The tab s1 cannot be closed now: the question who is alive is already on its way", true)));
        assert_eq!(sent.borrow().len(), 1, "the second close sends nothing");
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
