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
use crate::i18n::tr_known;
use std::time::{Duration, Instant};
use rustam_tree::{Button, Color, Key, Laid, Outcome, Point, TreeState, diff_scrolled};
use crate::anim::Players;
use crate::app::{Cx, Dues};
use crate::term::{Ask, Look, Pane};
use crate::wl::input::{InputEvent, TOUCHPAD_PX_PER_STEP, TouchPhase};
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
            let changed = if *pressed && *keysym == ESC { slot.take().is_some() } else { *pressed && menu::scroll_by_key(tree, laid, *keysym, slot.as_ref().map_or(menu::ROW, Menu::row), scale120) };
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
    /// The window's size and scale: where the node's menu stands, so its later items go on the side away from the
    /// pointer (`menu::add_term_items`).
    pub viewport: rustam_tree::SizePx,
    pub scale120: u32,
}

/// What a click on a key of the overlays did (`Overlays::click`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Picked {
    /// The toast closed, or a dimmed item said why it is dimmed (`true`: the window lays its tree out again).
    Changed(bool),
    /// An item of the menu was chosen: the menu has closed; the window runs the act on the target.
    Chosen(Act, Target),
    /// The item at that place of the menu opens the list of that target beside the menu (`Item::sub`): the menu stays open;
    /// the window opens the list (`Ui::open_sub`).
    Sub(usize, Target),
}

impl Overlays<'_> {
    /// What the node asked of its window during a call on it: a message becomes a toast; its context menu opens at the
    /// point (a menu already open is replaced) — the press that asked for it was the node's, its release is the menu's
    /// (the open menu takes the pointer), so the node holds no button any more. True when the window lays its tree out
    /// again.
    pub(super) fn asked(&mut self, ask: Ask, now: Instant) -> bool {
        match ask {
            Ask::Toast(text) => self.toasts.push_with(text, false, None, now),
            Ask::Say(text) => self.toasts.push_with(text, false, None, now),
            Ask::Menu { at, over, items, finger } => {
                show_menu(self.menu, self.tree, Menu { finger, ..menu::term_menu(at, over, items) });
                self.route.grab = false;
                true
            }
            // The path's items of the node's menu, when that menu is still the open one: it grows in place.
            Ask::MenuMore { at, items } => self.menu.as_mut().is_some_and(|menu| menu::add_term_items(menu, at, items, self.viewport, self.scale120)),
            // A pasted picture is the window's to save (`Ui::pane_asked`, `Attached::pane_asked`): no overlay shows it.
            Ask::Picture { .. } => false,
        }
    }
    /// A click on `key` when it is a key of the overlays (`None` otherwise): on the toast it closes it at once (painted
    /// after the menu, the toast takes the pointer over an open menu too); on an item of the open menu, the item is
    /// chosen and the menu closes; an item that opens a list beside the menu keeps the menu (`Picked::Sub`); a dimmed
    /// item does nothing, and when it knows why it says so in a toast (the menu stays).
    pub(super) fn click(&mut self, key: Key, now: Instant) -> Option<Picked> {
        if key == toast::toast_key() { return Some(Picked::Changed(self.toasts.dismiss(now))); }
        let menu = self.menu.as_ref()?;
        // An item of the list beside the menu is chosen for the list's own target; an item of the menu for the menu's.
        let (item, by, target) = match (menu::sub_pos(menu, key), menu.sub.as_ref()) {
            (Some(k), Some(sub)) => (&sub.items[k], None, sub.target),
            _ => { let k = menu::item_pos(menu, key)?; (&menu.items[k], Some(k), menu.target) }
        };
        let Some(act) = item.act else {
            let Some(why) = item.why else { return Some(Picked::Changed(false)) };
            self.toasts.push_with(tr_known(why).into_owned(), false, None, now);
            return Some(Picked::Changed(true));
        };
        if let (Some(opens), Some(k)) = (item.sub, by) { return Some(Picked::Sub(k, opens)); }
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
    /// A press said where the keyboard goes now (`true`: the terminal). A finger's touch says nothing here: its tap gives
    /// the keyboard when the node has taken it as one (`Pane::take_tapped`).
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
                // A finger's touch-down says nothing of the keyboard: it may be a scroll, which leaves the keyboard in
                // the field that has it. The node tells a tap after it (`Pane::take_tapped`).
                TouchPhase::Down => {
                    let inside = !modal && inside;
                    if inside && !self.touch_term.contains(id) { self.touch_term.push(*id); }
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
/// the double click), the wheel (`wheel`: its steps and pixels in the tree's device px of the scroll it reaches, by that
/// scroll's key, `WheelStep::delta`). `finger`: the press is a finger's tap, which takes no scroll bar (`button_by`).
/// `None` for any other event; an outcome here names the pointer's shape.
pub(super) fn tree_pointer(tree: &mut TreeState, laid: &Laid, ev: &InputEvent, scale120: u32, since: Duration, finger: bool, wheel: impl FnMut(Key, (f64, f64), (f64, f64)) -> (i32, i32)) -> Option<Outcome> {
    Some(match *ev {
        InputEvent::PointerEnter { x, y } | InputEvent::PointerMove { x, y } => tree.pointer_move(laid, device_point(x, y, scale120)),
        InputEvent::PointerLeave => tree.pointer_leave(laid),
        InputEvent::PointerButton { x, y, button, pressed } if button == LEFT || button == RIGHT => {
            tree.button_by(laid, pressed, device_point(x, y, scale120), if button == LEFT { Button::Primary } else { Button::Secondary }, since, finger)
        }
        InputEvent::Wheel { x, y, horizontal_steps, vertical_steps, horizontal_pixels, vertical_pixels } => {
            let wheel = std::cell::RefCell::new(wheel);
            tree.wheel_with(laid, device_point(x, y, scale120), |scroll, _| {
                let (dx, dy) = (wheel.borrow_mut())(scroll, (horizontal_steps, vertical_steps), (horizontal_pixels, vertical_pixels));
                // A scroll that only goes sideways (the strip of folder tabs) takes the wheel's up and down as its own sideways.
                if laid.get(scroll).and_then(|i| i.scroll_spec).is_some_and(|s| s.axis == rustam_tree::ScrollAxis::Horizontal) { (dx + dy, 0) } else { (dx, dy) }
            })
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

/// The one step of the wheel of every scroll of the window (the lists, the panels, the reader, the menus, Settings), device
/// px: as far as the terminal moves for it, `HISTORY_LINES_PER_STEP` rows of the terminal's font (the owner's `Look`, a
/// tab's own zoom aside) at the window's scale (`term::wheel_step_px`). The same for a scroll of any height: the owner's
/// word 26.11, "everywhere as in the terminal" (it was GTK's `pow(page, 2/3)`, so a short panel went slower than a tall
/// one). The row's height is the node's when it has that font (`Pane::row_px`), else the font's own (`term::glyphs_at`),
/// found again only when the look or the scale changed.
///
/// It keeps what a move left under a whole pixel (`rests`, as the terminal keeps its fraction of a step, `Pane::wheel`): a
/// touchpad's slow moves are fractions of a pixel, and each one rounded alone moved the list by none or by one pixel
/// whatever it was, so a slow move stuttered and lost its way. The fraction is the scroll's it was left in, by the scroll's
/// key: what one list kept does not move the next list the wheel goes to.
#[derive(Default)]
pub(super) struct WheelStep { made: Option<(Look, u32, f64)>, rests: std::collections::HashMap<Key, (f64, f64)> }
impl WheelStep {
    /// The tree's whole device px of the scroll `scroll` for the wheel's `steps` and a touchpad's `pixels` (`wheel_delta`),
    /// the fractions of that scroll's earlier moves added.
    pub(super) fn delta(&mut self, scroll: Key, look: &Look, scale120: u32, pane: Option<&Pane>, steps: (f64, f64), pixels: (f64, f64)) -> (i32, i32) {
        let step = self.px(look, scale120, pane);
        wheel_delta(steps, pixels, step, self.rests.entry(scroll).or_default())
    }
    pub(super) fn px(&mut self, look: &Look, scale120: u32, pane: Option<&Pane>) -> f64 {
        if let Some((made, at, px)) = &self.made && made == look && *at == scale120 { return *px; }
        let row = pane.and_then(|p| p.row_px(look, scale120))
            .or_else(|| crate::term::glyphs_at(look, scale120, 1.0).ok().map(|g| g.metrics().cell_h))
            .unwrap_or_else(|| crate::term::palette::font_px(look.pt, scale120).ceil() as u32);
        let px = crate::term::wheel_step_px(row);
        self.made = Some((look.clone(), scale120, px));
        px
    }
}
/// The wheel's move in the tree's device pixels for a wheel step of `step` device px (`WheelStep`): a wheel's detents
/// times it, a touchpad's surface px as steps of `TOUCHPAD_PX_PER_STEP` px, as the terminal takes them. What is left under a
/// whole pixel stays in `rest` for the next move.
pub(super) fn wheel_delta((horizontal_steps, vertical_steps): (f64, f64), (horizontal_pixels, vertical_pixels): (f64, f64), step: f64, rest: &mut (f64, f64)) -> (i32, i32) {
    let axis = |steps: f64, pixels: f64, rest: &mut f64| {
        let exact = if pixels != 0.0 { pixels / TOUCHPAD_PX_PER_STEP } else { steps } * step + *rest;
        let whole = exact.trunc();
        *rest = exact - whole;
        whole as i32
    };
    (axis(horizontal_steps, horizontal_pixels, &mut rest.0), axis(vertical_steps, vertical_pixels, &mut rest.1))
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
        show_menu(&mut slot, &mut tree, menu::term_menu((10, 10), None, vec![("Copy", MenuAct::Copy, true)]));
        // a key other than Esc is the menu's and changes nothing; the input method's text is swallowed
        assert_eq!(open_menu_input(&mut slot, &mut tree, &Laid::default(), &key(0x61), 120), MenuInput { taken: true, changed: false });
        assert_eq!(open_menu_input(&mut slot, &mut tree, &Laid::default(), &InputEvent::Commit("a".into()), 120), MenuInput { taken: true, changed: false });
        assert!(slot.is_some());
        assert_eq!(open_menu_input(&mut slot, &mut tree, &Laid::default(), &key(ESC), 120), MenuInput { taken: true, changed: true });
        assert!(slot.is_none(), "Esc closes it");
        show_menu(&mut slot, &mut tree, menu::term_menu((10, 10), None, vec![("Copy", MenuAct::Copy, true)]));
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
    /// Decision for the session divider's terminal side (the window's side keeps its 12 pt reach, `touch.rs`,
    /// `a_finger_near_a_divider_takes_it_sideways_scrolls_up_and_down_and_taps_the_row`): a finger that comes down inside the
    /// terminal's rectangle, even 6 pt from the divider, is the terminal's from its Down until it lifts, wherever it moves, so
    /// the divider is not taken from that side (the reach there is 0). A finger that came down outside is never the node's.
    #[test]
    fn a_finger_down_inside_the_terminal_next_to_the_divider_stays_the_terminals_when_it_goes_sideways() {
        let touch = |id: i32, phase: TouchPhase, x: f64| InputEvent::Touch { id, phase, x, y: 400.0, time_ms: 0 };
        let mut r = PointerRoute::default();
        // the divider is at x = 0; the terminal lies right of it, so the Down 6 pt inside is the terminal's
        assert!(r.route(&touch(0, TouchPhase::Down, 6.0), true, false).unwrap().node);
        assert_eq!(r.touch_term, [0]);
        // moved 40 pt sideways, across the divider's place: still the node's, the tree gets nothing
        assert!(r.route(&touch(0, TouchPhase::Move, -34.0), false, false).unwrap().node);
        assert!(r.route(&touch(0, TouchPhase::Up, -34.0), false, false).unwrap().node);
        assert!(r.touch_term.is_empty(), "the lift lets it go");
        // a finger that came down on the window's side (within its reach of the divider) is the window's all the way
        assert!(!r.route(&touch(1, TouchPhase::Down, -6.0), false, false).unwrap().node);
        assert!(r.touch_term.is_empty());
        assert!(!r.route(&touch(1, TouchPhase::Move, 34.0), true, false).unwrap().node, "it does not become the node's on crossing");
    }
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
        assert_eq!(r.route(&touch(2, TouchPhase::Down), true, false).map(|r| (r.node, r.focus)), Some((true, None)), "the touch-down takes no keyboard");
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
        let mut o = Overlays { menu: &mut menu, toasts: &mut toasts, tree: &mut tree, route: &mut route, viewport: rustam_tree::SizePx { w: 800, h: 600 }, scale120: 120 };
        assert_eq!(o.click(menu::item_key(0), t0), None, "no menu, no item");
        assert!(o.asked(Ask::Menu { at: (5, 5), over: None, items: vec![("Copy", MenuAct::Copy, false), ("Paste", MenuAct::Paste, true)], finger: false }, t0));
        assert!(!o.route.grab, "the press that asked for the menu is no longer the node's");
        assert_eq!(o.click(menu::item_key(0), t0), Some(Picked::Changed(false)), "a dimmed item without a reason does nothing");
        assert_eq!(o.click(Key::from_text("elsewhere"), t0), None);
        assert_eq!(o.click(menu::item_key(1), t0), Some(Picked::Chosen(Act::Term(MenuAct::Paste), Target::Terminal)));
        assert!(o.menu.is_none() && !o.dismiss(menu::menu_key()), "the chosen item closed the menu");
        *o.menu = Some(Menu { anchor: Point { x: 0, y: 0 }, around: None, target: Target::Project(1), items: vec![menu::Item { label: "Delete…", act: None, danger: true, why: Some("Not now"), shown: None, sub: None, tick: None }], actions: false, sends: false, width: 220.0, finger: false, sub: None });
        assert_eq!(o.click(menu::item_key(0), t0), Some(Picked::Changed(true)));
        assert!(o.menu.is_some() && o.toasts.current() == Some(("Not now", false)), "the reason is a toast and the menu stays");
        assert_eq!(o.click(toast::toast_key(), t0), Some(Picked::Changed(true)));
        assert!(!o.toasts.is_shown());
        assert!(o.dismiss(menu::menu_key()) && o.menu.is_none());
    }
    #[test]
    fn points_and_wheel_steps_in_the_trees_pixels() {
        assert_eq!(device_point(10.5, 3.9, 180), Point { x: 15, y: 5 });
        let mut rest = (0.0, 0.0);
        assert_eq!(wheel_delta((0.0, 1.5), (0.0, 0.0), 51.0, &mut rest), (0, 76));
        assert_eq!(wheel_delta((2.0, -1.0), (0.0, 0.0), 51.0, &mut rest), (102, -50), "the half pixel left goes on");
        // a touchpad's 3 surface px are a fifth of a step, as the terminal takes them
        let mut rest = (0.0, 0.0);
        assert_eq!(wheel_delta((0.0, 0.2), (0.0, 3.0), 51.0, &mut rest), (0, 10));
        assert_eq!(wheel_delta((0.0, 0.0), (-6.0, 3.0), 51.0, &mut rest), (-20, 10));
        // a slow move: twenty moves of 0.1 surface px are 0.34 px each, 6.8 px in all, none of it lost (rounded alone each
        // was none)
        let mut rest = (0.0, 0.0);
        let moved: i32 = (0..20).map(|_| wheel_delta((0.0, 0.0), (0.0, 0.1), 51.0, &mut rest).1).sum();
        assert_eq!(moved, 6);
        assert!((rest.1 - 0.8).abs() < 1e-9, "{rest:?}");
    }
    /// The fraction of a pixel a touchpad's move left is the scroll's it was made in: it does not move another list the wheel
    /// goes to next, and it is still there when the wheel comes back (it was one for the window, 26.11).
    #[test]
    fn the_fraction_a_move_left_stays_with_its_scroll() {
        let look = Look::default();
        let mut step = WheelStep { made: Some((look.clone(), 120, 51.0)), ..WheelStep::default() };
        let (a, b) = (Key::from_text("list-a"), Key::from_text("list-b"));
        let mut slow = |key| step.delta(key, &look, 120, None, (0.0, 0.0), (0.0, 0.2)).1;
        // 0.2 surface px are 0.68 px of the tree: none of it yet in the first list
        assert_eq!(slow(a), 0);
        assert_eq!(slow(b), 0, "the first list's 0.68 px do not move the second");
        assert_eq!(slow(a), 1, "the first list's fraction waited for it");
        assert_eq!(slow(b), 1);
    }
    /// The wheel's step is the terminal's, three rows of its font, at every scale; it is the node's own row when the node has
    /// that font, and it is found again when the scale changes.
    #[test]
    fn the_wheels_step_is_three_rows_of_the_terminal() {
        let look = Look::default();
        let Ok(glyphs) = crate::term::glyphs_at(&look, 120, 1.0) else { eprintln!("skipped: no font"); return };
        let mut step = WheelStep::default();
        assert_eq!(step.px(&look, 120, None), 3.0 * f64::from(glyphs.metrics().cell_h));
        let big = crate::term::glyphs_at(&look, 180, 1.0).unwrap().metrics().cell_h;
        assert_eq!(step.px(&look, 180, None), 3.0 * f64::from(big));
        let pane = Pane::with_look("p".into(), false, crate::term::Stats::default(), look.clone()).unwrap();
        assert_eq!(pane.row_px(&look, 120), Some(glyphs.metrics().cell_h));
        assert_eq!(pane.row_px(&look, 180), None, "the node's font is at another scale");
        assert_eq!(WheelStep::default().px(&look, 120, Some(&pane)), 3.0 * f64::from(glyphs.metrics().cell_h));
    }
}
