//! What the menus do with a project's or a conversation's own facts: the reference text, the fork, the folder of the
//! transcript, the name and the deletion.
//!
//! Who owns what:
//! - the reference text: the old hub's own functions (`reference_text`, `session_reference_text`), fed with the list
//!   the window's data already loaded on its worker (`Data::projects`, `reference_in`, `continue_in`): a click reads
//!   nothing. A window without data (a test) asks the hooks of `Link` instead;
//! - the right to rename and to delete: the window's one registry owner `Ui.registry` (`registry::Gate`, made once from `write::access` / `write::delete_access`). Deleting
//!   is asked again by the registry itself (`Registry::delete_session`), so this file is not the only guard;
//! - the answers: toasts (`toast.rs`); the question before a deletion: a dialog (`dialog.rs`), whose default button is Cancel.
use std::path::{Path, PathBuf};
use rustam_data::store::Project;
use rustam_data::store::registry::{reference_text, session_reference_text};
use super::Ui;
use super::menu::Target;
use crate::app::{Board, Cx};
use crate::i18n::{tr, tr_key, trf};

/// The original's `NotSent::NoSession` message (`sessions.rs:180`).
pub const NO_SESSION: &str = tr_key("Select a live session first");

/// A text this window asked a session to paste, until the session answers.
#[derive(Debug)]
pub struct Ask { id: u64, session: String, name: String, tell: Tell }
/// What the owner is told of a paste request's answer: "Sent to {name}" on acceptance, nothing, or — for the window's
/// own paste into a tab it no longer shows — a refusal in the paste's words (`paste_not_reached`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tell { Sent, Quiet, Paste }
/// The toast of a paste that did not reach the terminal of the tab named `name`.
pub(super) fn paste_not_reached(name: &str, why: &str) -> String { trf("The paste did not reach {0}: {1}", &[&name, &why]) }
/// What the window keeps of "send to a session": the live session selected last (the original's `last_live`), the
/// requests waiting for their answers, and the number of the last request.
#[derive(Debug, Default)]
pub struct Sending { pub last_live: Option<String>, asks: Vec<Ask>, next: u64 }

/// What a reference is asked for.
#[derive(Clone, Copy, Debug)]
pub enum Subject<'a> { Project(&'a Path), Session(&'a str) }
/// The reference text of a project (by its folder) or of a conversation (by Claude Code's id), or why there is none.
pub type ReferenceFn = Box<dyn FnMut(Subject<'_>) -> Result<String, String>>;

/// "Continue in new session…" of a conversation (by Claude Code's id): its folder and the text its new session's input
/// box gets, or why there is none.
pub type ContinueFn = Box<dyn FnMut(&str) -> Result<(PathBuf, String), String>>;

/// "Continue in new session…" of the conversation `id` from the loaded list (`projects`, the window's own load) and the
/// hub's name of it in that load (`hub`, `World::hub_name`): its folder and its text, the settings' prompt (`prompts`,
/// the original's text `sessions.rs:697` by default) with its name (`SessionMeta::shown_name`), the id and the
/// transcript. Nothing is read here.
pub fn continue_in(projects: &[Project], hub: Option<(&str, Option<i64>)>, prompts: &super::settings::Prompts, id: &str) -> Result<(PathBuf, String), String> {
    let meta = projects.iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == id).ok_or_else(|| tr("the conversation is not in the list").into_owned())?;
    let name = meta.shown_name(hub);
    Ok((meta.cwd.clone(), prompts.continue_text(name, &meta.id, &meta.path)))
}

/// The reference text of `subject` from the loaded list (`projects`, the window's own load), by the old hub's own
/// functions; a conversation is named by what the owner sees: the name of its row (`name`, `World::row_name`; `None`
/// from a caller with no window's rows: the store's own `SessionMeta::shown_name`). Nothing is read here. The text is
/// for a model: English, not translated.
pub fn reference_in(projects: &[Project], name: Option<&str>, subject: Subject<'_>) -> Result<String, String> {
    match subject {
        Subject::Project(dir) => projects.iter().find(|p| p.path == dir).map(reference_text).ok_or_else(|| tr("the project is not in the list").into_owned()),
        Subject::Session(id) => projects.iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == id).map(|s| session_reference_text(s, name.unwrap_or_else(|| s.shown_name(None)))).ok_or_else(|| tr("the conversation is not in the list").into_owned()),
    }
}

impl Ui {
    /// The conversation id of a row of the session column (an open session knows it once Claude Code has told it).
    /// The conversation of the row `id`: its own, else, for the card of a tab whose program ended, the conversation that
    /// tab ran (its "Rename…" names that conversation; its card shows the name, `Link::inject_dead`).
    pub(super) fn conversation_of(&self, id: u64) -> Option<String> {
        let row = self.model.sessions.iter().find(|s| s.id == id)?;
        row.claude.clone().or_else(|| row.card.as_ref().and_then(|card| self.link.dead_conversation(&card.session)))
    }
    /// The reference of `subject`: a window with data takes it from its loaded list (the rows of the window are made from
    /// that same list, so every row it is asked for is there); a window without data (a test) asks its hook.
    fn reference_for(&mut self, subject: Subject<'_>) -> Result<String, String> {
        match &self.data {
            Some(data) => {
                let name = match subject { Subject::Session(id) => data.row_name(id), Subject::Project(_) => None };
                reference_in(data.projects(), name.as_deref(), subject)
            }
            None => (self.link.hooks.reference)(subject),
        }
    }
    /// "Continue in new session…" of the conversation `id`, as `reference_for`: from the loaded list, or the hook.
    fn continued_for(&mut self, id: &str) -> Result<(PathBuf, String), String> {
        match &self.data {
            Some(data) => continue_in(data.projects(), data.hub_name(id), &self.settings.prompts, id),
            None => (self.link.hooks.continued)(id),
        }
    }
    fn reference_of(&mut self, target: Target) -> Result<String, String> {
        match target {
            Target::Project(id) => {
                let dir = self.model.projects.iter().find(|p| p.id == id).map(|p| p.dir.clone()).filter(|d| !d.as_os_str().is_empty()).ok_or_else(|| tr("the project has no folder").into_owned())?;
                self.reference_for(Subject::Project(&dir))
            }
            Target::Session(id) => {
                let conversation = self.conversation_of(id).ok_or_else(|| tr("the session has no conversation yet").into_owned())?;
                self.reference_for(Subject::Session(&conversation))
            }
            Target::Background(_) => Err(tr("a background job has no reference").into_owned()),
            Target::Window | Target::Notices | Target::Marked | Target::Folder(_) | Target::Folders | Target::AllTab | Target::ProjectFolders(_) => Err(tr("the window has no reference").into_owned()),
            Target::Terminal => Err(tr("the terminal has no reference").into_owned()),
            Target::Reader | Target::Report | Target::Image | Target::Field => Err(tr("the text has no reference").into_owned()),
        }
    }
    /// "Copy reference": the text goes to the clipboard.
    pub(super) fn copy_reference(&mut self, target: Target, cx: &mut Cx) {
        match self.reference_of(target) {
            Ok(text) => { cx.copy(Board::Clipboard, text); self.toast(tr("Reference copied"), cx); }
            Err(why) => self.toast_error(trf("No reference: {0}", &[&why]), cx),
        }
    }
    /// "Send reference to current session" (the menus of a saved conversation and the reader's "Actions"): the text
    /// goes to the input box of the current session. Like the original (`sessions.rs:283`) only a failure is told.
    pub(super) fn send_reference(&mut self, target: Target, cx: &mut Cx) {
        if let Err(why) = self.paste_reference(target, false) { self.toast_error(why, cx); }
    }
    /// The root of every "send the reference to the current session": the reference of `target` is asked to be pasted
    /// into the input box of the current session (`current_live`). `Ok` carries that session's name — the request is
    /// on its way, the session answers (`paste_answered`); `announce`: its acceptance is told as "Sent to {name}".
    /// `Err` is the message of why nothing was asked. (original `send_to_current`, `sessions.rs:461`)
    pub(super) fn paste_reference(&mut self, target: Target, announce: bool) -> Result<String, String> {
        let (session, name) = self.current_live().ok_or(NO_SESSION)?;
        let text = self.reference_of(target).map_err(|why| trf("No reference: {0}", &[&why]))?;
        self.paste_to(&session, &name, text, announce)?;
        Ok(name)
    }
    /// The label of a session in the "Send to session" list and the toast "Sent to …": "name — folder", the name alone when
/// there is no folder to show.
pub(super) fn target_label(name: &str, dir: &str) -> String { if dir.is_empty() { name.to_string() } else { format!("{name} — {dir}") } }
/// The live sessions of rustam a text can go to, as the original's `live_targets` (`sessions.rs:451`): every running
    /// session with a terminal, each with its row and the label "name — folder".
    pub(super) fn live_targets(&self) -> Vec<(u64, String, String)> {
        self.model.sessions.iter().filter(|s| s.live && s.card.is_none()).filter_map(|s| {
            let terminal = s.terminal.clone()?;
            let dir = self.model.projects.iter().find(|p| p.id == s.project_id).map(|p| p.dir.display().to_string()).unwrap_or_default();
            Some((s.id, terminal, Self::target_label(&s.name, &dir)))
        }).collect()
    }
    /// The session the owner is in, or was in last: the selected row when it is a live session, otherwise the last live
    /// session that was selected while it still runs. On the project page there is none (the original's
    /// `overview_active`). (session id, label)
    fn current_live(&self) -> Option<(String, String)> {
        let selected = self.state.selected_session?;
        let targets = self.live_targets();
        let pick = |row: Option<u64>, terminal: Option<&str>| targets.iter().find(|(id, t, _)| Some(*id) == row || Some(t.as_str()) == terminal).map(|(_, t, label)| (t.clone(), label.clone()));
        pick(Some(selected), None).or_else(|| pick(None, self.sending.last_live.as_deref()))
    }
    /// A live session was selected: it is the one a reference goes to while the owner reads something else.
    /// (original `last_live`, `sessions.rs:549`) It is dropped when that session no longer runs (`current_live`).
    pub(super) fn selected_live(&mut self, session: &str) {
        if self.live_targets().iter().any(|(_, t, _)| t == session) { self.sending.last_live = Some(session.to_owned()); }
    }
    /// Ask session `session` to paste `text` into its input box now (the original `send_to` → `paste_into_input`): the
    /// session owns the screen and decides; its answer comes back as `Pasted` (`paste_answered`). `Ok` carries the
    /// number of the request: the session's answer carries it back, so a caller that waits for it knows its own answer
    /// from the answer to another paste into the same session. `Err` when the request could not be sent.
    pub(super) fn paste_to(&mut self, session: &str, name: &str, text: String, announce: bool) -> Result<u64, String> {
        let tell = if announce { Tell::Sent } else { Tell::Quiet };
        self.ask_paste(session, name, text, tell, false, false).map_err(|why| format!("{}: {why}", tr(NO_SESSION)))
    }
    /// The window's own paste (Ctrl+V and its kin) for the terminal of `session`, whose tab was left before the board
    /// was read (`ui/paste.rs`): `terminal` — into the terminal as its shown node would paste it (text, a saved picture's
    /// path); otherwise into Claude Code's input box, as the node pastes copied files' paths. A request that cannot be
    /// sent and a refusal are told in the paste's own words.
    pub(super) fn paste_for_tab(&mut self, session: &str, name: &str, text: String, terminal: bool) -> Result<u64, String> {
        self.ask_paste(session, name, text, Tell::Paste, false, terminal).map_err(|why| paste_not_reached(name, &why))
    }
    /// The text of "Continue in new session…" for the session `session` that has just come up (`launch.rs`, `Added`):
    /// the session keeps it until its input box is ready (`wait: true`, the original's `paste_when_input_ready`). Like
    /// the original, an acceptance says nothing; a refusal comes back with the session's reason. `Ok`: the request's number.
    pub(super) fn paste_when_ready(&mut self, session: &str, text: String) -> Result<u64, String> {
        self.ask_paste(session, session, text, Tell::Quiet, true, false).map_err(|why| format!("{}: {why}", tr(NO_SESSION)))
    }
    /// One request to paste; `wait`: the session waits for its input box instead of refusing at once; `terminal`: into
    /// the terminal, not the box (`rustam_proto::Paste::terminal`). `Ok`: its number; `Err`: why it was not sent.
    fn ask_paste(&mut self, session: &str, name: &str, text: String, tell: Tell, wait: bool, terminal: bool) -> Result<u64, String> {
        self.sending.next += 1;
        let id = self.sending.next;
        let ask = rustam_proto::frame::Message::Paste(rustam_proto::Paste { id, text, wait, terminal });
        let sent = match (&mut self.link.hooks.send, &self.data) {
            (Some(send), _) => send(session, ask),
            (None, Some(data)) => data.send(session, ask),
            (None, None) => Err(tr("sessions are unavailable").into_owned()),
        };
        sent?;
        self.sending.asks.push(Ask { id, session: session.to_owned(), name: name.to_owned(), tell });
        Ok(id)
    }
    /// The page's "Send to session" for one live session (the only one, or the one chosen from the list): the project's
    /// reference goes to it, "Sent to {name — folder}" when it took it. (original `project_page.rs:547-558`)
    pub(super) fn send_project_to(&mut self, project: u64, row: u64, cx: &mut Cx) {
        let Some((_, session, label)) = self.live_targets().into_iter().find(|(r, ..)| *r == row) else { self.toast_error(tr(NO_SESSION), cx); return };
        let sent = self.reference_of(Target::Project(project)).map_err(|why| trf("No reference: {0}", &[&why])).and_then(|text| self.paste_to(&session, &label, text, true).map(drop));
        if let Err(why) = sent { self.toast_error(why, cx); }
    }
    /// The session can answer nothing more through this window's connection (it went, or the connection closed): its
    /// requests wait no more (an answer comes only through the connection that asked).
    pub(super) fn asks_lost(&mut self, session: &str) { self.sending.asks.retain(|a| a.session != session); }
    /// The requests still waiting for an answer from `session`.
    #[cfg(test)]
    pub(super) fn asks_of(&self, session: &str) -> usize { self.sending.asks.iter().filter(|a| a.session == session).count() }
    /// A session's answer to a text this window asked it to paste: a refusal is shown with the session's reason (the
    /// original's `NotSent::message`), an acceptance as "Sent to {name}" when the asker wanted it told.
    pub(super) fn paste_answered(&mut self, session: &str, answer: rustam_proto::Pasted, cx: &mut Cx) {
        let Some(k) = self.sending.asks.iter().position(|a| a.id == answer.id && a.session == session) else { return };
        let ask = self.sending.asks.remove(k);
        match (answer.refused, ask.tell) {
            (Some(why), Tell::Paste) => self.toast_error(paste_not_reached(&ask.name, &why), cx),
            (Some(why), _) => self.toast_error(why, cx),
            (None, Tell::Sent) => self.toast(trf("Sent to {0}", &[&ask.name]), cx),
            (None, Tell::Quiet | Tell::Paste) => {}
        }
    }
    /// "Fork": a new session that continues a copy of the conversation (`claude --resume <id> --fork-session`).
    pub(super) fn fork_conversation(&mut self, id: u64, cx: &mut crate::app::Cx) {
        let Some((project_id, conversation)) = self.model.sessions.iter().find(|s| s.id == id).and_then(|s| s.claude.clone().map(|c| (s.project_id, c))) else { return };
        let Some(project) = self.model.projects.iter().find(|p| p.id == project_id).filter(|p| !p.dir.as_os_str().is_empty()) else { return };
        let dir = project.dir.clone();
        self.launch_program(vec![self.settings.claude_bin.clone()], dir, project_id, None, Some(conversation), None, true, None, cx);
    }
    /// "Continue in new session…" (original `window.rs:208`, `sessions.rs:695`): the dialog of a new session opens on
    /// the conversation's folder with the folder's next name; its Start starts the session there and, once the session is
    /// up, its input box gets "Continue from session …. Task: " (`paste_when_ready`). The folder is the conversation's at
    /// the choice of the item; the text is made at Start (`continue_at_start`), as the original makes it then.
    pub(super) fn continue_new(&mut self, id: u64, cx: &mut Cx) {
        let Some(conversation) = self.conversation_of(id) else { return };
        match self.continued_for(&conversation) {
            Ok((folder, _)) => { self.open_new_dialog_at(folder.display().to_string(), Some(conversation), cx); }
            Err(why) => self.toast_error(trf("Could not continue: {0}", &[&why]), cx),
        }
    }
    /// Start of the dialog opened by "Continue in new session…" (the start was just asked for): the text of the
    /// conversation as it is now (the original's `open_session_with_reference` at Start: the hub name the conversation
    /// has then) goes to the starting session, pasted once it is up. Without it the session starts bare and says why.
    pub(super) fn continue_at_start(&mut self, conversation: &str, cx: &mut Cx) {
        match self.continued_for(conversation) {
            Ok((_, text)) => self.paste_when_up(text),
            Err(why) => self.toast_error(trf("Could not continue: {0}", &[&why]), cx),
        }
    }
    /// The model can still name a transcript after its file went away; check it at the action.
    pub(super) fn transcript_available(&mut self, id: u64, cx: &mut Cx) -> bool {
        if self.model.sessions.iter().find(|s| s.id == id).and_then(|s| s.transcript.as_deref()).is_some_and(Path::is_file) { return true; }
        self.toast_error(tr("Transcript is not available yet"), cx);
        false
    }
    /// "Show location": the folder of the transcript opens in the file manager.
    pub(super) fn show_location(&mut self, id: u64, cx: &mut Cx) {
        if !self.transcript_available(id, cx) { return; }
        let Some(folder) = self.model.sessions.iter().find(|s| s.id == id).and_then(|s| s.transcript.as_deref().and_then(Path::parent).map(Path::to_path_buf)) else { return };
        let mut command = std::process::Command::new("xdg-open");
        command.arg(folder);
        let result = (self.link.hooks.spawn)(self.handle.as_ref(), command);
        self.set_command_note(result.err().map(|e| trf("Could not open the folder: {0}", &[&e])));
    }
    /// The answer of the rename dialog: the name goes to the registry when this window may write it. Written, it is the
    /// name of the conversation at once: the window's copy of the registry's names takes it (`Data::named`) and the
    /// model is made again from it, so the row, the tab's head, the reader, the tray and the search show it in this
    /// very frame — also over a running Claude Code's own name, which is older than it (`data::session_name`).
    pub(super) fn rename_conversation(&mut self, target: Target, name: String, cx: &mut Cx) {
        let Target::Session(id) = target else { return };
        if let Some(why) = self.rename_off() { self.toast_error(why, cx); return; }
        let Some(conversation) = self.conversation_of(id) else { self.toast_error(tr("The session has no conversation to name yet"), cx); return };
        let shown = name.clone();
        if !self.registry_write("name", cx, |sink| sink.set_session_name(&conversation, name)) { return; }
        if let Some(data) = self.data.as_mut() {
            data.named(&conversation, &shown, chrono::Utc::now().timestamp_millis());
            // A running Claude Code of the conversation takes the name too, over its messaging socket (never typed into
            // its input, which may hold the owner's text).
            let peer = data.live_peer(&conversation);
            let model = data.model_now();
            if let Some((socket, sessions, pid)) = peer { (self.link.hooks.rename_live)(socket, sessions, pid, shown); }
            self.apply_model(model, cx);
        }
        self.toast(tr("Renamed"), cx);
    }
    // The question and the answer of "Delete…" are in `delete.rs` (one for an open session and a saved conversation, as
    // the original's `delete_dialog`).
}

#[cfg(test)]
mod tests {
    use std::fs;
    use rustam_data::load::{Paths, load};
    use rustam_data::store::{registry, sessions_fs::encode};
    use super::super::data::World;
    use super::*;

    #[test]
    fn the_send_label_has_no_dangling_dash() {
        assert_eq!(Ui::target_label("Sample tab", ""), "Sample tab");
        assert_eq!(Ui::target_label("Sample tab", "/work/x"), "Sample tab — /work/x");
    }

    /// The lookups as they were before A4-03 (a fresh read-only load of the store per click): the oracle.
    fn old_reference(paths: &Paths, subject: Subject<'_>) -> Result<String, String> {
        let loaded = load(paths, false);
        match subject {
            Subject::Project(dir) => loaded.projects.iter().find(|p| p.path == dir).map(reference_text).ok_or_else(|| "the project is not in the list".to_owned()),
            Subject::Session(id) => {
                let names = if loaded.registry_unreadable.is_none() { registry::load(&paths.config.join("projects.json")).session_names } else { Default::default() };
                loaded.projects.iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == id)
                    .map(|s| session_reference_text(s, names.get(id).map(String::as_str).unwrap_or(&s.title))).ok_or_else(|| "the conversation is not in the list".to_owned())
            }
        }
    }
    fn old_continue(paths: &Paths, id: &str) -> Result<(PathBuf, String), String> {
        let loaded = load(paths, false);
        let meta = loaded.projects.iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == id).ok_or("the conversation is not in the list")?;
        let names = if loaded.registry_unreadable.is_none() { registry::load(&paths.config.join("projects.json")).session_names } else { Default::default() };
        let name = names.get(id).cloned().unwrap_or_else(|| meta.title.clone());
        Ok((meta.cwd.clone(), crate::ui::settings::Prompts::default().continue_text(&name, &meta.id, &meta.path)))
    }

    /// A4-03: "Copy reference", "Send reference" and "Continue in new session…" take their text from the list the
    /// window's data loaded on its worker; it is the text the old scan per click gave (on test data in a folder of the
    /// test: a project with a title and a summary, a conversation with a hub name).
    #[test]
    fn the_references_from_the_loaded_list_are_the_ones_the_old_scan_gave() {
        let root = super::super::test_dir::TestDir::new("w66", "ref");
        let paths = Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") };
        let dir = root.join("work").join("proj");
        let folder = paths.claude.join("projects").join(encode(&dir));
        for d in [&dir, &paths.config, &folder] { fs::create_dir_all(d).unwrap(); }
        fs::write(paths.config.join("config.toml"), "roots = []\n").unwrap();
        fs::write(folder.join("conv-r.jsonl"), format!("{{\"cwd\":\"{}\",\"type\":\"user\",\"timestamp\":\"2026-11-18T00:00:00Z\",\"message\":{{\"content\":\"hello there\"}}}}\n", dir.display())).unwrap();
        fs::write(paths.config.join("projects.json"), format!("{{\"projects\":{{\"{}\":{{\"title\":\"Proj\",\"last_opened\":null,\"summary\":\"About it\"}}}},\"session_names\":{{\"conv-r\":\"Named\"}}}}", dir.display())).unwrap();
        let mut world = World::default();
        world.replace(load(&paths, false));
        let project = world.projects().iter().find(|p| p.sessions.iter().any(|s| s.id == "conv-r")).expect("the test's project is listed").path.clone();
        for subject in [Subject::Project(&project), Subject::Project(Path::new("/nowhere")), Subject::Session("conv-r"), Subject::Session("nope")] {
            let name = if let Subject::Session(id) = subject { world.row_name(id) } else { None };
            assert_eq!(reference_in(world.projects(), name.as_deref(), subject), old_reference(&paths, subject), "{subject:?}");
        }
        assert!(reference_in(world.projects(), None, Subject::Project(&project)).unwrap().starts_with("Project Proj — "));
        let line = reference_in(world.projects(), world.row_name("conv-r").as_deref(), Subject::Session("conv-r")).unwrap();
        assert_eq!(line, format!("Claude Code session \"Named\" — project {}, transcript {}", dir.display(), folder.join("conv-r.jsonl").display()), "a renamed conversation is named as the owner sees it");
        assert!(!line.contains("hello there") && line.lines().count() == 1, "no message text");
        let prompts = crate::ui::settings::Prompts::default();
        let continued = continue_in(world.projects(), world.hub_name("conv-r"), &prompts, "conv-r");
        assert_eq!(continued, old_continue(&paths, "conv-r"));
        assert!(continued.unwrap().1.starts_with("Continue from session \"Named\" (id conv-r"), "the hub name of the load");
        // the prompt of the settings is what the new session gets
        let changed = crate::ui::settings::Prompts { continue_new: "Go on with {name} ({id}): ".into(), ..prompts.clone() };
        assert_eq!(continue_in(world.projects(), world.hub_name("conv-r"), &changed, "conv-r").unwrap().1, "Go on with Named (conv-r): ");
        assert_eq!(continue_in(world.projects(), world.hub_name("nope"), &prompts, "nope"), old_continue(&paths, "nope"));
    }

    /// A conversation renamed on the go (`/rename` in its running Claude Code, a name the hub never heard of) is named in
    /// its reference as its row names it, not by its hub name or title alone.
    #[test]
    fn the_reference_of_a_renamed_on_the_go_conversation_has_the_name_of_its_row() {
        let root = super::super::test_dir::TestDir::new("w66", "ref-live");
        let paths = Paths { config: root.join("config"), cache: root.join("cache"), claude: root.join("claude") };
        let dir = root.join("work").join("proj");
        let folder = paths.claude.join("projects").join(encode(&dir));
        for d in [&dir, &paths.config, &folder] { fs::create_dir_all(d).unwrap(); }
        fs::write(paths.config.join("config.toml"), "roots = []\n").unwrap();
        fs::write(folder.join("conv-l.jsonl"), format!("{{\"cwd\":\"{}\",\"type\":\"user\",\"timestamp\":\"2026-11-18T00:00:00Z\",\"message\":{{\"content\":\"hello there\"}}}}\n", dir.display())).unwrap();
        fs::write(paths.config.join("projects.json"), format!("{{\"projects\":{{\"{}\":{{\"title\":\"Proj\",\"last_opened\":null,\"summary\":\"\"}}}}}}", dir.display())).unwrap();
        let mut loaded = load(&paths, false);
        loaded.live.push(rustam_data::store::LiveSession { session_id: "conv-l".into(), pid: 1, status: "idle".into(), cwd: dir.clone(), name: Some("Renamed live".into()), name_source: Some("user".into()), name_since: Some(5), ..Default::default() });
        let mut world = World::default();
        world.replace(loaded);
        let meta = world.projects().iter().flat_map(|p| p.sessions.iter()).find(|s| s.id == "conv-l").expect("the conversation is listed");
        assert_ne!(meta.shown_name(None), "Renamed live", "the store alone does not know the new name");
        assert_eq!(world.row_name("conv-l").as_deref(), Some("Renamed live"));
        let line = reference_in(world.projects(), world.row_name("conv-l").as_deref(), Subject::Session("conv-l")).unwrap();
        assert_eq!(line, format!("Claude Code session \"Renamed live\" — project {}, transcript {}", dir.display(), folder.join("conv-l.jsonl").display()));
    }
}
