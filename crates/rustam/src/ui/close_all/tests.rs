use std::cell::RefCell;
use std::rc::Rc;
use rustam_client::sessions::{SessionEvent, SessionInfo};
use rustam_proto::frame::Message;
use rustam_proto::{Agent, Agents, Alive, EndMode, Process, ProgramState};
use super::super::dialog::{Dialog, DialogAct};
use super::super::foreign::tests::{Rig, rig};
use super::super::menu::{self, Act, Target};
use super::HeldAct;

/// What went to which session: the question who is alive, or an end with its mode.
type Sent = Rc<RefCell<Vec<(String, String)>>>;

/// The rig with two more tabs in its project: `s4` runs, `s5` is a start on its way (its state not known yet).
fn three_tabs(name: &str) -> (Rig, Sent) {
    let mut r = rig(name);
    let s1 = r.ui.model.sessions.iter().find(|s| s.terminal.as_deref() == Some("s1")).unwrap().clone();
    let mut s4 = s1.clone();
    (s4.id, s4.name, s4.terminal, s4.claude) = (4, "s4".into(), Some("s4".into()), Some("c4".into()));
    let mut s5 = s1.clone();
    (s5.id, s5.name, s5.terminal, s5.claude, s5.own) = (5, "s5".into(), Some("s5".into()), Some("c5".into()), None);
    let mut model = r.ui.model.clone();
    model.sessions.extend([s4, s5]);
    r.ui.apply_model(model, &mut r.cx);
    let sent: Sent = Rc::default();
    let log = sent.clone();
    r.ui.link.hooks.send = Some(Box::new(move |id, message| {
        let what = match message { Message::WhoIsAlive => "who".to_owned(), Message::End(end) => format!("end {:?}", end.mode), other => format!("{other:?}") };
        log.borrow_mut().push((id.to_owned(), what));
        Ok(())
    }));
    (r, sent)
}
fn process(pid: u32, comm: &str) -> Process { Process { pid, comm: comm.into(), ..Default::default() } }
fn alive(processes: Vec<Process>, agents: Agents) -> Alive { Alive { time: "12:00:01".into(), processes, agents } }
fn running(id: &str) -> SessionEvent {
    SessionEvent::Changed(id.into(), SessionInfo { program_state: Some(ProgramState::Running), stream_status: None, agents: Agents::default(), title: None,
        program: None, cwd: None, pid: None, claude_session_id: None, activity: None, build: None, claude: None })
}
fn dialog_text(r: &Rig) -> Option<(String, String)> {
    match &r.ui.dialog { Some(Dialog::Alert { title, body, .. }) => Some((title.clone(), body.clone())), _ => None }
}

/// "Close all sessions": one question; its answer asks every running tab of the project who is alive, a start on its
/// way when its program runs; a session that still runs more than its program is shown in one window, whose "Kill all
/// and close" ends it whole.
#[test]
fn close_all_asks_once_closes_each_tab_and_shows_the_sessions_that_still_run_more() {
    let (mut r, sent) = three_tabs("close-all-held");
    r.ui.run_act(Act::CloseAll, Target::Project(0), &mut r.cx);
    let (title, body) = dialog_text(&r).expect("a question first");
    assert!(title.contains("Close all sessions of") && body.starts_with("3 sessions run"), "{title} / {body}");
    assert!(sent.borrow().is_empty(), "nothing closed before the answer");
    r.ui.dialog = None;
    r.ui.close_project_answered(0, &mut r.cx);
    let mut asked: Vec<String> = sent.borrow().iter().filter(|(_, w)| w == "who").map(|(id, _)| id.clone()).collect();
    asked.sort();
    assert_eq!(asked, ["s1", "s4"], "the running tabs; the starting one waits for its program");
    sent.borrow_mut().clear();
    // s1: only its program lives — it closes politely at once; s4: a build and an agent live besides.
    r.ui.session_event(SessionEvent::Alive("s1".into(), alive(vec![process(10, "claude")], Agents::default())), &mut r.cx);
    assert!(r.ui.dialog.is_none(), "the window waits for every answer");
    let agents = Agents { by_id: [("a1".to_owned(), Agent::default())].into_iter().collect(), tasks: Vec::new() };
    r.ui.session_event(SessionEvent::Alive("s4".into(), alive(vec![process(20, "claude"), process(21, "cargo")], agents)), &mut r.cx);
    assert_eq!(*sent.borrow(), [("s1".to_owned(), "end Close".to_owned())]);
    let (title, body) = dialog_text(&r).expect("the sessions still running more are shown");
    assert_eq!(title, "Processes still run in 1 session");
    assert!(body.contains("• s4: claude, cargo, agents: 1") && !body.contains("s1:"), "{body}");
    r.ui.dialog = None;
    r.ui.held_answered(HeldAct::KillAll, &mut r.cx);
    assert_eq!(sent.borrow().last(), Some(&("s4".to_owned(), format!("end {:?}", EndMode::All))));
    // the start on its way is asked once its program runs
    sent.borrow_mut().clear();
    // the window's model learns the state from the same news before this module reads it (`session_news`)
    let mut model = r.ui.model.clone();
    let own = model.sessions.iter().find(|s| s.id == 1).unwrap().own.clone();
    model.sessions.iter_mut().find(|s| s.id == 5).unwrap().own = own;
    r.ui.apply_model(model, &mut r.cx);
    r.ui.session_event(running("s5"), &mut r.cx);
    assert_eq!(*sent.borrow(), [("s5".to_owned(), "who".to_owned())]);
}

/// The question's answer closes the tabs it was asked about, not one opened while it was on screen; what cannot be
/// asked is said in one toast with every reason.
#[test]
fn the_answer_closes_the_tabs_asked_about_and_one_toast_names_every_refusal() {
    let (mut r, sent) = three_tabs("close-all-asked");
    r.ui.run_act(Act::CloseAll, Target::Project(0), &mut r.cx);
    r.ui.dialog = None;
    let mut later = r.ui.model.sessions.iter().find(|s| s.id == 4).unwrap().clone();
    (later.id, later.name, later.terminal) = (6, "s6".into(), Some("s6".into()));
    let mut model = r.ui.model.clone();
    model.sessions.push(later);
    r.ui.apply_model(model, &mut r.cx);
    // s1's question is already on its way: it cannot be asked twice
    let _ = r.ui.bar_ask_close("s1");
    sent.borrow_mut().clear();
    r.ui.close_project_answered(0, &mut r.cx);
    assert_eq!(*sent.borrow(), [("s4".to_owned(), "who".to_owned())], "not s6, opened after the question; not s1, asked already");
    r.ui.session_event(SessionEvent::Alive("s4".into(), alive(vec![process(20, "claude")], Agents::default())), &mut r.cx);
    let toast = r.ui.toasts.current().map(|(t, _)| t.to_owned()).unwrap_or_default();
    assert!(toast.starts_with("Not closed now: s1: the question who is alive is already on its way"), "{toast}");
}

/// "Close" of a session's menu for a tab that is not the one shown closes watched: its choice comes as the window.
#[test]
fn close_from_the_menu_of_a_tab_not_shown_shows_its_choice_in_a_window() {
    let (mut r, sent) = three_tabs("close-menu-unseen");
    assert_ne!(r.ui.state.selected_session, Some(4));
    r.ui.run_act(Act::Close, Target::Session(4), &mut r.cx);
    assert_eq!(*sent.borrow(), [("s4".to_owned(), "who".to_owned())]);
    r.ui.session_event(SessionEvent::Alive("s4".into(), alive(vec![process(20, "claude"), process(21, "node")], Agents::default())), &mut r.cx);
    assert!(matches!(&r.ui.dialog, Some(Dialog::Alert { buttons, .. }) if buttons.iter().any(|b| b.act == DialogAct::Held(HeldAct::KillAll))));
    r.ui.dialog = None;
    r.ui.held_answered(HeldAct::Leave, &mut r.cx);
    assert!(r.ui.state.bars.get("s4").is_some_and(|e| !e.choice), "left open: the bar's choice is taken back");
    assert!(sent.borrow().iter().all(|(_, w)| w == "who"), "nothing ended");
}

/// The item is off for a project without tabs.
#[test]
fn the_item_is_off_without_tabs() {
    let (mut r, _) = three_tabs("close-all-off");
    let mut model = r.ui.model.clone();
    model.sessions.retain(|s| s.terminal.is_none() && s.card.is_none());
    model.readers.clear();
    r.ui.apply_model(model, &mut r.cx);
    let items = menu::items_of(&r.ui.model, Target::Project(0), menu::Rights { write: true, delete: true }).unwrap();
    assert!(items.iter().any(|i| i.label == "Close all sessions" && i.act.is_none()));
}
