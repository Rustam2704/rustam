//! Closes the owner asks for where the tab's bar is not seen: "Close all sessions" of a project, and "Close" of a
//! session's menu for a tab that is not the one shown. Each tab closes as its own "Close" does (`bar.rs`): a running
//! session is asked who is alive and closes when only its program is; when more lives, the bar keeps its choice.
//! What this adds is that the owner sees that choice: one window names every such session and what still runs in it,
//! with "Kill all and close", "Close programs only" and "Leave open".
//!
//! Who owns what:
//! - the tabs the question "Close all sessions of …?" was asked about: `CloseAll::asked` (the answer closes those, not
//!   a tab opened while the question was on screen);
//! - the sessions such a close asked who is alive and waits for: `waiting` (set when the question went out, cleared
//!   by the answer, the end of the connection or the session's end);
//! - tabs still starting when the close was asked: `starting`; each is asked when its program runs, or forgotten when
//!   it ends or never comes up;
//! - the sessions whose answer found more than the program alive: `held`, until the window shows them (`shown`); the
//!   bar's own state (`Entry::choice`) stays the truth of whether a choice is still open;
//! - what could not be asked: `refused`, said in one toast once nothing is waited for.
use std::collections::HashSet;
use rustam_client::sessions::SessionEvent;
use rustam_proto::ProgramState;
use super::Ui;
use super::bar;
use super::dialog::{Button, Dialog, DialogAct};
use super::toast::ToastButton;
use super::view::ended;
use crate::app::Cx;
use crate::i18n::{tr, trf};

/// The owner's choice for the sessions that still run more than their program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldAct { KillAll, ClosePrograms, Leave }

/// How many sessions the window names one by one; the rest are counted.
const NAMED: usize = 8;

#[derive(Debug, Default)]
pub struct CloseAll {
    asked: Option<(u64, Vec<u64>)>,
    waiting: HashSet<String>,
    starting: HashSet<String>,
    held: Vec<String>,
    shown: Vec<String>,
    refused: Vec<(String, String)>,
}

impl Ui {
    /// "Close all sessions" of a project's menu. With a session that runs (or starts), one question first: closing stops
    /// their programs, the conversations stay. With only ended tabs, cards and readers, they go at once.
    pub(super) fn ask_close_project(&mut self, id: u64, cx: &mut Cx) {
        let rows: Vec<u64> = self.model.project_tabs(id).map(|s| s.id).collect();
        let running = self.model.project_tabs(id).filter(|s| s.terminal.is_some() && !ended(s)).count();
        if running == 0 { self.close_rows(&rows, cx); return; }
        let Some(name) = self.model.projects.iter().find(|p| p.id == id).map(|p| p.name.clone()) else { return };
        let body = if running == 1 { tr("1 session runs in it. Its program stops; the conversation stays and can be resumed.").into_owned() }
            else { trf("{0} sessions run in it. Their programs stop; the conversations stay and can be resumed.", &[&running]) };
        let buttons = vec![
            Button { label: tr("Cancel").into_owned(), act: DialogAct::Close, danger: false },
            Button { label: tr("Close all").into_owned(), act: DialogAct::CloseProject(id), danger: true },
        ];
        self.close_all.asked = Some((id, rows));
        self.open_dialog(Dialog::alert(trf("Close all sessions of {0}?", &[&super::delete::shorten_name(&name)]), body, buttons), cx);
    }
    /// "Close all" of that question: the tabs it was asked about that are still there.
    pub(super) fn close_project_answered(&mut self, id: u64, cx: &mut Cx) {
        let Some((_, rows)) = self.close_all.asked.take().filter(|(project, _)| *project == id) else { return };
        self.close_rows(&rows, cx);
    }
    /// Close the tabs `rows` as each one's own "Close" does, and watch the running ones' answers.
    pub(super) fn close_rows(&mut self, rows: &[u64], cx: &mut Cx) {
        for &row in rows {
            let Some(s) = self.model.sessions.iter().find(|s| s.id == row) else { continue };
            let (terminal, card, running, known, name) = (s.terminal.clone(), s.card.as_ref().map(|c| c.session.clone()), !ended(s), s.own.is_some(), s.name.clone());
            match (terminal, card) {
                // a start on its way: asked when its program runs
                (Some(terminal), _) if running && !known => { self.close_all.starting.insert(terminal); }
                (Some(terminal), _) if running => self.ask_watched(&terminal, name),
                (Some(session), _) | (None, Some(session)) => { self.close_nonlive(None, Some(&session), cx); }
                (None, None) => { self.close_reader(row, cx); }
            }
        }
        self.close_all_settle(cx);
        self.rebuild(cx);
    }
    fn ask_watched(&mut self, terminal: &str, name: String) {
        match self.bar_ask_close(terminal) {
            Ok(()) => { self.close_all.waiting.insert(terminal.to_owned()); }
            Err(why) => self.close_all.refused.push((name, why)),
        }
    }
    fn name_of(&self, terminal: &str) -> String {
        self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(terminal)).map_or_else(|| terminal.to_owned(), |s| s.name.clone())
    }
    /// The session news, after the bar took it (`launch.rs`): the answers, ends and starts of the sessions watched here.
    pub(super) fn close_all_news(&mut self, events: &[SessionEvent], cx: &mut Cx) {
        if self.close_all.waiting.is_empty() && self.close_all.starting.is_empty() { return; }
        for event in events {
            match event {
                SessionEvent::Alive(id, _) if self.close_all.waiting.remove(id) => {
                    if self.state.bars.get(id).is_some_and(|e| e.choice) { self.close_all.held.push(id.clone()); }
                    else if !self.state.bars.is_closing(id) { let name = self.name_of(id); self.close_all.refused.push((name, tr("the close could not be sent").into_owned())); }
                }
                SessionEvent::Disconnected { id, reason, .. } | SessionEvent::ConnectFailed(id, reason) => {
                    if self.close_all.waiting.remove(id) | self.close_all.starting.remove(id) {
                        let name = self.name_of(id);
                        self.close_all.refused.push((name, trf("the connection closed ({0})", &[reason])));
                    }
                }
                SessionEvent::Added(id, welcome) => self.started_while_closing(id, welcome.state.as_ref()),
                SessionEvent::Changed(id, info) => self.started_while_closing(id, info.program_state.as_ref()),
                SessionEvent::Removed(id, _) => { self.close_all.waiting.remove(id); self.close_all.starting.remove(id); }
                _ => {}
            }
        }
        self.close_all_settle(cx);
    }
    /// A tab that was starting when it was asked to close: its program runs now, so it is asked; one that ended is done.
    fn started_while_closing(&mut self, id: &str, state: Option<&ProgramState>) {
        if !self.close_all.starting.contains(id) { return; }
        match state {
            Some(ProgramState::Running) => { self.close_all.starting.remove(id); let name = self.name_of(id); self.ask_watched(id, name); }
            Some(ProgramState::Exited { .. } | ProgramState::Leftover | ProgramState::CloseRequested) => { self.close_all.starting.remove(id); }
            None => {}
        }
    }
    /// Once nothing is waited for: what could not be asked, in one toast; the sessions still running more, in one window
    /// (or, when another dialog is open, a toast whose button shows it).
    fn close_all_settle(&mut self, cx: &mut Cx) {
        if !self.close_all.waiting.is_empty() { return; }
        let refused = std::mem::take(&mut self.close_all.refused);
        if !refused.is_empty() {
            let lines: Vec<String> = refused.iter().map(|(name, why)| format!("{name}: {why}")).collect();
            self.toast_error(trf("Not closed now: {0}", &[&lines.join("; ")]), cx);
        }
        if self.close_all.held.is_empty() { return; }
        let ours = matches!(&self.dialog, Some(Dialog::Alert { buttons, .. }) if buttons.iter().any(|b| matches!(b.act, DialogAct::Held(_))));
        if self.dialog.is_some() && !ours {
            let count = self.close_all.held.len();
            let label = tr("Show").into_owned();
            self.toast_button_with(trf("Processes still run in {0} sessions", &[&count]), true, Some(ToastButton { label, action: Box::new(|ui, cx| ui.show_held(cx)) }), cx);
            return;
        }
        self.show_held(cx);
    }
    /// The window of the sessions that still run more than their program; the ones whose choice was taken meanwhile (on
    /// their bar) are left out.
    fn show_held(&mut self, cx: &mut Cx) {
        let mut ids = std::mem::take(&mut self.close_all.shown);
        ids.append(&mut self.close_all.held);
        let mut seen = HashSet::new();
        ids.retain(|id| seen.insert(id.clone()) && self.state.bars.get(id).is_some_and(|e| e.choice && e.open));
        if ids.is_empty() { return; }
        let mut lines: Vec<String> = ids.iter().take(NAMED).map(|id| format!("• {}: {}", self.name_of(id), self.alive_line(id))).collect();
        if ids.len() > NAMED { lines.push(trf("and {0} more", &[&(ids.len() - NAMED)])); }
        let body = format!("{}\n\n{}", tr("Besides the program, these still run. Killing them may lose their unsaved work."), lines.join("\n"));
        let title = if ids.len() == 1 { tr("Processes still run in 1 session").into_owned() } else { trf("Processes still run in {0} sessions", &[&ids.len()]) };
        let buttons = vec![
            Button { label: tr("Leave open").into_owned(), act: DialogAct::Held(HeldAct::Leave), danger: false },
            Button { label: tr("Close programs only").into_owned(), act: DialogAct::Held(HeldAct::ClosePrograms), danger: false },
            Button { label: tr("Kill all and close").into_owned(), act: DialogAct::Held(HeldAct::KillAll), danger: true },
        ];
        self.close_all.shown = ids;
        self.open_dialog(Dialog::alert(title, body, buttons), cx);
    }
    /// The owner's choice in that window: each session shown gets it, as from its own bar (`bar::Act`).
    pub(super) fn held_answered(&mut self, act: HeldAct, cx: &mut Cx) {
        let act = match act { HeldAct::KillAll => bar::Act::EndAll, HeldAct::ClosePrograms => bar::Act::CloseProgram, HeldAct::Leave => bar::Act::Cancel };
        for id in std::mem::take(&mut self.close_all.shown) { self.bar_do_on(&id, act, cx); }
        self.rebuild(cx);
    }
}

#[cfg(test)]
mod tests;
