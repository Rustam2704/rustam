//! Tooltips: the text a node carries (`Behave::tooltip`, a dimmed node's too) in a small plate by the pointer, as the
//! old hub's GTK tooltips. The texts are the nodes' own; this file only decides when and where one is shown.
//!
//! Who owns what:
//! - `Tip` (the field `Ui.tip`) is the only copy of "whose tooltip waits or is shown, at what point, until when";
//! - the wait is one exact moment (`Tip::due`) handed to the loop's single exact-time slot with the script's, the node's,
//!   the toasts' and the long touch's (`Ui::due`). It is asked for only when the pointer moves onto a node with a
//!   tooltip: a window nobody moves over asks for no time. A move on the same node starts the wait again: the tooltip
//!   comes when the pointer rests;
//! - on screen: `branch` is an overlay over everything (after the dialogs) anchored at the pointer's cursor box: below and
//!   to the right of the pointer, above it at the bottom edge, moved in at the side edges (the tree's overlay placement).
//!   Its showing and its going mark only its own rectangle;
//! - what hides it and drops the wait: the pointer onto another node or onto none with a tooltip, a press, the wheel, a
//!   key, a finger, the pointer leaving the window. After a press, the wheel or a key the node under the pointer stays
//!   quiet until the pointer leaves it (GTK does not bring the tooltip of a just-clicked button back);
//! - GTK's "browse mode": once a tooltip was shown, the next node's tooltip is shown at once — while the pointer goes from
//!   node to node, and for `BROWSE` after the last one went because the pointer left its node.
use std::time::{Duration, Instant};
use rustam_tree::{Anchor, Behave, Edges, Fills, Key, Kind, Laid, Leaf, Measure, Node, Overlay, Point, RectPx, Side, Stroke, TextSpec, logical_px};
use crate::wl::input::{InputEvent, TouchPhase};
use super::widgets::{fixed, text};

fn spec(value: &str) -> TextSpec { TextSpec { spans: super::hints::spans(value, rustam_style::Role::Text.color(), SIZE), ..TextSpec::default() } }

/// How long the pointer rests on a node before its tooltip shows (GTK's hover timeout).
pub const DELAY: Duration = Duration::from_millis(500);
/// How long after a tooltip went with the pointer the next one still shows at once.
pub const BROWSE: Duration = Duration::from_millis(500);
/// The box of the cursor under the pointer (logical px): the plate goes below it.
const CURSOR: f32 = 20.0;
/// How far a finger's pad reaches from its point (logical px): a tooltip shown by a finger stands clear of it.
const FINGER: f32 = 28.0;
const PAD_X: f32 = 8.0;
const PAD_Y: f32 = 5.0;

pub fn tip_key() -> Key { Key::from_text("tooltip") }

/// The widest a tooltip's line gets before it wraps, in characters: GTK's tooltip label (`gtktooltipwindow.c`,
/// `max-width-chars` 50).
const MAX_CHARS: i32 = 50;
/// The text the width of "a character" is taken from (Pango's approximate character width is an average of the like).
const CHAR_SAMPLE: &str = "abcdefghijklmnopqrstuvwxyz";
const SIZE: f32 = 12.0;

/// The measured plate (device px): its width, and the width its text wraps at (`None`: one line is narrow enough).
#[derive(Clone, Copy, Default)]
struct Fit { plate_w: i32, wrap_px: Option<i32> }
/// `finger`: shown by a finger held on the node (`Tip::held`): it stands above the finger, which covers what is below it.
struct Target { key: Key, text: String, point: Point, due: Option<Instant>, fit: Fit, finger: bool }

#[derive(Default)]
pub struct Tip {
    /// The node whose tooltip waits (`due` is its moment) or is shown (`due` is `None`), and the pointer's point.
    target: Option<Target>,
    /// A node the owner pressed, wheeled or typed over: its tooltip does not come back until the pointer leaves it.
    quiet: Option<Key>,
    /// Until when the next tooltip shows at once (the last one went with the pointer).
    browse_until: Option<Instant>,
}

impl Tip {
    /// The moment the waiting tooltip shows; `None` when none waits (nothing is asked of the loop).
    pub fn due(&self) -> Option<Instant> { self.target.as_ref().and_then(|t| t.due) }
    #[cfg(test)]
    pub fn shown(&self) -> Option<&str> { self.target.as_ref().filter(|t| t.due.is_none()).map(|t| t.text.as_str()) }
    fn is_shown(&self) -> bool { self.target.as_ref().is_some_and(|t| t.due.is_none()) }
    /// The pointer moved to `point`, over the tooltip `under` (the tree's `tooltip_at`). True when the screen changed.
    pub fn moved(&mut self, under: Option<(Key, String)>, point: Point, now: Instant) -> bool {
        let Some((key, text)) = under else {
            self.quiet = None;
            let shown = self.is_shown();
            if shown { self.browse_until = Some(now + BROWSE); }
            self.target = None;
            return shown;
        };
        if self.quiet == Some(key) { return false; }
        self.quiet = None;
        if let Some(t) = self.target.as_mut().filter(|t| t.key == key) {
            if t.due.is_some() {
                // Still waiting: the pointer has not rested yet.
                *t = Target { key, text, point, due: Some(now + DELAY), fit: Fit::default(), finger: false };
                return false;
            }
            // Shown: it stays where it is; a new text of the same node is drawn.
            let changed = t.text != text;
            t.text = text;
            return changed;
        }
        let was_shown = self.is_shown();
        let at_once = was_shown || self.browse_until.is_some_and(|until| now < until);
        self.browse_until = None;
        self.target = Some(Target { key, text, point, due: (!at_once).then_some(now + DELAY), fit: Fit::default(), finger: false });
        was_shown || at_once
    }
    /// A new layout under a still pointer at `point`, which now lies over the tooltip `under`. The tooltip of the node that
    /// is still under it stays as it is — a layout does not restart its wait — and a new text of it is drawn. Another node
    /// under the pointer (the wheel or the touchpad scrolled a list, a toast or a menu came) starts no tooltip: only the
    /// pointer's rest after a move does (lead's decision B2; a row's name popped up after a touchpad scroll, live w6). What
    /// waited or was shown goes. True when the screen changed.
    pub fn relaid(&mut self, under: Option<(Key, String)>, _point: Point, now: Instant) -> bool {
        if let (Some((key, text)), Some(t)) = (&under, self.target.as_mut()) && t.key == *key {
            if t.due.is_some() || t.text == *text { return false; }
            t.text.clone_from(text);
            return true;
        }
        let shown = self.is_shown();
        if shown { self.browse_until = Some(now + BROWSE); }
        self.target = None;
        shown
    }
    /// A finger held on the node (`Ui::touch_timer`, the hold of a node with neither text nor a menu): its tooltip shows at
    /// once above the finger at `point` and stays until the next input (no time of its own: the next touch, the pointer,
    /// a key or the wheel take it away, `tip_event`). True when the screen changed.
    pub fn held(&mut self, key: Key, text: String, point: Point) -> bool {
        self.quiet = None;
        self.browse_until = None;
        self.target = Some(Target { key, text, point, due: None, fit: Fit::default(), finger: true });
        true
    }
    /// The node whose tooltip waits or is shown.
    fn key(&self) -> Option<Key> { self.target.as_ref().map(|t| t.key) }
    /// A press, the wheel, a key, a finger or the pointer leaving: the tooltip goes, the wait is dropped, browsing ends;
    /// `quiet` is the node under the pointer that stays quiet (none when the pointer left). True when the screen changed.
    pub fn dismiss(&mut self, quiet: Option<Key>) -> bool {
        let shown = self.is_shown();
        self.quiet = quiet;
        self.target = None;
        self.browse_until = None;
        shown
    }
    /// The moment has come: the waiting tooltip shows, if its node is still laid out. True when the screen changed.
    pub fn expire(&mut self, now: Instant, laid: &Laid) -> bool {
        let Some(t) = self.target.as_mut() else { return false };
        let Some(due) = t.due else { return false };
        if due > now { return false; }
        if !laid.index.contains_key(&t.key) { self.target = None; return false; }
        t.due = None;
        true
    }
    /// A new layout: the shown tooltip's node is not on the screen any more (its row went, the page changed under a
    /// resting pointer), so the tooltip goes with it, as a GTK tooltip goes with its widget. True when it went.
    pub fn lost(&mut self, laid: &Laid) -> bool {
        if !self.target.as_ref().is_some_and(|t| t.due.is_none() && !laid.index.contains_key(&t.key)) { return false; }
        self.dismiss(None)
    }
    /// Measure the shown tooltip (device px), when the window is rebuilt: the plate is centred under the pointer, so its
    /// width is needed, and a text wider than `MAX_CHARS` characters wraps at that width (GTK's tooltip label).
    pub fn fit(&mut self, measure: &impl Measure, scale120: u32) {
        let Some(t) = self.target.as_mut().filter(|t| t.due.is_none()) else { return };
        let natural = measure.text(&spec(&t.text), None, scale120).w;
        let sample = measure.text(&spec(CHAR_SAMPLE), None, scale120).w;
        let max = (sample * MAX_CHARS + CHAR_SAMPLE.len() as i32 / 2) / CHAR_SAMPLE.len() as i32;
        let wrap_px = (max > 0 && natural > max).then_some(max);
        t.fit = Fit { plate_w: wrap_px.unwrap_or(natural) + 2 * logical_px(PAD_X, scale120), wrap_px };
    }
    /// The shown tooltip as a branch over the root; `None` when none is shown. It stands centred below the pointer's
    /// cursor box, above it when there is no room below, moved in at the side edges (GTK's tooltip: the middle of its
    /// top edge at the bottom of the cursor, flipped at the bottom edge, slid along the side ones).
    pub fn branch(&self, scale120: u32) -> Option<Node> {
        let t = self.target.as_ref().filter(|t| t.due.is_none())?;
        let mut n = Node::new(tip_key(), Kind::Row);
        n.style.radius = 6.0;
        n.style.padding = Edges { left: PAD_X, top: PAD_Y, right: PAD_X, bottom: PAD_Y };
        n.style.fill = Some(Fills { normal: rustam_style::Role::Tip.color(), hover: None, pressed: None, disabled: None, selected: None });
        n.style.stroke = Some(Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 });
        // The plate takes no pointer: a pointer that comes onto it still points at what lies below.
        n.behave = Behave { no_pointer: true, ..Behave::default() };
        // The label is the text that was measured (`spec`: its keys apart, `hints`), so the plate fits what is drawn.
        let mut label = Node::new(tip_key().child_text("text"), Kind::Leaf(Leaf::Text(spec(&t.text))));
        if let Some(px) = t.fit.wrap_px {
            if let Kind::Leaf(Leaf::Text(spec)) = &mut label.kind { spec.wrap = true; }
            label.size.w = fixed(px as f32 * 120.0 / scale120.max(1) as f32);
        }
        n.children.push(label);
        // A finger's: above the pad of the finger (it hides what is below its point), below it when there is no room above.
        let (cursor, prefer) = if t.finger {
            let pad = logical_px(FINGER, scale120);
            (RectPx { x: t.point.x - t.fit.plate_w / 2, y: t.point.y - pad, w: 0, h: 2 * pad }, Side::Above)
        } else {
            (RectPx { x: t.point.x - t.fit.plate_w / 2, y: t.point.y, w: 0, h: logical_px(CURSOR, scale120) }, Side::Below)
        };
        n.overlay = Some(Overlay { anchor: Anchor::Rect(cursor), min_width_of_anchor: false, prefer, modal: false });
        Some(n)
    }
}

impl super::Ui {
    /// Every input of the window passes here first (nothing is taken): the pointer's moves arm or move the tooltip, the
    /// rest hides it.
    pub(super) fn tip_event(&mut self, ev: &InputEvent, cx: &mut crate::app::Cx) {
        let changed = match ev {
            // A held button belongs to what it pressed (a divider, a row in the hand, the terminal): no tooltips meanwhile.
            InputEvent::PointerEnter { x, y } | InputEvent::PointerMove { x, y } if !self.route.grab && !self.route.tree_grab => { let p = self.point(*x, *y); return self.tip_moved(p, cx); }
            InputEvent::PointerEnter { .. } | InputEvent::PointerMove { .. } => false,
            InputEvent::PointerButton { x, y, pressed: true, .. } | InputEvent::Wheel { x, y, .. } => {
                let under = rustam_tree::tooltip_at(&self.laid, self.point(*x, *y)).map(|(key, _)| key);
                self.tip.dismiss(under)
            }
            InputEvent::Key { pressed: true, .. } => { let quiet = self.tip.key(); self.tip.dismiss(quiet) }
            // The pointer is nowhere the tree can light or a layout can show a tooltip at (`relaid_pointer`) until it moves
            // again; the tree hears of a leave after this, and a finger is no pointer.
            InputEvent::PointerLeave | InputEvent::Touch { phase: TouchPhase::Down | TouchPhase::Cancel, .. } => { self.state.tree.pointer_on_node(None); self.tip.dismiss(None) }
            // A finger's moves and its lift are not new input: the tooltip its hold showed stays after the lift (`Tip::held`).
            InputEvent::Touch { .. } => { self.state.tree.pointer_on_node(None); false }
            _ => false,
        };
        if changed { self.rebuild(cx); }
    }
    /// The pointer is at `p` (device pixels) over the window's own nodes.
    /// The plate takes no pointer (`Behave::no_pointer`): a pointer on it points at the node below, as anywhere else.
    pub(super) fn tip_moved(&mut self, p: Point, cx: &mut crate::app::Cx) {
        // The tree hears of the move after this; a layout this makes must already find the pointer here
        // (`relaid_pointer`), not at its last place.
        self.state.tree.pointer_on_node(Some(p));
        let under = rustam_tree::tooltip_at(&self.laid, p);
        if self.tip.moved(under, p, cx.now()) { self.rebuild(cx); }
    }
    /// After every layout, as the hover (`rustam_tree::hover_in`): the pointer's shape and the tooltip follow what the layout
    /// put under a pointer that did not move (a row the wheel brought, a menu or a toast that came up). The tooltip keeps
    /// its usual wait (`Tip::relaid`). Nothing while a held button has the pointer, as for its moves. True when the tooltip
    /// changed what is drawn (the window is laid out once more).
    pub(super) fn relaid_pointer(&mut self, cx: &mut crate::app::Cx) -> bool {
        if self.route.grab || self.route.tree_grab { return false; }
        let Some((p, out)) = rustam_tree::still_pointer(&self.laid, &self.state.tree) else { return false };
        self.set_cursor(out.cursor, cx);
        self.tip.relaid(out.tooltip, p, cx.now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use crate::app::{Content, Cx, Rect, Size};
    use crate::ui::model::{Model, ProjectRow, Status};
    use crate::ui::painter::app_rect;
    use crate::ui::{Ui, UiStats};
    use rustam_tree::{layout, Measure, ImageSpec, ScrollOffsets, SizePx, TextSpec};

    fn ui() -> (Ui, Cx) {
        let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/tmp/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
        let model = Model { projects: vec![project], ..Model::default() };
        let now = Instant::now();
        let mut ui = Ui::new_at(model, Arc::new(UiStats::default()), Arc::default(), Vec::new(), now);
        let mut cx = Cx::new(now);
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        (ui, cx)
    }
    /// A node of the window with a tooltip and the point (logical = device at scale 120) at its middle.
    fn tipped(ui: &Ui) -> (Key, String, f64, f64) {
        let item = ui.laid.items.iter().find(|i| i.behave.tooltip.is_some() && !i.culled && i.rect.w > 4 && i.rect.h > 4).expect("a node with a tooltip");
        let (x, y) = (item.rect.x + item.rect.w / 2, item.rect.y + item.rect.h / 2);
        let (key, text) = rustam_tree::tooltip_at(&ui.laid, Point { x, y }).expect("its tooltip");
        (key, text, f64::from(x), f64::from(y))
    }
    fn ms(n: u64) -> Duration { Duration::from_millis(n) }

    /// The shown tooltip's node goes from the screen with a rebuild (its row went, the page changed) while the pointer
    /// rests: the plate goes with that rebuild, not at the next move.
    #[test]
    fn a_shown_tooltip_goes_with_its_node_at_the_rebuild() {
        let (mut ui, mut cx) = ui();
        let (_, text, x, y) = tipped(&ui);
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        let due = ui.tip.due().unwrap();
        ui.timer(due, &mut cx);
        assert_eq!(ui.tip.shown(), Some(text.as_str()));
        ui.rebuild(&mut cx);
        assert!(ui.tip.shown().is_some() && ui.laid.get(tip_key()).is_some(), "its node is still there: it stays");
        // The node it belongs to is not in the next layout (as a row that went: no node has this key).
        let gone = Key::from_text("a-node-that-went");
        assert!(ui.laid.get(gone).is_none());
        if let Some(t) = ui.tip.target.as_mut() { t.key = gone; }
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        ui.rebuild(&mut cx);
        assert!(ui.tip.shown().is_none() && ui.laid.get(tip_key()).is_none(), "the plate went with its node");
        assert!(!cx.take_marks(Rect::new(0, 0, 1405, 942)).is_empty(), "and its place is drawn again");
    }
    #[test]
    fn it_shows_after_its_time_and_not_before_and_marks_only_its_plate() {
        let (mut ui, mut cx) = ui();
        assert_eq!(ui.started, cx.now(), "the window and its context share one clock");
        let (_, text, x, y) = tipped(&ui);
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        let due = ui.tip.due().expect("the move over the node starts the wait");
        assert_eq!(ui.due(), Some(due), "its moment goes to the loop's slot");
        ui.timer(due - ms(1), &mut cx);
        assert!(ui.tip.shown().is_none() && ui.laid.get(tip_key()).is_none(), "not before its time");
        assert_eq!(ui.due(), Some(due), "the wait is asked for again");
        ui.timer(due, &mut cx);
        assert_eq!(ui.tip.shown(), Some(text.as_str()));
        let plate = ui.laid.get(tip_key()).expect("the plate is laid out").rect;
        assert_eq!(cx.take_marks(Rect::new(0, 0, 1405, 942)), vec![app_rect(plate)], "only the plate is drawn again");
        assert!(plate.y >= y as i32 + 20 && ((plate.x + plate.w / 2 - x as i32).abs() <= 1 || plate.x == 0), "centred below the pointer (slid in at the left edge): {plate:?} {x}");
        assert!(ui.tip.due().is_none() && ui.due().is_none(), "nothing more is asked of the loop");
        // Going away marks only the plate too (a key: the pointer stays, so the node keeps its hover).
        ui.event(InputEvent::Key { raw: 38, keysym: 0x61, unshifted: 0x61, base: 0x61, keypad: false, text: Some("a".into()), mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert!(ui.laid.get(tip_key()).is_none());
        assert_eq!(cx.take_marks(Rect::new(0, 0, 1405, 942)), vec![app_rect(plate)]);
    }
    #[test]
    fn without_a_move_over_a_node_with_a_tooltip_no_time_is_asked() {
        let (mut ui, mut cx) = ui();
        assert!(ui.tip.due().is_none() && ui.due().is_none());
        // A point with no tooltip (the far bottom right of the work area, above the draft strip).
        let p = Point { x: 1400, y: 905 };
        assert!(rustam_tree::tooltip_at(&ui.laid, p).is_none());
        ui.event(InputEvent::PointerMove { x: 1400.0, y: 905.0 }, &mut cx);
        assert!(ui.tip.due().is_none() && ui.due().is_none());
    }
    #[test]
    fn every_other_input_hides_it_and_drops_the_wait() {
        let events = [
            InputEvent::PointerLeave,
            InputEvent::Wheel { x: 0.0, y: 0.0, horizontal_steps: 0.0, vertical_steps: 1.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 },
            InputEvent::PointerButton { x: 0.0, y: 0.0, button: 0x110, pressed: true },
            InputEvent::Key { raw: 38, keysym: 0x61, unshifted: 0x61, base: 0x61, keypad: false, text: Some("a".into()), mods: Default::default(), pressed: true, repeat: false },
        ];
        for ev in events {
            for shown in [false, true] {
                let (mut ui, mut cx) = ui();
                let (_, _, x, y) = tipped(&ui);
                ui.event(InputEvent::PointerMove { x, y }, &mut cx);
                if shown { let due = ui.tip.due().unwrap(); ui.timer(due, &mut cx); assert!(ui.tip.shown().is_some()); }
                let ev = match ev.clone() {
                    InputEvent::PointerButton { button, pressed, .. } => InputEvent::PointerButton { x, y, button, pressed },
                    InputEvent::Wheel { horizontal_steps, vertical_steps, horizontal_pixels, vertical_pixels, .. } => InputEvent::Wheel { x, y, horizontal_steps, vertical_steps, horizontal_pixels, vertical_pixels },
                    other => other,
                };
                ui.event(ev.clone(), &mut cx);
                assert!(ui.tip.shown().is_none() && ui.tip.due().is_none() && ui.laid.get(tip_key()).is_none(), "{ev:?} (shown: {shown})");
            }
        }
        // A move onto another node: the old one's tooltip goes, the wait starts for the new one.
        let (mut ui, mut cx) = ui();
        let (key, _, x, y) = tipped(&ui);
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        let due = ui.tip.due().unwrap();
        ui.timer(due, &mut cx);
        let other = ui.laid.items.iter().find(|i| i.behave.tooltip.is_some() && !i.culled && i.rect.w > 4 && i.key != key && rustam_tree::tooltip_at(&ui.laid, Point { x: i.rect.x + i.rect.w / 2, y: i.rect.y + i.rect.h / 2 }).is_some_and(|(k, _)| k != key)).map(|i| i.rect).expect("a second node with a tooltip");
        ui.event(InputEvent::PointerMove { x: f64::from(other.x + 1), y: f64::from(other.y + other.h / 2) }, &mut cx);
        assert!(ui.tip.shown().is_some_and(|t| !t.is_empty()), "browsing: the next one at once");
        assert_ne!(ui.laid.get(tip_key()).map(|i| i.rect), None);
    }
    /// The pointer rests and a layout moves what lies under it (here the window gets narrower, as the wheel, a toast or a
    /// menu move it): the tooltip and the pointer's shape follow that layout at once, as the hover does (`hover_in`),
    /// without a move. Before, the plate of the node that left stayed shown and the shape stayed until the next move. A
    /// layout under the same node does not restart the tooltip's wait.
    #[test]
    fn the_tooltip_and_the_shape_follow_a_layout_under_a_still_pointer() {
        let (mut ui, mut cx) = ui();
        // the rightmost node with a tooltip: a narrower window moves it from under the pointer
        let item = ui.laid.items.iter().filter(|i| i.behave.tooltip.is_some() && !i.culled && i.rect.w > 4 && i.rect.h > 4).max_by_key(|i| i.rect.x).expect("a node with a tooltip");
        let p = Point { x: item.rect.x + item.rect.w / 2, y: item.rect.y + item.rect.h / 2 };
        let (key, _) = rustam_tree::tooltip_at(&ui.laid, p).expect("its tooltip");
        ui.event(InputEvent::PointerMove { x: f64::from(p.x), y: f64::from(p.y) }, &mut cx);
        let due = ui.tip.due().expect("the wait started");
        // a layout over the same node keeps the wait where it was
        cx.set_now(due - ms(100));
        ui.rebuild(&mut cx);
        assert_eq!(ui.tip.due(), Some(due), "a layout does not restart the wait");
        ui.timer(due, &mut cx);
        assert!(ui.tip.shown().is_some());
        let _ = cx.take_cursor();
        ui.resize(Size { w: 1205, h: 942 }, 120, &mut cx);
        let under = rustam_tree::tooltip_at(&ui.laid, p);
        assert_ne!(under.as_ref().map(|u| u.0), Some(key), "the node left the pointer");
        let shape = rustam_tree::still_pointer(&ui.laid, &ui.state.tree).map(|(_, out)| out.cursor);
        assert!(shape.is_some());
        assert_eq!(cx.take_cursor(), shape, "the shape of what is under the pointer now");
        // the plate goes with the node that left; the one under the pointer now neither shows nor waits (B2: a layout
        // under a still pointer starts no tooltip, only a rest after a move does)
        assert!(ui.tip.shown().is_none() && ui.tip.due().is_none() && ui.laid.get(tip_key()).is_none(), "{under:?}");
    }
    /// w7-livefix B2 (live w6: a row's name popped up after a touchpad scroll under a pointer that did not move): the wheel
    /// brings another node under the still pointer; no wait starts, nothing shows. The next move over it starts the wait.
    #[test]
    fn a_scroll_under_a_still_pointer_starts_no_tooltip() {
        let mut tip = Tip::default();
        let now = Instant::now();
        let (a, b, p) = (Key::from_text("row a"), Key::from_text("row b"), Point { x: 5, y: 5 });
        assert!(!tip.moved(Some((a, "a".into())), p, now));
        assert!(!tip.dismiss(Some(a)) && tip.due().is_none(), "the wheel drops the wait");
        assert!(!tip.relaid(Some((b, "b".into())), p, now + ms(10)));
        assert_eq!(tip.due(), None, "the row the scroll brought under the pointer waits for nothing");
        assert!(!tip.moved(Some((b, "b".into())), Point { x: 6, y: 5 }, now + ms(20)));
        assert_eq!(tip.due(), Some(now + ms(20) + DELAY), "a move over it starts the wait");
    }
    #[test]
    fn the_plate_takes_no_pointer_what_lies_below_it_does() {
        let (mut ui, mut cx) = ui();
        let (key, _, x, y) = tipped(&ui);
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        let due = ui.tip.due().unwrap();
        ui.timer(due, &mut cx);
        let plate = ui.laid.get(tip_key()).expect("shown").rect;
        let inside = Point { x: plate.x + plate.w / 2, y: plate.y + plate.h / 2 };
        let hit = rustam_tree::hit(&ui.laid, inside);
        assert!(!hit.contains(&tip_key()), "the plate is looked through");
        // The pointer on the plate is on whatever is below it: the tooltip follows that, not the plate.
        let below = rustam_tree::tooltip_at(&ui.laid, inside).map(|(k, _)| k);
        ui.event(InputEvent::PointerMove { x: f64::from(inside.x), y: f64::from(inside.y) }, &mut cx);
        assert_eq!(ui.tip.shown().is_some(), below.is_some(), "the plate does not hold the pointer for {key:?}: below it is {below:?}");
    }
    #[test]
    fn after_a_press_the_node_stays_quiet_until_the_pointer_leaves_it() {
        let mut tip = Tip::default();
        let t0 = Instant::now();
        let k = Key::from_text("a");
        let p = Point { x: 1, y: 1 };
        tip.moved(Some((k, "A".into())), p, t0);
        assert!(!tip.dismiss(Some(k)) && tip.due().is_none(), "a waiting tooltip had nothing on screen");
        assert!(!tip.moved(Some((k, "A".into())), p, t0 + ms(10)) && tip.due().is_none(), "quiet on the pressed node");
        tip.moved(None, p, t0 + ms(20));
        tip.moved(Some((k, "A".into())), p, t0 + ms(30));
        assert_eq!(tip.due(), Some(t0 + ms(30) + DELAY), "back after the pointer left it");
        // A move on the same node starts the wait again.
        tip.moved(Some((k, "A".into())), Point { x: 2, y: 1 }, t0 + ms(40));
        assert_eq!(tip.due(), Some(t0 + ms(40) + DELAY));
    }
    #[test]
    fn a_long_tooltip_wraps_at_fifty_characters_and_stands_centred_below_the_pointer_flipped_and_slid_at_the_edges() {
        // Every character 7 px wide, a line 14 px high; a wrapped text is as many lines as its width needs.
        struct M;
        impl Measure for M {
            fn text(&self, spec: &TextSpec, max: Option<i32>, _: u32) -> SizePx {
                let w = spec.spans.iter().map(|s| s.text.chars().count() as i32 * 7).sum::<i32>();
                match max { Some(m) if spec.wrap && w > m => SizePx { w: m, h: 14 * ((w + m - 1) / m) }, _ => SizePx { w, h: 14 } }
            }
            fn image(&self, _: &ImageSpec, _: u32) -> SizePx { SizePx { w: 10, h: 10 } }
        }
        let window = SizePx { w: 1000, h: 600 };
        let place = |text: &str, at: Point| {
            let mut tip = Tip::default();
            let t0 = Instant::now();
            tip.moved(Some((Key::from_text("b"), text.into())), at, t0);
            tip.moved(Some((Key::from_text("b"), text.into())), at, t0);
            let mut root = Node::new(Key::from_text("root"), Kind::Stack);
            root.children.push(Node::new(Key::from_text("b"), Kind::Row));
            let laid = layout(&root, window, 120, &M, &ScrollOffsets::new());
            assert!(tip.expire(t0 + DELAY, &laid));
            tip.fit(&M, 120);
            root.children.extend(tip.branch(120));
            let laid = layout(&root, window, 120, &M, &ScrollOffsets::new());
            (laid.get(tip_key()).unwrap().rect, laid.get(tip_key().child_text("text")).unwrap().rect)
        };
        let long = "word ".repeat(30);
        // 150 characters: the line is 50 characters (350 px) wide and wraps into three.
        let (plate, text) = place(&long, Point { x: 500, y: 100 });
        assert_eq!((text.w, text.h), (350, 42), "{text:?}");
        assert_eq!((plate.w, plate.x + plate.w / 2, plate.y), (350 + 16, 500, 120), "centred under the pointer, below its cursor box");
        // A short one stays one line, as wide as it is.
        let (plate, text) = place("Rename…", Point { x: 500, y: 100 });
        assert_eq!((text.w, text.h, plate.x + plate.w / 2), (49, 14, 500));
        // At the right edge it is slid in; at the bottom edge it goes above the pointer.
        let (plate, _) = place(&long, Point { x: 990, y: 590 });
        assert_eq!((plate.right(), plate.bottom()), (1000, 590), "{plate:?}");
        let (plate, _) = place(&long, Point { x: 5, y: 100 });
        assert_eq!(plate.x, 0);
    }
    #[test]
    fn a_dimmed_button_shows_its_tooltip() {
        struct M;
        impl Measure for M {
            fn text(&self, _: &TextSpec, _: Option<i32>, _: u32) -> SizePx { SizePx { w: 30, h: 14 } }
            fn image(&self, _: &ImageSpec, _: u32) -> SizePx { SizePx { w: 10, h: 10 } }
        }
        let mut root = Node::new(Key::from_text("root"), Kind::Row);
        let button = crate::ui::view::dimmed(crate::ui::widgets::icon_button(Key::from_text("b"), "Why it is off"));
        root.children.push(button);
        let laid = layout(&root, SizePx { w: 200, h: 100 }, 120, &M, &ScrollOffsets::new());
        let item = laid.get(Key::from_text("b")).unwrap();
        assert!(item.behave.disabled);
        let p = Point { x: item.rect.x + 5, y: item.rect.y + 5 };
        let mut tip = Tip::default();
        let t0 = Instant::now();
        tip.moved(rustam_tree::tooltip_at(&laid, p), p, t0);
        assert!(tip.expire(t0 + DELAY, &laid));
        assert_eq!(tip.shown(), Some("Why it is off"));
        assert!(tip.branch(120).is_some());
    }
}
