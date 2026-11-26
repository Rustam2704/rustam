//! What both windows that show a terminal node — the hub's window (`Ui`) and the window of `rustam --attach ID`
//! (`Attached`) — do the same way, kept here once and used by both (neither window calls the other):
//! - the node's exact time follows the node after every call on it, and what it asked of its window meanwhile is taken
//!   (`after_call`); its time is served when it comes (`node_due`); the frame ticks are the set their owners hold
//!   (`ticks`);
//! - every menu opens the same way (`show_menu`), and an open menu takes the input the same way (`open_menu_input`);
//! - the overlays of the window (`Overlays`: the open menu and the toasts) take what the node asks of its window
//!   (`Overlays::asked`) and the clicks on their own keys (`Overlays::click`: the toast closes, a menu item is chosen or
//!   says why it is dimmed) and close the menu the tree dismisses (`Overlays::dismiss`);
//! - the pointer goes between the node and the tree by one set of rules (`PointerRoute::route`: a held button stays on
//!   its side, an open menu or popup takes the pointer, a finger belongs to where it went down), and what goes to the
//!   tree becomes its outcome the same way (`tree_pointer`);
//! - the window's points become the tree's device pixels (`device_point`), the wheel's steps the tree's pixels
//!   (`wheel_delta`);
//! - a new layout marks what moved (`mark_moved`); a script step says what it marked in one line the rig reads
//!   (`script_done`).
//!
//! The state stays with each window (its menu, its toasts, its tree, its pointer's route, its node's time): these take
//! it by reference (`Overlays` is a window's own fields lent for one call), or the window owns one of the type
//! (`PointerRoute`).
use std::time::{Duration, Instant};
use rustam_tree::{Button, Color, Key, Laid, Outcome, Point, SizePx, TreeState, diff_scrolled};
use crate::anim::Players;
use crate::app::{Cx, Dues};
use crate::term::{Ask, Pane};
use crate::wl::input::{InputEvent, TouchPhase};
use super::menu::{self, Act, Menu, Target};
use super::painter::app_rect;
use super::toast::{self, Toasts};
use super::ScriptAction;

/// The left button (evdev `BTN_LEFT`).
pub(super) const LEFT: u32 = 0x110;
/// The right button (evdev `BTN_RIGHT`).
pub(super) const RIGHT: u32 = 0x111;
/// The key Escape.
pub(super) const ESC: u32 = 0xff1b;

/// After a call on the node: the window's copy of its time is read from the node (`Pane::due`), not from what it asked
/// — a term it dropped (a released trough, a finger lifted before its long touch) leaves the window's slot. Returns what
/// the node asked of its window during the call (`term::Ask`), for the window to show.
pub(super) fn after_call(pane: &mut Pane, due: &mut Option<Instant>) -> Vec<Ask> {
    *due = pane.due();
    pane.take_asks()
}

/// The window's frame ticks (`Content::ticks`), read after every call: the films', the node's (a taken frame, its glide)
/// and the window's own (`own`: the hub's list glide). The earliest of the times these owners hold now replaces the frame
/// clock's request, so a tick an owner dropped is not taken.
pub(super) fn ticks(players: &Players, pane: Option<&Pane>, own: Option<Instant>) -> Dues {
    Dues::of([players.due(), pane.and_then(Pane::tick_due), own].into_iter().flatten())
}

/// The loop's slot woke the window at `now`: true when the node's time has come (it is taken off the slot; the node's
/// `timer` gives the next one through `after_call`).
pub(super) fn node_due(due: &mut Option<Instant>, now: Instant) -> bool {
    if !due.is_some_and(|at| at <= now) { return false; }
    *due = None;
    true
}

/// Every menu opens here (a menu already open is replaced): it does not dim the window (the modal branch dims by
/// default), and its items start from the top — the scroll of the menu before it goes with it.
pub(super) fn show_menu(slot: &mut Option<Menu>, tree: &mut TreeState, menu: Menu) {
    tree.set_overlay_dim(menu::menu_key(), Color { r: 0, g: 0, b: 0, a: 0 });
    tree.scroll.remove(&menu::scroll_key());
    *slot = Some(menu);
}

/// What an open menu did with an input (`open_menu_input`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct MenuInput {
    /// The input is the menu's: it goes no further (not to the terminal, not to the window's own keys).
    pub taken: bool,
    /// The menu closed or scrolled: the window lays its tree out again.
    pub changed: bool,
}

/// An open menu takes the keyboard whole (Esc closes it, the paging keys scroll its items) and the input method; a right
/// press outside it closes it and goes on (to open the next one). Anything else, and any input with no menu open, goes
/// on unchanged.
pub(super) fn open_menu_input(slot: &mut Option<Menu>, tree: &mut TreeState, laid: &Laid, ev: &InputEvent, scale120: u32) -> MenuInput {
    if slot.is_none() { return MenuInput::default(); }
    match ev {
        InputEvent::Key { keysym, pressed, .. } => {
            let changed = if *pressed && *keysym == ESC { slot.take().is_some() } else { *pressed && menu::scroll_by_key(tree, laid, *keysym, scale120) };
            MenuInput { taken: true, changed }
        }
        InputEvent::Pasted { .. } | InputEvent::Preedit { .. } | InputEvent::Commit(_) => MenuInput { taken: true, changed: false },
        InputEvent::PointerButton { x, y, button: RIGHT, pressed: true } if rustam_tree::hit(laid, device_point(*x, *y, scale120)).is_empty() => {
            MenuInput { taken: false, changed: slot.take().is_some() }
        }
        _ => MenuInput::default(),
    }
}

/// The overlays of a window that shows a terminal node, lent from the window's own fields for one call: its open menu,
/// its toasts, its tree's state (the menu's scroll and dimming) and its pointer's route.
pub(super) struct Overlays<'a> {
    pub menu: &'a mut Option<Menu>,
    pub toasts: &'a mut Toasts,
    pub tree: &'a mut TreeState,
    pub route: &'a mut PointerRoute,
}

/// What a click on a key of the overlays did (`Overlays::click`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Picked {
    /// The toast closed, or a dimmed item said why it is dimmed (`true`: the window lays its tree out again).
    Changed(bool),
    /// An item of the menu was chosen: the menu has closed; the window runs the act on the target.
    Chosen(Act, Target),
}

impl Overlays<'_> {
    /// What the node asked of its window during a call on it: a message becomes a toast; its context menu opens at the
    /// point (a menu already open is replaced) — the press that asked for it was the node's, its release is the menu's
    /// (the open menu takes the pointer), so the node holds no button any more. True when the window lays its tree out
    /// again.
    pub(super) fn asked(&mut self, ask: Ask, now: Instant) -> bool {
        match ask {
            Ask::Toast(text) => self.toasts.push_with(text, false, None, now),
            Ask::Menu { at, items } => {
                show_menu(self.menu, self.tree, menu::term_menu(at, items));
                self.route.grab = false;
                true
            }
            // A pasted picture is the window's to save (`Ui::pane_asked`, `Attached::pane_asked`): no overlay shows it.
            Ask::Picture { .. } => false,
        }
    }
    /// A click on `key` when it is a key of the overlays (`None` otherwise): on the toast it closes it at once (painted
    /// after the menu, the toast takes the pointer over an open menu too); on an item of the open menu, the item is
    /// chosen and the menu closes; a dimmed item does nothing, and when it knows why it says so in a toast (the menu
    /// stays).
    pub(super) fn click(&mut self, key: Key, now: Instant) -> Option<Picked> {
        if key == toast::toast_key() { return Some(Picked::Changed(self.toasts.dismiss(now))); }
        let menu = self.menu.as_ref()?;
        let item = menu.items.get(menu::item_index(key, menu.items.len())?)?;
        let Some(act) = item.act else {
            let Some(why) = item.why else { return Some(Picked::Changed(false)) };
            self.toasts.push_with(why, false, None, now);
            return Some(Picked::Changed(true));
        };
        let target = menu.target;
        *self.menu = None;
        Some(Picked::Chosen(act, target))
    }
    /// The tree dismissed the overlay `id` (a click outside a modal branch): when it is the menu, the menu closes. True
    /// when a menu was open.
    pub(super) fn dismiss(&mut self, id: Key) -> bool { id == menu::menu_key() && self.menu.take().is_some() }
}

/// The pointer's way between the terminal node and the window's tree: the state is each window's own (one of this
/// type in `Ui`, one in `Attached`), the rules are here.
#[derive(Debug, Default)]
pub(super) struct PointerRoute {
    /// A button pressed inside the terminal is still down: moves and the release belong to the node.
    pub grab: bool,
    /// A button pressed outside the terminal (or while a menu or a popup was open) is still down: its moves and its
    /// release belong to the tree.
    pub tree_grab: bool,
    /// The pointer was last given to the node: a move that goes to the tree tells the node it left.
    pub over_term: bool,
    /// Fingers that went down inside the terminal and have not lifted yet.
    pub touch_term: Vec<i32>,
}

/// Where `PointerRoute::route` sent an event of the pointer, a finger or a drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Routed {
    /// The event is the node's.
    pub node: bool,
    /// The pointer came onto the node from the tree: the tree forgets its hover.
    pub entered: bool,
    /// The pointer went from the node to the tree (or under a menu or a popup): the node is told it left, as when the
    /// pointer leaves the window, so what it shows under the pointer (the slider's highlight) goes.
    pub left: bool,
    /// A press or a finger's touch-down said where the keyboard goes now (`true`: the terminal).
    pub focus: Option<bool>,
}

impl PointerRoute {
    /// Where an event goes: `inside` — its point is on the terminal (the hub's window: the terminal's rectangle; the
    /// window of `--attach`: everywhere); `modal` — a menu or a popup is open, which takes the pointer. A button pressed
    /// on one side keeps its moves and its release there; a finger is the node's from its touch-down inside the terminal
    /// until it lifts, wherever it moves. `None` for the events that are not the pointer's, a finger's or a drop.
    pub(super) fn route(&mut self, ev: &InputEvent, inside: bool, modal: bool) -> Option<Routed> {
        let mut focus = None;
        let node = match ev {
            InputEvent::Dropped { .. } | InputEvent::Wheel { .. } => !modal && inside,
            InputEvent::PointerEnter { .. } | InputEvent::PointerMove { .. } => !modal && (self.grab || (!self.tree_grab && inside)),
            InputEvent::PointerButton { pressed, .. } if modal => { self.tree_grab = *pressed; false }
            InputEvent::PointerButton { pressed: true, .. } => { focus = Some(inside); self.grab = inside; self.tree_grab = !inside; inside }
            InputEvent::PointerButton { pressed: false, .. } => {
                let (held, tree) = (std::mem::take(&mut self.grab), std::mem::take(&mut self.tree_grab));
                held || (inside && !tree)
            }
            InputEvent::PointerLeave => std::mem::take(&mut self.over_term),
            InputEvent::Touch { id, phase, .. } => match phase {
                TouchPhase::Down => {
                    let inside = !modal && inside;
                    if inside { if !self.touch_term.contains(id) { self.touch_term.push(*id); } focus = Some(true); }
                    inside
                }
                TouchPhase::Move => self.touch_term.contains(id),
                TouchPhase::Up | TouchPhase::Cancel => {
                    let owned = self.touch_term.contains(id);
                    self.touch_term.retain(|t| t != id);
                    owned
                }
            },
            _ => return None,
        };
        let pointer = matches!(ev, InputEvent::PointerEnter { .. } | InputEvent::PointerMove { .. });
        let entered = node && pointer && !std::mem::replace(&mut self.over_term, true);
        let left = !node && pointer && std::mem::take(&mut self.over_term);
        Some(Routed { node, entered, left, focus })
    }
    /// The pointer left the window (a compositor that breaks the grab sends the leave without the release): a held button
    /// is no longer either side's.
    pub(super) fn let_go(&mut self) { self.grab = false; self.tree_grab = false; }
    /// The node went: it holds no button, no finger and not the pointer.
    pub(super) fn node_gone(&mut self) { self.touch_term.clear(); self.grab = false; self.over_term = false; }
}

/// The point of an event of the pointer, a finger or a drop (logical, in the window).
pub(super) fn point_of(ev: &InputEvent) -> Option<(f64, f64)> {
    match *ev {
        InputEvent::PointerEnter { x, y } | InputEvent::PointerMove { x, y } | InputEvent::PointerButton { x, y, .. } | InputEvent::Wheel { x, y, .. }
        | InputEvent::Touch { x, y, .. } | InputEvent::Dropped { x, y, .. } => Some((x, y)),
        _ => None,
    }
}

/// The tree's outcome of an event of the pointer that is not the node's, at the event's point: a move, the leave (the
/// tree forgets its hover and capture), the left and the right button (`since`: the time since the window started, for
/// the double click), the wheel (`floor`: the scroll whose wheel step goes at least so many device px). `None` for any other
/// event; an outcome here names the pointer's shape.
pub(super) fn tree_pointer(tree: &mut TreeState, laid: &Laid, ev: &InputEvent, scale120: u32, since: Duration, floor: (Key, i32)) -> Option<Outcome> {
    Some(match *ev {
        InputEvent::PointerEnter { x, y } | InputEvent::PointerMove { x, y } => tree.pointer_move(laid, device_point(x, y, scale120)),
        InputEvent::PointerLeave => tree.pointer_leave(laid),
        InputEvent::PointerButton { x, y, button, pressed } if button == LEFT || button == RIGHT => {
            tree.button(laid, pressed, device_point(x, y, scale120), if button == LEFT { Button::Primary } else { Button::Secondary }, since)
        }
        InputEvent::Wheel { x, y, horizontal_steps, vertical_steps, horizontal_pixels, vertical_pixels } => {
            let least = |key: Key| if key == floor.0 { floor.1 } else { 0 };
            tree.wheel_with(laid, device_point(x, y, scale120), |key, viewport| wheel_delta((horizontal_steps, vertical_steps), (horizontal_pixels, vertical_pixels), viewport, scale120, least(key)))
        }
        _ => return None,
    })
}

/// The tree's scroll bars taken to the pass's time (`rustam_tree::bars_frame`): a moved offset shows its bar, a fade out
/// whose time came starts, and what changed of them is marked. After every layout, frame tick and timer of the window.
pub(super) fn bars_frame(tree: &mut TreeState, laid: &mut Laid, scale120: u32, cx: &mut Cx) {
    for r in rustam_tree::bars_frame(tree, laid, scale120, cx.now()) { cx.mark(app_rect(r)); }
}

/// A pointer event's part for the scroll bars (`TreeState::bars_pointer`): `true` when a bar's "over" changed, so the
/// width of what takes the pointer did and the window lays the tree out again.
pub(super) fn bars_pointer(tree: &mut TreeState, laid: &Laid, ev: &InputEvent, scale120: u32, now: Instant) -> bool {
    let point = match *ev {
        InputEvent::PointerEnter { x, y } | InputEvent::PointerMove { x, y } | InputEvent::PointerButton { x, y, .. } => {
            Some(device_point(x, y, scale120))
        }
        InputEvent::PointerLeave => None,
        _ => return false,
    };
    tree.bars_pointer(laid, point, scale120, now)
}

/// A point of the window (logical) in the tree's device pixels.
pub(super) fn device_point(x: f64, y: f64, scale120: u32) -> Point {
    let s = f64::from(scale120) / 120.0;
    Point { x: (x * s).floor() as i32, y: (y * s).floor() as i32 }
}

/// GTK's factor of a touchpad's move (`MAGIC_SCROLL_FACTOR` of gtkscrolledwindow.c, GTK 4.24): a scrolled window moves 2.5
/// of the surface pixels the touchpad gives (`GDK_SCROLL_UNIT_SURFACE`), and its glide starts at 2.5 times their speed.
pub(super) const TOUCHPAD_FACTOR: f64 = 2.5;
/// How far one wheel step moves a scroll whose viewport is `page` device px high (or wide): GTK's step of a wheel detent,
/// `pow(page_size, 2/3)` of the logical page (`get_wheel_detent_scroll_step`, gtkscrolledwindow.c), in device px, and never
/// less than `floor` device px.
pub(super) fn wheel_step(page: i32, scale120: u32, floor: i32) -> f64 {
    let s = f64::from(scale120.max(1)) / 120.0;
    ((f64::from(page.max(0)) / s).powf(2.0 / 3.0) * s).max(f64::from(floor))
}
/// The wheel's move in the tree's device pixels in a scroll with `viewport` (device px): a touchpad's own pixels (logical,
/// the compositor's surface units) times GTK's factor; a wheel's steps (the window gives no pixels for them) times the step of
/// that scroll (`wheel_step`, at least `floor`).
pub(super) fn wheel_delta((horizontal_steps, vertical_steps): (f64, f64), (horizontal_pixels, vertical_pixels): (f64, f64), viewport: SizePx, scale120: u32, floor: i32) -> (i32, i32) {
    let s = f64::from(scale120) / 120.0;
    let axis = |steps: f64, pixels: f64, page: i32| (if pixels != 0.0 { pixels * TOUCHPAD_FACTOR * s } else { steps * wheel_step(page, scale120, floor) }).round() as i32;
    (axis(horizontal_steps, horizontal_pixels, viewport.w), axis(vertical_steps, vertical_pixels, viewport.h))
}

/// The new layout `next` against the one on screen `old`: what moved is marked to be drawn again. Returns the number of
/// marks and their area (device pixels). A scroll that only moved its content shifts the pixels already drawn
/// (`Cx::shift`), and only what the shift does not make right is marked (`rustam_tree::diff_scrolled`).
pub(super) fn mark_moved(old: &Laid, next: &Laid, cx: &mut Cx) -> (usize, u64) {
    let (dirty, shift) = diff_scrolled(old, next);
    if let Some(shift) = shift { cx.shift(app_rect(shift.region), shift.dy); }
    let area = dirty.iter().map(|r| (r.w.max(0) as u64) * (r.h.max(0) as u64)).sum();
    for &r in &dirty { cx.mark(app_rect(r)); }
    (dirty.len(), area)
}

/// What `step` marked on the screen: the rectangles and their area every mark of it put into the pass, whoever made it
/// (a rebuild of the tree, the terminal node's repaint of its rows, its scrollbar). Read from the pass (`Cx::marked`).
pub(super) fn step_marks(cx: &mut Cx, step: impl FnOnce(&mut Cx)) -> (u64, u64) {
    let before = cx.marked();
    step(cx);
    let after = cx.marked();
    (after.0 - before.0, after.1 - before.1)
}

/// The line a script step leaves on stderr: what it marked (the rig reads `marks=0 area=0` as a step that changed nothing).
pub(super) fn script_done(action: &ScriptAction, (count, area): (impl std::fmt::Display, u64)) {
    eprintln!("script {action:?}: marks={count} area={area}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::MenuAct;

    fn key(keysym: u32) -> InputEvent {
        InputEvent::Key { raw: 1, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }
    }

    #[test]
    fn with_no_menu_open_every_input_goes_on() {
        let (mut slot, mut tree) = (None, TreeState::default());
        for ev in [key(ESC), InputEvent::Commit("a".into()), InputEvent::PointerButton { x: 1.0, y: 1.0, button: RIGHT, pressed: true }] {
            assert_eq!(open_menu_input(&mut slot, &mut tree, &Laid::default(), &ev, 120), MenuInput::default());
        }
    }
    #[test]
    fn an_open_menu_takes_the_keys_esc_closes_it_and_a_right_press_outside_closes_it_and_goes_on() {
        let mut tree = TreeState::default();
        let mut slot = None;
        show_menu(&mut slot, &mut tree, menu::term_menu((10, 10), vec![("Copy", MenuAct::Copy, true)]));
        // a key other than Esc is the menu's and changes nothing; the input method's text is swallowed
        assert_eq!(open_menu_input(&mut slot, &mut tree, &Laid::default(), &key(0x61), 120), MenuInput { taken: true, changed: false });
        assert_eq!(open_menu_input(&mut slot, &mut tree, &Laid::default(), &InputEvent::Commit("a".into()), 120), MenuInput { taken: true, changed: false });
        assert!(slot.is_some());
        assert_eq!(open_menu_input(&mut slot, &mut tree, &Laid::default(), &key(ESC), 120), MenuInput { taken: true, changed: true });
        assert!(slot.is_none(), "Esc closes it");
        show_menu(&mut slot, &mut tree, menu::term_menu((10, 10), vec![("Copy", MenuAct::Copy, true)]));
        // nothing is laid out: the press is outside the menu
        let ev = InputEvent::PointerButton { x: 5.0, y: 5.0, button: RIGHT, pressed: true };
        assert_eq!(open_menu_input(&mut slot, &mut tree, &Laid::default(), &ev, 120), MenuInput { taken: false, changed: true });
        assert!(slot.is_none(), "a right press outside closes it and goes on");
    }
    #[test]
    fn the_nodes_time_is_served_once_when_it_comes() {
        let t0 = Instant::now();
        let mut due = Some(t0 + std::time::Duration::from_secs(1));
        assert!(!node_due(&mut due, t0) && due.is_some(), "not yet");
        assert!(node_due(&mut due, t0 + std::time::Duration::from_secs(1)) && due.is_none());
        assert!(!node_due(&mut due, t0 + std::time::Duration::from_secs(2)), "taken off the slot");
    }
    fn button(x: f64, pressed: bool) -> InputEvent { InputEvent::PointerButton { x, y: 1.0, button: LEFT, pressed } }
    fn moved(x: f64) -> InputEvent { InputEvent::PointerMove { x, y: 1.0 } }
    /// The one set of rules both windows route the pointer by: a held button keeps its side, an open menu takes the
    /// pointer, the node is told when the pointer leaves it for the tree, a finger is the node's from where it went down.
    #[test]
    fn a_held_button_keeps_its_side_and_the_node_hears_the_pointer_come_and_go() {
        let mut r = PointerRoute::default();
        let node = |r: &mut PointerRoute, ev: &InputEvent, inside: bool, modal: bool| r.route(ev, inside, modal).expect("the pointer's").node;
        // onto the node: it is the node's, and the tree forgets its hover
        assert_eq!(r.route(&moved(1.0), true, false), Some(Routed { node: true, entered: true, left: false, focus: None }));
        // a press inside: the keyboard goes to the terminal, the moves outside stay the node's until the release
        assert_eq!(r.route(&button(1.0, true), true, false).and_then(|r| r.focus), Some(true));
        assert!(node(&mut r, &moved(9.0), false, false) && node(&mut r, &button(9.0, false), false, false));
        // out of the node with no button: the tree's, and the node is told it left (once)
        assert_eq!(r.route(&moved(9.0), false, false), Some(Routed { node: false, entered: false, left: true, focus: None }));
        assert!(!r.route(&moved(9.0), false, false).unwrap().left);
        // a press outside: the moves into the terminal stay the tree's until the release
        assert_eq!(r.route(&button(9.0, true), false, false).and_then(|r| r.focus), Some(false));
        assert!(!node(&mut r, &moved(1.0), true, false) && !node(&mut r, &button(1.0, false), true, false));
        // an open menu takes the pointer over the terminal; a button pressed over it is the tree's after it closes
        assert!(!node(&mut r, &moved(1.0), true, true) && !node(&mut r, &button(1.0, true), true, true));
        assert!(!node(&mut r, &moved(1.0), true, false), "the button pressed over the menu is still down");
        // the leave without the release lets it go
        r.let_go();
        assert!(node(&mut r, &moved(1.0), true, false));
        assert!(r.route(&InputEvent::PointerLeave, false, false).unwrap().node, "the node was under the pointer: it hears the leave");
        assert!(!r.route(&InputEvent::PointerLeave, false, false).unwrap().node);
        // a finger that went down under an open menu is not the node's; one that went down inside is, wherever it moves
        let touch = |id, phase| InputEvent::Touch { id, phase, x: 1.0, y: 1.0, time_ms: 0 };
        assert!(!node(&mut r, &touch(1, TouchPhase::Down), true, true) && !node(&mut r, &touch(1, TouchPhase::Move), true, false));
        assert_eq!(r.route(&touch(2, TouchPhase::Down), true, false).and_then(|r| r.focus), Some(true));
        assert!(node(&mut r, &touch(2, TouchPhase::Move), false, false) && node(&mut r, &touch(2, TouchPhase::Up), false, false));
        assert!(r.touch_term.is_empty());
        // the keyboard is not the route's
        assert_eq!(r.route(&key(0x61), true, false), None);
    }
    /// The clicks on the overlays' keys, the same in both windows: the toast closes; a dimmed item that knows why says so
    /// and the menu stays; a chosen item closes the menu and gives its act; the node's menu takes the node's button.
    #[test]
    fn a_click_on_the_overlays_closes_the_toast_chooses_an_item_or_says_why_it_is_dimmed() {
        let (mut menu, mut toasts, mut tree, mut route) = (None, Toasts::default(), TreeState::default(), PointerRoute { grab: true, ..PointerRoute::default() });
        let t0 = Instant::now();
        let mut o = Overlays { menu: &mut menu, toasts: &mut toasts, tree: &mut tree, route: &mut route };
        assert_eq!(o.click(menu::item_key(0), t0), None, "no menu, no item");
        assert!(o.asked(Ask::Menu { at: (5, 5), items: vec![("Copy", MenuAct::Copy, false), ("Paste", MenuAct::Paste, true)] }, t0));
        assert!(!o.route.grab, "the press that asked for the menu is no longer the node's");
        assert_eq!(o.click(menu::item_key(0), t0), Some(Picked::Changed(false)), "a dimmed item without a reason does nothing");
        assert_eq!(o.click(Key::from_text("elsewhere"), t0), None);
        assert_eq!(o.click(menu::item_key(1), t0), Some(Picked::Chosen(Act::Term(MenuAct::Paste), Target::Terminal)));
        assert!(o.menu.is_none() && !o.dismiss(menu::menu_key()), "the chosen item closed the menu");
        *o.menu = Some(Menu { anchor: Point { x: 0, y: 0 }, around: None, target: Target::Project(1), items: vec![menu::Item { label: "Delete…", act: None, danger: true, why: Some("Not now"), shown: None }], actions: false, sends: false, width: 220.0 });
        assert_eq!(o.click(menu::item_key(0), t0), Some(Picked::Changed(true)));
        assert!(o.menu.is_some() && o.toasts.current() == Some(("Not now", false)), "the reason is a toast and the menu stays");
        assert_eq!(o.click(toast::toast_key(), t0), Some(Picked::Changed(true)));
        assert!(!o.toasts.is_shown());
        assert!(o.dismiss(menu::menu_key()) && o.menu.is_none());
    }
    #[test]
    fn points_and_wheel_steps_in_the_trees_pixels() {
        assert_eq!(device_point(10.5, 3.9, 180), Point { x: 15, y: 5 });
        let page = SizePx { w: 1000, h: 729 };
        // GTK's step of a detent: 729^(2/3) = 80.99… logical px; at the scale 1.5 the logical page is 486, 486^(2/3) = 61.8, 92.7 device px
        assert_eq!(wheel_delta((0.0, 1.5), (0.0, 0.0), page, 120, 0), (0, 121));
        assert_eq!(wheel_delta((0.0, -1.0), (0.0, 0.0), page, 180, 0), (0, -93));
        assert_eq!(wheel_delta((0.0, 1.0), (0.0, 0.0), page, 120, 200), (0, 200), "never less than the floor");
        assert_eq!(wheel_delta((2.0, 1.0), (7.0, -3.0), page, 120, 0), (18, -8), "the touchpad's own pixels come first, times 2.5");
    }
}
