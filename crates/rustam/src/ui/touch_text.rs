//! A finger held on text of the window (the reader, the Reports and Chat panels' text, a field): it selects the word under
//! it, a drag of the same finger widens the selection by words, a finger standing past the edge of the text's view scrolls
//! it a step a frame, and its lift opens the text's menu over the selection, made for a finger.
//!
//! The hold of a finger decides its target once, in one place (`Ui::touch_timer`): text first (here), then a node with a
//! menu, then a node with a tooltip. Text is a property of the node under the finger: a text leaf that may be selected
//! (`TextSpec::selectable`: the reader's paragraphs, the panels' texts) or edited (`TextSpec::caret`: every field), not a
//! list of places.
//!
//! The finger is the pointer's own route, marked as the finger's (`Ui::by_finger`): the hold is the left button's press at
//! its point, taking the word at once (`Press::Word`: every text's press reads it through `Ui::press_kind`, and counts no
//! click), the drag is the pointer's moves with the button held, the lift is its release (the selection goes to the
//! primary selection there) and then the right button at the point of the hold, which opens the text's own menu (the
//! reader's, the panels', a one-line field's); a field of lines, which has no menu of its own for the pointer, gets the
//! fields' (`Target::Field`). The menu stands over the selection as drawn (`menu::selection_key`). The owner of the
//! finger's text state is `TouchText`, a part of `touch::Touch`.
use std::time::Instant;

use rustam_tree::{Action, RectPx, ScrollAxis};

use super::Ui;
use super::reader::{EDGE_STEP, Press};
use crate::app::Cx;
use crate::wl::input::InputEvent;

const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;

/// What the window keeps of a finger held on text, from its hold to its lift.
#[derive(Default)]
pub(super) struct TouchText {
    /// The press being handled is the hold's: the text under it takes the word (`Ui::press_kind`).
    words: bool,
    /// Where the hold was (points of the window).
    down: (f64, f64),
    /// The innermost scroll the held text lies in that scrolls up and down: its view's top and bottom are the edges.
    view: Option<rustam_tree::Key>,
    /// The finger stands past the view's edge and the last step scrolled: its point and the moment of the next step.
    edge: Option<((f64, f64), Instant)>,
}
impl TouchText {
    /// The moment of the next step of the scroll past the edge (one moment of the fingers' own, `Touch::due`).
    pub(super) fn due(&self) -> Option<Instant> { self.edge.map(|(_, due)| due) }
}

impl Ui {
    /// How the press of the left button being handled takes text: the word at once for a finger's hold (`Press::Word`),
    /// else a click, with Shift as the keyboard last said it.
    pub(super) fn press_kind(&self) -> Press {
        if self.touch.text.words { Press::Word } else { self.fields.shift().into() }
    }
    /// The finger at `at` (points of the window) has been held for the long touch's time: `true` when text under it took
    /// the hold (the word there is selected and the finger now drags the selection), `false` to let the hold go on to the
    /// menu or the tooltip of the node there.
    pub(super) fn touch_text_hold(&mut self, at: (f64, f64), cx: &mut Cx) -> bool {
        let p = self.point(at.0, at.1);
        let hit = rustam_tree::hit(&self.laid, p);
        let text = hit.iter().any(|key| super::caret::laid_text(&self.root, &self.laid, *key).is_some_and(|(spec, _)| spec.selectable || spec.caret.is_some()));
        if !text { return false; }
        let view = hit.iter().copied().find(|key| self.laid.get(*key).and_then(|i| i.scroll_spec).is_some_and(|s| s.axis != ScrollAxis::Horizontal));
        self.touch.text = TouchText { words: true, down: at, view, edge: None };
        self.text_pointer(InputEvent::PointerMove { x: at.0, y: at.1 }, cx);
        self.text_pointer(InputEvent::PointerButton { x: at.0, y: at.1, button: LEFT, pressed: true }, cx);
        self.touch.text.words = false;
        // The press selects: it is no click of what lies under the text (a link, a heading), at the lift or ever.
        if self.state.tree.pressed.take().is_some() { self.rebuild(cx); }
        true
    }
    /// The finger that holds text moved to `at`: the selection runs on to the word there, as the pointer's drag does; past
    /// the top or the bottom of the text's view the view scrolls (`touch_text_edge`).
    pub(super) fn touch_text_move(&mut self, at: (f64, f64), now: Instant, cx: &mut Cx) {
        self.text_pointer(InputEvent::PointerMove { x: at.0, y: at.1 }, cx);
        self.text_edge_step(at, now, cx);
    }
    /// The moment of the next step past the edge came: the view scrolls on under the still finger. True when it was it.
    pub(super) fn touch_text_edge(&mut self, now: Instant, cx: &mut Cx) -> bool {
        let Some((at, due)) = self.touch.text.edge else { return false };
        if due > now { return false; }
        self.text_edge_step(at, now, cx);
        true
    }
    /// The finger that held text lifts at `at`: the pointer's release ends the drag (the selection goes to the primary
    /// selection), then the text's menu opens over the selection.
    pub(super) fn touch_text_lift(&mut self, at: (f64, f64), cx: &mut Cx) {
        self.touch.text.edge = None;
        self.text_pointer(InputEvent::PointerButton { x: at.0, y: at.1, button: LEFT, pressed: false }, cx);
        self.text_pointer(InputEvent::PointerLeave, cx);
        let down = self.touch.text.down;
        let over = self.drawn_selection(cx);
        let field = self.edited_text_at(down);
        let before = self.menu.as_ref().map(|menu| menu.anchor);
        // The text's own menu, as its right button opens it (the reader's, the panels', a one-line field's).
        for ev in [InputEvent::PointerMove { x: down.0, y: down.1 }, InputEvent::PointerButton { x: down.0, y: down.1, button: RIGHT, pressed: true },
            InputEvent::PointerButton { x: down.0, y: down.1, button: RIGHT, pressed: false }, InputEvent::PointerLeave] {
            self.text_pointer(ev, cx);
        }
        let opened = self.menu.as_ref().is_some_and(|menu| Some(menu.anchor) != before);
        // A field of lines (an answer of Questions, the draft, the composer, a summary) has no menu for the pointer: the
        // fields' menu, whose items are the keys of the field that has the keyboard (the hold gave it the keyboard).
        let opened = opened || field.is_some_and(|(selected, any)| { self.open_text_field_menu((selected, any), true, self.point(down.0, down.1), cx); true });
        if !opened { return; }
        let Some(menu) = self.menu.as_mut() else { return };
        // The finger's menu, wherever it was made (the right button's route or the fields' menu here).
        menu.finger = true;
        if let Some(over) = over { menu.around = Some((super::menu::selection_key(), over)); }
        self.rebuild(cx);
    }
    /// A finger that held text was cancelled: the drag ends where it was (its selection stays), no menu opens.
    pub(super) fn touch_text_cancel(&mut self, at: (f64, f64), cx: &mut Cx) {
        self.touch.text.edge = None;
        self.text_pointer(InputEvent::PointerButton { x: at.0, y: at.1, button: LEFT, pressed: false }, cx);
        self.text_pointer(InputEvent::PointerLeave, cx);
    }

    /// The pointer's events the finger on text makes, marked as the finger's (`Ui::by_finger`).
    fn text_pointer(&mut self, ev: InputEvent, cx: &mut Cx) { self.finger_pointer(ev, cx); }
    /// The finger at `at` with the drag of text: past the top or the bottom of the view of the held text, the view scrolls by
    /// as far as the finger is out (a step a frame while it stays there, as the reader's own drag does, `reader_drag`) and
    /// the selection runs on to the text the scroll brought under the finger. The reader's text scrolls by its own drag.
    fn text_edge_step(&mut self, at: (f64, f64), now: Instant, cx: &mut Cx) {
        self.touch.text.edge = None;
        if self.reader.dragging() { return; }
        let Some(view) = self.touch.text.view.and_then(|key| self.laid.get(key)).map(|i| i.rect.intersect(i.clip)) else { return };
        let p = self.point(at.0, at.1);
        let out = if p.y < view.y { p.y - view.y } else if p.y >= view.bottom() { p.y - view.bottom() + 1 } else { 0 };
        if out == 0 { return; }
        let down = self.touch.text.down;
        let wheel = self.state.tree.wheel(&self.laid, self.point(down.0, down.1), 0, out);
        let moved = wheel.actions.iter().any(|a| matches!(a, Action::Scrolled(..)));
        self.apply(wheel, cx);
        if !moved { return; }
        self.text_pointer(InputEvent::PointerMove { x: at.0, y: at.1 }, cx);
        self.touch.text.edge = Some((at, now + EDGE_STEP));
    }
    /// The editable text under the point `at` (points of the window), when there is one: whether it has a selection and
    /// whether it has any text, as drawn.
    fn edited_text_at(&self, at: (f64, f64)) -> Option<(bool, bool)> {
        rustam_tree::hit(&self.laid, self.point(at.0, at.1)).iter().find_map(|key| {
            let (spec, _) = super::caret::laid_text(&self.root, &self.laid, *key)?;
            let caret = spec.caret?;
            Some((caret.selection.is_some_and(|(a, b, _)| a < b), spec.spans.iter().any(|s| !s.text.is_empty())))
        })
    }
    /// The selection as drawn now, in the view of the held text (device pixels of the window): the boxes of the reader's
    /// selection and of every text leaf that draws one (`Caret::selection`), joined. `None` when none is on screen.
    fn drawn_selection(&self, cx: &Cx) -> Option<RectPx> {
        let view = self.touch.text.view.and_then(|key| self.laid.get(key)).map(|i| i.rect.intersect(i.clip));
        let scale = self.state.scale120;
        let leaves = self.laid.items.iter().filter(|i| !i.culled && i.kind_tag == rustam_tree::KindTag::Text).filter_map(|item| {
            let (spec, inner) = super::caret::laid_text(&self.root, &self.laid, item.key)?;
            spec.caret?.selection?;
            let lines = super::text::layout(spec, Some(inner.w.max(1)), scale, |s: &str, st: &crate::panel_render::text::TextStyle| cx.measure_text(s, st));
            let clip = item.clip;
            Some(lines.selection.iter().map(|r| RectPx { x: inner.x + r.x, y: inner.y + r.y, w: r.w, h: r.h }.intersect(clip)).collect::<Vec<_>>())
        }).flatten();
        leaves.chain(self.reader_selection_boxes())
            .map(|r| view.map_or(r, |v| r.intersect(v)))
            .filter(|r| r.w > 0 && r.h > 0)
            .reduce(|a, b| {
                let (x, y) = (a.x.min(b.x), a.y.min(b.y));
                RectPx { x, y, w: a.right().max(b.right()) - x, h: a.bottom().max(b.bottom()) - y }
            })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use rustam_tree::Key;
    use super::super::menu::{Act, FINGER_ROW, ROW, Target, item_key, selection_key};
    use super::super::model::Model;
    use super::super::touch::{LONG_PRESS, Sample};
    use super::super::view::{project_key, session_key};
    use super::super::{ScriptAction, UiStats, Ui, parse_script};
    use crate::app::{Board, Content, Cx, Size};
    use crate::wl::input::{InputEvent, TouchPhase};

    fn fresh() -> (Ui, Cx) {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        (ui, cx)
    }
    fn centre(ui: &Ui, key: Key) -> (f64, f64) { let r = ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect; (f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2)) }
    fn finger(ui: &mut Ui, cx: &mut Cx, phase: TouchPhase, (x, y): (f64, f64), ms: u64, t0: Instant) {
        ui.finger_event(Sample { id: 0, phase, x, y, time_ms: ms as u32 }, t0 + Duration::from_millis(ms), cx);
    }
    /// A finger held at `at` from `ms` until its hold came; it is not lifted.
    fn hold(ui: &mut Ui, cx: &mut Cx, at: (f64, f64), ms: u64, t0: Instant) {
        finger(ui, cx, TouchPhase::Down, at, ms, t0);
        ui.timer(t0 + Duration::from_millis(ms) + LONG_PRESS, cx);
    }
    fn tap(ui: &mut Ui, cx: &mut Cx, at: (f64, f64), ms: u64, t0: Instant) {
        finger(ui, cx, TouchPhase::Down, at, ms, t0);
        finger(ui, cx, TouchPhase::Up, at, ms + 80, t0);
    }
    fn item_h(ui: &Ui) -> i32 { ui.laid.get(item_key(0)).expect("the menu is laid out").rect.h }

    /// A menu a finger opens (a hold on a row) has items a fingertip high; the right button's menu of the same row keeps
    /// its own height. Before: 30 points for both.
    #[test]
    fn a_menu_a_finger_opens_has_rows_a_fingertip_high_and_the_pointers_keeps_its_own() {
        let (mut ui, mut cx) = fresh();
        let t0 = Instant::now();
        let at = centre(&ui, project_key(1));
        hold(&mut ui, &mut cx, at, 0, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, at, 700, t0);
        assert!(ui.menu.as_ref().is_some_and(|m| m.finger && m.target == Target::Project(1)), "the row's menu, made for a finger");
        assert_eq!(item_h(&ui), FINGER_ROW as i32);
        ui.run_script(ScriptAction::MenuClose, &mut cx);
        for ev in [InputEvent::PointerMove { x: at.0, y: at.1 }, InputEvent::PointerButton { x: at.0, y: at.1, button: 0x111, pressed: true }, InputEvent::PointerButton { x: at.0, y: at.1, button: 0x111, pressed: false }] {
            ui.event(ev, &mut cx);
        }
        assert!(ui.menu.as_ref().is_some_and(|m| !m.finger), "the right button's menu");
        assert_eq!(item_h(&ui), ROW as i32);
    }

    /// A finger ticks session rows without Ctrl, as on a phone: "Select" of a row's menu starts the mode; in it a finger's
    /// tap on a row ticks it or lets it go (the shown row stays), the hold on a ticked row opens the set's menu (one row
    /// too), on another row its own menu, and the set stays. A tap off the rows keeps the set; "Clear selection", the bar's
    /// "✕" and letting the last row go end the mode, and then a tap shows its row again. The pointer's plain click in the
    /// mode ticks as the finger's tap.
    #[test]
    fn a_finger_ticks_rows_in_the_mode_and_leaves_it_by_its_ways_only() {
        let (mut ui, mut cx) = fresh();
        let rows: Vec<u64> = ui.model.sessions.iter().filter(|s| s.project_id == ui.state.selected_project).map(|s| s.id).filter(|id| ui.laid.get(session_key(*id)).is_some()).take(3).collect();
        assert_eq!(rows.len(), 3, "three rows of the shown project are laid out");
        let (a, b, c) = (rows[0], rows[1], rows[2]);
        let (pa, pb, pc) = (centre(&ui, session_key(a)), centre(&ui, session_key(b)), centre(&ui, session_key(c)));
        let shown = ui.state.selected_session;
        let t0 = Instant::now();
        let select = |ui: &mut Ui, cx: &mut Cx| {
            let k = ui.menu.as_ref().and_then(|m| m.items.iter().position(|i| i.label == "Select")).expect("the row's menu has Select");
            ui.run_script(ScriptAction::MenuItem(k), cx);
        };
        hold(&mut ui, &mut cx, pa, 0, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, pa, 700, t0);
        select(&mut ui, &mut cx);
        assert_eq!(ui.state.marks.ids(), vec![a], "Select ticks the row");
        tap(&mut ui, &mut cx, pb, 1000, t0);
        assert_eq!(ui.state.marks.ids(), vec![a, b], "a finger's tap ticks another row while the set is there");
        assert_eq!(ui.state.selected_session, shown, "and shows nothing");
        tap(&mut ui, &mut cx, pb, 2000, t0);
        assert_eq!(ui.state.marks.ids(), vec![a], "a tap on a ticked row lets it go");
        // The hold on the one ticked row: the set's menu.
        hold(&mut ui, &mut cx, pa, 3000, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, pa, 3700, t0);
        assert_eq!(ui.menu.as_ref().map(|m| m.target), Some(Target::Marked), "a set of one has the set's menu");
        ui.run_script(ScriptAction::MenuClose, &mut cx);
        // The hold on a row outside the set: its own menu, with "Select"; the set stays.
        hold(&mut ui, &mut cx, pc, 4000, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, pc, 4700, t0);
        assert_eq!(ui.state.marks.ids(), vec![a], "the set stays");
        select(&mut ui, &mut cx);
        assert_eq!(ui.state.marks.ids(), vec![a, c]);
        // A tap off the rows (the bar's count) keeps the set.
        let off = centre(&ui, super::super::selbar::count_key());
        tap(&mut ui, &mut cx, off, 5000, t0);
        assert_eq!(ui.state.marks.ids(), vec![a, c], "a tap off the rows keeps the set");
        // The set's menu and its Clear selection.
        hold(&mut ui, &mut cx, pc, 6000, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, pc, 6700, t0);
        let menu = ui.menu.clone().expect("the set's menu");
        assert_eq!(menu.target, Target::Marked);
        let k = menu.items.iter().position(|i| i.act == Some(Act::ClearMarks)).expect("Clear selection");
        ui.run_script(ScriptAction::MenuItem(k), &mut cx);
        assert!(ui.state.marks.is_empty(), "Clear selection lets the set go");
        // The bar's "✕" under a finger ends the mode; a tap then shows its row.
        hold(&mut ui, &mut cx, pa, 7000, t0);
        finger(&mut ui, &mut cx, TouchPhase::Up, pa, 7700, t0);
        select(&mut ui, &mut cx);
        assert!(!ui.state.marks.is_empty());
        let exit = centre(&ui, super::super::selbar::Button::Exit.key());
        tap(&mut ui, &mut cx, exit, 8000, t0);
        assert!(ui.state.marks.is_empty(), "✕ ends the mode");
        tap(&mut ui, &mut cx, pb, 9000, t0);
        assert_eq!((ui.state.marks.ids(), ui.state.selected_session), (vec![], Some(b)), "a tap shows its row again");
        // The pointer: a plain click on a row in the mode ticks it, as the finger's tap.
        ui.run_script(ScriptAction::SelectProject(0), &mut cx);
        let script = parse_script("ctrl-click-session 0;ctrl-click-session 1").unwrap();
        for step in script { ui.run_script(step, &mut cx); }
        assert_eq!(ui.state.marks.len(), 2);
        let mut mine: Vec<u64> = ui.model.sessions.iter().filter(|s| s.project_id == ui.state.selected_project).map(|s| s.id).take(3).collect();
        let shown = ui.state.selected_session;
        let at = centre(&ui, session_key(mine[2]));
        mine.sort_unstable();
        for ev in [InputEvent::PointerMove { x: at.0, y: at.1 }, InputEvent::PointerButton { x: at.0, y: at.1, button: 0x110, pressed: true }, InputEvent::PointerButton { x: at.0, y: at.1, button: 0x110, pressed: false }] {
            ui.event(ev, &mut cx);
        }
        assert_eq!((ui.state.marks.ids(), ui.state.selected_session), (mine.clone(), shown), "the pointer's plain click ticks in the mode");
    }

    /// The window on the sample data with a real font (the text has widths to put a place in), or `None` without the fonts.
    fn with_fonts() -> Option<(Ui, Cx)> {
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return None; }
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        Some((ui, cx))
    }
    /// The logical point inside the character `col` of the dialog field 1's text (its middle height).
    fn inside(ui: &Ui, cx: &Cx, text: &str, col: usize) -> (f64, f64) {
        let key = super::super::dialog::field_n_key(1).child_text("text");
        let (spec, inner) = super::super::caret::laid_text(&ui.root, &ui.laid, key).map(|(s, r)| (s.clone(), r)).expect("the field's text");
        let st = super::super::text::style(&spec.spans[0], 1.0);
        let w = |s: &str| f64::from(cx.measure_text(s, &st).w);
        (f64::from(inner.x) + (w(&text[..col]) + w(&text[..col + 1])) / 2.0, f64::from(inner.y + inner.h / 2))
    }

    /// A finger held on a word of a field selects the word at once (one press by words, no click counted), the same finger
    /// dragged to another word widens the selection by words, and its lift gives the selection to the primary selection
    /// and opens the field's menu over the selection, made for a finger. Before: the hold opened the field's menu at the
    /// finger with nothing selected.
    #[test]
    fn a_finger_held_on_a_field_selects_the_word_drags_by_words_and_its_lift_opens_the_menu_over_it() {
        let Some((mut ui, mut cx)) = with_fonts() else { return };
        for step in parse_script("new-dialog;dialog-field 1 hello world again").unwrap() { ui.run_script(step, &mut cx); }
        ui.rebuild(&mut cx);
        let text = "hello world again";
        let t0 = cx.now();
        let world = inside(&ui, &cx, text, 8);
        hold(&mut ui, &mut cx, world, 0, t0);
        let name = |ui: &mut Ui| ui.dialog.as_mut().and_then(|d| d.field_editor_mut(1)).and_then(|e| e.selected_text());
        assert_eq!(name(&mut ui).as_deref(), Some("world"), "the word under the finger");
        assert!(ui.menu.is_none(), "no menu while the finger stays");
        let again = inside(&ui, &cx, text, 14);
        finger(&mut ui, &mut cx, TouchPhase::Move, again, 600, t0);
        assert_eq!(name(&mut ui).as_deref(), Some("world again"), "the drag goes on by words");
        cx.take_copies();
        finger(&mut ui, &mut cx, TouchPhase::Up, again, 700, t0);
        assert_eq!(cx.take_copies(), vec![(Board::Primary, "world again".to_string())], "the lift gives the primary selection");
        let menu = ui.menu.clone().expect("the field's menu");
        assert_eq!(menu.target, Target::Field);
        assert!(menu.finger, "made for a finger");
        assert_eq!(menu.items[1].act, Some(Act::FieldCopy), "Copy works: there is a selection");
        let (key, over) = menu.around.expect("it stands over the selection");
        let field = ui.laid.get(super::super::dialog::field_n_key(1).child_text("text")).unwrap().inner;
        assert!(key == selection_key() && over.y >= field.y - 2 && over.bottom() <= field.bottom() + 2 && over.x > field.x, "over the selection: {over:?} in {field:?}");
        // The run of clicks was left alone: a click after the hold is a first click (the caret), not a third.
        ui.run_script(ScriptAction::MenuClose, &mut cx);
        let later = cx.now() + Duration::from_millis(100);
        cx.set_now(later);
        for pressed in [true, false] { ui.event(InputEvent::PointerButton { x: world.0, y: world.1, button: 0x110, pressed }, &mut cx); }
        assert_eq!(name(&mut ui), None, "one click puts the caret");
    }
    /// A finger held on no text (a row, a blank place) is not text's: the hold goes on to the row's menu.
    #[test]
    fn a_hold_off_text_is_not_texts() {
        let (mut ui, mut cx) = fresh();
        let t0 = Instant::now();
        let at = centre(&ui, project_key(2));
        hold(&mut ui, &mut cx, at, 0, t0);
        assert!(ui.menu.as_ref().is_some_and(|m| m.target == Target::Project(2)));
    }
}
