//! What both windows that show a terminal node — the hub's window (`Ui`) and the window of `rustam --attach ID`
//! (`Attached`) — do the same way, kept here once and used by both (neither window calls the other):
//! - the node's exact time follows the node after every call on it, and what it asked of its window meanwhile is taken
//!   (`after_call`); its time is served when it comes (`node_due`); the frame ticks are the set their owners hold
//!   (`ticks`);
//! - every menu opens the same way (`show_menu`), and an open menu takes the input the same way (`open_menu_input`);
//! - the window's points become the tree's device pixels (`device_point`), the wheel's steps the tree's pixels
//!   (`wheel_delta`);
//! - a new layout marks what moved (`mark_moved`); a script step says what it marked in one line the rig reads
//!   (`script_done`).
//!
//! The state stays with each window (its menu, its tree, its node's time): these take it by reference.
use std::time::Instant;
use rustam_tree::{Color, Laid, Point, TreeState, diff};
use crate::anim::Players;
use crate::app::{Cx, Dues};
use crate::term::{Ask, Pane};
use crate::wl::input::InputEvent;
use super::menu::{self, Menu};
use super::painter::app_rect;
use super::ScriptAction;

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

/// A point of the window (logical) in the tree's device pixels.
pub(super) fn device_point(x: f64, y: f64, scale120: u32) -> Point {
    let s = f64::from(scale120) / 120.0;
    Point { x: (x * s).floor() as i32, y: (y * s).floor() as i32 }
}

/// The wheel's move in the tree's pixels: the device's pixels when it gives them, otherwise 40 per step.
pub(super) fn wheel_delta(horizontal_steps: f64, vertical_steps: f64, horizontal_pixels: f64, vertical_pixels: f64) -> (i32, i32) {
    let dx = if horizontal_pixels != 0.0 { horizontal_pixels as i32 } else { (horizontal_steps * 40.0) as i32 };
    let dy = if vertical_pixels != 0.0 { vertical_pixels as i32 } else { (vertical_steps * 40.0) as i32 };
    (dx, dy)
}

/// The new layout `next` against the one on screen `old`: what moved is marked to be drawn again. Returns the number of
/// marks and their area (device pixels).
pub(super) fn mark_moved(old: &Laid, next: &Laid, cx: &mut Cx) -> (usize, u64) {
    let dirty = diff(old, next);
    let area = dirty.iter().map(|r| (r.w.max(0) as u64) * (r.h.max(0) as u64)).sum();
    for &r in &dirty { cx.mark(app_rect(r)); }
    (dirty.len(), area)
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
    #[test]
    fn points_and_wheel_steps_in_the_trees_pixels() {
        assert_eq!(device_point(10.5, 3.9, 180), Point { x: 15, y: 5 });
        assert_eq!(wheel_delta(0.0, 1.5, 0.0, 0.0), (0, 60));
        assert_eq!(wheel_delta(2.0, 1.0, 7.0, -3.0), (7, -3), "the device's own pixels come first");
    }
}
