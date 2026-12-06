//! Acts on several sessions at once: the rows of the session column ticked with Ctrl+click and Shift+click
//! (`selection.rs` owns the set and its writers), the menu of the set, and its acts.
//!
//! Who owns what:
//! - the set: `ViewState::marks`, one writer (`selection.rs`); a ticked row is drawn from it at every rebuild (`tick`: its
//!   own fill, the accent strip along its left edge and a "✓" at the right), nothing here keeps a second list;
//! - the menu of the set: `Target::Marked`; its items are made from the set every time the window is laid out
//!   (`Ui::marked_items`, `refresh_menu`), so a set that falls under two rows takes its menu with it;
//! - "Close N sessions": the path of "Close all sessions" over the open tabs among the ticked rows (`close_all.rs`);
//! - "Delete N…": one question here, then each row is deleted as its own «Delete» does it (`delete.rs`, `delete_rows`);
//! - "Move N to project…" is not offered: the chooser of a project (`move_picker.rs`) is made for one conversation (its own
//!   folder, its row, its search), so a move of the set is a change of that chooser, which this task does not make.
use rustam_tree::{Fills, Key, Kind, Node, Point};
use super::Ui;
use super::dialog::{Button, Dialog, DialogAct};
use super::menu::{Act, Item, Menu, NO_DELETE, Target, WIDTH};
use super::model::SessionRow;
use super::selection::{Marks, Pick};
use super::view::{is_open, session_key};
use super::widgets::{fill, fixed, text};
use crate::app::Cx;
use crate::i18n::{tr, tr_key, trf};
use crate::wl::input::{InputEvent, Modifiers};

/// How many sessions the question of a deletion names one by one; the rest are counted.
const NAMED: usize = 8;
/// The lines that name the rows an act of the set is asked about: one "• name" for each of the first `NAMED`, then the count
/// of the rest ("and M more"). The questions "Delete N sessions?" and "Close N sessions?" both say it this way.
pub(super) fn named_lines(names: &[&str]) -> Vec<String> {
    let mut lines: Vec<String> = names.iter().take(NAMED).map(|name| format!("• {name}")).collect();
    if names.len() > NAMED { lines.push(trf("and {0} more", &[&(names.len() - NAMED)])); }
    lines
}
/// The width of the accent strip of a ticked row, logical.
const STRIP: f32 = 4.0;

/// The font size of the tick of a ticked row.
const CHECK: f32 = 15.0;

/// The row `row` (`h` high) as a ticked row is drawn: its own fill (`Role::Hover`, not the fill of the shown row), the accent
/// strip along its left edge and a "✓" in accent colour by its time at the right edge. A row that is only shown, with a set
/// beside it, has none of the three and keeps the fill of the shown row, so the two read apart; a row that is shown and
/// ticked has the fill of the shown row and the strip and the tick. `shown`: this is the shown row. The row keeps its key
/// and its place.
pub(super) fn tick(mut row: Node, h: f32, shown: bool) -> Node {
    if !shown {
        row.behave.selected = false;
        if let Some(fills) = &mut row.style.fill { fills.normal = rustam_style::Role::Hover.color(); }
    }
    // The tick stands in the row's own line before the time, which is never covered.
    let check = text(row.key.child_text("check"), "✓", rustam_style::Role::Accent.color(), CHECK, false);
    let time = row.key.child_text("time");
    let at = row.children.iter().position(|c| c.key == time).unwrap_or(row.children.len());
    row.children.insert(at, check);
    let key = row.key.child_text("tick");
    let mut strip = Node::new(key.child_text("strip"), Kind::Col);
    strip.size.w = fixed(STRIP); strip.size.h = fixed(h - 1.0);
    strip.style.fill = Some(Fills { normal: rustam_style::Role::Accent.color(), hover: None, pressed: None, disabled: None, selected: None });
    let mut lane = Node::new(key.child_text("lane"), Kind::Row);
    lane.size.w = fill(); lane.size.h = fill();
    // The strip lies over the row and takes no press: a click on it is the row's.
    lane.behave.no_pointer = true;
    lane.children.push(strip);
    let mut stack = Node::new(key, Kind::Stack);
    stack.size.w = fill(); stack.size.h = fixed(h);
    stack.children = vec![row, lane];
    stack
}
/// The items of the menu of `target` as the set `marks` stands: the "Select" of a ticked session row is dimmed (the row is
/// in the set already). The menu's items are made from the model (`menu::items_of`); the set is the window's.
pub(super) fn with_marks(mut items: Vec<Item>, target: Target, marks: &Marks) -> Vec<Item> {
    if let Target::Session(id) = target && marks.contains(id) {
        for it in items.iter_mut().filter(|it| it.act == Some(Act::Select)) { it.act = None; }
    }
    items
}
/// The strip of the ticked row `id`, for the tests and the stand.
#[cfg(test)]
pub(super) fn strip_key(id: u64) -> Key { session_key(id).child_text("tick").child_text("strip") }
/// The tick of the ticked row `id`, for the tests and the stand.
#[cfg(test)]
pub(super) fn check_key(id: u64) -> Key { session_key(id).child_text("check") }

impl Ui {
    /// The ticked rows, in the order of the model.
    pub(super) fn marked_rows(&self) -> Vec<&SessionRow> { self.model.sessions.iter().filter(|s| self.state.marks.contains(s.id)).collect() }
    /// The ticked rows that are tabs now (a running session, a dead tab's card, a reader tab), in the order of the model.
    pub(super) fn marked_open(&self) -> Vec<u64> { self.marked_rows().into_iter().filter(|s| is_open(s)).map(|s| s.id).collect() }
    /// The right button or a finger's hold on the row `id` is about to open a menu. True: it is a ticked row (a set of one
    /// too), and the menu of the set opens. A row outside the set opens its own menu and the set stays: the mode of
    /// selection ends only by its own ways (its last row let go, "✕", Esc, another project).
    pub(super) fn marks_before_menu(&self, id: u64) -> bool { self.state.marks.contains(id) }
    /// The menu of the set at the point `at`, standing by the row `key` the button was pressed on.
    pub(super) fn open_marked_menu(&mut self, key: Key, at: Point) -> bool {
        let items = self.marked_items();
        if items.is_empty() { return false; }
        let around = self.laid.get(key).map(|i| (key, i.rect));
        self.show_menu(Menu { anchor: at, around, target: Target::Marked, items, actions: false, sends: false, width: WIDTH, finger: false, sub: None });
        true
    }
    /// The items of the menu of the set: "Close N sessions" (N: the ticked rows that are open tabs; none without one),
    /// "Clear selection", which lets the set go (a finger has no Esc), and, last, the red "Delete N…" (dimmed with its
    /// reason without the right to delete, as the single one). Empty without a ticked row.
    pub(super) fn marked_items(&self) -> Vec<Item> {
        let rows = self.marked_rows();
        if rows.is_empty() { return Vec::new(); }
        let open = rows.iter().filter(|s| is_open(s)).count();
        let mut items = Vec::new();
        if open > 0 {
            let shown = if open == 1 { tr("Close 1 session").into_owned() } else { trf("Close {0} sessions", &[&open]) };
            items.push(Item { label: tr_key("Close {0} sessions"), act: Some(Act::CloseMarked), danger: false, why: None, shown: Some(shown), sub: None, tick: None });
        }
        let delete = self.rights().delete;
        items.push(super::menu::item(tr_key("Clear selection"), Act::ClearMarks, true));
        items.push(Item { label: tr_key("Delete {0}…"), act: delete.then_some(Act::DeleteMarked), danger: true, why: (!delete).then_some(NO_DELETE), shown: Some(trf("Delete {0}…", &[&rows.len()])), sub: None, tick: None });
        items
    }
    /// "Delete N…": one question naming the ticked rows (up to `NAMED`, then "and M more"); its «Delete» deletes them.
    pub(super) fn ask_delete_marked(&mut self, cx: &mut Cx) {
        let names: Vec<&str> = self.marked_rows().iter().map(|s| s.name.as_str()).collect();
        if names.is_empty() { return; }
        let lines = named_lines(&names);
        let trash = rustam_data::store::sessions_fs::trash_root(&self.places).display().to_string();
        let body = format!("{}\n\n{}", lines.join("\n"), trf("Each is moved to {0} and disappears from /resume. A running session is closed first.", &[&trash]));
        let title = if names.len() == 1 { tr("Delete 1 session?").into_owned() } else { trf("Delete {0} sessions?", &[&names.len()]) };
        let buttons = vec![
            Button { label: tr("Cancel").into_owned(), act: DialogAct::Close, danger: false },
            Button { label: tr("Delete").into_owned(), act: DialogAct::DeleteMarked, danger: true },
        ];
        self.open_dialog(Dialog::alert(title, body, buttons), cx);
    }
    /// «Delete» of that question: the rows ticked now are deleted, and the set goes.
    pub(super) fn delete_marked_answered(&mut self, cx: &mut Cx) {
        let rows: Vec<u64> = self.marked_rows().into_iter().map(|s| s.id).collect();
        self.marks_clear();
        self.delete_rows(&rows, cx);
    }
    /// The script's `click-session N`, `ctrl-click-session N`, `shift-click-session N`: a press and a release of the left
    /// button on the middle of the row N of the shown project, with that modifier held, by the window's own pointer path.
    pub(super) fn script_click_session(&mut self, n: usize, pick: Pick, cx: &mut Cx) -> (usize, u64) {
        let Some(id) = self.model.sessions.iter().filter(|s| s.project_id == self.state.selected_project).nth(n).map(|s| s.id) else { return (0, 0) };
        if self.unfold_for(id) { self.rebuild(cx); }
        let key = session_key(id);
        self.reveal_row(key, cx);
        let Some(rect) = self.laid.get(key).map(|i| i.rect) else { return (0, 0) };
        let k = f64::from(self.state.scale120) / 120.0;
        let (x, y) = (f64::from(rect.x + rect.w / 2) / k, f64::from(rect.y + rect.h / 2) / k);
        let held = Modifiers { ctrl: pick == Pick::Toggle, shift: pick == Pick::Range, ..Modifiers::default() };
        for ev in [InputEvent::Modifiers(held), InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, InputEvent::Modifiers(Modifiers::default())] {
            crate::app::Content::event(self, ev, cx);
        }
        self.rebuild(cx)
    }
}

#[cfg(test)]
mod tests;
