//! What the reader's tests share: the windows they open (`rig`, `compose_rig`, `file_rig`), the conversation they read, the
//! hands that press, click and type, and the looks at the reader.
use super::*;
use rustam_tree::{Action, Outcome};
use crate::ui::model::{ProjectRow, SessionRow, Status};
use crate::ui::view::session_key;
use rustam_client::launch::{PendingSession, SessionRequest};
pub(super) use crate::app::{Content, Rect, Size};
pub(super) use crate::ui::model::Model;
pub(super) use crate::ui::view::TERM_VIEW;
pub(super) use crate::ui::{ScriptAction, UiStats, key_events};

pub(super) fn has_text(node: &Node, wanted: &str) -> bool {
    matches!(&node.kind, Kind::Leaf(Leaf::Text(spec)) if spec.spans.iter().any(|s| s.text.contains(wanted))) || node.children.iter().any(|c| has_text(c, wanted))
}
/// 1000 blocks: every third one is a tool output; "needle" is in blocks 10 and 990.
pub(super) fn transcript() -> Transcript {
    let blocks = (0..1000).map(|i| {
        let role = match i % 3 { 0 => Role::User, 1 => Role::Assistant, _ => Role::ToolResult };
        let text = if i == 10 || i == 990 { format!("message {i} with the needle inside") } else { format!("message {i}") };
        Block { role, time: None, text }
    }).collect();
    Transcript { blocks, previous: None, truncated: false, total_lines: 1000 }
}
fn row(id: u64, terminal: Option<&str>, path: Option<&str>) -> SessionRow {
    SessionRow { id, project_id: 0, name: format!("s{id}"), subtitle: String::new(), live: terminal.is_some(), status: Status::Idle, time: String::new(), terminal: terminal.map(str::to_string), card: None, own: None, claude: None, transcript: path.map(PathBuf::from), foreign_pid: None }
}
pub(super) fn rig() -> (Ui, Cx) {
    let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/tmp/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
    let model = Model { projects: vec![project], sessions: vec![row(1, None, Some("/nowhere/a.jsonl")), row(2, Some("t2"), None)], ..Model::default() };
    let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
    let mut cx = Cx::default();
    ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
    cx.take_marks(Rect::new(0, 0, 1405, 942));
    (ui, cx)
}
pub(super) fn click_row(ui: &mut Ui, cx: &mut Cx, id: u64) { ui.apply(Outcome { actions: vec![Action::Click(session_key(id))], ..Outcome::default() }, cx); }
pub(super) fn open(ui: &mut Ui, cx: &mut Cx, t: Transcript) { click_row(ui, cx, 1); assert!(ui.reader.finish(1, Ok(t))); ui.rebuild(cx); }
pub(super) fn laid(ui: &Ui, id: u64) -> bool { ui.laid.get(Key::from_text("para").child_number(id)).is_some() }
pub(super) fn laid_count(ui: &Ui) -> usize { (0..1000).filter(|&i| laid(ui, i)).count() }
pub(super) fn press(ui: &mut Ui, cx: &mut Cx, keysym: u32, shift: bool) {
    let mods = crate::wl::input::Modifiers { shift, ..Default::default() };
    ui.event(InputEvent::Key { raw: 9, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods, pressed: true, repeat: false }, cx);
    ui.event(InputEvent::Key { raw: 9, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods, pressed: false, repeat: false }, cx);
}

// ---- the composer ----
pub(super) type Started = Rc<RefCell<Vec<SessionRequest>>>;
/// A window with a saved conversation (row 1, Claude Code's id "conv-1") whose reader is open and read; starting a session
/// is replaced by a log, and the state file lives in the temp folder.
pub(super) fn compose_rig(name: &str) -> (Ui, Cx, Started) {
    let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/tmp/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
    let mut saved = row(1, None, Some("/nowhere/a.jsonl"));
    saved.claude = Some("conv-1".into());
    let model = Model { projects: vec![project], sessions: vec![saved], ..Model::default() };
    let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
    let dir = std::env::temp_dir().join(format!("rustam-t40-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("window.json");
    let _ = std::fs::remove_file(&file);
    ui.open_state(file);
    let started: Started = Rc::default();
    let log = started.clone();
    ui.link.hooks.start = Box::new(move |request| { log.borrow_mut().push(request); Ok(PendingSession { id: "n1".into(), job: 7 }) });
    ui.link.trusts.work = std::sync::Arc::new(|_| Ok(true));
    let mut cx = Cx::default();
    ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
    cx.take_marks(Rect::new(0, 0, 1405, 942));
    open(&mut ui, &mut cx, transcript());
    (ui, cx, started)
}
pub(super) fn centre(ui: &Ui, key: Key) -> (f64, f64) { let b = ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect; (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2)) }
pub(super) fn click(ui: &mut Ui, cx: &mut Cx, (x, y): (f64, f64)) {
    ui.event(InputEvent::PointerMove { x, y }, cx);
    ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
    ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, cx);
}
pub(super) fn into_composer(ui: &mut Ui, cx: &mut Cx) { let at = centre(ui, compose_field_key()); click(ui, cx, at); assert_eq!(ui.reader.focus(), Focus::Compose); }
pub(super) fn type_in(ui: &mut Ui, cx: &mut Cx, text: &str) { for ev in text.chars().flat_map(key_events) { ui.event(ev, cx); } }
pub(super) fn chord(ui: &mut Ui, cx: &mut Cx, ch: char, shift: bool) {
    let mods = crate::wl::input::Modifiers { ctrl: true, shift, ..Default::default() };
    ui.event(InputEvent::Key { raw: 9, keysym: ch as u32, unshifted: ch as u32, base: ch as u32, keypad: false, text: None, mods, pressed: true, repeat: false }, cx);
}
pub(super) fn shift_enter(ui: &mut Ui, cx: &mut Cx) {
    let mods = crate::wl::input::Modifiers { shift: true, ..Default::default() };
    ui.event(InputEvent::Key { raw: 9, keysym: 0xff0d, unshifted: 0xff0d, base: 0xff0d, keypad: false, text: None, mods, pressed: true, repeat: false }, cx);
}
pub(super) fn value(ui: &Ui) -> String { ui.reader.compose_value().unwrap() }
pub(super) fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }

// ---- the previous transcript, reading again, the actions menu, the zoom ----
pub(super) type Spawned = Rc<RefCell<Vec<(String, Vec<String>)>>>;
/// A window with a saved conversation (row 1, file "/nowhere/a.jsonl") whose reader is open and read. No file is looked at or read:
/// the readings asked for are in `ui.reader.asked`, every file has the size in `len` and "/nowhere/gone.jsonl" does not exist.
pub(super) fn file_rig(len: &Rc<Cell<u64>>, previous: Option<&str>) -> (Ui, Cx, Spawned) {
    let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/tmp/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
    let mut saved = row(1, None, Some("/nowhere/a.jsonl"));
    saved.claude = Some("conv-1".into());
    let model = Model { projects: vec![project], sessions: vec![saved], ..Model::default() };
    let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
    let size = len.clone();
    ui.reader.fake_stat = Some(Box::new(move |p| (p != Path::new("/nowhere/gone.jsonl")).then(|| Stamp { modified: None, len: size.get() })));
    let spawned: Spawned = Rc::default();
    let log = spawned.clone();
    ui.link.hooks.spawn = Box::new(move |_, command| {
        log.borrow_mut().push((command.get_program().to_string_lossy().into_owned(), command.get_args().map(|a| a.to_string_lossy().into_owned()).collect()));
        Ok(1)
    });
    let mut cx = Cx::default();
    ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
    cx.take_marks(Rect::new(0, 0, 1405, 942));
    let mut t = transcript();
    t.previous = previous.map(PathBuf::from);
    open(&mut ui, &mut cx, t);
    (ui, cx, spawned)
}
pub(super) fn more_blocks(t: &mut Transcript, to: u64) {
    t.blocks.extend((1000..to).map(|i| Block { role: match i % 3 { 0 => Role::User, 1 => Role::Assistant, _ => Role::ToolResult }, time: None, text: format!("message {i}") }));
}

// ---- the selection of the text, the place of the view ----
pub(super) fn ready_of(ui: &Ui) -> &Ready { ui.reader.ready().unwrap() }
pub(super) fn chosen_text(ui: &Ui) -> Option<String> { ui.reader.text_selection() }
/// The paragraph at the top of the view (its block) and its place on the screen.
pub(super) fn top(ui: &Ui) -> (u64, i64) { let r = ready_of(ui); let (i, s) = r.pager.first_visible().unwrap(); (r.pager.item(i).id, s) }
pub(super) fn wheel(ui: &mut Ui, cx: &mut Cx, steps: f64) {
    let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
    ui.event(InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: steps, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, cx);
}
