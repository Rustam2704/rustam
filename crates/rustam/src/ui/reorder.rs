//! Reordering the pinned projects by dragging a row of the Pinned section.
//!
//! Who owns what:
//! - the order itself: the registry's file. Nothing here keeps a copy of it: a drop asks the registry to move the
//!   project and the list changes when the window's watch brings the new model;
//! - the right to write: the overview's gate (`overview.rs`). Without it the rows are not marked draggable, so the
//!   tree never starts a drag;
//! - the row in the hand and the place the line shows: `Ui.reorder`, one value. It ends with the release, the
//!   pointer leaving the window and any new model; the line is drawn from it and from nothing else.
//!
//! No picture of the row follows the pointer: the line is the whole feedback.
use rustam_tree::{Fills, Justify, Key, Kind, Node, Point, RectPx};
use super::Ui;
use super::model::split_sections;
use super::view::{PROJECT_SCROLL, project_key};
use super::widgets::{ACCENT, fill, fixed};
use crate::app::Cx;
use crate::wl::input::InputEvent;

/// Where a drop would put the row: next to the pinned row `row`, above it or (`after`) below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot { pub row: u64, pub after: bool }

/// What the list needs to know: whether the pinned rows may be dragged and where the line is.
#[derive(Default)]
pub struct Lane { pub draggable: bool, pub line: Option<Slot> }

/// The row in the hand and the place under the pointer.
#[derive(Default)]
pub struct Reorder { held: Option<Held> }
struct Held { id: u64, slot: Option<Slot> }

/// The key of the Pinned section's header band.
fn header_key() -> Key { Key::from_text("section").child_number(0) }

/// The place of the dragged row after the move, as the old hub counted it: the row `dragged` is moved next to
/// `target` (below it when `after`). Returns where it was and the index it ends at; `None` when either is not in
/// `order`.
pub fn move_target<T: PartialEq>(order: &[T], dragged: &T, target: &T, after: bool) -> Option<(usize, usize)> {
    let from = order.iter().position(|x| x == dragged)?;
    let at = order.iter().position(|x| x == target)? + usize::from(after);
    Some((from, if from < at { at - 1 } else { at }))
}

fn inside(r: RectPx, p: Point) -> bool { p.x >= r.x && p.x < r.x + r.w && p.y >= r.y && p.y < r.y + r.h }

/// The place under the pointer `p`: the lower half of a pinned row is "after" it, the upper half "before"; the
/// header band of the section means "above the first row" (`first`). Outside the list or the section: nothing.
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
    line.style.fill = Some(Fills { normal: ACCENT, hover: None, pressed: None, disabled: None, selected: None });
    let mut lane = Node::new(key.child_text("lane"), Kind::Col);
    lane.size.w = fill(); lane.size.h = fill();
    lane.flex.justify = if after { Justify::End } else { Justify::Start };
    lane.children.push(line);
    let mut stack = Node::new(key, Kind::Stack);
    stack.size.w = fill(); stack.size.h = fixed(40.0);
    stack.children = vec![row, lane];
    stack
}
/// The key of the line's node (for the tests and the script).
#[cfg(test)]
pub fn line_key(row: u64) -> Key { project_key(row).child_text("drop").child_text("line") }

impl Ui {
    /// The pinned rows shown, in the order of the list.
    fn pinned_ids(&self) -> Vec<u64> { split_sections(&self.model.projects)[0].iter().map(|&i| self.model.projects[i].id).collect() }
    /// What the list draws now.
    pub(super) fn reorder_lane(&self) -> Lane { Lane { draggable: self.registry_writable(), line: self.reorder.held.as_ref().and_then(|h| h.slot) } }
    /// The tree began dragging `key`: true when it is a pinned row, which is now in the hand.
    pub(super) fn reorder_start(&mut self, key: Key) -> bool {
        if !self.registry_writable() { return false; }
        let Some(id) = self.pinned_ids().into_iter().find(|&id| project_key(id) == key) else { return false };
        self.reorder.held = Some(Held { id, slot: None });
        true
    }
    /// The pointer moved with a row in the hand; true when the line moved.
    pub(super) fn reorder_move(&mut self, point: Point) -> bool {
        if self.reorder.held.is_none() { return false; }
        let pinned = self.pinned_ids();
        let rows: Vec<(u64, RectPx)> = pinned.iter().filter_map(|&id| self.laid.get(project_key(id)).map(|i| (id, i.rect))).collect();
        let area = self.laid.get(PROJECT_SCROLL).map(|i| i.rect);
        let header = self.laid.get(header_key()).map(|i| i.rect);
        let slot = area.and_then(|a| slot_at(a, header, pinned.first().copied(), &rows, point));
        match self.reorder.held.as_mut() {
            Some(held) if held.slot != slot => { held.slot = slot; true }
            _ => false,
        }
    }
    /// The row in the hand is let go; true when there was one (the line goes).
    pub(super) fn reorder_end(&mut self, cx: &mut Cx) -> bool {
        let Some(held) = self.reorder.held.take() else { return false };
        let Some(slot) = held.slot else { return true };
        let Some((from, to)) = move_target(&self.pinned_ids(), &held.id, &slot.row, slot.after) else { return true };
        if from == to { return true; }
        let Some(dir) = self.model.projects.iter().find(|p| p.id == held.id).map(|p| p.dir.clone()) else { return true };
        self.registry_call("Could not reorder", cx, |sink| sink.move_pinned(&dir, to));
        true
    }
    /// Forget the row in the hand (a new model, the pointer left the window); true when there was one.
    pub(super) fn reorder_cancel(&mut self) -> bool { self.reorder.held.take().is_some() }
    /// Script: take the `from`-th pinned row (from 0) and drop it where the `to`-th stands.
    pub(super) fn script_drag_pinned(&mut self, from: usize, to: usize, cx: &mut Cx) -> (usize, u64) {
        let pinned = self.pinned_ids();
        let (Some(&a), Some(&b)) = (pinned.get(from), pinned.get(to)) else { return (0, 0) };
        let (Some(ra), Some(rb)) = (self.laid.get(project_key(a)).map(|i| i.rect), self.laid.get(project_key(b)).map(|i| i.rect)) else { return (0, 0) };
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
    use crate::ui::overview::{Gate, Sink};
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
        fn delete_session(&mut self, _: &str, _: bool) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
    }
    struct Rig { ui: Ui, cx: Cx, calls: Calls }
    /// Four pinned projects (ids 0..3) and the rest unpinned, each with a folder.
    fn rig(granted: bool) -> Rig {
        let mut model = Model::sample();
        for p in &mut model.projects { p.dir = PathBuf::from(format!("/p/{}", p.id)); p.status = Status::Idle; }
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let calls: Calls = Rc::default();
        if granted { let c = calls.clone(); ui.overview.gate = Gate::granted(Box::new(move || Ok(Box::new(Rec(c.clone()))))); }
        let mut cx = Cx::default();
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
    /// Press on the row `from` and move to `to` (two moves: the first starts the drag).
    fn hold(r: &mut Rig, from: Key, to: (f64, f64)) {
        use crate::ui::PointerStep::*;
        let start = on(r, from, 0.5);
        at(r, Move, start); at(r, Press, start); at(r, Move, to); at(r, Move, to);
    }
    fn release(r: &mut Rig, p: (f64, f64)) { at(r, crate::ui::PointerStep::Release, p); }
    fn moves(r: &Rig) -> Vec<String> { r.calls.borrow().clone() }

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
        let (k0, k2) = (project_key(0), project_key(2));
        let lower = on(&r, k2, 0.75);
        hold(&mut r, k0, lower);
        assert_eq!(r.ui.reorder.held.as_ref().map(|h| (h.id, h.slot)), Some((0, Some(Slot { row: 2, after: true }))));
        assert!(r.ui.laid.get(line_key(2)).is_some(), "the line is drawn");
        assert_eq!(r.ui.laid.get(line_key(2)).map(|i| i.rect.y), Some(rect(&r, k2).y + rect(&r, k2).h - r.ui.laid.get(line_key(2)).unwrap().rect.h), "below the row");
        let upper = on(&r, project_key(1), 0.25);
        at(&mut r, crate::ui::PointerStep::Move, upper);
        assert!(r.ui.laid.get(line_key(2)).is_none() && r.ui.laid.get(line_key(1)).is_some(), "the line follows the pointer");
        assert_eq!(r.ui.laid.get(line_key(1)).map(|i| i.rect.y), Some(rect(&r, project_key(1)).y), "above the row");
        at(&mut r, crate::ui::PointerStep::Move, lower);
        release(&mut r, lower);
        assert_eq!(moves(&r), ["move /p/0 2"]);
        assert!(r.ui.reorder.held.is_none() && r.ui.laid.get(line_key(2)).is_none(), "nothing is held after the drop");
        assert_eq!(r.ui.state.selected_project, before, "the drag did not click");
    }
    #[test]
    fn the_header_band_means_above_the_first_row_and_a_drop_on_its_own_place_asks_nothing() {
        let mut r = rig(true);
        let band = on(&r, header_key(), 0.5);
        hold(&mut r, project_key(2), band);
        assert_eq!(r.ui.reorder.held.as_ref().and_then(|h| h.slot), Some(Slot { row: 0, after: false }));
        release(&mut r, band);
        assert_eq!(moves(&r), ["move /p/2 0"]);
        let mut r = rig(true);
        let own = on(&r, project_key(1), 0.75);
        hold(&mut r, project_key(1), own);
        release(&mut r, own);
        assert!(moves(&r).is_empty(), "from == to: no call");
    }
    #[test]
    fn without_the_right_the_rows_are_not_dragged_and_there_is_no_line() {
        let mut r = rig(false);
        let lower = on(&r, project_key(2), 0.75);
        hold(&mut r, project_key(0), lower);
        assert!(r.ui.reorder.held.is_none());
        assert!(r.ui.laid.get(line_key(2)).is_none() && r.ui.laid.get(line_key(0)).is_none());
        release(&mut r, lower);
        assert!(moves(&r).is_empty());
        assert!(!r.ui.laid.get(project_key(0)).is_some_and(|i| i.behave.drag), "the row is not marked draggable");
    }
    #[test]
    fn a_drop_outside_the_pinned_section_does_nothing() {
        let mut r = rig(true);
        let recent = on(&r, project_key(10), 0.5);
        hold(&mut r, project_key(0), recent);
        assert_eq!(r.ui.reorder.held.as_ref().map(|h| h.slot), Some(None), "no line over another section");
        release(&mut r, recent);
        assert!(moves(&r).is_empty());
        assert!(r.ui.reorder.held.is_none());
    }
    #[test]
    fn a_new_model_and_the_pointer_leaving_end_the_drag() {
        let mut r = rig(true);
        let lower = on(&r, project_key(2), 0.75);
        hold(&mut r, project_key(0), lower);
        assert!(r.ui.reorder.held.is_some());
        let mut next = r.ui.model.clone();
        next.projects[5].time = "9h".into();
        assert!(r.ui.apply_model(next, &mut r.cx));
        assert!(r.ui.reorder.held.is_none() && r.ui.laid.get(line_key(2)).is_none(), "a rebuilt model drops the row in the hand");
        release(&mut r, lower);
        assert!(moves(&r).is_empty(), "the release after it asks nothing");
        let mut r = rig(true);
        hold(&mut r, project_key(0), lower);
        r.ui.event(InputEvent::PointerLeave, &mut r.cx);
        assert!(r.ui.reorder.held.is_none() && r.ui.laid.get(line_key(2)).is_none());
        release(&mut r, lower);
        assert!(moves(&r).is_empty());
    }
    #[test]
    fn a_plain_click_selects_as_before_and_a_failed_write_says_so() {
        let mut r = rig(true);
        let p = on(&r, project_key(3), 0.5);
        at(&mut r, crate::ui::PointerStep::Move, p); at(&mut r, crate::ui::PointerStep::Press, p); release(&mut r, p);
        assert_eq!(r.ui.state.selected_project, 3);
        assert!(r.ui.reorder.held.is_none() && moves(&r).is_empty());
        let mut r = rig(true);
        r.ui.overview.gate = Gate::granted(Box::new(|| Err("boom".to_string())));
        let lower = on(&r, project_key(2), 0.75);
        hold(&mut r, project_key(0), lower);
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
}
