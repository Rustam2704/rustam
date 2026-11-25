//! What the window has chosen: the project, the row of its session list (none: the project's page) and the row whose
//! transcript is read in place of its card. One writer, `Ui::reselect`: what a change takes off the screen is left at the
//! change itself — the field of the project's page loses the keyboard and is saved (`Ui::overview_leave`) — not by a later
//! look at what the screen shows, and never by a rebuild.
use super::Ui;
use super::view::SESSION_SCROLL;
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
}
