//! The tray icon of the window (`--tray`): a glow while a session works, red while one waits for the owner.
//!
//! Who owns what:
//! - the item on the bus, its pictures and the clock of its glow belong to `rustam-tray::Tray`; this file only names
//!   the state that the model stands for (`summary`) and tells it when it changes (`Badge`);
//! - the one copy of "what the icon shows" is `Badge::shown`; the model is the only source of the state, so the
//!   icon is set from `apply_model` and from nowhere else, and not at all when the summary stayed the same;
//! - without `--tray` there is no `Tray` and no `Badge`: nothing is put on the bus (the old hub's icon is the owner's
//!   until it is replaced).
//!
//! A click on the icon puts an empty request into the inbox of the instance transport: the loop wakes and `wake`
//! takes it as it takes a request of a second launch. The tray item gives no activation token (the panel sends only
//! the pointer position), so there is no token for the compositor to raise the window with; see the report.
use calloop::LoopHandle;
use rustam_instance::Request;
use rustam_tray::{AppState, Tray, TrayConfig, strongest};
use super::Ui;
use super::commands::Inbox;
use super::model::{Model, Status};
use crate::wl::Win;

/// The state of the icon for the whole model, by the rules of `AppState` (needs input > working > finished > nothing):
/// a session that waits is `Attention`; one that works, or is idle with agents or background tasks still running,
/// or a background job that works, is `Working`; a live session whose work is finished is `Done`; a row without a
/// live session (`Gone`, a dead tab) is nothing.
pub fn summary(model: &Model) -> AppState {
    let sessions = model.sessions.iter().map(|s| match s.status {
        Status::Blocked => AppState::Attention,
        Status::Working => AppState::Working,
        Status::Idle | Status::Done if s.own.as_ref().is_some_and(|o| o.agents + o.tasks > 0) => AppState::Working,
        Status::Idle | Status::Done => AppState::Done,
        Status::Gone => AppState::Quiet,
    });
    let background = model.background.iter().map(|b| match b.status {
        Status::Blocked => AppState::Attention,
        Status::Working => AppState::Working,
        Status::Idle | Status::Done | Status::Gone => AppState::Quiet,
    });
    strongest(sessions.chain(background))
}

/// What the icon shows now: `change` answers whether the state is a new one.
#[derive(Default)]
pub struct Badge { shown: Option<AppState> }
impl Badge {
    pub fn change(&mut self, state: AppState) -> Option<AppState> {
        if self.shown == Some(state) { return None; }
        self.shown = Some(state);
        Some(state)
    }
}

/// Where a new state goes: the tray item, or (in tests) a record of the calls.
pub enum Sink {
    Item(Tray<'static, Win>),
    #[cfg(test)]
    Record(std::rc::Rc<std::cell::RefCell<Vec<AppState>>>),
}
impl Sink {
    fn set(&self, state: AppState) {
        match self {
            Self::Item(tray) => tray.set_state(state),
            #[cfg(test)]
            Self::Record(log) => log.borrow_mut().push(state),
        }
    }
}
pub struct Link { badge: Badge, sink: Sink }

/// The name of the item: the window's name on the bus, with the instance suffix when there is one.
pub fn config(instance: Option<&str>) -> Result<TrayConfig, String> {
    Ok(TrayConfig::new(rustam_instance::bus_name(instance)?, "rustam"))
}

impl Ui {
    /// `--tray`: the window puts an item on the bus when it joins its loop (`attach`). Without this call, never.
    pub fn want_tray(&mut self, config: TrayConfig) { self.tray_wanted = Some(config); }
    /// The item goes up, with the state of the model that is shown. Only in the live mode that has an inbox for clicks.
    pub(super) fn start_tray(&mut self, handle: &LoopHandle<'static, Win>) {
        let Some(config) = self.tray_wanted.take() else { return };
        let Some(inbox) = self.inbox.clone() else { return };
        match Tray::new(handle, config, move |token| click(&inbox, token)) {
            Ok(tray) => { self.tray = Some(Link { badge: Badge::default(), sink: Sink::Item(tray) }); self.sync_tray(); }
            Err(error) => eprintln!("rustam: tray: {error}"),
        }
    }
    /// The model changed: the icon follows when the summary is another one.
    pub(super) fn sync_tray(&mut self) {
        let state = summary(&self.model);
        if let Some(link) = &mut self.tray && let Some(state) = link.badge.change(state) { link.sink.set(state); }
    }
    #[cfg(test)]
    pub fn record_tray(&mut self) -> std::rc::Rc<std::cell::RefCell<Vec<AppState>>> {
        let log = std::rc::Rc::default();
        self.tray = Some(Link { badge: Badge::default(), sink: Sink::Record(std::rc::Rc::clone(&log)) });
        self.sync_tray();
        log
    }
    #[cfg(test)]
    pub fn has_tray(&self) -> bool { self.tray.is_some() }
}
/// A click: an empty request, so that the window wakes and looks at its inbox.
/// A click on the item is a request with no commands; the token the panel gave with the click lets the window raise itself.
fn click(inbox: &Inbox, token: Option<String>) { inbox.borrow_mut().push(Request { commands: Vec::new(), activation_token: token }); }

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::model::{BgRow, OwnState, SessionRow};
    use super::super::UiStats;
    use crate::anim::RenderStats;
    use std::sync::Arc;

    fn row(status: Status, own: Option<OwnState>) -> SessionRow {
        SessionRow { id: 1, project_id: 1, name: "s".into(), subtitle: String::new(), live: true, status, time: String::new(), terminal: None, card: None, own, claude: None, transcript: None, foreign_pid: None }
    }
    fn bg(status: Status) -> BgRow { BgRow { id: 1, project_id: 1, name: "b".into(), subtitle: String::new(), status, time: String::new(), job: "j".into() } }
    fn ui_with_model(model: Model) -> Ui { Ui::new(model, Arc::new(UiStats::default()), Arc::new(RenderStats::default()), Vec::new()) }
    fn with(sessions: Vec<SessionRow>, background: Vec<BgRow>) -> Model { Model { sessions, background, ..Model::default() } }

    #[test]
    fn the_model_gives_the_state_of_the_icon() {
        let agents = OwnState { state: None, agents: 1, tasks: 0 };
        let table = [
            (with(vec![], vec![]), AppState::Quiet, "nothing at all"),
            (with(vec![row(Status::Gone, None)], vec![bg(Status::Idle)]), AppState::Quiet, "a dead tab and an idle job are nothing"),
            (with(vec![row(Status::Working, None)], vec![]), AppState::Working, "a session works"),
            (with(vec![row(Status::Idle, Some(agents))], vec![]), AppState::Working, "idle, but agents run"),
            (with(vec![], vec![bg(Status::Working)]), AppState::Working, "a background job works"),
            (with(vec![row(Status::Blocked, None), row(Status::Working, None)], vec![]), AppState::Attention, "waiting for the owner beats working"),
            (with(vec![], vec![bg(Status::Blocked)]), AppState::Attention, "a job waits for the owner"),
            (with(vec![row(Status::Idle, None), row(Status::Gone, None)], vec![]), AppState::Done, "open, work finished"),
            (with(vec![row(Status::Done, None), row(Status::Idle, None)], vec![]), AppState::Done, "finished"),
            (with(vec![row(Status::Done, None), row(Status::Working, None)], vec![]), AppState::Working, "working beats finished"),
        ];
        for (model, want, why) in table { assert_eq!(summary(&model), want, "{why}"); }
    }

    #[test]
    fn the_icon_is_set_only_when_the_summary_changes() {
        let mut badge = Badge::default();
        assert_eq!(badge.change(AppState::Quiet), Some(AppState::Quiet), "the first state is shown");
        assert_eq!(badge.change(AppState::Quiet), None);
        assert_eq!(badge.change(AppState::Working), Some(AppState::Working));
        assert_eq!(badge.change(AppState::Working), None);
        assert_eq!(badge.change(AppState::Quiet), Some(AppState::Quiet));
    }

    #[test]
    fn the_window_tells_the_tray_when_its_model_changes_and_not_when_the_summary_stays() {
        let mut ui = ui_with_model(with(vec![], vec![]));
        let calls = ui.record_tray();
        assert_eq!(calls.borrow().as_slice(), [AppState::Quiet]);
        let mut cx = crate::app::Cx::default();
        ui.apply_model(with(vec![row(Status::Working, None)], vec![]), &mut cx);
        ui.apply_model(with(vec![row(Status::Working, None), row(Status::Working, None)], vec![]), &mut cx);
        assert_eq!(calls.borrow().as_slice(), [AppState::Quiet, AppState::Working], "a second working session changes nothing");
        ui.apply_model(with(vec![row(Status::Blocked, None)], vec![]), &mut cx);
        assert_eq!(calls.borrow().last(), Some(&AppState::Attention));
        assert_eq!(calls.borrow().len(), 3);
    }

    #[test]
    fn without_the_key_there_is_no_item() {
        let ui = ui_with_model(with(vec![], vec![]));
        assert!(!ui.has_tray());
        assert!(ui.tray_wanted.is_none());
    }

    #[test]
    fn the_name_of_the_item_carries_the_instance() {
        assert_eq!(config(None).unwrap().id, "dev.rustam.Hub");
        assert_eq!(config(Some("probe7e")).unwrap().id, "dev.rustam.Hub.probe7e");
        assert!(config(Some("bad-name")).is_err());
    }

    #[test]
    fn a_click_wakes_the_window_through_its_inbox() {
        let inbox: Inbox = Default::default();
        click(&inbox, Some("token".into()));
        assert_eq!(inbox.borrow().as_slice(), [Request { commands: Vec::new(), activation_token: Some("token".into()) }], "the token of the click goes with the request");
    }
}
