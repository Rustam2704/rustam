use rustam_tree::{Key, Kind, Leaf};
use super::super::dialog::Dialog;
use super::super::foreign::tests::{Rig, rig};
use super::super::model::SessionRow;
use super::super::registry::Gate;
use super::super::parse_script;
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
fn laid(r: &Rig, key: Key) -> bool { r.ui.laid.get(key).is_some() }
fn words(r: &Rig, key: Key) -> String {
    fn find(n: &rustam_tree::Node, key: Key) -> Option<String> {
        if n.key == key && let Kind::Leaf(Leaf::Text(spec)) = &n.kind { return Some(spec.spans.iter().map(|s| s.text.as_str()).collect()); }
        n.children.iter().find_map(|c| find(c, key))
    }
    find(&r.ui.root, key).unwrap_or_default()
}
fn title(r: &Rig) -> String { match r.ui.dialog.as_ref() { Some(Dialog::Alert { title, .. }) => title.clone(), other => panic!("no question: {other:?}") } }
/// A press and a release of the left button on the middle of the laid node `key`, by the window's pointer path.
fn click(r: &mut Rig, key: Key) {
    let rect = r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect;
    let k = f64::from(r.ui.state.scale120) / 120.0;
    let (x, y) = (f64::from(rect.x + rect.w / 2) / k, f64::from(rect.y + rect.h / 2) / k);
    for ev in [InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, InputEvent::PointerButton { x, y, button: 0x110, pressed: false }] {
        crate::app::Content::event(&mut r.ui, ev, &mut r.cx);
    }
}

/// The bar stands in place of the column's head exactly while rows are ticked: none without a set (the head with its fold
/// and "+"), there with the first ticked row and its count, gone with the last one let go.
#[test]
fn the_bar_is_there_only_while_rows_are_ticked() {
    let mut r = window("sb-there");
    r.ui.state.session_width = 300.0;
    let fold = Key::from_text("fold-sessions");
    assert!(!laid(&r, bar_key()) && laid(&r, fold), "no set: the head as it was");
    run(&mut r, "ctrl-click-session 2");
    assert!(laid(&r, bar_key()) && laid(&r, Button::Exit.key()) && !laid(&r, fold), "the bar in the head's place");
    assert_eq!(words(&r, count_key()), "1 selected");
    run(&mut r, "ctrl-click-session 3");
    assert_eq!(words(&r, count_key()), "2 selected");
    let exit = r.ui.laid.get(Button::Exit.key()).unwrap();
    let k = r.ui.state.scale120 as i32;
    assert!(exit.rect.w * 120 >= 40 * k && exit.rect.h * 120 >= 40 * k, "✕ is a finger's size: {:?}", exit.rect);
    assert_eq!(r.ui.laid.get(Button::Exit.key()).and_then(|i| i.behave.tooltip.clone()).as_deref(), Some("Exit selection (Esc)"));
    run(&mut r, "ctrl-click-session 2;ctrl-click-session 3");
    assert!(ticked(&r).is_empty() && !laid(&r, bar_key()) && laid(&r, fold), "the last row let go: the mode ended with its bar");
}

/// In the mode a plain click of the pointer ticks the row or lets it go and shows nothing; the last row let go ends the
/// mode, and the next plain click shows its row again.
#[test]
fn a_plain_click_in_the_mode_ticks_and_letting_the_last_row_go_ends_it() {
    let mut r = window("sb-plain");
    run(&mut r, "ctrl-click-session 2");
    run(&mut r, "click-session 3");
    assert_eq!((ticked(&r), shown(&r)), (vec![5, 6], Some(4)), "a plain click ticks, the shown row stays");
    run(&mut r, "click-session 2");
    assert_eq!((ticked(&r), shown(&r)), (vec![6], Some(4)), "a plain click on a ticked row lets it go");
    run(&mut r, "shift-click-session 5");
    assert_eq!(ticked(&r), vec![5, 6, 7, 8], "Shift keeps its range, from the row clicked last");
    run(&mut r, "click-session 2;click-session 3;click-session 4;click-session 5");
    assert!(ticked(&r).is_empty(), "the last one let go: no set, no mode");
    run(&mut r, "click-session 3");
    assert_eq!((ticked(&r), shown(&r)), (vec![], Some(6)), "a plain click shows its row again");
}

/// "✕" ends the mode as Esc does, and the clicks are as before it: a plain click shows the row.
#[test]
fn exit_ends_the_mode_and_a_plain_click_shows_again() {
    let mut r = window("sb-exit");
    run(&mut r, "ctrl-click-session 0;ctrl-click-session 2");
    assert_eq!(ticked(&r), vec![1, 5]);
    run(&mut r, "selection-exit");
    assert!(ticked(&r).is_empty() && !laid(&r, bar_key()), "the set and its bar are gone");
    run(&mut r, "click-session 2");
    assert_eq!((ticked(&r), shown(&r)), (vec![], Some(5)), "a plain click shows the row");
    // Esc too
    run(&mut r, "ctrl-click-session 0");
    r.ui.keys = super::super::keyboard::Holder::Window;
    run(&mut r, "key esc");
    assert!(ticked(&r).is_empty() && !laid(&r, bar_key()));
}

/// The overview row takes no click in the mode: a stray click does not lead away from the set. Out of the mode it shows
/// the overview again.
#[test]
fn the_overview_takes_no_click_in_the_mode() {
    let mut r = window("sb-overview");
    let overview = Key::from_text("overview");
    run(&mut r, "ctrl-click-session 2");
    click(&mut r, overview);
    assert_eq!((ticked(&r), shown(&r)), (vec![5], Some(4)), "nothing changed");
    run(&mut r, "selection-exit");
    click(&mut r, overview);
    assert_eq!(shown(&r), None, "out of the mode it shows the overview");
}

/// A background job's row cannot be ticked, so in the mode it takes no click either (its click is "Attach").
#[test]
fn a_background_row_takes_no_click_in_the_mode() {
    let mut r = window("sb-background");
    let job = super::super::view::background_key(9);
    assert!(r.ui.laid.get(job).is_some(), "the rig lists the job");
    run(&mut r, "ctrl-click-session 2");
    let shown_before = shown(&r);
    click(&mut r, job);
    assert_eq!((ticked(&r), shown(&r)), (vec![5], shown_before), "nothing changed");
}

/// "Close" is there while a ticked row is an open tab and asks the question of "Close N sessions"; "Delete" asks the one of
/// "Delete N…", and without the right to delete it is dimmed, says why and asks nothing.
#[test]
fn close_and_delete_ask_the_questions_of_the_sets_menu() {
    let mut r = window("sb-acts");
    run(&mut r, "ctrl-click-session 1;ctrl-click-session 4");
    assert!(laid(&r, Button::Close.key()) && laid(&r, Button::Delete.key()));
    run(&mut r, "selection-close");
    assert_eq!(title(&r), "Close 1 session?", "one of the two is an open tab");
    r.ui.dialog_button(0, &mut r.cx);
    assert_eq!(ticked(&r), vec![4, 7], "Cancel keeps the set");
    let delete = r.ui.laid.get(Button::Delete.key()).unwrap();
    assert!(!delete.behave.click && delete.behave.tooltip.as_deref() == Some(super::super::menu::NO_DELETE), "no right: dimmed with its reason");
    run(&mut r, "selection-delete");
    assert!(r.ui.dialog.is_none(), "a dimmed Delete asks nothing");
    r.ui.registry = Gate::granted(Box::new(|| Err("not opened".into()))).with_delete();
    r.ui.rebuild(&mut r.cx);
    run(&mut r, "selection-delete");
    assert_eq!(title(&r), "Delete 2 sessions?");
    r.ui.dialog_button(0, &mut r.cx);
    // only saved rows: nothing to close
    run(&mut r, "ctrl-click-session 1");
    assert_eq!(ticked(&r), vec![7]);
    assert!(!laid(&r, Button::Close.key()) && laid(&r, Button::Delete.key()), "no open tab ticked: no Close");
    run(&mut r, "selection-delete");
    assert_eq!(title(&r), "Delete 1 session?");
}

/// The bar's shape by the column's width: the words where they fit (never at 200 or under), then the icons, the bare
/// number, and "✕" alone; and in a real layout nothing of it lies past the column.
#[test]
fn the_bar_takes_the_shape_that_fits_its_column() {
    let shape = |w: f32, close: bool| Shape::of(w, 3, close);
    let (words, mixed, icons) = (Some(Acts { close: true, delete: true }), Some(Acts { close: true, delete: false }), Some(Acts { close: false, delete: false }));
    assert_eq!(shape(300.0, true), Shape { count: Count::Words, acts: words });
    assert_eq!(shape(234.0, true), Shape { count: Count::Words, acts: mixed }, "the bin first; Close keeps its word");
    assert_eq!(shape(200.0, false), Shape { count: Count::Words, acts: mixed }, "200 and under: the bin, though the word would fit");
    assert_eq!(shape(210.0, false), Shape { count: Count::Words, acts: words });
    assert_eq!(shape(173.0, true), Shape { count: Count::Number, acts: mixed }, "the column's first width");
    assert_eq!(shape(160.0, true), Shape { count: Count::Number, acts: icons });
    assert_eq!(shape(140.0, true), Shape { count: Count::Words, acts: None });
    assert_eq!(shape(100.0, true), Shape { count: Count::Number, acts: None });
    assert_eq!(shape(62.0, true), Shape { count: Count::Tip, acts: None });
    // laid out: every part of the bar inside the session column, at the default width and narrower
    for width in [400.0, 234.0, 160.0, 90.0, 62.0] {
        let mut r = window(&format!("sb-shape-{width}"));
        r.ui.state.session_width = width;
        run(&mut r, "ctrl-click-session 0;ctrl-click-session 4");
        let column = r.ui.laid.get(Key::from_text("sessions-panel")).unwrap().rect;
        let bar = r.ui.laid.get(bar_key()).unwrap_or_else(|| panic!("no bar at {width}"));
        assert!(bar.rect.right() <= column.right(), "{width}: the bar {:?} in the column {column:?}", bar.rect);
        for key in [Button::Exit.key(), count_key(), Button::Close.key(), Button::Delete.key()] {
            // (the test's window has no fonts: a text is laid 0 wide, so this holds the buttons to the column)
            if let Some(item) = r.ui.laid.get(key) { assert!(item.rect.right() <= column.right(), "{width}: {key:?} {:?} past {column:?}", item.rect); }
        }
    }
}

#[test]
fn the_script_steps_parse() {
    let step = |text: &str| match parse_script(text).unwrap().remove(0) { super::super::ScriptAction::SelBar(b) => b, other => panic!("{other:?}") };
    assert_eq!(step("selection-exit"), Button::Exit);
    assert_eq!(step("selection-close"), Button::Close);
    assert_eq!(step("selection-delete"), Button::Delete);
}
