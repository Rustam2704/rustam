//! What the window has chosen: the project, the row of its session list (none: the project's page) and the row whose
//! transcript is read in place of its card. One writer, `Ui::reselect`: what a change takes off the screen is left at the
//! change itself — the field of the project's page loses the keyboard and is saved (`Ui::overview_leave`) — not by a later
//! look at what the screen shows, and never by a rebuild.
use super::Ui;
use super::model::Model;
use super::view::{SESSION_SCROLL, is_open};
use crate::app::Cx;

/// The three parts of the choice, as `ViewState` keeps them (`selected_project`, `selected_session`, `reading`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Selection { pub(super) project: u64, pub(super) session: Option<u64>, pub(super) reading: Option<u64> }

impl Ui {
    pub(super) fn selection(&self) -> Selection {
        Selection { project: self.state.selected_project, session: self.state.selected_session, reading: self.state.reading }
    }
    /// The one writer of the selection: `change` edits a copy of it, the copy is taken when it differs (a read row that
    /// is not the chosen one is read no more). Another project
    /// starts with its delegates folded and its session list at the top. Then the page of a field being edited is looked
    /// at, also without a change (the project went from the model under an unchanged id): a page that is not the one shown
    /// now is left and its field saved, here and now. True when the selection moved.
    pub(super) fn reselect(&mut self, cx: &mut Cx, change: impl FnOnce(&mut Selection)) -> bool {
        let from = self.selection();
        let mut to = from;
        change(&mut to);
        // Only the chosen row is read in place of its card.
        if to.reading.is_some() && to.reading != to.session { to.reading = None; }
        if to != from {
            self.state.selected_project = to.project;
            self.state.selected_session = to.session;
            self.state.reading = to.reading;
            if to.project != from.project { self.state.delegates_open = false; self.state.project_in_all = false; self.state.tree.scroll.remove(&SESSION_SCROLL); }
        }
        self.overview_leave(cx);
        to != from
    }
    /// A move of the selection the window made by itself, not at the owner's hand (the owner's clicks and keys are his
    /// own news): one line in the window's journal — what was chosen, what is now, and why — so the next jump is seen at
    /// once (p-ovw). `before`: the model the old choice was made in (its rows name what was chosen).
    pub(super) fn tell_moved(&self, from: Selection, before: &Model, why: &str) {
        let to = self.selection();
        if to == from { return; }
        eprintln!("rustam: selection: {} -> {}: {why}", said(before, from), said(&self.model, to));
    }
}

/// The open rows beside the row `chosen` in the column of `project`, nearest first: the ones after it, then the ones
/// before it going back. The tab that takes the place of a chosen tab that went (a closed tab, `settle`; a row that went
/// from the model, `Ui::apply_model`).
pub(super) fn beside(model: &Model, project: u64, chosen: u64) -> Vec<u64> {
    let open: Vec<u64> = model.sessions.iter().filter(|s| s.project_id == project && is_open(s)).map(|s| s.id).collect();
    let Some(at) = open.iter().position(|s| *s == chosen) else { return Vec::new() };
    open[at + 1..].iter().chain(open[..at].iter().rev()).copied().collect()
}

/// A choice in words, for the journal: the project's folder and the row's name with its session and conversation.
fn said(model: &Model, s: Selection) -> String {
    let project = model.projects.iter().find(|p| p.id == s.project).map_or_else(|| format!("project {}", s.project), |p| p.dir.display().to_string());
    let Some(id) = s.session else { return format!("{project} (overview)") };
    match model.sessions.iter().find(|r| r.id == id) {
        Some(row) => format!("{project} row {id} \"{}\" session {} conversation {}", row.name, row.terminal.as_deref().unwrap_or("-"), row.claude.as_deref().unwrap_or("-")),
        None => format!("{project} row {id}"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::{Model, OwnState, ProjectRow, SessionRow, Status};
    use super::super::{Ui, UiStats};
    use crate::app::Cx;
    use std::sync::Arc;

    fn project(id: u64, dir: &str) -> ProjectRow {
        ProjectRow { id, name: dir.into(), path: dir.into(), dir: dir.into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(),
            pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None }
    }
    /// The row of a running tab of rustam (its session `s<id>`).
    fn tab(id: u64, project_id: u64) -> SessionRow {
        SessionRow { id, project_id, name: format!("tab {id}"), subtitle: String::new(), live: true, status: Status::Working, time: String::new(),
            terminal: Some(format!("s{id}")), card: None, own: Some(OwnState { state: Some(rustam_proto::ProgramState::Running), agents: 0, tasks: 0, shell: None }),
            claude: Some(format!("c{id}")), transcript: None, foreign_pid: None }
    }
    /// A window that shows project 1 with the tabs 10, 11, 12 and has chosen tab 11 (the owner works in it).
    fn window() -> (Ui, Cx) {
        let model = Model { projects: vec![project(1, "/w/a"), project(2, "/w/a/sub")], sessions: vec![tab(10, 1), tab(11, 1), tab(12, 1)], ..Model::default() };
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.reselect(&mut cx, |s| { s.project = 1; s.session = Some(11); });
        (ui, cx)
    }
    fn chosen(ui: &Ui) -> (u64, Option<u64>) { (ui.state.selected_project, ui.state.selected_session) }

    /// The row of the chosen tab comes under another project in a new model (its conversation's folder became a project of
    /// its own): the tab is the same, so it stays chosen, and its project with it — the window does not fall to an overview.
    #[test]
    fn a_chosen_tab_whose_row_is_under_another_project_now_stays_chosen() {
        let (mut ui, mut cx) = window();
        let mut next = ui.model.clone();
        next.sessions[1].project_id = 2;
        ui.apply_model(next, &mut cx);
        assert_eq!(chosen(&ui), (2, Some(11)));
    }
    /// The chosen tab's row went from the model while it ran: the tab beside it is chosen, as for a closed tab, not the
    /// project's overview; with no tab left, the overview.
    #[test]
    fn a_chosen_tab_that_went_from_the_model_gives_its_place_to_the_tab_beside_it() {
        let (mut ui, mut cx) = window();
        let mut next = ui.model.clone();
        next.sessions.retain(|s| s.id != 11);
        ui.apply_model(next, &mut cx);
        assert_eq!(chosen(&ui), (1, Some(12)), "the tab after it");
        let mut next = ui.model.clone();
        next.sessions.retain(|s| s.id != 12);
        ui.apply_model(next, &mut cx);
        assert_eq!(chosen(&ui), (1, Some(10)), "the last tab: the one before it");
        let mut next = ui.model.clone();
        next.sessions.clear();
        ui.apply_model(next, &mut cx);
        assert_eq!(chosen(&ui), (1, None), "no tab is left: the overview");
    }
    /// A new model with the chosen row where it was changes nothing.
    #[test]
    fn a_new_model_with_the_chosen_row_keeps_the_choice() {
        let (mut ui, mut cx) = window();
        let mut next = ui.model.clone();
        next.sessions[1].status = Status::Idle;
        ui.apply_model(next, &mut cx);
        assert_eq!(chosen(&ui), (1, Some(11)));
    }
}
