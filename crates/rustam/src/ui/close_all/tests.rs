use std::cell::RefCell;
use std::rc::Rc;
use rustam_client::sessions::SessionEvent;
use rustam_proto::frame::Message;
use rustam_proto::{Agent, Agents, Alive, EndMode, Process, ProgramState};
use super::super::dialog::{Dialog, DialogAct};
use super::super::foreign::tests::{Rig, rig};
use super::super::menu::{self, Act, Target};
use super::HeldAct;
use super::super::ScriptAction;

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
fn dialog_text(r: &Rig) -> Option<(String, String)> {
    match &r.ui.dialog { Some(Dialog::Alert { title, body, .. }) => Some((title.clone(), body.clone())), _ => None }
}

/// "Close all sessions": one question; its answer asks every running tab of the project who is alive; a tab still
/// starting is named in the toast, not asked; a session that still runs more than its program is shown in one window,
/// whose "Kill all and close" ends it whole.
#[test]
fn close_all_asks_once_closes_each_tab_and_shows_the_sessions_that_still_run_more() {
    let (mut r, sent) = three_tabs("close-all-held");
    r.ui.run_act(Act::CloseAll, Target::Project(0), &mut r.cx);
    let (title, body) = dialog_text(&r).expect("a question first");
    assert!(title.contains("Close all sessions of") && body.starts_with("2 sessions run"), "{title} / {body}");
    assert!(sent.borrow().is_empty(), "nothing closed before the answer");
    r.ui.dialog = None;
    r.ui.close_project_answered(0, &mut r.cx);
    let mut asked: Vec<String> = sent.borrow().iter().filter(|(_, w)| w == "who").map(|(id, _)| id.clone()).collect();
    asked.sort();
    assert_eq!(asked, ["s1", "s4"], "the running tabs");
    let toast = r.ui.toasts.current().map(|(t, _)| t.to_owned()).unwrap_or_default();
    assert_eq!(toast, "Not closed now: s5: it is still starting");
    sent.borrow_mut().clear();
    // s4: a build and an agent live besides; it is shown at once, without waiting for s1
    let agents = Agents { by_id: [("a1".to_owned(), Agent::default())].into_iter().collect(), tasks: Vec::new() };
    r.ui.session_event(SessionEvent::Alive("s4".into(), alive(vec![process(20, "claude"), process(21, "cargo")], agents)), &mut r.cx);
    let (title, body) = dialog_text(&r).expect("the session still running more is shown");
    assert_eq!(title, "Processes still run in 1 session");
    assert!(body.contains("• s4: claude, cargo, agents: 1"), "{body}");
    // s1: only its program lives — it closes politely at once and is not added
    r.ui.session_event(SessionEvent::Alive("s1".into(), alive(vec![process(10, "claude")], Agents::default())), &mut r.cx);
    assert_eq!(*sent.borrow(), [("s1".to_owned(), "end Close".to_owned())]);
    assert!(!dialog_text(&r).unwrap().1.contains("s1:"));
    r.ui.dialog = None;
    r.ui.held_answered(HeldAct::KillAll, &mut r.cx);
    assert_eq!(sent.borrow().last(), Some(&("s4".to_owned(), format!("end {:?}", EndMode::All))));
}

/// A session whose program left processes behind is not killed without a word: it is named in the window, and
/// "Kill all and close" ends it. A window dismissed with Esc does not come back with it later.
#[test]
fn left_behind_processes_are_shown_not_killed_and_a_dismissed_window_stays_gone() {
    let (mut r, sent) = three_tabs("close-all-leftover");
    let mut model = r.ui.model.clone();
    for s in model.sessions.iter_mut().filter(|s| s.id == 4) { s.own.as_mut().unwrap().state = Some(ProgramState::Leftover); }
    model.sessions.retain(|s| s.id != 5);
    r.ui.apply_model(model, &mut r.cx);
    r.ui.run_act(Act::Close, Target::Session(4), &mut r.cx);
    assert!(sent.borrow().is_empty(), "nothing sent: the owner chooses");
    let (_, body) = dialog_text(&r).expect("the window names it");
    assert!(body.contains("• s4: its program has left processes behind"), "{body}");
    // "Close programs only" has nothing to close there: s4 stays open and the toast says so
    r.ui.dialog = None;
    let shown = r.ui.close_all.shown.clone();
    r.ui.held_answered(HeldAct::ClosePrograms, &mut r.cx);
    assert!(sent.borrow().is_empty() && shown == ["s4"]);
    assert_eq!(r.ui.toasts.current().map(|(t, _)| t.to_owned()).as_deref(), Some("Left open, their programs had already exited: s4"));
    r.ui.run_act(Act::Close, Target::Session(4), &mut r.cx);
    assert!(dialog_text(&r).is_some(), "asked again, it is named again");
    // Esc: the window goes, and nothing brings s4 back by itself
    r.ui.run_script(ScriptAction::DialogKey(0xff1b), &mut r.cx);
    assert!(r.ui.dialog.is_none());
    r.ui.held_due(&mut r.cx);
    assert!(r.ui.dialog.is_none(), "nothing waits any more");
    r.ui.run_act(Act::Close, Target::Session(4), &mut r.cx);
    r.ui.dialog = None;
    r.ui.held_answered(HeldAct::KillAll, &mut r.cx);
    assert_eq!(*sent.borrow(), [("s4".to_owned(), format!("end {:?}", EndMode::All))]);
}

/// The window waits for another dialog the owner has open, and comes when it closes.
#[test]
fn the_window_waits_for_an_open_dialog() {
    let (mut r, _) = three_tabs("close-all-waits");
    r.ui.run_act(Act::Close, Target::Session(4), &mut r.cx);
    r.ui.dialog = Some(Dialog::prompt("Rename", "Name", "typed", "OK", DialogAct::Close));
    r.ui.session_event(SessionEvent::Alive("s4".into(), alive(vec![process(20, "claude"), process(21, "node")], Agents::default())), &mut r.cx);
    assert!(matches!(r.ui.dialog, Some(Dialog::Prompt { .. })), "the owner's dialog stays");
    r.ui.run_script(ScriptAction::DialogKey(0xff1b), &mut r.cx);
    assert!(dialog_text(&r).is_some_and(|(t, _)| t == "Processes still run in 1 session"), "shown once that dialog closed");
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
    let toast = r.ui.toasts.current().map(|(t, _)| t.to_owned()).unwrap_or_default();
    assert_eq!(toast, "Not closed now: s1: the question who is alive is already on its way; s5: it is still starting", "every reason in one toast");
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
    // Esc is "Leave open"
    r.ui.run_script(ScriptAction::DialogKey(0xff1b), &mut r.cx);
    assert!(r.ui.dialog.is_none());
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
