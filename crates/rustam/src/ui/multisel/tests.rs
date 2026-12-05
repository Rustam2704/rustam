use std::cell::RefCell;
use std::rc::Rc;
use rustam_proto::frame::Message;
use super::super::dialog::Dialog;
use super::super::foreign::tests::{Rig, rig};
use super::super::menu::{Act, Target};
use super::super::model::{ProjectRow, SessionRow, Status};
use super::super::registry::Gate;
use super::super::{ScriptAction, parse_script};
use super::*;

/// The window of `foreign.rs` with one project holding the rows (model order = column order, the saved ones under an open
/// "Sessions"): the tabs 1, 4, 5, 6 (running) and the saved conversations 7, 8. The tab 4 is shown.
fn window(name: &str) -> Rig {
    let mut r = rig(name);
    let base = r.ui.model.sessions[0].clone();
    let tab = |id: u64| SessionRow { id, name: format!("s{id}"), terminal: Some(format!("s{id}")), claude: Some(format!("c{id}")), ..base.clone() };
    let saved = |id: u64| SessionRow { id, name: format!("s{id}"), live: false, terminal: None, own: None, claude: Some(format!("c{id}")), transcript: Some("/nonexistent/t.jsonl".into()), foreign_pid: None, ..base.clone() };
    let mut model = r.ui.model.clone();
    model.sessions = vec![tab(1), tab(4), tab(5), tab(6), saved(7), saved(8)];
    r.ui.apply_model(model, &mut r.cx);
    r.ui.state.sessions_open = true;
    r.ui.select_session(4, &mut r.cx);
    r.ui.rebuild(&mut r.cx);
    r
}
fn run(r: &mut Rig, line: &str) { for a in parse_script(line).unwrap() { r.ui.run_script(a, &mut r.cx); } }
fn ticked(r: &Rig) -> Vec<u64> { r.ui.state.marks.ids() }
fn shown(r: &Rig) -> Option<u64> { r.ui.state.selected_session }
fn alert(r: &Rig) -> (String, String) { match r.ui.dialog.as_ref() { Some(Dialog::Alert { title, body, .. }) => (title.clone(), body.clone()), other => panic!("no question: {other:?}") } }
fn shown_items(r: &Rig) -> Vec<String> { r.ui.menu.as_ref().unwrap().items.iter().map(|i| i.shown.clone().unwrap_or_else(|| i.label.to_owned())).collect() }

/// Ctrl+click puts a row into the set or takes it out and leaves the shown row alone; a set begins with the one row clicked
/// (the shown row is not in it); a ticked row is lit and has the accent strip, the shown row beside the set has not.
#[test]
fn ctrl_click_ticks_and_unticks_rows_and_the_shown_row_stays() {
    let mut r = window("ms-ctrl");
    assert!(ticked(&r).is_empty());
    run(&mut r, "ctrl-click-session 2");
    assert_eq!((ticked(&r), shown(&r)), (vec![5], Some(4)), "a set of the one row clicked; the shown row is not in it");
    run(&mut r, "ctrl-click-session 3;ctrl-click-session 4");
    assert_eq!((ticked(&r), shown(&r)), (vec![5, 6, 7], Some(4)));
    run(&mut r, "ctrl-click-session 3");
    assert_eq!(ticked(&r), vec![5, 7], "the same row again takes it out");
    let node = |id: u64| r.ui.laid.get(session_key(id)).unwrap_or_else(|| panic!("row {id} is not laid out"));
    assert!(!node(5).behave.selected && !node(7).behave.selected, "a ticked row does not take the fill of the shown row");
    assert_eq!(node(5).fill, Some(rustam_style::Role::Hover.color()), "it has its own fill");
    assert!(node(4).behave.selected, "the shown row keeps its fill");
    assert!(r.ui.laid.get(strip_key(5)).is_some() && r.ui.laid.get(strip_key(7)).is_some(), "a ticked row has the strip");
    assert!(r.ui.laid.get(check_key(5)).is_some() && r.ui.laid.get(check_key(7)).is_some(), "a ticked row has the tick");
    assert!(r.ui.laid.get(strip_key(4)).is_none() && r.ui.laid.get(check_key(4)).is_none(), "the shown row beside a set has neither");
    assert!(!node(6).behave.selected && r.ui.laid.get(strip_key(6)).is_none() && r.ui.laid.get(check_key(6)).is_none(), "an untouched row is plain");
    // a row both shown and ticked: the fill of the shown row, and the strip and the tick
    run(&mut r, "ctrl-click-session 1");
    assert_eq!(ticked(&r), vec![4, 5, 7]);
    assert!(r.ui.laid.get(session_key(4)).unwrap().behave.selected, "shown and ticked: the fill of the shown row");
    assert!(r.ui.laid.get(strip_key(4)).is_some() && r.ui.laid.get(check_key(4)).is_some(), "and the strip and the tick");
}

/// Shift+click ticks the rows from the anchor to the clicked one in the order of the column; the anchor is the shown row
/// until a row was clicked with Ctrl, and the range replaces the set; only the rows the column shows count.
#[test]
fn shift_click_ticks_the_range_from_the_anchor_over_the_rows_as_shown() {
    let mut r = window("ms-shift");
    run(&mut r, "shift-click-session 3");
    assert_eq!((ticked(&r), shown(&r)), (vec![4, 5, 6], Some(4)), "no set: the shown row is the anchor and is in the range");
    run(&mut r, "shift-click-session 0");
    assert_eq!(ticked(&r), vec![1, 4], "the same anchor, the other way: the range replaces the set");
    run(&mut r, "ctrl-click-session 4;shift-click-session 5");
    assert_eq!(ticked(&r), vec![7, 8], "the row clicked with Ctrl is the anchor now");
    // A section folded away is not walked: with the open rows folded the anchor (the shown row) is not on the screen.
    let mut r = window("ms-shift-folded");
    r.ui.state.open_folded = true;
    r.ui.rebuild(&mut r.cx);
    run(&mut r, "shift-click-session 5");
    assert_eq!(ticked(&r), vec![8], "the rows between are not on the screen, the clicked one stands alone");
    // The saved rows folded: a range over the open rows does not take them.
    let mut r = window("ms-shift-saved");
    r.ui.state.sessions_open = false;
    r.ui.rebuild(&mut r.cx);
    run(&mut r, "shift-click-session 3");
    assert_eq!(ticked(&r), vec![4, 5, 6]);
    assert!(r.ui.laid.get(session_key(7)).is_none());
}

/// A plain click in the mode ticks the row and keeps the set; Esc lets it go (not while a dialog or a menu is open), and so
/// does another project.
#[test]
fn esc_and_another_project_let_the_set_go_and_a_plain_click_keeps_it() {
    let mut r = window("ms-clear");
    run(&mut r, "ctrl-click-session 2;ctrl-click-session 3");
    assert_eq!(ticked(&r), vec![5, 6]);
    run(&mut r, "click-session 3;click-session 2");
    assert!(ticked(&r).is_empty() && shown(&r) == Some(4), "a plain click lets its row go and shows nothing");
    // Esc
    run(&mut r, "ctrl-click-session 0;ctrl-click-session 1");
    assert_eq!(ticked(&r), vec![1, 4]);
    // a terminal with the keyboard keeps its Esc (Claude Code's interrupt): the set stays
    r.ui.keys = super::super::keyboard::Holder::Terminal;
    let esc = crate::wl::input::InputEvent::Key { raw: 1, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false };
    assert!(!r.ui.marks_escape(&esc, &mut r.cx));
    assert_eq!(ticked(&r), vec![1, 4], "the terminal's Esc is its own");
    // the window's own nodes with the keyboard: Esc ends the mode
    r.ui.keys = super::super::keyboard::Holder::Window;
    run(&mut r, "key esc");
    assert!(ticked(&r).is_empty(), "Esc let it go");
    // a question on the screen takes Esc for itself
    run(&mut r, "ctrl-click-session 0;ctrl-click-session 1");
    r.ui.ask_delete_marked(&mut r.cx);
    assert!(r.ui.dialog.is_some());
    run(&mut r, "key esc");
    assert!(r.ui.dialog.is_none() && ticked(&r) == vec![1, 4], "Esc closed the question, the set stays");
    // an open menu too
    run(&mut r, "menu session 0");
    assert_eq!(r.ui.menu.as_ref().map(|m| m.target), Some(Target::Marked));
    run(&mut r, "key esc");
    assert!(r.ui.menu.is_none() && ticked(&r) == vec![1, 4], "Esc closed the menu, the set stays");
    r.ui.keys = super::super::keyboard::Holder::Window;
    run(&mut r, "key esc");
    assert!(ticked(&r).is_empty());
    // another project
    run(&mut r, "ctrl-click-session 0;ctrl-click-session 1");
    assert_eq!(ticked(&r), vec![1, 4]);
    r.ui.model.projects.push(ProjectRow { id: 2, name: "q".into(), path: "/q".into(), dir: "/q".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None });
    r.ui.reselect(&mut r.cx, |s| s.project = 2);
    assert!(ticked(&r).is_empty(), "the set lives within the shown project");
}

/// A row that is not in the shown project's list any more (closed away, moved, deleted) leaves the set when the model is shown.
#[test]
fn a_row_that_left_the_list_leaves_the_set_with_the_new_model() {
    let mut r = window("ms-follow");
    run(&mut r, "ctrl-click-session 1;ctrl-click-session 2;ctrl-click-session 3;ctrl-click-session 4");
    assert_eq!(ticked(&r), vec![4, 5, 6, 7]);
    let mut next = r.ui.model.clone();
    next.sessions.retain(|s| s.id != 5);
    next.sessions.iter_mut().find(|s| s.id == 7).unwrap().project_id = 2;
    assert!(r.ui.apply_model(next, &mut r.cx));
    assert_eq!(ticked(&r), vec![4, 6], "a row that went and a row under another project are out");
    // a model that changes nothing of it keeps it
    let mut next = r.ui.model.clone();
    next.sessions.iter_mut().find(|s| s.id == 6).unwrap().subtitle = "x".into();
    r.ui.apply_model(next, &mut r.cx);
    assert_eq!(ticked(&r), vec![4, 6]);
}

/// A section folded away takes its ticked rows out of the set, at the fold itself; a row scrolled out of view stays in it.
#[test]
fn folding_a_section_takes_its_rows_out_of_the_set() {
    let mut r = window("ms-fold");
    run(&mut r, "ctrl-click-session 1;ctrl-click-session 2;ctrl-click-session 4;ctrl-click-session 5");
    assert_eq!(ticked(&r), vec![4, 5, 7, 8]);
    run(&mut r, "sessions-toggle");
    assert_eq!(ticked(&r), vec![4, 5],"the saved rows went with their fold");
    run(&mut r, "open-toggle");
    assert!(ticked(&r).is_empty(), "the open rows went with theirs");
    run(&mut r, "open-toggle;sessions-toggle");
    assert!(ticked(&r).is_empty(), "unfolding does not bring them back");
    // by the click on the header, as the owner folds
    run(&mut r, "ctrl-click-session 1;ctrl-click-session 4");
    assert_eq!(ticked(&r), vec![4, 7]);
    assert_eq!(r.ui.click_toggle(super::super::view::sessions_header_key()), Some(true));
    assert_eq!(ticked(&r), vec![4]);
}

/// The right button on a ticked row opens the menu of the set: "Close N sessions" with N the open tabs among them (no item
/// without one), and the red "Delete N…"; a set of one row too, in the singular. A row outside the set opens its own menu and
/// the set stays.
#[test]
fn the_menu_of_the_set_counts_what_is_ticked_and_a_row_outside_keeps_it() {
    let mut r = window("ms-menu");
    run(&mut r, "ctrl-click-session 1;ctrl-click-session 2;ctrl-click-session 4");
    run(&mut r, "menu session 2");
    let menu = r.ui.menu.as_ref().unwrap();
    assert_eq!(menu.target, Target::Marked);
    assert_eq!(shown_items(&r), ["Close 2 sessions", "Clear selection", "Delete 3…"], "two of the three are open tabs");
    assert_eq!(menu.items[0].act, Some(Act::CloseMarked));
    assert!(menu.items[2].danger && menu.items[2].act.is_none() && menu.items[2].why.is_some(), "a window without the right: dimmed, says why");
    assert!(menu.items.iter().all(|i| !["Copy reference", "Rename…", "Continue in new session…", "Close", "Delete…"].contains(&i.label)), "none of the one-row items");
    // with the right to delete
    r.ui.registry = Gate::granted(Box::new(|| Err("not opened".into()))).with_delete();
    run(&mut r, "menu-close;menu session 2");
    assert_eq!(r.ui.menu.as_ref().unwrap().items[2].act, Some(Act::DeleteMarked));
    // only saved rows: nothing to close
    run(&mut r, "menu-close;ctrl-click-session 1;ctrl-click-session 2");
    assert_eq!(ticked(&r), vec![7]);
    run(&mut r, "ctrl-click-session 5");
    run(&mut r, "menu session 4");
    assert_eq!(shown_items(&r), ["Clear selection", "Delete 2…"], "no open tab ticked: no close item");
    // a row outside the set: the row's own menu opens, the set stays
    run(&mut r, "menu-close;menu session 2");
    assert_eq!(r.ui.menu.as_ref().unwrap().target, Target::Session(5));
    assert_eq!(ticked(&r), vec![7, 8], "the mode ends only by its own ways");
    assert!(shown_items(&r).iter().any(|i| i == "Close") && shown_items(&r).iter().any(|i| i == "Delete…"), "the single menu, as before");
    // a set of one row: the menu of the set, in the singular
    run(&mut r, "menu-close;selection-exit;ctrl-click-session 3;menu session 3");
    assert_eq!((r.ui.menu.as_ref().unwrap().target, ticked(&r)), (Target::Marked, vec![6]));
    assert_eq!(shown_items(&r), ["Close 1 session", "Clear selection", "Delete 1…"]);
    run(&mut r, "menu-item 0");
    let (title, body) = alert(&r);
    assert_eq!((title.as_str(), body.as_str()), ("Close 1 session?", "• s6\n\nIt runs. Its program stops; the conversation stays and can be resumed."));
}

/// "Close N sessions" asks once when a ticked tab runs, then asks each running tab who is alive — the ticked ones and no other,
/// the saved row among them is not touched — and the set goes.
#[test]
fn close_n_reaches_every_ticked_open_tab_and_no_other() {
    let mut r = window("ms-close");
    let sent: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
    let log = sent.clone();
    r.ui.link.hooks.send = Some(Box::new(move |id, m| { log.borrow_mut().push((id.to_owned(), if matches!(m, Message::WhoIsAlive) { "who".into() } else { format!("{m:?}") })); Ok(()) }));
    run(&mut r, "ctrl-click-session 1;ctrl-click-session 2;ctrl-click-session 4");
    run(&mut r, "menu session 1");
    run(&mut r, "menu-item 0");
    let (title, body) = alert(&r);
    assert_eq!(title, "Close 2 sessions?");
    assert_eq!(body, "• s4\n• s5\n\n2 of them run. Their programs stop; the conversations stay and can be resumed.");
    assert!(sent.borrow().is_empty() && ticked(&r) == vec![4, 5, 7], "nothing before the answer; Cancel would keep the set");
    assert!(r.ui.dialog_button(1, &mut r.cx));
    let mut asked: Vec<String> = sent.borrow().iter().map(|(id, w)| format!("{id} {w}")).collect();
    asked.sort();
    assert_eq!(asked, ["s4 who", "s5 who"], "the ticked tabs; not s1, s6, nor the saved rows");
    assert!(ticked(&r).is_empty(), "the set goes with the act");
    // the question can be cancelled and then the set stays
    run(&mut r, "ctrl-click-session 0;ctrl-click-session 3");
    run(&mut r, "menu session 0;menu-item 0");
    r.ui.dialog_button(0, &mut r.cx);
    assert_eq!(ticked(&r), vec![1, 6]);
    assert_eq!(sent.borrow().len(), 2);
}

/// "Close N sessions" asks and names the rows also when none of them runs (their programs have ended), and closes only after
/// the answer; with more than eight it counts the rest.
#[test]
fn close_n_asks_and_names_the_rows_when_none_runs() {
    let mut r = window("ms-close-ended");
    let mut model = r.ui.model.clone();
    for s in &mut model.sessions { if let Some(own) = &mut s.own { own.state = Some(rustam_proto::ProgramState::Exited { code: Some(0), signal: None }); } }
    r.ui.apply_model(model, &mut r.cx);
    let sent: Rc<RefCell<Vec<String>>> = Rc::default();
    let log = sent.clone();
    r.ui.link.hooks.send = Some(Box::new(move |id, _| { log.borrow_mut().push(id.to_owned()); Ok(()) }));
    run(&mut r, "ctrl-click-session 1;ctrl-click-session 2");
    run(&mut r, "menu session 1;menu-item 0");
    let (title, body) = alert(&r);
    assert_eq!(title, "Close 2 sessions?");
    assert_eq!(body, "• s4\n• s5", "the rows are named; nothing runs, so no word about running");
    assert_eq!(ticked(&r), vec![4, 5], "nothing closed before the answer");
    r.ui.dialog_button(0, &mut r.cx);
    assert_eq!(ticked(&r), vec![4, 5], "Cancel keeps the set");
    // more than eight rows: the rest are counted
    let mut model = r.ui.model.clone();
    let template = model.sessions[1].clone();
    model.sessions.extend((20..30).map(|id| SessionRow { id, name: format!("s{id}"), terminal: Some(format!("s{id}")), claude: Some(format!("c{id}")), ..template.clone() }));
    r.ui.apply_model(model, &mut r.cx);
    for id in 20..30 { r.ui.marks_pick(id, Pick::Toggle); }
    r.ui.ask_close_marked(&mut r.cx);
    let (title, body) = alert(&r);
    assert_eq!(title, "Close 12 sessions?");
    assert_eq!(body.lines().filter(|l| l.starts_with("• ")).count(), 8);
    assert!(body.ends_with("\nand 4 more"), "{body}");
}

/// "Delete N…" asks once and names the ticked rows (up to eight, then "and M more").
#[test]
fn the_question_of_a_deletion_names_the_rows_up_to_eight_and_counts_the_rest() {
    let mut r = window("ms-ask");
    run(&mut r, "ctrl-click-session 0;ctrl-click-session 1");
    r.ui.ask_delete_marked(&mut r.cx);
    let (title, body) = alert(&r);
    assert_eq!(title, "Delete 2 sessions?");
    assert!(body.starts_with("• s1\n• s4\n\nEach is moved to "), "{body}");
    r.ui.dialog = None;
    let mut model = r.ui.model.clone();
    let template = model.sessions[4].clone();
    model.sessions.extend((20..30).map(|id| SessionRow { id, name: format!("s{id}"), claude: Some(format!("c{id}")), ..template.clone() }));
    r.ui.apply_model(model, &mut r.cx);
    for id in 20..30 { r.ui.marks_pick(id, Pick::Toggle); }
    r.ui.ask_delete_marked(&mut r.cx);
    let (title, body) = alert(&r);
    assert_eq!(title, "Delete 12 sessions?");
    assert_eq!(body.lines().filter(|l| l.starts_with("• ")).count(), 8);
    assert!(body.contains("\nand 4 more\n"), "{body}");
}

#[test]
fn the_script_steps_parse() {
    use super::super::selection::Pick;
    let step = |text: &str| match parse_script(text).unwrap().remove(0) { ScriptAction::ClickSession(n, pick) => (n, pick), other => panic!("{other:?}") };
    assert_eq!(step("click-session 3"), (3, Pick::Show));
    assert_eq!(step("ctrl-click-session 1"), (1, Pick::Toggle));
    assert_eq!(step("shift-click-session 0"), (0, Pick::Range));
    assert!(parse_script("ctrl-click-session x").is_err());
}
