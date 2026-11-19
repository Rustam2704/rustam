//! The window of `rustam --attach ID`: one terminal node over the whole window and, over it, what the node asks of
//! its window (`term::Ask`): its context menu (right button, long touch) and its toasts ("The input box is empty").
//!
//! Who owns what:
//! - the code of the menu and the toast is `Ui`'s own, not a copy: the menu is made by `menu::term_menu`, put into the
//!   tree by `menu::wrap`, the toasts are a `toast::Toasts` that makes its own branch; the same nodes of the tree, laid
//!   out and painted by the same tree as in `Ui`; what both windows do with the node, its menu and the input the same
//!   way is `node_host`'s, used by both (the node's time and asks after a call, how a menu opens and takes the input,
//!   points and wheel steps, the marks of a new layout, the script step's line);
//! - the state is this window's own: the open menu (`menu`, one field), the toast queue (`toasts`), the tree's hover and
//!   press (`tree`); `Ui` keeps its own of each;
//! - the loop's one exact-time slot is shared by the node, the toasts and the script: each holds its own time and the
//!   window reads the earliest of them after every call (`Content::dues`), as in `Ui`;
//! - the input: an open menu takes the keyboard whole (Esc closes it) and the pointer; a right press outside it
//!   closes it and goes on to the terminal (which may open the next one); otherwise everything is the node's, the
//!   whole window being the terminal (as in `Ui`, the toast over the terminal takes no click and goes by its time;
//!   over an open menu it is painted after the menu and a click closes it).
use std::sync::Arc;
use std::time::Instant;
use calloop::LoopHandle;
use rustam_tree::{Action, Button, Kind, Laid, Leaf, Node, Outcome, Point, RectPx, SizePx, TermSpec, TreeState, layout_with_state, paint, reconcile};
use crate::anim::{Players, RenderStats};
use crate::app::{Canvas, Content, Cx, Dues, Rect, Size};
use crate::term::{Ask, Pane};
use crate::wl::Win;
use crate::wl::input::{InputEvent, TouchPhase};
use super::menu::{self, Act, Menu};
use super::node_host::{self, RIGHT};
use super::painter::{CanvasPainter, app_rect, tree_rect};
use super::text::{MeasureCache, TextMeasure};
use super::toast::{self, Toasts};
use super::view::TERM_VIEW;
use super::widgets::fill;
use super::{PointerStep, Schedule, ScriptAction};

pub struct Attached {
    pane: Pane,
    tree_id: u64,
    /// The tree's hover and press of this window's own branches (the menu's items).
    tree: TreeState,
    viewport: SizePx,
    scale120: u32,
    root: Node,
    laid: Laid,
    measures: MeasureCache,
    players: Players,
    /// The menu of the node that is open, if any: the only copy of that fact in this window.
    menu: Option<Menu>,
    /// The toasts of this window: the queue, the one shown and its time.
    toasts: Toasts,
    /// When the node asked to be woken.
    pane_due: Option<Instant>,
    schedule: Schedule,
    started: Instant,
    /// A button pressed while the menu was open is still down: its moves and its release are the tree's.
    tree_grab: bool,
    /// The pointer was last given to the node: a move that goes to the menu tells the node it left.
    over_term: bool,
    /// The rectangle and the scale the node was last given.
    placed: Option<(Rect, u32)>,
}

impl Attached {
    pub fn new(pane: Pane, session: &str, render_stats: Arc<RenderStats>, script: Vec<ScriptAction>) -> Self {
        let now = Instant::now();
        let mut s = Self {
            pane, tree_id: super::data::stable_id(session), tree: TreeState::default(), viewport: SizePx::default(), scale120: 120,
            root: Node::new(TERM_VIEW, Kind::Col), laid: Laid::default(), measures: MeasureCache::default(), players: Players::new(now, render_stats),
            menu: None, toasts: Toasts::default(), pane_due: None, schedule: Schedule::new(script), started: now, tree_grab: false, over_term: false, placed: None,
        };
        s.root = s.compose();
        s
    }
    /// The script starts with the window.
    pub fn initial(&mut self, cx: &mut Cx) {
        self.schedule.start(cx.now());
    }
    /// The tree of the window: the terminal's leaf over the whole window, over it the node's menu, then the toast centred
    /// at the bottom of the window.
    fn compose(&self) -> Node {
        let mut term = Node::new(TERM_VIEW, Kind::Leaf(Leaf::Term(TermSpec { id: self.tree_id })));
        term.size.w = fill(); term.size.h = fill();
        let mut tree = menu::wrap(term, self.menu.as_ref(), &self.tree.scroll, self.viewport, self.scale120);
        tree.children.extend(self.toasts.branch(RectPx { x: 0, y: 0, w: self.viewport.w, h: self.viewport.h }, self.scale120));
        tree
    }
    /// Lay the tree out again and mark what moved; the node gets its rectangle. Returns the marks and their area.
    fn rebuild(&mut self, cx: &mut Cx) -> (usize, u64) {
        self.toasts.fit(&TextMeasure::new(cx, &self.measures), self.scale120);
        if let Some(menu) = self.menu.as_mut() { menu.fit(&TextMeasure::new(cx, &self.measures), self.scale120); }
        self.root = self.compose();
        let next = layout_with_state(&self.root, self.viewport, self.scale120, &TextMeasure::new(cx, &self.measures), &self.tree);
        let marked = node_host::mark_moved(&self.laid, &next, cx);
        self.laid = next;
        reconcile(&mut self.tree, &self.laid);
        self.place_pane(cx);
        marked
    }
    fn place_pane(&mut self, cx: &mut Cx) {
        let Some(rect) = self.laid.get(TERM_VIEW).map(|item| app_rect(item.rect)) else { return };
        if self.placed == Some((rect, self.scale120)) { return; }
        self.placed = Some((rect, self.scale120));
        let scale = self.scale120;
        self.with_pane(cx, |pane, cx| pane.set_rect(rect, scale, cx));
    }
    /// Run a call on the node: its own exact time is read from it and kept apart from the others; what it asked of the
    /// window meanwhile is shown (`node_host::after_call`, as in `Ui`).
    fn with_pane<R>(&mut self, cx: &mut Cx, f: impl FnOnce(&mut Pane, &mut Cx) -> R) -> R {
        let out = f(&mut self.pane, cx);
        for ask in node_host::after_call(&mut self.pane, &mut self.pane_due) { self.pane_asked(ask, cx); }
        out
    }
    fn pane_asked(&mut self, ask: Ask, cx: &mut Cx) {
        match ask {
            Ask::Toast(text) => self.toast(text, cx),
            Ask::Menu { at, items } => {
                node_host::show_menu(&mut self.menu, &mut self.tree, menu::term_menu(at, items));
                self.rebuild(cx);
            }
        }
    }
    fn toast(&mut self, text: impl Into<String>, cx: &mut Cx) {
        if self.toasts.push_with(text, false, None, cx.now()) { self.rebuild(cx); }
    }
    /// The earliest time of the window's three owners of the loop's slot.
    fn due(&self) -> Option<Instant> {
        self.schedule.due().into_iter().chain(self.pane_due).chain(self.toasts.due()).min()
    }
    fn close_menu(&mut self, cx: &mut Cx) -> bool {
        if self.menu.take().is_none() { return false; }
        self.rebuild(cx);
        true
    }
    /// An item of the menu chosen: the menu closes and the node runs the item; a dimmed item does nothing.
    fn choose_item(&mut self, k: usize, cx: &mut Cx) -> bool {
        let Some(Act::Term(act)) = self.menu.as_ref().and_then(|m| m.items.get(k)).and_then(|i| i.act) else { return false };
        self.menu = None;
        self.rebuild(cx);
        self.with_pane(cx, |pane, cx| pane.menu_act(act, cx));
        true
    }
    fn apply(&mut self, out: Outcome, cx: &mut Cx) -> (usize, u64) {
        let mut changed = out.changed;
        for action in out.actions {
            match action {
                Action::DismissOverlay(id) if id == menu::menu_key() => { self.menu = None; changed = true; }
                Action::Click(key) | Action::DoubleClick(key) => {
                    if let Some(k) = self.menu.as_ref().and_then(|m| menu::item_index(key, m.items.len())) { self.choose_item(k, cx); }
                    // The toast is painted over the open menu and takes the pointer there: a click closes it.
                    else if key == toast::toast_key() && self.toasts.dismiss(cx.now()) { changed = true; }
                }
                _ => {}
            }
        }
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
    fn point(&self, x: f64, y: f64) -> Point { node_host::device_point(x, y, self.scale120) }
    fn event_inner(&mut self, ev: InputEvent, cx: &mut Cx) {
        let gate = node_host::open_menu_input(&mut self.menu, &mut self.tree, &self.laid, &ev, self.scale120);
        if gate.changed { self.rebuild(cx); }
        if gate.taken { return; }
        let open = self.menu.is_some();
        let to_pane = match &ev {
            InputEvent::PointerEnter { .. } | InputEvent::PointerMove { .. } | InputEvent::Wheel { .. } | InputEvent::Dropped { .. } => !open && !self.tree_grab,
            InputEvent::PointerButton { pressed, .. } if open => { self.tree_grab = *pressed; false }
            InputEvent::PointerButton { pressed: false, .. } if self.tree_grab => { self.tree_grab = false; false }
            InputEvent::Touch { phase: TouchPhase::Down, .. } => !open,
            _ => true,
        };
        if to_pane {
            if matches!(ev, InputEvent::PointerEnter { .. } | InputEvent::PointerMove { .. }) { self.over_term = true; }
            self.with_pane(cx, |pane, cx| pane.event(ev, cx));
            return;
        }
        // The pointer went from the terminal to the menu: the node is told it left (the slider's highlight goes).
        if matches!(ev, InputEvent::PointerEnter { .. } | InputEvent::PointerMove { .. }) && std::mem::take(&mut self.over_term) {
            self.with_pane(cx, |pane, cx| pane.event(InputEvent::PointerLeave, cx));
        }
        let out = match ev {
            InputEvent::PointerEnter { x, y } | InputEvent::PointerMove { x, y } => self.tree.pointer_move(&self.laid, self.point(x, y)),
            InputEvent::PointerButton { x, y, button, pressed } if button == 0x110 || button == RIGHT => {
                self.tree.button(&self.laid, pressed, self.point(x, y), if button == 0x110 { Button::Primary } else { Button::Secondary }, cx.now().saturating_duration_since(self.started))
            }
            // The wheel over an open menu moves its items (the same steps as `Ui`'s wheel).
            InputEvent::Wheel { x, y, horizontal_steps, vertical_steps, horizontal_pixels, vertical_pixels } => {
                let (dx, dy) = node_host::wheel_delta(horizontal_steps, vertical_steps, horizontal_pixels, vertical_pixels);
                self.tree.wheel(&self.laid, self.point(x, y), dx, dy)
            }
            _ => Outcome::default(),
        };
        self.apply(out, cx);
    }
    /// One step of `--script` in this window: the steps that act on a terminal (`term-text`, `press`/`move`/`release`,
    /// `hover`, `term-menu`, `menu-item`, `menu-close`, `toast`, `wait`); any other step names a part of the hub's window
    /// that this one has not and does nothing.
    fn run_script(&mut self, action: ScriptAction, cx: &mut Cx) -> (usize, u64) {
        match action {
            ScriptAction::Wait(_) => (0, 0),
            ScriptAction::TermText(text) => { self.with_pane(cx, |pane, cx| pane.script_output(text.as_bytes(), cx)); (0, 0) }
            ScriptAction::Hover(x, y) => { self.event(InputEvent::PointerMove { x: f64::from(x), y: f64::from(y) }, cx); (0, 0) }
            ScriptAction::Pointer(step, x, y) => {
                let ev = match step {
                    PointerStep::Move => InputEvent::PointerMove { x, y },
                    PointerStep::Press | PointerStep::Release => InputEvent::PointerButton { x, y, button: 0x110, pressed: step == PointerStep::Press },
                };
                if step == PointerStep::Press { self.event(InputEvent::PointerMove { x, y }, cx); }
                self.event(ev, cx);
                (0, 0)
            }
            ScriptAction::TermMenu(x, y) => {
                for ev in [InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: RIGHT, pressed: true }, InputEvent::PointerButton { x, y, button: RIGHT, pressed: false }] { self.event(ev, cx); }
                (usize::from(self.menu.is_some()), 0)
            }
            ScriptAction::MenuItem(k) => self.apply(Outcome { actions: vec![Action::Click(menu::item_key(k))], ..Outcome::default() }, cx),
            ScriptAction::MenuClose => self.apply(Outcome { actions: vec![Action::DismissOverlay(menu::menu_key())], ..Outcome::default() }, cx),
            ScriptAction::Toast(text) => { self.toast(text, cx); (1, 0) }
            other => { eprintln!("script {other:?}: not a step of the --attach window"); (0, 0) }
        }
    }
}

impl Content for Attached {
    fn resize(&mut self, logical: Size, scale120: u32, cx: &mut Cx) {
        let device = crate::app::device_size(logical, scale120);
        self.viewport = SizePx { w: device.w as i32, h: device.h as i32 };
        self.scale120 = scale120;
        self.rebuild(cx);
    }
    fn event(&mut self, ev: InputEvent, cx: &mut Cx) {
        // Losing the window's keyboard focus closes the menu, as in `Ui`; the node is told either way.
        if let InputEvent::KeyboardFocus(false) = ev { self.close_menu(cx); }
        if matches!(ev, InputEvent::KeyboardFocus(_) | InputEvent::Modifiers(_)) {
            self.with_pane(cx, |pane, cx| pane.event(ev, cx));
            return;
        }
        self.event_inner(ev, cx);
    }
    fn tick(&mut self, now: Instant, cx: &mut Cx) {
        self.players.tick(now, cx);
        self.with_pane(cx, |pane, cx| pane.tick(now, cx));
    }
    fn timer(&mut self, now: Instant, cx: &mut Cx) {
        if let Some(action) = self.schedule.take_due(now) {
            let marked = self.run_script(action.clone(), cx);
            node_host::script_done(&action, marked);
        }
        if node_host::node_due(&mut self.pane_due, now) { self.with_pane(cx, |pane, cx| pane.timer(now, cx)); }
        if self.toasts.expire(now) { self.rebuild(cx); }
    }
    fn dues(&self) -> Dues { Dues::Full(self.due()) }
    /// The window's frame ticks are the films' and the node's, as in `Ui` (`node_host::ticks`).
    fn ticks(&self) -> Dues { node_host::ticks(&self.players, Some(&self.pane), None) }
    fn draw(&mut self, canvas: &mut Canvas<'_>, damage: &[Rect]) {
        let rects: Vec<RectPx> = damage.iter().copied().map(tree_rect).collect();
        let mut painter = CanvasPainter::new(canvas, &mut self.players, Some((self.tree_id, &mut self.pane)), None);
        paint(&self.laid, &self.root, &rects, &mut painter);
    }
    fn attach(&mut self, handle: &LoopHandle<'static, Win>, cx: &mut Cx) { self.pane.attach(handle, cx); }
    fn wake(&mut self, cx: &mut Cx) { self.with_pane(cx, |pane, cx| pane.wake(cx)); }
    fn accepts_drop(&self, x: f64, y: f64) -> bool { self.menu.is_none() && self.pane.accepts_drop(x, y) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::node_host::ESC;
    use crate::term::Stats;

    fn window(name: &str) -> (Attached, Cx) {
        let pane = Pane::new(format!("attached-{name}"), false, Stats::default()).unwrap();
        let mut w = Attached::new(pane, &format!("attached-{name}"), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        w.resize(Size { w: 800, h: 500 }, 120, &mut cx);
        cx.take_marks(Rect::new(0, 0, 800, 500));
        (w, cx)
    }
    fn press(w: &mut Attached, cx: &mut Cx, button: u32, x: f64, y: f64) {
        w.event(InputEvent::PointerMove { x, y }, cx);
        w.event(InputEvent::PointerButton { x, y, button, pressed: true }, cx);
        w.event(InputEvent::PointerButton { x, y, button, pressed: false }, cx);
    }
    fn labels(w: &Attached) -> Vec<&'static str> { w.menu.as_ref().map(|m| m.items.iter().map(|i| i.label).collect()).unwrap_or_default() }

    #[test]
    fn the_terminal_fills_the_window_and_its_right_button_opens_the_menu_of_the_tree() {
        let (mut w, mut cx) = window("menu");
        assert_eq!(w.laid.get(TERM_VIEW).map(|i| i.rect), Some(RectPx { x: 0, y: 0, w: 800, h: 500 }));
        w.run_script(ScriptAction::TermText("hello world".into()), &mut cx);
        press(&mut w, &mut cx, RIGHT, 30.0, 8.0);
        // over the word: its own items first (`term::behave::context_menu`)
        assert_eq!(labels(&w), ["Show location", "Open", "Copy", "Paste", "Open selection…", "Select all"]);
        let item = w.laid.get(menu::menu_key()).expect("the menu is a branch of this window's tree");
        assert!(item.overlay.is_some_and(|o| o.modal) && item.rect.x == 30 && item.rect.y == 8, "{:?}", item.rect);
        assert!(w.laid.get(menu::item_key(3)).is_some(), "its items are laid out");
        // Esc closes it; keys do not reach the terminal while it is open
        w.event(InputEvent::Key { raw: 1, keysym: ESC, unshifted: ESC, base: ESC, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert!(w.menu.is_none() && w.laid.get(menu::menu_key()).is_none());
    }
    #[test]
    fn select_all_then_copy_run_in_the_node_and_copy_puts_the_text_on_the_clipboard() {
        let (mut w, mut cx) = window("copy");
        w.run_script(ScriptAction::TermText("hello world".into()), &mut cx);
        // over empty cells: no target, no selection
        press(&mut w, &mut cx, RIGHT, 400.0, 200.0);
        assert_eq!(labels(&w), ["Copy", "Paste", "Open selection…", "Select all"]);
        assert!(w.menu.as_ref().is_some_and(|m| m.items[0].act.is_none()), "Copy is dimmed without a selection");
        // a click on "Select all" through the pointer's route
        let r = w.laid.get(menu::item_key(3)).unwrap().rect;
        press(&mut w, &mut cx, 0x110, f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
        assert!(w.menu.is_none(), "a chosen item closes the menu");
        // the selection is there now: the menu has "Show location" for it, and Copy works and puts the text on the clipboard
        w.run_script(ScriptAction::TermMenu(400.0, 200.0), &mut cx);
        assert_eq!(labels(&w), ["Show location", "Copy", "Paste", "Open selection…", "Select all"]);
        cx.take_copies();
        w.run_script(ScriptAction::MenuItem(1), &mut cx);
        let copies = cx.take_copies();
        assert!(copies.iter().any(|(board, text)| *board == crate::app::Board::Clipboard && text.contains("hello world")), "{copies:?}");
    }
    #[test]
    fn a_click_outside_closes_the_menu_and_a_right_press_outside_opens_the_next_one() {
        let (mut w, mut cx) = window("outside");
        w.run_script(ScriptAction::TermText("hello".into()), &mut cx);
        press(&mut w, &mut cx, RIGHT, 30.0, 8.0);
        press(&mut w, &mut cx, 0x110, 700.0, 450.0);
        assert!(w.menu.is_none() && w.laid.get(menu::menu_key()).is_none());
        press(&mut w, &mut cx, RIGHT, 30.0, 8.0);
        press(&mut w, &mut cx, RIGHT, 500.0, 300.0);
        assert!(w.menu.as_ref().is_some_and(|m| m.anchor == Point { x: 500, y: 300 }), "{:?}", w.menu.as_ref().map(|m| m.anchor));
        w.event(InputEvent::KeyboardFocus(false), &mut cx);
        assert!(w.menu.is_none(), "losing the focus closes it");
    }
    #[test]
    fn the_nodes_toast_is_a_branch_of_the_tree_and_goes_by_its_time() {
        let (mut w, mut cx) = window("toast");
        w.pane_asked(Ask::Toast("The input box is empty"), &mut cx);
        let item = w.laid.get(toast::toast_key()).expect("the toast is laid out");
        assert!(item.overlay.is_some_and(|o| !o.modal) && item.rect.bottom() <= 500 && item.rect.y > 380, "{:?}", item.rect);
        let due = w.toasts.due().expect("the toast asks for its time");
        assert!(matches!(w.dues(), Dues::Full(Some(at)) if at <= due), "its time goes to the loop's one slot");
        w.timer(due, &mut cx);
        assert!(!w.toasts.is_shown() && w.laid.get(toast::toast_key()).is_none());
        assert!(cx.take_marks(Rect::new(0, 0, 800, 500)).iter().any(|r| r.y1 > 380), "the place of the toast is drawn again");
    }
    /// The toast is painted over the open menu, so it takes the pointer as it is seen: a click on it closes it (as in `Ui`).
    #[test]
    fn a_click_on_the_toast_over_an_open_menu_closes_the_toast() {
        let (mut w, mut cx) = window("toast-over-menu");
        w.run_script(ScriptAction::TermText("hello".into()), &mut cx);
        press(&mut w, &mut cx, RIGHT, 30.0, 8.0);
        w.pane_asked(Ask::Toast("The input box is empty"), &mut cx);
        let r = w.laid.get(toast::toast_key()).expect("the toast is laid out").rect;
        press(&mut w, &mut cx, 0x110, f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
        assert!(!w.toasts.is_shown() && w.laid.get(toast::toast_key()).is_none(), "the click closed the toast");
    }
    /// The window's frame ticks are the full set its owners hold, as in `Ui`: the glide of a flick holds its next tick,
    /// and a finger that stops the glide between ticks leaves the window no tick to take (before, the window only asked,
    /// and the tick the glide had asked for stayed armed).
    #[test]
    fn the_frame_ticks_are_the_set_the_node_and_the_films_hold() {
        let (mut w, mut cx) = window("ticks");
        let lines: String = (0..300).map(|i| format!("line{i}\r\n")).collect();
        w.run_script(ScriptAction::TermText(lines), &mut cx);
        let touch = |w: &mut Attached, cx: &mut Cx, phase, y: f64, time_ms| w.event(InputEvent::Touch { id: 0, phase, x: 100.0, y, time_ms }, cx);
        touch(&mut w, &mut cx, TouchPhase::Down, 50.0, 0);
        for i in 1..=5u32 { touch(&mut w, &mut cx, TouchPhase::Move, 50.0 + 40.0 * f64::from(i), 16 * i); }
        touch(&mut w, &mut cx, TouchPhase::Up, 250.0, 80);
        let held = w.pane.tick_due().expect("the glide holds its next tick");
        assert!(matches!(w.ticks(), Dues::Full(Some(at)) if at == held), "the node's tick is the window's");
        touch(&mut w, &mut cx, TouchPhase::Down, 250.0, 90);
        assert_eq!(w.pane.tick_due(), None, "the finger stopped the glide");
        assert!(matches!(w.ticks(), Dues::Full(None)), "the stopped glide leaves the window no tick");
    }
    /// A term the node drops (a finger lifted before its long touch) leaves this window's slot too.
    #[test]
    fn a_term_the_node_drops_leaves_the_slot_of_this_window_too() {
        let (mut w, mut cx) = window("dropped-term");
        w.event(InputEvent::Touch { id: 1, phase: TouchPhase::Down, x: 100.0, y: 100.0, time_ms: 100 }, &mut cx);
        assert!(w.pane_due.is_some(), "the node's long touch");
        w.event(InputEvent::Touch { id: 1, phase: TouchPhase::Up, x: 100.0, y: 100.0, time_ms: 700 }, &mut cx);
        assert_eq!(w.pane_due, None, "the node waits for nothing after the lift");
    }
}
