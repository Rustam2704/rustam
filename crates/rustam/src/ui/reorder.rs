//! Reordering the rows of a list by dragging one of them: the pinned projects and the open rows of the session column
//! (the old hub's `ui/reorder.rs`, one mechanism for both lists).
//!
//! Who owns what:
//! - the order itself. Pinned: the registry's file; nothing here keeps a copy of it: a drop asks the registry to move
//!   the project and the list changes when the window's watch brings the new model. Open rows: the places of the tabs
//!   in the window's state file (`launch.rs`, `place_open`); the drop puts the shown rows in the new order and the
//!   places go to the file by the window's one save time;
//! - the right to drag: pinned rows only with the overview's gate (`registry_writable`); open rows only when their
//!   place can be kept (`keeps_place`: the row of a tab of the state file). Rows without it are not marked
//!   draggable, so the tree never starts a drag. The old hub drags every row of its "Open" section, and every one of
//!   them is a tab (`workspace.rs:434`, `Action::Open`); a conversation running in another terminal is not among its
//!   open rows at all, so rustam's row of one (no tab, no place to keep) stays where the model puts it;
//! - the row in the hand, the place the line shows and where the ghost stands: `Ui.reorder`, one value. It ends with
//!   the release, the pointer leaving the window and any new model; the line and the ghost are drawn from it and from
//!   nothing else.
//!
//! The ghost is the picture of the held row under the pointer (the old hub's drag icon, `WidgetPaintable` of the row
//! at the point it was taken by): a node of the window's top stack anchored at the pointer, not a surface of its own.
//! It moves with the pointer, so a move repaints its old and its new place.
use crate::i18n::tr;
use rustam_tree::{Anchor, Fills, Justify, Key, Kind, Node, Overlay, Point, RectPx};
use super::Ui;
use super::model::split_sections;
use super::view::{PROJECT_SCROLL, SESSION_SCROLL, column_groups, project_key, session_key};
use super::widgets::{fill, fixed, project_row, row_item};
use crate::app::Cx;
use crate::wl::input::InputEvent;

/// The two lists whose rows are dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List { Pinned, Open }
impl List {
    /// The key of a row of the list.
    pub fn row_key(self, id: u64) -> Key { match self { Self::Pinned => project_key(id), Self::Open => session_key(id) } }
    /// The scrolling list the rows stand in.
    fn area(self) -> Key { match self { Self::Pinned => PROJECT_SCROLL, Self::Open => SESSION_SCROLL } }
    /// The header band of the rows' section: a drop on it means "above the first row".
    fn header(self) -> Key { match self { Self::Pinned => Key::from_text("section").child_number(0), Self::Open => Key::from_text("open-header") } }
}

/// Where a drop would put the row: next to the row `row`, above it or (`after`) below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot { pub row: u64, pub after: bool }

/// What a list needs to know: whether its rows may be dragged at all, which of them, where the line is and which row
/// is in the hand (`held`).
#[derive(Default)]
pub struct Lane { pub draggable: bool, pub rows: Vec<u64>, pub line: Option<Slot>, pub held: Option<u64> }
impl Lane {
    /// The row `id` is marked draggable.
    pub fn drags(&self, id: u64) -> bool { self.draggable && self.rows.contains(&id) }
    /// The row `id` as its list draws it: dimmed to `GHOST_OPACITY` while it is in the hand (the old hub's
    /// `row.drag-source { opacity: 0.4 }`, from the drag's start to its end).
    pub fn look(&self, id: u64, mut row: Node) -> Node {
        if self.held == Some(id) { row.style.opacity = GHOST_OPACITY; }
        row
    }
}
/// The lanes of the two lists.
#[derive(Default)]
pub struct Lanes { pub pinned: Lane, pub open: Lane }

/// The row in the hand and the place under the pointer.
#[derive(Default)]
pub struct Reorder { held: Option<Held> }
struct Held {
    list: List,
    id: u64,
    slot: Option<Slot>,
    /// Where the pointer took the row, from the row's top left corner (device pixels), and the row's width.
    grab: Point,
    width: i32,
    /// The pointer since the drag moved (device pixels): the ghost is shown from then on.
    at: Option<Point>,
}

/// The opacity of the old hub's row in the hand (`style.css`: `.workspace-list row.drag-source { opacity: 0.4; }`).
pub const GHOST_OPACITY: f32 = 0.4;
/// The key of the ghost (its children are keyed from it, so nothing of it shares a key with the row it shows).
pub fn ghost_key() -> Key { Key::from_text("drag-ghost") }

/// The place of the dragged row after the move, as the old hub counted it: the row `dragged` is moved next to
/// `target` (below it when `after`). Returns where it was and the index it ends at; `None` when either is not in
/// `order`.
pub fn move_target<T: PartialEq>(order: &[T], dragged: &T, target: &T, after: bool) -> Option<(usize, usize)> {
    let from = order.iter().position(|x| x == dragged)?;
    let at = order.iter().position(|x| x == target)? + usize::from(after);
    Some((from, if from < at { at - 1 } else { at }))
}

fn inside(r: RectPx, p: Point) -> bool { p.x >= r.x && p.x < r.x + r.w && p.y >= r.y && p.y < r.y + r.h }

/// The place under the pointer `p`: the lower half of a row is "after" it, the upper half "before"; the header band
/// of the section means "above the first row" (`first`). Outside the list or the section: nothing.
pub fn slot_at(area: RectPx, header: Option<RectPx>, first: Option<u64>, rows: &[(u64, RectPx)], p: Point) -> Option<Slot> {
    if !inside(area, p) { return None; }
    if let (Some(band), Some(row)) = (header, first) && inside(band, p) { return Some(Slot { row, after: false }); }
    rows.iter().find(|(_, r)| inside(*r, p)).map(|&(row, r)| Slot { row, after: (p.y - r.y) * 2 >= r.h })
}

/// The row with the line on its top edge or (`after`) its bottom edge. The row keeps its key and its height.
pub fn mark(row: Node, after: bool) -> Node {
    let key = row.key.child_text("drop");
    let mut line = Node::new(key.child_text("line"), Kind::Row);
    line.size.w = fill(); line.size.h = fixed(2.0);
    line.style.fill = Some(Fills { normal: rustam_style::Role::Accent.color(), hover: None, pressed: None, disabled: None, selected: None });
    let mut lane = Node::new(key.child_text("lane"), Kind::Col);
    lane.size.w = fill(); lane.size.h = fill();
    lane.flex.justify = if after { Justify::End } else { Justify::Start };
    lane.children.push(line);
    let mut stack = Node::new(key, Kind::Stack);
    stack.size.w = fill(); stack.size.h = fixed(40.0);
    stack.children = vec![row, lane];
    stack
}
/// The key of the line's node on the row `row` (a row key of either list; for the tests and the script).
#[cfg(test)]
pub fn line_key(row: Key) -> Key { row.child_text("drop").child_text("line") }

impl Ui {
    /// The rows of `list` that may be dragged, in the order of the list.
    fn rows_of(&self, list: List) -> Vec<u64> {
        match list {
            // The pinned rows are ordered among all pinned projects (`move_pinned`): not from the list of a folder, which
            // shows only some of them.
            List::Pinned if self.registry_writable() && super::folders::active(&self.model, &self.state).is_none() => split_sections(&self.model.projects)[0].iter().map(|&i| self.model.projects[i].id).collect(),
            List::Pinned => Vec::new(),
            List::Open => column_groups(&self.model, &self.state).0.into_iter().filter(|s| self.keeps_place(s)).map(|s| s.id).collect(),
        }
    }
    /// What `list` draws now. The pinned rows need the right to write the registry; the open rows need none.
    fn lane(&self, list: List) -> Lane {
        let draggable = match list { List::Pinned => self.registry_writable(), List::Open => true };
        let held = self.reorder.held.as_ref().filter(|h| h.list == list);
        Lane { draggable, rows: self.rows_of(list), line: held.and_then(|h| h.slot), held: held.map(|h| h.id) }
    }
    /// What the lists draw now.
    pub(super) fn reorder_lanes(&self) -> Lanes { Lanes { pinned: self.lane(List::Pinned), open: self.lane(List::Open) } }
    /// What the pinned list draws now (its rows are dragged only with the right to write the registry).
    #[cfg(test)]
    pub(super) fn reorder_lane(&self) -> Lane { self.lane(List::Pinned) }
    /// The tree began dragging `key` from `point`: true when it is a row of one of the lists, which is now in the hand.
    pub(super) fn reorder_start(&mut self, key: Key, point: Point) -> bool {
        for list in [List::Pinned, List::Open] {
            let Some(id) = self.rows_of(list).into_iter().find(|&id| list.row_key(id) == key) else { continue };
            let Some(rect) = self.laid.get(key).map(|i| i.rect) else { return false };
            self.reorder.held = Some(Held { list, id, slot: None, grab: Point { x: point.x - rect.x, y: point.y - rect.y }, width: rect.w, at: None });
            return true;
        }
        false
    }
    /// The pointer moved with a row in the hand; true when the line or the ghost moved.
    pub(super) fn reorder_move(&mut self, point: Point) -> bool {
        let Some(list) = self.reorder.held.as_ref().map(|h| h.list) else { return false };
        let ids = self.rows_of(list);
        let rows: Vec<(u64, RectPx)> = ids.iter().filter_map(|&id| self.laid.get(list.row_key(id)).map(|i| (id, i.rect))).collect();
        let area = self.laid.get(list.area()).map(|i| i.rect);
        let header = self.laid.get(list.header()).map(|i| i.rect);
        let slot = area.and_then(|a| slot_at(a, header, ids.first().copied(), &rows, point));
        let Some(held) = self.reorder.held.as_mut() else { return false };
        let changed = held.slot != slot || held.at != Some(point);
        held.slot = slot; held.at = Some(point);
        changed
    }
    /// The row in the hand is let go; true when there was one (the line and the ghost go).
    pub(super) fn reorder_end(&mut self, cx: &mut Cx) -> bool {
        let Some(held) = self.reorder.held.take() else { return false };
        let Some(slot) = held.slot else { return true };
        let order = self.rows_of(held.list);
        let Some((from, to)) = move_target(&order, &held.id, &slot.row, slot.after) else { return true };
        if from == to { return true; }
        match held.list {
            List::Pinned => {
                let Some(dir) = self.model.projects.iter().find(|p| p.id == held.id).map(|p| p.dir.clone()) else { return true };
                self.registry_call(&tr("Could not reorder"), cx, |sink| sink.move_pinned(&dir, to));
            }
            List::Open => {
                let mut order = order;
                let id = order.remove(from);
                order.insert(to, id);
                self.place_open(&order);
            }
        }
        true
    }
    /// Forget the row in the hand (the pointer left the window, the row is no longer in its list); true when there was one.
    pub(super) fn reorder_cancel(&mut self) -> bool { self.reorder.held.take().is_some() }
    /// A new model is shown: the row in the hand stays while its list still has it (the hand keeps ids, not places: the
    /// next move finds the line's place again and the release counts the order anew, `reorder_end`); a row the list no
    /// longer has (gone, unpinned, the right to write the registry lost) is let go. True when it was let go.
    pub(super) fn reorder_keep(&mut self) -> bool {
        let gone = self.reorder.held.as_ref().is_some_and(|h| !self.rows_of(h.list).contains(&h.id));
        gone && self.reorder_cancel()
    }
    /// The picture of the held row under the pointer, once the drag has moved: a node over the window, anchored where
    /// the pointer took the row.
    pub(super) fn reorder_ghost(&self) -> Option<Node> {
        let held = self.reorder.held.as_ref()?;
        let at = held.at?;
        let mut row = match held.list {
            List::Pinned => {
                let p = self.model.projects.iter().find(|p| p.id == held.id)?;
                project_row(ghost_key(), p, false)
            }
            List::Open => {
                let s = self.model.sessions.iter().find(|s| s.id == held.id)?;
                super::view::session_shape(row_item(ghost_key(), &s.name, &s.subtitle, &s.time, s.status, false, false), super::view::SESSION_ROW_H).1
            }
        };
        let k = 120.0 / self.state.scale120.max(1) as f32;
        row.size.w = fixed(held.width as f32 * k);
        row.style.fill = Some(Fills { normal: rustam_style::Role::Selected.color(), hover: None, pressed: None, disabled: None, selected: None });
        row.style.radius = 4.0;
        // The old hub's drag icon is a live picture of the row (`WidgetPaintable`), and the row in the hand is drawn at
        // `opacity: 0.4` (`style.css`, `row.drag-source`) for the whole drag: the icon shows it at that opacity too.
        row.style.opacity = GHOST_OPACITY;
        row.behave = Default::default();
        row.overlay = Some(Overlay { anchor: Anchor::Point(Point { x: at.x - held.grab.x, y: at.y - held.grab.y }), min_width_of_anchor: false, prefer: rustam_tree::Side::Below, modal: false });
        Some(row)
    }
    /// Script: take the `from`-th draggable row of `list` (from 0) and drop it where the `to`-th stands.
    pub(super) fn script_drag(&mut self, list: List, from: usize, to: usize, cx: &mut Cx) -> (usize, u64) {
        let ids = self.rows_of(list);
        let (Some(&a), Some(&b)) = (ids.get(from), ids.get(to)) else { return (0, 0) };
        let (Some(ra), Some(rb)) = (self.laid.get(list.row_key(a)).map(|i| i.rect), self.laid.get(list.row_key(b)).map(|i| i.rect)) else { return (0, 0) };
        let k = 120.0 / f64::from(self.state.scale120);
        let at = |dev: i32| (f64::from(dev) + 0.25) * k;
        let (x, y) = (at(ra.x + ra.w / 2), at(ra.y + ra.h / 2));
        // Lower quarter of the target row when moving down, upper quarter otherwise.
        let to_y = at(if to > from { rb.y + rb.h * 3 / 4 } else { rb.y + rb.h / 4 });
        let to_x = at(rb.x + rb.w / 2);
        for ev in [InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, InputEvent::PointerMove { x: to_x, y: to_y }, InputEvent::PointerMove { x: to_x, y: to_y }, InputEvent::PointerButton { x: to_x, y: to_y, button: 0x110, pressed: false }] { self.event_inner(ev, cx); }
        (0, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::Arc;
    use crate::app::{Content, Size};
    use crate::ui::model::{Model, Status};
    use crate::ui::registry::{Gate, Sink};
    use crate::ui::{ScriptAction, UiStats, parse_script};

    type Calls = Rc<RefCell<Vec<String>>>;
    /// The registry as a record of the calls made to it; only the move is of interest here.
    struct Rec(Calls);
    impl Sink for Rec {
        fn set_pinned(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_archived(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_title(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn set_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn move_pinned(&mut self, p: &Path, to: usize) -> io::Result<()> { self.0.borrow_mut().push(format!("move {} {to}", p.display())); Ok(()) }
        fn set_session_name(&mut self, _: &str, _: String) -> io::Result<()> { Ok(()) }
        fn delete_session(&mut self, _: &str, _: bool, _: &[rustam_data::store::BgSession]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn project_delete_blocker(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> Option<String> { None }
        fn delete_project(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> io::Result<usize> { Ok(0) }
        fn move_session(&mut self, _: &str, _: &Path, _: &[String]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn apply_generated_summary(&mut self, _: &Path, _: &str, _: &str) -> io::Result<bool> { Ok(false) }
        fn set_claude_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>> { Ok(Vec::new()) }
        fn registration_blocker(&mut self, _: &Path) -> Option<String> { None }
        fn register_project(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
        fn set_icon(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn touch_opened(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
    }
    struct Rig { ui: Ui, cx: Cx, calls: Calls }
    /// Four pinned projects (ids 0..3) and the rest unpinned, each with a folder.
    fn rig(granted: bool) -> Rig {
        let mut model = Model::sample();
        for p in &mut model.projects { p.dir = PathBuf::from(format!("/p/{}", p.id)); p.status = Status::Idle; }
        let now = std::time::Instant::now();
        let mut ui = Ui::new_at(model, Arc::new(UiStats::default()), Arc::default(), Vec::new(), now);
        let calls: Calls = Rc::default();
        if granted { let c = calls.clone(); ui.registry = Gate::granted(Box::new(move || Ok(Box::new(Rec(c.clone()))))); }
        let mut cx = Cx::new(now);
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        Rig { ui, cx, calls }
    }
    fn rect(r: &Rig, key: Key) -> RectPx { r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect }
    /// A point at `fy` of the height of the row `key` (0.25: upper part, 0.75: lower part).
    fn on(r: &Rig, key: Key, fy: f64) -> (f64, f64) { let b = rect(r, key); (f64::from(b.x + b.w / 2), f64::from(b.y) + f64::from(b.h) * fy) }
    fn at(r: &mut Rig, step: crate::ui::PointerStep, (x, y): (f64, f64)) {
        use crate::ui::PointerStep::*;
        let ev = match step { Move => InputEvent::PointerMove { x, y }, Press => InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, Release => InputEvent::PointerButton { x, y, button: 0x110, pressed: false } };
        r.ui.event(ev, &mut r.cx);
    }
    /// Press on the row `from` and move to `to`: one move, which starts the drag and is its first move (a second move at
    /// the same point would be laid out under the line the first one made, and may name the next row).
    fn hold(r: &mut Rig, from: Key, to: (f64, f64)) {
        use crate::ui::PointerStep::*;
        let start = on(r, from, 0.5);
        at(r, Move, start); at(r, Press, start); at(r, Move, to);
    }
    fn release(r: &mut Rig, p: (f64, f64)) { at(r, crate::ui::PointerStep::Release, p); }
    fn moves(r: &Rig) -> Vec<String> { r.calls.borrow().clone() }
    fn pk(id: u64) -> Key { project_key(id) }

    #[test]
    fn move_target_up_down_in_place_and_after_the_last() {
        let order = ["a", "b", "c", "d"];
        assert_eq!(move_target(&order, &"d", &"b", false), Some((3, 1)), "up: before b");
        assert_eq!(move_target(&order, &"d", &"b", true), Some((3, 2)), "up: after b");
        assert_eq!(move_target(&order, &"a", &"c", false), Some((0, 1)), "down: before c");
        assert_eq!(move_target(&order, &"a", &"c", true), Some((0, 2)), "down: after c");
        assert_eq!(move_target(&order, &"b", &"b", false), Some((1, 1)), "on its own place");
        assert_eq!(move_target(&order, &"b", &"b", true), Some((1, 1)), "on its own place, below");
        assert_eq!(move_target(&order, &"c", &"b", true), Some((2, 2)), "just under the row above: no move");
        assert_eq!(move_target(&order, &"a", &"d", true), Some((0, 3)), "after the last");
        assert_eq!(move_target(&order, &"x", &"d", true), None);
        assert_eq!(move_target(&order, &"a", &"x", true), None);
    }
    #[test]
    fn the_place_under_the_pointer_halves_header_and_outside() {
        let r = |y| RectPx { x: 0, y, w: 100, h: 40 };
        let area = RectPx { x: 0, y: 50, w: 100, h: 300 };
        let rows = [(7, r(100)), (8, r(140))];
        let band = Some(r(52));
        let p = |x, y| Point { x, y };
        assert_eq!(slot_at(area, band, Some(7), &rows, p(10, 110)), Some(Slot { row: 7, after: false }));
        assert_eq!(slot_at(area, band, Some(7), &rows, p(10, 120)), Some(Slot { row: 7, after: true }), "the middle belongs to the lower half");
        assert_eq!(slot_at(area, band, Some(7), &rows, p(10, 150)), Some(Slot { row: 8, after: false }));
        assert_eq!(slot_at(area, band, Some(7), &rows, p(10, 60)), Some(Slot { row: 7, after: false }), "the header band: above the first row");
        assert_eq!(slot_at(area, band, Some(7), &rows, p(10, 200)), None, "below the section");
        assert_eq!(slot_at(area, band, Some(7), &rows, p(150, 110)), None, "outside the list");
    }
    #[test]
    fn dragging_a_pinned_row_shows_the_line_and_the_drop_asks_the_registry() {
        let mut r = rig(true);
        let before = r.ui.state.selected_project;
        let (k0, k2) = (pk(0), pk(2));
        let lower = on(&r, k2, 0.75);
        hold(&mut r, k0, lower);
        assert_eq!(r.ui.reorder.held.as_ref().map(|h| (h.id, h.slot)), Some((0, Some(Slot { row: 2, after: true }))));
        assert!(r.ui.laid.get(line_key(k2)).is_some(), "the line is drawn");
        assert_eq!(r.ui.laid.get(line_key(k2)).map(|i| i.rect.y), Some(rect(&r, k2).y + rect(&r, k2).h - r.ui.laid.get(line_key(k2)).unwrap().rect.h), "below the row");
        let upper = on(&r, pk(1), 0.25);
        at(&mut r, crate::ui::PointerStep::Move, upper);
        assert!(r.ui.laid.get(line_key(k2)).is_none() && r.ui.laid.get(line_key(pk(1))).is_some(), "the line follows the pointer");
        assert_eq!(r.ui.laid.get(line_key(pk(1))).map(|i| i.rect.y), Some(rect(&r, pk(1)).y), "above the row");
        at(&mut r, crate::ui::PointerStep::Move, lower);
        release(&mut r, lower);
        assert_eq!(moves(&r), ["move /p/0 2"]);
        assert!(r.ui.reorder.held.is_none() && r.ui.laid.get(line_key(k2)).is_none(), "nothing is held after the drop");
        assert_eq!(r.ui.state.selected_project, before, "the drag did not click");
    }
    #[test]
    fn the_header_band_means_above_the_first_row_and_a_drop_on_its_own_place_asks_nothing() {
        let mut r = rig(true);
        let band = on(&r, List::Pinned.header(), 0.5);
        hold(&mut r, pk(2), band);
        assert_eq!(r.ui.reorder.held.as_ref().and_then(|h| h.slot), Some(Slot { row: 0, after: false }));
        release(&mut r, band);
        assert_eq!(moves(&r), ["move /p/2 0"]);
        let mut r = rig(true);
        let own = on(&r, pk(1), 0.75);
        hold(&mut r, pk(1), own);
        release(&mut r, own);
        assert!(moves(&r).is_empty(), "from == to: no call");
    }
    #[test]
    fn without_the_right_the_rows_are_not_dragged_and_there_is_no_line() {
        let mut r = rig(false);
        let lower = on(&r, pk(2), 0.75);
        hold(&mut r, pk(0), lower);
        assert!(r.ui.reorder.held.is_none());
        assert!(r.ui.laid.get(line_key(pk(2))).is_none() && r.ui.laid.get(line_key(pk(0))).is_none());
        release(&mut r, lower);
        assert!(moves(&r).is_empty());
        assert!(!r.ui.laid.get(pk(0)).is_some_and(|i| i.behave.drag), "the row is not marked draggable");
    }
    #[test]
    fn a_drop_outside_the_pinned_section_does_nothing() {
        let mut r = rig(true);
        let recent = on(&r, pk(10), 0.5);
        hold(&mut r, pk(0), recent);
        assert_eq!(r.ui.reorder.held.as_ref().map(|h| h.slot), Some(None), "no line over another section");
        release(&mut r, recent);
        assert!(moves(&r).is_empty());
        assert!(r.ui.reorder.held.is_none());
    }
    #[test]
    fn a_new_model_that_still_has_the_row_keeps_it_in_the_hand() {
        let mut r = rig(true);
        let lower = on(&r, pk(2), 0.75);
        hold(&mut r, pk(0), lower);
        assert!(r.ui.reorder.held.is_some());
        // Another project's time and status change, as at every event of a running session.
        let mut next = r.ui.model.clone();
        next.projects[5].time = "9h".into();
        next.projects[5].status = Status::Working;
        assert!(r.ui.apply_model(next, &mut r.cx));
        assert_eq!(r.ui.reorder.held.as_ref().map(|h| (h.id, h.slot)), Some((0, Some(Slot { row: 2, after: true }))), "the row stays in the hand");
        assert!(r.ui.laid.get(line_key(pk(2))).is_some() && r.ui.laid.get(ghost_key()).is_some(), "the line and the ghost stay");
        release(&mut r, lower);
        assert_eq!(moves(&r), ["move /p/0 2"], "the release moves the row");
    }
    #[test]
    fn a_new_model_without_the_row_and_the_pointer_leaving_end_the_drag() {
        let mut r = rig(true);
        let lower = on(&r, pk(2), 0.75);
        hold(&mut r, pk(0), lower);
        let mut next = r.ui.model.clone();
        next.projects.retain(|p| p.id != 0);
        assert!(r.ui.apply_model(next, &mut r.cx));
        assert!(r.ui.reorder.held.is_none() && r.ui.laid.get(line_key(pk(2))).is_none() && r.ui.laid.get(ghost_key()).is_none(), "the row is gone from the list: the hand lets it go");
        release(&mut r, lower);
        assert!(moves(&r).is_empty(), "the release after it asks nothing");
        let mut r = rig(true);
        hold(&mut r, pk(0), lower);
        assert!(r.ui.route.tree_grab, "the press on the row: the button is the tree's");
        r.ui.event(InputEvent::PointerLeave, &mut r.cx);
        assert!(r.ui.reorder.held.is_none() && r.ui.laid.get(line_key(pk(2))).is_none() && r.ui.laid.get(ghost_key()).is_none());
        assert!(!r.ui.route.tree_grab && !r.ui.route.grab, "after the leave no button is held on either side (the tooltip and the terminal see the moves again)");
        assert!(matches!(crate::ui::parse_script("leave").as_deref(), Ok([crate::ui::ScriptAction::Leave])), "the leave has its step of the script");
        release(&mut r, lower);
        assert!(moves(&r).is_empty());
        // The window losing the keyboard lets the row go too.
        let mut r = rig(true);
        hold(&mut r, pk(0), lower);
        r.ui.event(InputEvent::KeyboardFocus(false), &mut r.cx);
        assert!(r.ui.reorder.held.is_none() && r.ui.laid.get(ghost_key()).is_none());
        release(&mut r, lower);
        assert!(moves(&r).is_empty());
    }
    #[test]
    fn a_plain_click_selects_as_before_and_a_failed_write_says_so() {
        let mut r = rig(true);
        let p = on(&r, pk(3), 0.5);
        at(&mut r, crate::ui::PointerStep::Move, p); at(&mut r, crate::ui::PointerStep::Press, p); release(&mut r, p);
        assert_eq!(r.ui.state.selected_project, 3);
        assert!(r.ui.reorder.held.is_none() && moves(&r).is_empty());
        let mut r = rig(true);
        r.ui.registry = Gate::granted(Box::new(|| Err("boom".to_string())));
        let lower = on(&r, pk(2), 0.75);
        hold(&mut r, pk(0), lower);
        release(&mut r, lower);
        assert_eq!(r.ui.toasts.current(), Some(("Could not reorder: boom", true)));
    }
    #[test]
    fn the_script_drags_a_pinned_row_to_the_place_of_another() {
        assert!(matches!(parse_script("drag-pinned 0 2").as_deref(), Ok([ScriptAction::DragPinned(0, 2)])));
        assert!(parse_script("drag-pinned x 2").is_err());
        let mut r = rig(true);
        r.ui.run_script(ScriptAction::DragPinned(0, 2), &mut r.cx);
        assert_eq!(moves(&r), ["move /p/0 2"]);
        let mut r = rig(true);
        r.ui.run_script(ScriptAction::DragPinned(3, 1), &mut r.cx);
        assert_eq!(moves(&r), ["move /p/3 1"]);
        let mut r = rig(true);
        r.ui.run_script(ScriptAction::DragPinned(0, 9), &mut r.cx);
        assert!(moves(&r).is_empty(), "no such row");
    }

    // ---- the open rows of the session column ----

    /// The open rows of project 0 as the column shows them.
    fn open(r: &Rig) -> Vec<u64> { column_groups(&r.ui.model, &r.ui.state).0.iter().map(|s| s.id).collect() }
    fn sk(id: u64) -> Key { session_key(id) }

    #[test]
    fn an_open_row_dragged_down_changes_the_order_of_the_rows_and_of_ctrl_tab() {
        let mut r = rig(false);
        let before = open(&r);
        assert_eq!(&before[..3], &[0, 1, 2]);
        let lower = on(&r, sk(2), 0.75);
        hold(&mut r, sk(0), lower);
        assert_eq!(r.ui.reorder.held.as_ref().map(|h| (h.list, h.id, h.slot)), Some((List::Open, 0, Some(Slot { row: 2, after: true }))));
        assert!(r.ui.laid.get(line_key(sk(2))).is_some(), "the line under the row");
        release(&mut r, lower);
        let after = open(&r);
        assert_eq!(&after[..3], &[1, 2, 0], "the row went under the third");
        assert_eq!(after.len(), before.len());
        let ring = crate::ui::view::session_ring(&r.ui.model, &r.ui.state);
        assert_eq!(&ring[..3], &[1, 2, 0], "Ctrl+Tab walks the new order");
        assert!(r.ui.laid.get(sk(0)).unwrap().rect.y > r.ui.laid.get(sk(2)).unwrap().rect.y, "the rows are laid in the new order");
        assert_eq!(r.ui.state.selected_session, None, "the drag did not click");
        // and up again, onto the band of "Open": above the first row
        let band = on(&r, List::Open.header(), 0.5);
        hold(&mut r, sk(0), band);
        release(&mut r, band);
        assert_eq!(&open(&r)[..3], &[0, 1, 2]);
    }
    #[test]
    fn only_open_rows_are_dragged_and_a_drop_on_other_groups_does_nothing() {
        let mut r = rig(false);
        r.ui.state.sessions_open = true;
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(sk(0)).is_some_and(|i| i.behave.drag));
        for k in [sk(6), sk(12), crate::ui::view::background_key(0), Key::from_text("sessions-header"), Key::from_text("overview")] {
            assert!(!r.ui.laid.get(k).unwrap_or_else(|| panic!("{k:?}")).behave.drag, "{k:?} is not dragged");
        }
        let before = open(&r);
        let saved = on(&r, sk(12), 0.5);
        hold(&mut r, sk(0), saved);
        assert_eq!(r.ui.reorder.held.as_ref().map(|h| h.slot), Some(None), "no line over the saved rows");
        release(&mut r, saved);
        assert_eq!(open(&r), before);
        // a saved row taken by the pointer starts nothing
        let target = on(&r, sk(1), 0.25);
        hold(&mut r, sk(12), target);
        assert!(r.ui.reorder.held.is_none());
        release(&mut r, target);
        assert_eq!(open(&r), before);
    }
    #[test]
    fn the_ghost_follows_the_pointer_and_goes_with_the_drop_and_a_move_marks_its_two_places() {
        let mut r = rig(false);
        assert_eq!(r.ui.started, r.cx.now(), "the window and its context share one clock");
        let row = rect(&r, sk(1));
        let lower = on(&r, sk(3), 0.75);
        hold(&mut r, sk(1), lower);
        let ghost = r.ui.laid.get(ghost_key()).expect("the ghost is drawn").rect;
        assert_eq!((ghost.w, ghost.h), (row.w, row.h), "the size of the row");
        assert_eq!((ghost.x, ghost.y), (lower.0 as i32 - row.w / 2, lower.1 as i32 - row.h / 2), "taken by its middle, it stays under the pointer");
        assert!(r.ui.laid.get(ghost_key().child_text("labels")).is_some(), "the picture of the row: its labels");
        assert_eq!(r.ui.laid.get(ghost_key()).map(|i| i.opacity), Some(GHOST_OPACITY), "drawn as the old hub's row in the hand");
        // Two points over the work area: no line before or after, the ghost alone moves.
        let work = rect(&r, Key::from_text("work-panel"));
        let (a, b) = ((f64::from(work.x + 300), 200.0), (f64::from(work.x + 300), 600.0));
        at(&mut r, crate::ui::PointerStep::Move, a);
        let full = crate::app::Rect::new(0, 0, 1405, 942);
        r.cx.take_marks(full);
        at(&mut r, crate::ui::PointerStep::Move, b);
        let marks = r.cx.take_marks(full);
        assert_eq!(marks.len(), 2, "the old and the new place of the ghost: {marks:?}");
        assert!(marks.iter().all(|m| m.height() == row.h && m.width() == row.w), "{marks:?}");
        release(&mut r, b);
        assert!(r.ui.laid.get(ghost_key()).is_none() && r.ui.reorder.held.is_none(), "the ghost goes with the drop");
        assert_eq!(&open(&r)[..2], &[0, 1], "a drop outside the list moved nothing");
    }
    /// The row in the hand is dimmed in its own list to 0.4 from the drag's start (the first move past the threshold,
    /// before any other move) to the drop, as the old hub's `row.drag-source`; the other rows and the ghost keep theirs.
    #[test]
    fn the_row_in_the_hand_is_dimmed_in_its_list_until_the_drop() {
        use crate::ui::PointerStep::*;
        let opacity = |r: &Rig, key: Key| r.ui.laid.get(key).map(|i| i.opacity);
        let mut r = rig(true);
        let (start, lower) = (on(&r, sk(1), 0.5), on(&r, sk(3), 0.75));
        at(&mut r, Move, start); at(&mut r, Press, start);
        assert_eq!(opacity(&r, sk(1)), Some(1.0), "pressed, not yet in the hand");
        at(&mut r, Move, lower);
        assert!(r.ui.reorder.held.is_some());
        assert_eq!(opacity(&r, sk(1)), Some(GHOST_OPACITY), "dimmed at the drag's start");
        at(&mut r, Move, lower);
        assert_eq!((opacity(&r, sk(1)), opacity(&r, sk(0)), opacity(&r, sk(3))), (Some(GHOST_OPACITY), Some(1.0), Some(1.0)));
        assert_eq!(opacity(&r, ghost_key()), Some(GHOST_OPACITY), "the ghost is not dimmed twice");
        release(&mut r, lower);
        assert!(r.ui.reorder.held.is_none());
        assert_eq!(opacity(&r, sk(1)), Some(1.0), "not dimmed after the drop");
        // A pinned row, the same.
        let (start, lower) = (on(&r, pk(0), 0.5), on(&r, pk(2), 0.75));
        hold(&mut r, pk(0), lower);
        assert_eq!((opacity(&r, pk(0)), opacity(&r, pk(1))), (Some(GHOST_OPACITY), Some(1.0)));
        release(&mut r, start);
        assert_eq!(opacity(&r, pk(0)), Some(1.0));
    }
    #[test]
    fn a_pinned_row_has_its_ghost_too() {
        let mut r = rig(true);
        let lower = on(&r, pk(2), 0.75);
        hold(&mut r, pk(0), lower);
        assert!(r.ui.laid.get(ghost_key()).is_some());
        release(&mut r, lower);
        assert!(r.ui.laid.get(ghost_key()).is_none());
    }
    #[test]
    fn the_script_drags_an_open_row() {
        assert!(matches!(parse_script("drag-open 0 2").as_deref(), Ok([ScriptAction::DragOpen(0, 2)])));
        assert!(parse_script("drag-open 0").is_err());
        let mut r = rig(false);
        r.ui.run_script(ScriptAction::DragOpen(0, 2), &mut r.cx);
        assert_eq!(&open(&r)[..3], &[1, 2, 0]);
        r.ui.run_script(ScriptAction::DragOpen(3, 0), &mut r.cx);
        assert_eq!(&open(&r)[..4], &[3, 1, 2, 0]);
    }
}
