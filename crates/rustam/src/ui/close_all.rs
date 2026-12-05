//! Closes the owner asks for where the tab's bar is not seen: "Close all sessions" of a project, and "Close" of a
//! session's menu for a tab that is not the one shown. Each tab closes as its own "Close" does (`bar.rs`): a running
//! session is asked who is alive and closes when only its program is; when more lives, its bar keeps the choice. What
//! this adds is that the owner sees that choice: one window names every such session, and every session whose program
//! already left processes behind, with what still runs in it: "Leave open", "Close programs only", "Kill all and close"
//! (the bar's own acts).
//!
//! Who owns what:
//! - whether a session's close was asked from where its bar is not seen, and whether it waits to be named in the
//!   window: its bar entry (`Entry::watched`, `Entry::held`, `bar.rs`), which goes with the session and its connection;
//!   nothing here keeps a second list of sessions in flight;
//! - the tabs the question "Close all sessions of …?" was asked about: `CloseAll::asked` (its answer closes those, not a
//!   tab opened while the question was on screen);
//! - the sessions the window on screen names: `CloseAll::shown`, for its answer; a window that is not on screen any more
//!   names nothing.
//!
//! The window shows when a held session appears (the session news, `close_rows`) and no other dialog is open; else when
//! that dialog closes (`Ui::dialog_reacted`). A tab still starting is not asked: it has no program to ask yet, and the
//! toast of what was not closed names it.
use super::Ui;
use super::bar;
use super::dialog::{Button, Dialog, DialogAct};
use super::view::ended;
use crate::app::Cx;
use crate::i18n::{tr, trf};
use rustam_proto::ProgramState;

/// The owner's choice for the sessions that still run more than their program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldAct { KillAll, ClosePrograms, Leave }

/// How many sessions the window names one by one; the rest are counted.
const NAMED: usize = 8;

#[derive(Debug, Default)]
pub struct CloseAll {
    asked: Option<(u64, Vec<u64>)>,
    shown: Vec<String>,
}

/// The program of the row is known and has not exited: something in the session runs (its program, or what it left).
fn runs(s: &super::model::SessionRow) -> bool {
    s.terminal.is_some() && s.own.as_ref().is_some_and(|o| !matches!(o.state, Some(ProgramState::Exited { .. })))
}
fn left_behind(s: &super::model::SessionRow) -> bool {
    matches!(s.own.as_ref().and_then(|o| o.state.as_ref()), Some(ProgramState::Leftover))
}

impl Ui {
    /// "Close all sessions" of a project's menu. With a session that runs, one question first: closing stops their
    /// programs, the conversations stay. With only ended tabs, cards and readers, they go at once.
    pub(super) fn ask_close_project(&mut self, id: u64, cx: &mut Cx) {
        let rows: Vec<u64> = self.model.project_tabs(id).map(|s| s.id).collect();
        let running = self.model.project_tabs(id).filter(|s| runs(s)).count();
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
    /// "Close N sessions" of the menu of the ticked rows (`multisel.rs`): the same path over the open tabs among them — one
    /// question always, naming the rows, then each closes as its own "Close" does, then the window of what still runs. The
    /// set is let go when they are closed, not when the question is cancelled.
    pub(super) fn ask_close_marked(&mut self, cx: &mut Cx) {
        let open = self.marked_open();
        if open.is_empty() { return; }
        let rows: Vec<&super::model::SessionRow> = self.model.sessions.iter().filter(|s| open.contains(&s.id)).collect();
        let running = rows.iter().filter(|s| runs(s)).count();
        let names: Vec<&str> = rows.iter().map(|s| s.name.as_str()).collect();
        let mut body = super::multisel::named_lines(&names).join("\n");
        if running > 0 {
            let runs = if rows.len() == 1 { tr("It runs. Its program stops; the conversation stays and can be resumed.").into_owned() }
                else if running == 1 { tr("1 of them runs. Its program stops; the conversation stays and can be resumed.").into_owned() }
                else { trf("{0} of them run. Their programs stop; the conversations stay and can be resumed.", &[&running]) };
            body = format!("{body}\n\n{runs}");
        }
        let rows = open;
        let title = if rows.len() == 1 { tr("Close 1 session?").into_owned() } else { trf("Close {0} sessions?", &[&rows.len()]) };
        let buttons = vec![
            Button { label: tr("Cancel").into_owned(), act: DialogAct::Close, danger: false },
            Button { label: tr("Close").into_owned(), act: DialogAct::CloseMarked, danger: true },
        ];
        self.open_dialog(Dialog::alert(title, body, buttons), cx);
    }
    /// "Close" of that question: the open tabs among the ticked rows, as they are now.
    pub(super) fn close_marked_answered(&mut self, cx: &mut Cx) {
        let rows = self.marked_open();
        self.marks_clear();
        self.close_rows(&rows, cx);
    }
    /// "Close all" of that question: the tabs it was asked about that are still there.
    pub(super) fn close_project_answered(&mut self, id: u64, cx: &mut Cx) {
        let Some((_, rows)) = self.close_all.asked.take().filter(|(project, _)| *project == id) else { return };
        self.close_rows(&rows, cx);
    }
    /// Close the tabs `rows` from where their bars are not seen: a running session is asked who is alive (watched), a
    /// session whose program left processes behind waits for the window, an ended session, a dead tab's card and a
    /// reader tab go. What cannot be asked now is said in one toast, every one with its reason.
    pub(super) fn close_rows(&mut self, rows: &[u64], cx: &mut Cx) {
        let mut refused: Vec<String> = Vec::new();
        for &row in rows {
            let Some(s) = self.model.sessions.iter().find(|s| s.id == row) else { continue };
            let (terminal, card, name) = (s.terminal.clone(), s.card.as_ref().map(|c| c.session.clone()), s.name.clone());
            let (starting, leftover, running) = (s.terminal.is_some() && s.own.is_none(), left_behind(s), !ended(s));
            match (terminal, card) {
                (Some(_), _) if starting => refused.push(format!("{name}: {}", tr("it is still starting"))),
                (Some(terminal), _) if leftover => self.state.bars.hold(&terminal),
                (Some(terminal), _) if running => if let Err(why) = self.bar_ask_close(&terminal) { refused.push(format!("{name}: {why}")) },
                (Some(session), _) | (None, Some(session)) => { self.close_nonlive(None, Some(&session), cx); }
                (None, None) => { self.close_reader(row, cx); }
            }
        }
        if !refused.is_empty() { self.toast_error(trf("Not closed now: {0}", &[&refused.join("; ")]), cx); }
        self.held_due(cx);
        self.rebuild(cx);
    }
    /// The window, when a session waits to be named in it and no other dialog is open (one that is, is answered first:
    /// its closing calls this again). The window on screen is shown again with the new ones added.
    pub(super) fn held_due(&mut self, cx: &mut Cx) {
        if self.state.bars.held().next().is_none() { return; }
        let ours = self.held_window_open();
        if self.dialog.is_some() && !ours { return; }
        // a window that is gone (answered, Esc) names nothing any more
        if !ours { self.close_all.shown.clear(); }
        let mut ids = std::mem::take(&mut self.close_all.shown);
        let mut held: Vec<String> = self.state.bars.held().map(str::to_owned).collect();
        held.sort();
        for id in held {
            self.state.bars.unhold(&id);
            if !ids.contains(&id) { ids.push(id); }
        }
        // a choice taken meanwhile on its own bar, or a session gone, is not named
        ids.retain(|id| self.still_held(id));
        if ids.is_empty() { if ours { self.close_dialog(cx); } return; }
        let mut lines: Vec<String> = ids.iter().take(NAMED).map(|id| format!("• {}: {}", self.held_name(id), self.alive_line(id))).collect();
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
    /// The dialog on screen is this window.
    pub(super) fn held_window_open(&self) -> bool {
        matches!(&self.dialog, Some(Dialog::Alert { buttons, .. }) if buttons.iter().any(|b| matches!(b.act, DialogAct::Held(_))))
    }
    /// The session still has its choice open on its bar, or its program left processes behind.
    fn still_held(&self, id: &str) -> bool {
        let Some(row) = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id)) else { return false };
        left_behind(row) || self.state.bars.get(id).is_some_and(|e| e.choice && e.open)
    }
    fn held_name(&self, id: &str) -> String {
        self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id)).map_or_else(|| id.to_owned(), |s| s.name.clone())
    }
    /// The owner's choice in the window: each session it named gets the act its own bar has for it now. "Leave open"
    /// takes back a running one's choice. A session whose program already exited has only its processes left: "Close
    /// programs only" leaves them running, and the toast says which sessions stay open for that.
    pub(super) fn held_answered(&mut self, act: HeldAct, cx: &mut Cx) {
        let mut stayed: Vec<String> = Vec::new();
        for id in std::mem::take(&mut self.close_all.shown) {
            let leftover = self.model.sessions.iter().any(|s| s.terminal.as_deref() == Some(id.as_str()) && left_behind(s));
            match act {
                HeldAct::KillAll => { self.bar_do_on(&id, bar::Act::EndAll, cx); }
                HeldAct::ClosePrograms if leftover => stayed.push(self.held_name(&id)),
                HeldAct::ClosePrograms => { self.bar_do_on(&id, bar::Act::CloseProgram, cx); }
                HeldAct::Leave if leftover => {}
                HeldAct::Leave => { self.bar_do_on(&id, bar::Act::Cancel, cx); }
            }
        }
        if !stayed.is_empty() {
            self.toast(trf("Left open, their programs had already exited: {0}", &[&stayed.join(", ")]), cx);
        }
        self.rebuild(cx);
    }
}

#[cfg(test)]
mod tests;
