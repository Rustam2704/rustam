//! The window of `rustam --attach ID`: one terminal node over the whole window and, over it, what the node asks of
//! its window (`term::Ask`): its context menu (right button, long touch) and its toasts ("The input box is empty").
//!
//! Who owns what:
//! - the code of the menu and the toast is `Ui`'s own, not a copy: the menu is made by `menu::term_menu`, put into the
//!   tree by `menu::wrap`, the toasts are a `toast::Toasts` that makes its own branch; the same nodes of the tree, laid
//!   out and painted by the same tree as in `Ui`; what both windows do with the node, its menu and the input the same
//!   way is `node_host`'s, used by both (the node's time and asks after a call, how a menu opens and takes the input,
//!   what the overlays make of the node's asks and of the clicks on their keys, the pointer's route between the node
//!   and the tree and the tree's outcome of the pointer, points and wheel steps, the marks of a new layout, the script
//!   step's line);
//! - the state is this window's own: the open menu (`menu`, one field), the toast queue (`toasts`), the tree's hover and
//!   press (`tree`), the pointer's route (`route`); `Ui` keeps its own of each;
//! - the loop's one exact-time slot is shared by the node, the toasts and the script: each holds its own time and the
//!   window reads the earliest of them after every call (`Content::dues`), as in `Ui`;
//! - the input: an open menu takes the keyboard whole (Esc closes it) and the pointer; a right press outside it
//!   closes it and goes on to the terminal (which may open the next one); otherwise the keyboard is the node's, and the
//!   pointer goes by `Ui`'s route with the whole window inside the terminal (as in `Ui`, the toast over the terminal
//!   takes no click and goes by its time; over an open menu it is painted after the menu and a click closes it).
use std::sync::Arc;
use std::time::Instant;
use calloop::LoopHandle;
use rustam_tree::{Action, Kind, Laid, Leaf, Node, Outcome, RectPx, SizePx, TermSpec, TreeState, layout_with_state, paint, reconcile};
use crate::anim::{Players, RenderStats};
use crate::app::{Canvas, Content, Cx, Dues, Rect, Size};
use crate::term::{Ask, Pane};
use crate::wl::Win;
use crate::wl::input::InputEvent;
use super::menu::{self, Act, Menu};
use super::node_host::{self, Overlays, Picked, PointerRoute, RIGHT};
use super::painter::{CanvasPainter, app_rect, tree_rect};
use super::text::{MeasureCache, TextMeasure};
use super::toast::Toasts;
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
    /// The pointer's way between the node and the menu: a held button's side, the node's fingers, whether the pointer
    /// was last the node's (`node_host::PointerRoute`, as in `Ui`).
    route: PointerRoute,
    /// The wheel's step of the menu: the node's own (`node_host::WheelStep`, as in `Ui`).
    wheel_step: node_host::WheelStep,
    /// The rectangle and the scale the node was last given.
    placed: Option<(Rect, u32)>,
    /// The saving of the pictures pasted into the node, off the window's loop: the same owner as `Ui`'s
    /// (`reader::TermPictures`); what it saved this window takes in its wake.
    pictures: super::reader::TermPictures,
    /// Where they are saved (`reader::paste_dir`; a test gives its own folder).
    paste_dir: std::path::PathBuf,
}

impl Attached {
    pub fn new(pane: Pane, session: &str, render_stats: Arc<RenderStats>, script: Vec<ScriptAction>) -> Self {
        let now = crate::clock::now();
        let mut s = Self {
            pane, tree_id: super::data::stable_id(session), tree: TreeState::default(), viewport: SizePx::default(), scale120: 120,
            root: Node::new(TERM_VIEW, Kind::Col), laid: Laid::default(), measures: MeasureCache::default(), players: Players::new(now, render_stats),
            menu: None, toasts: Toasts::default(), pane_due: None, schedule: Schedule::new(script), started: now, route: PointerRoute::default(), wheel_step: node_host::WheelStep::default(), placed: None,
            pictures: Default::default(), paste_dir: super::reader::paste_dir(),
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
        self.toasts.fit(&TextMeasure::new(cx, &self.measures), self.scale120, self.viewport.w);
        if let Some(menu) = self.menu.as_mut() { menu.fit(&TextMeasure::new(cx, &self.measures), self.scale120); }
        self.root = self.compose();
        let next = layout_with_state(&self.root, self.viewport, self.scale120, &TextMeasure::new(cx, &self.measures), &self.tree);
        let marked = node_host::mark_moved(&self.laid, &next, cx);
        self.laid = next;
        reconcile(&mut self.tree, &self.laid);
        node_host::bars_frame(&mut self.tree, &mut self.laid, self.scale120, cx);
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
    /// This window's overlays lent for one call to the rules both windows share (`node_host::Overlays`).
    fn overlays(&mut self) -> Overlays<'_> { Overlays { menu: &mut self.menu, toasts: &mut self.toasts, tree: &mut self.tree, route: &mut self.route, viewport: self.viewport, scale120: self.scale120 } }
    /// What the node asked: a toast, or its menu at the point (`node_host::Overlays::asked`, as in `Ui`).
    fn pane_asked(&mut self, ask: Ask, cx: &mut Cx) {
        // A pasted picture: saved off the loop by the same owner as in `Ui` (`reader::TermPictures`); its path goes into the
        // program when it is saved (`take_pictures`). The window's one node is the session, so no session is named.
        if let Ask::Picture { mime, bytes } = ask {
            self.pictures.save(self.paste_dir.clone(), String::new(), mime, bytes);
            self.take_pictures(cx);
            return;
        }
        if self.overlays().asked(ask, cx.now()) { self.rebuild(cx); }
    }
    /// The pictures saved since the last wake: each file's path goes into the program, a failure is a toast.
    fn take_pictures(&mut self, cx: &mut Cx) {
        for (_, file) in self.pictures.take() {
            match file {
                Ok(path) => self.with_pane(cx, |pane, cx| pane.paste_picture_file(&path, cx)),
                Err(why) => {
                    // nothing is pasted: the node replaces nothing
                    self.with_pane(cx, |pane, _| pane.picture_not_saved());
                    self.toast(why, cx);
                }
            }
        }
    }
    fn toast(&mut self, text: impl Into<String>, cx: &mut Cx) {
        if self.toasts.push_with(text, false, None, cx.now()) { self.rebuild(cx); }
    }
    /// The earliest time of the window's three owners of the loop's slot.
    fn due(&self) -> Option<Instant> {
        self.schedule.due().into_iter().chain(self.pane_due).chain(self.toasts.due()).chain(self.tree.bars.due(self.tree.held_bar())).min()
    }
    fn close_menu(&mut self, cx: &mut Cx) -> bool {
        if self.menu.take().is_none() { return false; }
        self.rebuild(cx);
        true
    }
    /// The tree's actions: the menu it dismissed closes; a click on the toast or on an item of the menu is parsed as in
    /// `Ui` (`node_host::Overlays::click`) — a chosen item closes the menu and the node runs it.
    fn apply(&mut self, out: Outcome, cx: &mut Cx) -> (usize, u64) {
        let mut changed = out.changed;
        for action in out.actions {
            match action {
                Action::DismissOverlay(id) => changed |= self.overlays().dismiss(id),
                Action::Click(key) | Action::DoubleClick(key) => match self.overlays().click(key, cx.now()) {
                    Some(Picked::Changed(c)) => changed |= c,
                    Some(Picked::Chosen(act, _)) => {
                        changed = true;
                        // This window's only menu is the node's: its items are the node's acts.
                        if let Act::Term(act) = act { self.with_pane(cx, |pane, cx| pane.menu_act(act, cx)); }
                    }
                    // This window's menu has no item that opens a list.
                    Some(Picked::Sub(..)) | None => {}
                },
                _ => {}
            }
        }
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
    fn event_inner(&mut self, ev: InputEvent, cx: &mut Cx) {
        let gate = node_host::open_menu_input(&mut self.menu, &mut self.tree, &self.laid, &ev, self.scale120);
        if gate.changed { self.rebuild(cx); }
        if gate.taken { return; }
        // The keyboard is the node's; the pointer goes by `Ui`'s route, the whole window being the terminal.
        let open = self.menu.is_some();
        let Some(routed) = self.route.route(&ev, true, open) else {
            self.with_pane(cx, |pane, cx| pane.event(ev, cx));
            return;
        };
        let leave = matches!(ev, InputEvent::PointerLeave);
        if routed.node {
            self.with_pane(cx, |pane, cx| pane.event(ev.clone(), cx));
            if routed.entered { let out = self.tree.pointer_leave(&self.laid); self.apply(out, cx); self.bars_pointer(&InputEvent::PointerLeave, cx); }
            // Leaving the window also clears the tree's hover.
            if !leave { return; }
        }
        // The pointer went from the terminal to the menu: the node is told it left (the slider's highlight goes).
        if routed.left { self.with_pane(cx, |pane, cx| pane.event(InputEvent::PointerLeave, cx)); }
        // Over an open menu: its items' hover and press, the wheel moves its items (the same steps as `Ui`'s).
        // The tree names the pointer's shape over its own nodes (a menu item, a toast: the arrow), as in `Ui`: without
        // it the text bar of the terminal's last move stayed over the menu.
        let (wheel_step, pane) = (&mut self.wheel_step, &self.pane);
        if let Some(out) = node_host::tree_pointer(&mut self.tree, &self.laid, &ev, self.scale120, cx.now().saturating_duration_since(self.started), false, |scroll, steps, pixels| wheel_step.delta(scroll, pane.look(), self.scale120, Some(pane), steps, pixels)) {
            cx.cursor(out.cursor);
            self.apply(out, cx);
            self.bars_pointer(&ev, cx);
        }
    }
    /// The pointer's part for the scroll bars of the menu, as in `Ui`.
    fn bars_pointer(&mut self, ev: &InputEvent, cx: &mut Cx) {
        if node_host::bars_pointer(&mut self.tree, &self.laid, ev, self.scale120, cx.now()) {
            self.rebuild(cx);
        } else {
            node_host::bars_frame(&mut self.tree, &mut self.laid, self.scale120, cx);
        }
    }
    /// One step of `--script` in this window: the steps that act on a terminal (`term-text`, `press`/`move`/`release`,
    /// `hover`, `term-menu`, `menu-item`, `menu-close`, `toast`, `wait`); any other step names a part of the hub's window
    /// that this one has not and does nothing.
    fn run_script(&mut self, action: ScriptAction, cx: &mut Cx) -> (usize, u64) {
        match action {
            ScriptAction::Wait(_) => (0, 0),
            ScriptAction::TermText(text) => { self.with_pane(cx, |pane, cx| pane.script_output(text.as_bytes(), cx)); (0, 0) }
            ScriptAction::TermPicture(path) => {
                if let Some(content) = super::script::picture_paste(&path) { self.with_pane(cx, |pane, cx| pane.event(InputEvent::Pasted { board: crate::app::Board::Clipboard, content }, cx)); }
                (0, 0)
            }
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
        // The pointer left the window (a compositor that breaks the grab sends no release): a held button is no longer
        // either side's, as in `Ui`.
        if matches!(ev, InputEvent::PointerLeave) { self.route.let_go(); }
        if matches!(ev, InputEvent::KeyboardFocus(_) | InputEvent::Modifiers(_)) {
            self.with_pane(cx, |pane, cx| pane.event(ev, cx));
            return;
        }
        self.event_inner(ev, cx);
    }
    fn tick(&mut self, now: Instant, cx: &mut Cx) {
        self.players.tick(now, cx);
        self.with_pane(cx, |pane, cx| pane.tick(now, cx));
        node_host::bars_frame(&mut self.tree, &mut self.laid, self.scale120, cx);
    }
    fn timer(&mut self, now: Instant, cx: &mut Cx) {
        if let Some(action) = self.schedule.take_due(now) {
            let marked = node_host::step_marks(cx, |cx| { let _ = self.run_script(action.clone(), cx); });
            node_host::script_done(&action, marked);
        }
        if node_host::node_due(&mut self.pane_due, now) { self.with_pane(cx, |pane, cx| pane.timer(now, cx)); }
        if self.toasts.expire(now) { self.rebuild(cx); }
        node_host::bars_frame(&mut self.tree, &mut self.laid, self.scale120, cx);
    }
    fn dues(&self) -> Dues { Dues::Full(self.due()) }
    /// The window's frame ticks are the films' and the node's, as in `Ui` (`node_host::ticks`).
    fn ticks(&self) -> Dues { node_host::ticks(&self.players, Some(&self.pane), self.tree.bars.tick_due()) }
    fn draw(&mut self, canvas: &mut Canvas<'_>, damage: &[Rect]) {
        let rects: Vec<RectPx> = damage.iter().copied().map(tree_rect).collect();
        let mut painter = CanvasPainter::new(canvas, &mut self.players, Some((self.tree_id, &mut self.pane)), None);
        paint(&self.laid, &self.root, &rects, &mut painter);
    }
    fn attach(&mut self, handle: &LoopHandle<'static, Win>, cx: &mut Cx) {
        self.pictures.attach(handle);
        self.pane.attach(handle, cx);
    }
    fn wake(&mut self, cx: &mut Cx) {
        self.take_pictures(cx);
        self.with_pane(cx, |pane, cx| pane.wake(cx));
    }
    fn accepts_drop(&self, x: f64, y: f64) -> bool { self.menu.is_none() && self.pane.accepts_drop(x, y) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::node_host::ESC;
    use crate::ui::toast;
    use crate::term::Stats;
    use crate::wl::input::TouchPhase;
    use rustam_tree::Point;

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
        // over the word: the menu opens at once; the path's items would come with the worker's answer (none here)
        assert_eq!(labels(&w), ["Copy", "Paste", "Select all"]);
        let item = w.laid.get(menu::menu_key()).expect("the menu is a branch of this window's tree");
        // Centred under the point (the old hub's popover), pushed in at the window's left edge.
        assert!(item.overlay.is_some_and(|o| o.modal) && item.rect.x == 0 && item.rect.y == 8, "{:?}", item.rect);
        assert!(w.laid.get(menu::item_key(2)).is_some(), "its items are laid out");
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
        assert_eq!(labels(&w), ["Copy", "Paste", "Select all"]);
        assert!(w.menu.as_ref().is_some_and(|m| m.items[0].act.is_none()), "Copy is dimmed without a selection");
        // a click on "Select all" through the pointer's route
        let r = w.laid.get(menu::item_key(2)).unwrap().rect;
        press(&mut w, &mut cx, 0x110, f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
        assert!(w.menu.is_none(), "a chosen item closes the menu");
        // the selection is there now: Copy works and puts the text on the clipboard
        w.run_script(ScriptAction::TermMenu(400.0, 200.0), &mut cx);
        assert_eq!(labels(&w), ["Copy", "Paste", "Select all"]);
        cx.take_copies();
        w.run_script(ScriptAction::MenuItem(0), &mut cx);
        let copies = cx.take_copies();
        assert!(copies.iter().any(|(board, text)| *board == crate::app::Board::Clipboard && text.contains("hello world")), "{copies:?}");
    }
    #[test]
    fn the_pointer_over_a_menu_item_is_the_arrow_not_the_terminals_text_bar() {
        let (mut w, mut cx) = window("shape");
        w.run_script(ScriptAction::TermText("hello".into()), &mut cx);
        press(&mut w, &mut cx, RIGHT, 400.0, 200.0);
        let r = w.laid.get(menu::item_key(1)).unwrap().rect;
        cx.take_cursor();
        w.event(InputEvent::PointerMove { x: f64::from(r.x + r.w / 2), y: f64::from(r.y + r.h / 2) }, &mut cx);
        assert_eq!(cx.take_cursor(), Some(rustam_tree::Cursor::Arrow), "the tree names the shape over its own nodes");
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
    /// The pointer goes by `Ui`'s route: a button pressed over the open menu and never released (the compositor broke
    /// the grab: the leave comes without the release) is let go with the leave, so after the menu closes the moves are the
    /// node's again (before, this window kept the button as the tree's and the terminal saw no move until a release).
    #[test]
    fn a_leave_without_the_release_gives_the_pointer_back_to_the_node() {
        let (mut w, mut cx) = window("leave");
        w.run_script(ScriptAction::TermText("hello".into()), &mut cx);
        press(&mut w, &mut cx, RIGHT, 30.0, 8.0);
        let r = w.laid.get(menu::menu_key()).expect("open").rect;
        w.event(InputEvent::PointerButton { x: f64::from(r.x + 2), y: f64::from(r.y + 2), button: 0x110, pressed: true }, &mut cx);
        assert!(w.route.tree_grab, "the press over the menu is the tree's");
        w.event(InputEvent::PointerLeave, &mut cx);
        w.event(InputEvent::Key { raw: 1, keysym: ESC, unshifted: ESC, base: ESC, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert!(w.menu.is_none());
        w.event(InputEvent::PointerEnter { x: 400.0, y: 200.0 }, &mut cx);
        assert!(w.route.over_term && !w.route.tree_grab, "the move is the node's");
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
    /// A picture pasted into the node is saved off the window's loop by `Ui`'s owner (`reader::TermPictures`): nothing goes
    /// to the program in the call (before, the picture was decoded and written right there); its path, a blank after it,
    /// goes in the wake after the loop brought the file; a picture that cannot be read is a toast.
    #[test]
    fn a_pasted_picture_is_saved_off_the_loop_and_its_path_goes_in_when_it_comes() {
        let (mut w, mut cx) = window("picture");
        let dir = crate::ui::test_dir::TestDir::new("at", "picture");
        w.paste_dir = dir.to_path_buf();
        w.pane.record_live();
        let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        w.pictures.attach(&event_loop.handle());
        let png = tiny_skia::Pixmap::new(4, 4).unwrap().encode_png().unwrap();
        w.pane_asked(Ask::Picture { mime: "image/png".into(), bytes: png.clone() }, &mut cx);
        assert!(w.pane.recorded_inputs().is_empty(), "nothing in the call");
        w.pane_asked(Ask::Picture { mime: "image/png".into(), bytes: Vec::new() }, &mut cx);
        let until = Instant::now() + std::time::Duration::from_secs(20);
        while !w.toasts.is_shown() && Instant::now() < until {
            event_loop.dispatch(Some(std::time::Duration::from_millis(100)), &mut ()).unwrap();
            w.wake(&mut cx);
        }
        let files: Vec<_> = std::fs::read_dir(&*dir).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(files.len(), 1);
        assert_eq!(std::fs::read(&files[0]).unwrap(), png, "the bytes as they came");
        assert_eq!(w.pane.recorded_inputs(), vec![format!("{} ", files[0].display()).into_bytes()]);
        assert!(w.toasts.is_shown(), "the empty picture is told");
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
