//! Who inside the window has the keyboard: one value, `Ui::keys`, changed by one function, `Ui::give_keys`.
//!
//! Who owns what:
//! - the holder among the window's own places (the terminal, a part of the reader — its text, its search field, its
//!   composer —, the search field, the list of its results, a place of the questions panel, the overview page's field, or
//!   none of them — the window's own nodes): `Ui::keys`, a `Holder`. Every "does X have the keyboard" of those places is
//!   read from it (`term_keys`, `reader_focus`, `search_keys`, `ask_keys`, the fields' frames and carets, the panel's
//!   highlighted place); none of them keeps a flag of its own. The reader's tab remembers the part it had when it gave the
//!   keyboard up (`reader::Host::remember`); that memory is read only when the tab takes the keyboard again (`tab_keys`);
//! - the layers that take the keyboard whole while they are open: a dialog (`Ui::dialog`) and a menu or popup (`Ui::menu`,
//!   the account and usage popups, the icon, move and quick reference choosers, the gallery). Their being open is their
//!   own state; under them the holder stays as it was and has the keyboard again when they close (`Ui::keyboard`);
//! - the change: `give_keys` runs the exit of the place that had it (a questions field writes its drafts, a dictation
//!   into it ends) and stores the new holder. What the change needs the loop for runs where the event ends, in
//!   `sync_keys`: the overview's field that lost the keyboard is left and saved, the input method is let go and placed
//!   again for the new holder, the window is laid out with it, and the terminal node is told its focus.
//!
//! The text of the overview's field lives while it is edited in `Ui.overview.edit` (`overview.rs`); the field has the
//! keyboard exactly while `keys` is `Holder::Overview`.
use super::Ui;
use super::ask::Spot;
use super::reader::Focus;
use crate::app::{Content, Cx};
use crate::wl::input::InputEvent;

/// The holder of the keyboard among the window's own places.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Holder {
    /// None of the places below: the window's own nodes (the tree's focus walk by Tab through the lists' rows, a press on a
    /// list, the reports' text). Typing goes nowhere.
    #[default]
    Window,
    /// The terminal node of the shown session. Only while there is one: without a node the holder is `Window`.
    Terminal,
    /// A part of the open reader: its text, its search field or its composer. Only while a reader is open. The part it had
    /// when it gave the keyboard up is its tab's memory (`reader::Host::remembered`): the tab shown again takes it there.
    Reader(Focus),
    /// The search field over the project column.
    Search,
    /// The list of the search's results (Tab from the field, as GTK's focus went from the old hub's GtkSearchEntry to its
    /// GtkListBox).
    Results,
    /// A place of the questions panel.
    Questions(Spot),
    /// The field of the overview page being edited (its title or its summary).
    Overview,
    /// The editor of the draft panel at the bottom of the window (`draft.rs`). Only while the panel is open.
    Draft,
}

/// Who takes the next key: a layer open over the window, or the holder under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keyboard {
    /// An open dialog: it is modal and takes every key.
    Dialog,
    /// An open menu or popup (a field's menu over a dialog too).
    Popup,
    /// No layer is open: the holder has it.
    Has(Holder),
}

impl Ui {
    /// The one change of the holder: the exit of the place that had the keyboard, then the new holder. The terminal is
    /// given it only while there is a node; without one the holder stays as it is.
    pub(super) fn give_keys(&mut self, to: Holder) {
        if to == Holder::Terminal && self.pane.is_none() { return; }
        if matches!(to, Holder::Reader(_)) && !self.reader.is_open() { return; }
        if to == Holder::Draft && !self.drafts.is_open() { return; }
        if self.layer_open { self.layer_touched = true; }
        let from = self.keys;
        if from == to { return; }
        // The questions panel's own exit and entry (`ask.rs`).
        if let Holder::Questions(spot) = from { self.ask_left(spot); } else if matches!(to, Holder::Questions(_)) { self.ask_entered(); }
        // A dictation into the draft editor ends with its keyboard; one held over from elsewhere ends as the editor takes it.
        if from == Holder::Draft || to == Holder::Draft { self.voice_cancel(); }
        // The reader that gives the keyboard up remembers where it had it, for its tab.
        if let (Holder::Reader(focus), false) = (from, matches!(to, Holder::Reader(_))) { self.reader.remember(focus); }
        self.keys = to;
        self.keys_left = if to == Holder::Window { Some(from) } else { None };
        // The focus the window's walk shows is the keyboard's place only while the walk holds it (GTK draws the ring of
        // the one focused widget): another holder takes the ring away; Tab shows it again (`TreeState::focus_visible`).
        if to != Holder::Window { self.state.tree.focus_visible = false; }
    }
    /// Tab or Shift+Tab that the holder let go (the search field, the list of its results, the overview's field): the
    /// window's walk takes the keyboard and goes on from the holder's node, as GTK's focus chain goes on from the focused
    /// entry. The other holders keep what they had.
    pub(super) fn walk_keys(&mut self) {
        let from = match self.keys {
            Holder::Search | Holder::Results => Some(self.search_walk_from()),
            Holder::Overview => self.overview_field(),
            Holder::Window | Holder::Terminal | Holder::Reader(_) | Holder::Questions(_) | Holder::Draft => None,
        };
        let Some(from) = from else { return };
        self.state.tree.focus = Some(from);
        self.give_keys(Holder::Window);
    }
    /// The reader's part that has the keyboard, when the open reader holds it.
    pub(super) fn reader_focus(&self) -> Option<Focus> { if let Holder::Reader(focus) = self.keys { Some(focus) } else { None } }
    /// The reader's part `to` takes the keyboard (a click on it, Ctrl+F, Esc, a key that moves it). True when that is a change.
    /// The composer taken from another place has its caret at the end; a press in it puts the caret under the pointer after.
    pub(super) fn reader_keys(&mut self, to: Focus) -> bool {
        let before = self.keys;
        self.give_keys(Holder::Reader(to));
        if self.keys == before { return false; }
        if to == Focus::Compose { self.reader.compose_entered(); }
        true
    }
    /// The shown tab takes the keyboard, as the old hub's selected page did (`focus_page` → `focus_target`): its terminal, or
    /// the open reader at the part its tab remembers. A reader that has it keeps its part.
    pub(super) fn tab_keys(&mut self) {
        if self.pane.is_some() { self.give_keys(Holder::Terminal); }
        else if self.reader_focus().is_none() { let to = self.reader.remembered(); self.give_keys(Holder::Reader(to)); }
    }
    /// A place gives the keyboard up without naming who takes it (a press outside its field, a field or a panel that no
    /// longer stands, Esc in the empty search field): the shown tab takes it, so the next key goes to the session without
    /// a click into it; the window's own nodes take it only when no tab is shown. What it was taken from is remembered
    /// for a layer the same press opens (`layer_gives_keys_back`).
    pub(super) fn rest_keys(&mut self) {
        let from = self.keys;
        self.tab_keys();
        if self.keys == from { self.give_keys(Holder::Window); } else { self.keys_left = Some(from); }
    }
    /// The terminal loses the keyboard to the window's own nodes (a press on the reports' text); any other holder keeps it.
    pub(super) fn keys_off_terminal(&mut self) {
        if self.keys == Holder::Terminal { self.give_keys(Holder::Window); }
    }
    /// The terminal has the keyboard among the window's places (a dialog over it may still take the keys).
    pub(super) fn term_keys(&self) -> bool { self.keys == Holder::Terminal }
    /// The place of the questions panel that has the keyboard.
    pub(super) fn ask_spot(&self) -> Option<Spot> { if let Holder::Questions(spot) = self.keys { Some(spot) } else { None } }
    /// Who takes the next key, the layers first, in the order `event_inner` asks them.
    pub(crate) fn keyboard(&self) -> Keyboard {
        if self.dialog.is_some() { return if self.menu.is_some() { Keyboard::Popup } else { Keyboard::Dialog }; }
        if self.menu.is_some() || self.chrome_open() || self.icon_picker.is_open() || self.move_picker.is_open() || self.quick.is_open() || self.gallery.is_open() {
            return Keyboard::Popup;
        }
        Keyboard::Has(self.keys)
    }
    /// Where an event ends: what the change of the holder needs the loop for. The overview's field that lost the keyboard
    /// is left and saved (as the old hub's field saved when it lost the focus); a new holder lets the input method go and
    /// the window is laid out with it (its frame, its caret, the input method at its caret); the terminal node is told
    /// whether it has the keyboard, which it has only when the window has it, the terminal holds it and no dialog is over it.
    /// The terminal that loses the keyboard is told before the layout, so its letting go of the input method comes
    /// before the new holder's field places it (hour-crit-05 B5); the terminal that gets it is told after, so its input
    /// method comes after the layout's.
    pub(super) fn sync_keys(&mut self, cx: &mut Cx) {
        self.layer_gives_keys_back();
        let left = self.keys != Holder::Overview && self.end_edit(true, cx);
        // Under a layer (a dialog, a menu, a popup) the terminal keeps the holder's place but not the node's focus.
        let focused = self.win_focus && self.pane.is_some() && self.keyboard() == Keyboard::Has(Holder::Terminal);
        if !focused { self.tell_pane_focus(false, cx); }
        if left || self.keys_told != self.keys {
            self.keys_told = self.keys;
            cx.ime(None);
            self.rebuild(cx);
        }
        if focused { self.tell_pane_focus(true, cx); }
    }
    /// A layer that took the keyboard whole (a popup or a dialog) has closed, by any door (a click aside, Esc, an item, the
    /// button again, the window losing the keyboard): the keyboard goes back to the terminal or the reader part that had it
    /// before the layer opened, unless the closing gave it to a place of its own (a field, a dialog, the new session's
    /// terminal), which shows as a holder other than the window's nodes. The press on the button that opens a layer takes
    /// the keyboard off the terminal before the layer is there (the layer opens on the release), so what the layer gives
    /// back is what that press took (`keys_left`, alive until the gesture ends) or else the holder at its opening.
    /// Runs at the end of every event, timer and wake-up, so no door is missed.
    fn layer_gives_keys_back(&mut self) {
        if !matches!(self.keyboard(), Keyboard::Has(_)) {
            if !self.layer_open { self.layer_back = self.keys_left.unwrap_or(self.keys); self.layer_touched = false; }
            self.layer_open = true;
            self.keys_left = None;
            return;
        }
        // Any place that still stands: the overview's field (saved when it lost the keyboard) and the questions panel's
        // places (their drafts were written) are not taken back into an edit.
        let stands = match self.layer_back {
            Holder::Terminal | Holder::Reader(_) => true,
            Holder::Search | Holder::Results => self.laid.get(super::search::field_key()).is_some(),
            Holder::Draft => self.drafts.is_open(),
            Holder::Window | Holder::Questions(_) | Holder::Overview => false,
        };
        if std::mem::take(&mut self.layer_open) && !std::mem::take(&mut self.layer_touched) && stands { self.give_keys(self.layer_back); }
        // The gesture that took the keyboard opened no layer and is over once its button is up.
        if !self.route.grab && !self.route.tree_grab { self.keys_left = None; }
    }
    /// The terminal node is told whether it has the keyboard, once per change.
    fn tell_pane_focus(&mut self, focused: bool, cx: &mut Cx) {
        if focused == self.pane_focus_told { return; }
        self.pane_focus_told = focused;
        self.with_pane(cx, |pane, cx| pane.event(InputEvent::KeyboardFocus(focused), cx));
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::sync::Arc;
    use crate::app::Size;
    use crate::ui::menu::{Act, Target};
    use crate::ui::model::Model;
    use crate::ui::view::{TERM_VIEW, project_key};
    use crate::ui::{ScriptAction, UiStats};
    use crate::wl::input::Modifiers;
    use rustam_tree::Key;

    /// Who takes the next key, after checking that no two of the window's places think they have it: the terminal, the
    /// search field, its results, the questions panel, the overview's field. The terminal node was told it has the
    /// keyboard exactly when it takes the next key; the search field is drawn with the keyboard exactly when it has it.
    pub(in crate::ui) fn one_holder(ui: &Ui) -> Keyboard {
        let places = [("terminal", ui.term_keys()), ("reader", ui.reader_focus().is_some()), ("search", ui.keys == Holder::Search), ("results", ui.keys == Holder::Results), ("questions", ui.ask_keys()), ("overview", ui.overview.editing()), ("draft", ui.keys == Holder::Draft)];
        let holding: Vec<_> = places.iter().filter(|(_, has)| *has).map(|(name, _)| *name).collect();
        assert!(holding.len() <= 1, "more than one place has the keyboard: {holding:?}");
        assert_eq!(ui.overview.editing(), ui.keys == Holder::Overview, "the overview's field is edited exactly while it holds the keyboard");
        assert!(ui.keys != Holder::Terminal || ui.pane.is_some(), "the terminal holds the keyboard only with a node");
        assert!(ui.reader_focus().is_none() || ui.reader.is_open(), "a part of the reader holds the keyboard only with a reader open");
        let keyboard = ui.keyboard();
        assert_eq!(ui.pane_focus_told, ui.win_focus && keyboard == Keyboard::Has(Holder::Terminal), "the node's focus follows the holder");
        let framed = ui.laid.get(crate::ui::search::field_key()).is_some() && crate::ui::search::field_node(&ui.search, ui.keys == Holder::Search).style.stroke.is_some();
        assert_eq!(framed, ui.keys == Holder::Search, "the search field's frame follows the holder");
        keyboard
    }
    impl Ui {
        /// The reader's part that has the keyboard; the reader must hold it (one place at a time: `one_holder`).
        pub(in crate::ui) fn reader_holds(&self) -> Focus {
            one_holder(self);
            self.reader_focus().unwrap_or_else(|| panic!("the reader does not hold the keyboard: {:?}", self.keys))
        }
    }
    struct Rig { ui: Ui, cx: Cx }
    fn rig() -> Rig {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.event(InputEvent::KeyboardFocus(true), &mut cx);
        ui.run_script(ScriptAction::SelectSession(14), &mut cx);
        ui.sync_keys(&mut cx);
        assert!(ui.pane.is_some(), "the sample's session 14 has a terminal");
        Rig { ui, cx }
    }
    fn key(r: &mut Rig, keysym: u32, mods: Modifiers) {
        let unshifted = if (0x41..=0x5a).contains(&keysym) { keysym + 0x20 } else { keysym };
        let text = (0x20..0x7f).contains(&keysym).then(|| char::from_u32(keysym).map(String::from)).flatten().filter(|_| !mods.ctrl);
        r.ui.event(InputEvent::Key { raw: 9, keysym, unshifted, base: unshifted, keypad: false, text, mods, pressed: true, repeat: false }, &mut r.cx);
        r.ui.event(InputEvent::Key { raw: 9, keysym, unshifted, base: unshifted, keypad: false, text: None, mods, pressed: false, repeat: false }, &mut r.cx);
    }
    fn plain(r: &mut Rig, keysym: u32) { key(r, keysym, Modifiers::default()); }
    fn ctrl() -> Modifiers { Modifiers { ctrl: true, ..Modifiers::default() } }
    fn click(r: &mut Rig, k: Key) {
        let b = r.ui.laid.get(k).unwrap_or_else(|| panic!("{k:?} is not laid out")).rect;
        let (x, y) = (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2));
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut r.cx);
    }
    const TERMINAL: Keyboard = Keyboard::Has(Holder::Terminal);
    /// The window's own nodes have the keyboard, as after Tab out of the search field: the state the Tab walk starts from
    /// (a press on a row or a button no longer puts the keyboard there: it leaves it with the terminal).
    fn into_the_walk(r: &mut Rig) {
        r.ui.give_keys(Holder::Window);
        r.ui.sync_keys(&mut r.cx);
    }

    /// hour-crit-05 B5: the field that takes the keyboard from the terminal keeps the input method — the terminal lets it
    /// go before the layout places it at the field's caret, not after.
    #[test]
    fn the_field_that_takes_the_keyboard_from_the_terminal_keeps_the_input_method() {
        let mut r = rig();
        assert_eq!(one_holder(&r.ui), TERMINAL);
        r.cx.take_ime();
        key(&mut r, 0x46, Modifiers { shift: true, ..ctrl() });
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Search), "Ctrl+Shift+F");
        assert!(matches!(r.cx.take_ime(), Some(Some(_))), "the input method stands at the search field's caret");
    }

    /// Every way the keyboard moves between the terminal, the search field, its results and the window's own nodes leaves
    /// exactly one of them with it: Ctrl+Shift+F, Tab, Shift+Tab, Esc, Ctrl+Tab, a click in the terminal, a click on a list.
    #[test]
    fn every_move_of_the_keyboard_leaves_it_with_exactly_one_place() {
        let mut r = rig();
        assert_eq!(one_holder(&r.ui), TERMINAL, "the chosen row's terminal");
        key(&mut r, 0x46, Modifiers { shift: true, ..ctrl() });
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Search), "Ctrl+Shift+F");
        plain(&mut r, 0x73);
        plain(&mut r, 0xff09);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Results), "Tab: the results");
        key(&mut r, 0xff09, Modifiers { shift: true, ..Modifiers::default() });
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Search), "Shift+Tab: the field again");
        plain(&mut r, 0xff1b);
        plain(&mut r, 0xff1b);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Terminal), "Esc clears, Esc again gives the field up to the shown tab");
        click(&mut r, TERM_VIEW);
        assert_eq!(one_holder(&r.ui), TERMINAL, "a click in the terminal");
        click(&mut r, project_key(0));
        assert_eq!(one_holder(&r.ui), TERMINAL, "a click on the project list leaves the keyboard with the terminal");
        into_the_walk(&mut r);
        key(&mut r, 0x46, Modifiers { shift: true, ..ctrl() });
        key(&mut r, 0xfe20, Modifiers { shift: true, ..ctrl() });
        assert_eq!(r.ui.state.selected_session, Some(13));
        assert_eq!(one_holder(&r.ui), TERMINAL, "Ctrl+Shift+Tab from the field: the row before, its terminal");
        assert!(!r.cx.take_quit());
    }
    /// The nodes drawn with the ring of the shown focus (`Item::ring`).
    fn ringed(ui: &Ui) -> Vec<Key> { ui.laid.items.iter().filter(|i| i.ring.is_some()).map(|i| i.key).collect() }
    /// The focus the window's walk moved is drawn as GTK's `:focus-visible`: Tab puts the ring (libadwaita's 2 px outline
    /// of the accent at half opacity) on the one node with the focus — a row of a list, a button of the bar — and a
    /// press of the pointer, or another holder of the keyboard, takes it away; Tab shows it again.
    #[test]
    fn the_walk_of_tab_shows_its_focus_as_a_ring_that_a_click_takes_away() {
        let mut r = rig();
        assert!(ringed(&r.ui).is_empty(), "no ring at the start");
        click(&mut r, project_key(0));
        into_the_walk(&mut r);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Window));
        assert!(ringed(&r.ui).is_empty(), "a click on a row: no ring, as GTK after a click");
        plain(&mut r, 0xff09);
        let focus = r.ui.state.tree.focus.expect("Tab moved the focus");
        assert_eq!(ringed(&r.ui), [focus], "Tab: the ring on the focused node alone");
        let ring = r.ui.laid.get(focus).and_then(|i| i.ring).expect("its ring");
        assert_eq!((ring.stroke.width, ring.stroke.color.a, ring.outset), (2.0, 128, 0), "libadwaita's outline: 2 px, the accent at 50 %, inside the edge");
        // The chosen project's row is filled with the accent: its ring is libadwaita's light one on a coloured ground,
        // inside its edge (p-crit4 C1); the next row's is the accent's, inside its edge.
        while r.ui.state.tree.focus != Some(project_key(0)) { plain(&mut r, 0xff09); }
        let on_accent = r.ui.laid.get(project_key(0)).and_then(|i| i.ring).expect("the chosen row's ring");
        assert_eq!((on_accent.stroke, on_accent.outset), (crate::ui::widgets::focus_ring_on_accent(), 0), "light, inside the accent");
        plain(&mut r, 0xff09);
        assert_eq!(r.ui.state.tree.focus, Some(project_key(1)));
        assert_eq!(r.ui.laid.get(project_key(1)).and_then(|i| i.ring).map(|ring| ring.outset), Some(0), "inside a plain row");
        click(&mut r, project_key(0));
        into_the_walk(&mut r);
        assert!(ringed(&r.ui).is_empty(), "a click takes the ring away");
        // The walk goes on over the rows to the bar's buttons; each step rings only its node.
        use super::super::bar::Tool;
        let tool = [Tool::Rename, Tool::Read, Tool::ShowLocation, Tool::CopyReference].into_iter().map(Tool::key)
            .find(|k| r.ui.laid.get(*k).is_some_and(|i| !i.behave.disabled)).expect("a working button of the bar");
        let mut seen = Vec::new();
        for _ in 0..200 {
            plain(&mut r, 0xff09);
            let at = r.ui.state.tree.focus.expect("a stop");
            assert_eq!(ringed(&r.ui), [at], "one ring a step");
            seen.push(at);
            if at == tool { break; }
        }
        assert_eq!(seen.last(), Some(&tool), "the bar's button is a stop of the walk, as a GtkButton");
        assert!(seen.iter().any(|k| r.ui.model.sessions.iter().any(|s| crate::ui::view::session_key(s.id) == *k)), "and so is a row of the session list");
        // Another holder takes the ring: the terminal clicked, Ctrl+Shift+F to the search field.
        click(&mut r, TERM_VIEW);
        assert_eq!(one_holder(&r.ui), TERMINAL);
        assert!(ringed(&r.ui).is_empty(), "the terminal has the keyboard: no ring");
        click(&mut r, project_key(0));
        into_the_walk(&mut r);
        plain(&mut r, 0xff09);
        assert_eq!(ringed(&r.ui).len(), 1);
        key(&mut r, 0x46, Modifiers { shift: true, ..ctrl() });
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Search));
        assert!(ringed(&r.ui).is_empty(), "the search field has the keyboard: its own frame, no ring");
        // Tab out of the empty field: the walk has the keyboard and shows where.
        key(&mut r, 0xff09, Modifiers { shift: true, ..Modifiers::default() });
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Window));
        assert_eq!(ringed(&r.ui).len(), 1, "Shift+Tab out of the field: the ring where the walk went");
    }
    /// The search field is a stop of the window's walk, as GTK's entry is: the walk that reaches it gives it the keyboard
    /// (its frame is libadwaita's focus outline, no ring of the walk), and Tab or Shift+Tab out of it goes on from it.
    #[test]
    fn the_walk_goes_into_the_search_field_and_on_from_it() {
        let field = crate::ui::search::field_key();
        let mut r = rig();
        click(&mut r, project_key(0));
        into_the_walk(&mut r);
        for _ in 0..100 {
            if one_holder(&r.ui) == Keyboard::Has(Holder::Search) { break; }
            key(&mut r, 0xfe20, Modifiers { shift: true, ..Modifiers::default() });
        }
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Search), "Shift+Tab from the rows reaches the field");
        assert_eq!(r.ui.state.tree.focus, Some(field));
        assert!(ringed(&r.ui).is_empty(), "the field has the keyboard: its own frame, no ring");
        assert_eq!(crate::ui::search::field_node(&r.ui.search, r.ui.keys == Holder::Search).style.stroke, Some(crate::ui::widgets::focus_ring()), "libadwaita's entry:focus-within outline");
        plain(&mut r, 0x61);
        assert_eq!(r.ui.search.query(), "a", "typing goes into it");
        plain(&mut r, 0xff08);
        // Tab (no results with no query): the walk takes the keyboard and steps on from the field, not from anywhere else.
        plain(&mut r, 0xff09);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Window));
        let next = r.ui.state.tree.focus.expect("a stop");
        assert_ne!(next, field);
        assert_eq!(ringed(&r.ui), [next], "the ring on the stop after the field");
        key(&mut r, 0xfe20, Modifiers { shift: true, ..Modifiers::default() });
        assert_eq!((one_holder(&r.ui), r.ui.state.tree.focus), (Keyboard::Has(Holder::Search), Some(field)), "Shift+Tab: back into the field");
        key(&mut r, 0xfe20, Modifiers { shift: true, ..Modifiers::default() });
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Window), "Shift+Tab out of it");
        let before = r.ui.state.tree.focus.expect("a stop");
        assert_ne!(before, field);
        plain(&mut r, 0xff09);
        assert_eq!((one_holder(&r.ui), r.ui.state.tree.focus), (Keyboard::Has(Holder::Search), Some(field)), "and Tab into it again");
    }
    /// Enter and Space on the node the walk shows the focus on do what a click on it does, as GTK's `activate` keys of a
    /// GtkListBoxRow and a GtkButton; a focus a click took the ring from (not shown) is not activated.
    #[test]
    fn enter_and_space_on_the_focus_of_the_walk_click_it() {
        let selected = |r: &Rig, id: u64| r.ui.laid.get(project_key(id)).is_some_and(|i| i.behave.selected);
        let mut r = rig();
        click(&mut r, project_key(0));
        into_the_walk(&mut r);
        assert!(selected(&r, 0));
        while r.ui.state.tree.focus != Some(project_key(1)) { plain(&mut r, 0xff09); }
        assert!(!selected(&r, 1), "the walk only moves the focus");
        plain(&mut r, 0xff0d);
        assert!(selected(&r, 1) && !selected(&r, 0), "Enter: the focused row is chosen, as a click on it");
        // Space on the next row; the focus is still shown on it.
        click(&mut r, project_key(0));
        into_the_walk(&mut r);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Window), "the window's nodes have the keyboard");
        plain(&mut r, 0xff09);
        while r.ui.state.tree.focus != Some(project_key(1)) { plain(&mut r, 0xff09); }
        plain(&mut r, 0x20);
        assert!(selected(&r, 1), "Space: the same");
        // A click takes the ring away: Enter does not activate the focus no one sees.
        click(&mut r, project_key(0));
        into_the_walk(&mut r);
        assert!(ringed(&r.ui).is_empty() && r.ui.state.tree.focus.is_some());
        plain(&mut r, 0xff0d);
        assert!(selected(&r, 0) && !selected(&r, 1), "no ring: Enter clicks nothing");
        // With a modifier it is not an activation (Shift+Enter, Ctrl+Space belong to others).
        plain(&mut r, 0xff09);
        let focus = r.ui.state.tree.focus.expect("a stop");
        key(&mut r, 0xff0d, Modifiers { shift: true, ..Modifiers::default() });
        assert_eq!(r.ui.state.tree.focus, Some(focus));
        assert!(ringed(&r.ui) == [focus], "Shift+Enter: nothing clicked, the ring stays");
    }
    /// A dialog takes the keyboard whole while it is open and the terminal node is told it has none; closed (Esc), the
    /// holder under it has it again. Opened from the search field, the field has it again after the dialog.
    #[test]
    fn a_dialog_takes_the_keyboard_whole_and_gives_it_back_to_the_holder_under_it() {
        let mut r = rig();
        r.ui.run_act(Act::Rename, Target::Session(14), &mut r.cx);
        r.ui.sync_keys(&mut r.cx);
        assert_eq!(one_holder(&r.ui), Keyboard::Dialog, "the dialog");
        assert_eq!(r.ui.keys, Holder::Terminal, "the holder under it stays");
        plain(&mut r, 0xff1b);
        assert!(r.ui.dialog.is_none());
        assert_eq!(one_holder(&r.ui), TERMINAL, "Esc closes it: the terminal again");
        key(&mut r, 0x46, Modifiers { shift: true, ..ctrl() });
        r.ui.run_act(Act::Rename, Target::Session(14), &mut r.cx);
        r.ui.sync_keys(&mut r.cx);
        assert_eq!(one_holder(&r.ui), Keyboard::Dialog);
        plain(&mut r, 0xff1b);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Search), "the field again");
    }
    fn click_at(r: &mut Rig, x: f64, y: f64, button: u32) {
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button, pressed: false }, &mut r.cx);
    }
    fn centre(r: &Rig, k: Key) -> (f64, f64) { let b = r.ui.laid.get(k).unwrap_or_else(|| panic!("{k:?} is not laid out")).rect; (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2)) }
    /// Every way of opening a layer from the terminal, closed by every way: the keyboard is the terminal's again, and a
    /// key typed right after goes to it. The press that opens the layer takes the keyboard off the terminal first (a press
    /// outside it), as the owner saw: the layer must give it back whichever door closes it.
    #[test]
    fn a_layer_closed_by_any_door_gives_the_keyboard_back_to_the_terminal() {
        type Open = fn(&mut Rig);
        let openers: [(&str, Open); 5] = [
            ("usage ring", |r| { let (x, y) = centre(r, crate::ui::usage::ring_key()); click_at(r, x, y, 0x110); assert!(r.ui.usage.open); }),
            ("account bar", |r| { let (x, y) = centre(r, crate::ui::account::bar_key()); click_at(r, x, y, 0x110); assert!(r.ui.account.open); }),
            ("row menu", |r| { let (x, y) = centre(r, project_key(0)); click_at(r, x, y, 0x111); assert!(r.ui.menu.is_some()); }),
            ("quick reference", |r| { key(r, 0x52, Modifiers { shift: true, ..ctrl() }); assert!(r.ui.quick.is_open()); }),
            ("rename dialog", |r| { r.ui.run_act(Act::Rename, Target::Session(14), &mut r.cx); assert!(r.ui.dialog.is_some()); }),
        ];
        // Closers: Esc; a click aside on the window's blank margin; the opener's own button again (where it has one).
        let closers: [(&str, Open); 2] = [
            ("Esc", |r| plain(r, 0xff1b)),
            ("click aside", |r| click_at(r, 1.0, 1.0, 0x110)),
        ];
        for (opening, open) in openers {
            for (closing, close) in closers {
                let mut r = rig();
                assert_eq!(one_holder(&r.ui), TERMINAL);
                open(&mut r);
                assert!(!matches!(r.ui.keyboard(), Keyboard::Has(_)), "{opening}: a layer is open");
                close(&mut r);
                if r.ui.dialog.is_some() { plain(&mut r, 0xff1b); }
                assert_eq!(one_holder(&r.ui), TERMINAL, "{opening} closed by {closing}: the terminal has the keyboard again");
                assert!(r.ui.pane_focus_told, "{opening} closed by {closing}: the node knows it has the keyboard");
            }
        }
        // The ring and the bar closed by a second press on themselves.
        for opener in [crate::ui::usage::ring_key(), crate::ui::account::bar_key()] {
            let mut r = rig();
            let (x, y) = centre(&r, opener);
            click_at(&mut r, x, y, 0x110);
            assert!(!matches!(r.ui.keyboard(), Keyboard::Has(_)));
            let (x, y) = centre(&r, opener);
            click_at(&mut r, x, y, 0x110);
            assert_eq!(one_holder(&r.ui), TERMINAL, "the button pressed again: the terminal has the keyboard");
        }
    }
    /// The keyboard is given back only to the place that had it, whichever it was (the terminal, a field), and never over
    /// a new holder: the window's own nodes that had it (the walk of Tab) keep it, and a layer whose closing opened a
    /// field leaves the field with it.
    #[test]
    fn a_layer_gives_the_keyboard_back_only_to_who_had_it_and_never_over_a_new_holder() {
        // No popup at all: a press aside from the field that holds the keyboard gives it to the shown tab, not to nobody.
        let mut r = rig();
        key(&mut r, 0x46, Modifiers { shift: true, ..ctrl() });
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Search));
        click_at(&mut r, 1.0, 1.0, 0x110);
        assert_eq!(one_holder(&r.ui), TERMINAL, "a press on the margin: the search field gives the keyboard to the terminal");
        assert!(r.ui.pane_focus_told, "and the node knows it has the keyboard");
        // The search field had it before the popup opened: it has it again once the popup is closed.
        let mut r = rig();
        key(&mut r, 0x46, Modifiers { shift: true, ..ctrl() });
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Search));
        let (x, y) = centre(&r, crate::ui::usage::ring_key());
        click_at(&mut r, x, y, 0x110);
        assert!(r.ui.usage.open);
        plain(&mut r, 0xff1b);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Search), "the field had it before the popup: the field again");
        // The window's nodes had it (the Tab walk out of the field): they have it after the popup.
        plain(&mut r, 0xff09);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Window), "Tab leaves the field for the walk");
        let (x, y) = centre(&r, crate::ui::usage::ring_key());
        click_at(&mut r, x, y, 0x110);
        plain(&mut r, 0xff1b);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Terminal), "a press ends the walk of Tab: the shown tab has it after the popup");
        // A closing that opens a field leaves the field with it.
        let mut r = rig();
        let (x, y) = centre(&r, crate::ui::usage::ring_key());
        click_at(&mut r, x, y, 0x110);
        key(&mut r, 0x46, Modifiers { shift: true, ..ctrl() });
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Search), "Ctrl+Shift+F over the popup closes it and opens the search: the field has it");
    }
    /// A press outside the terminal that takes no keyboard itself leaves the keyboard with the terminal: the action runs and
    /// the next key goes to the session (the owner's "extra click into the input area"). A press on the blank margin, on
    /// each divider, on the bar's icon button and on the Questions and Reports toggles.
    #[test]
    fn a_press_on_a_plain_thing_leaves_the_keyboard_with_the_terminal() {
        use crate::ui::bar::Tool;
        let things: [(&str, Key); 4] = [
            ("copy reference", Tool::CopyReference.key()), ("project divider", Key::from_text("project-divider")),
            ("session divider", Key::from_text("session-divider")), ("reports toggle", crate::ui::report::button_key()),
        ];
        let mut r = rig();
        click_at(&mut r, 1.0, 1.0, 0x110);
        assert_eq!(one_holder(&r.ui), TERMINAL, "the blank margin");
        for (what, k) in things {
            let mut r = rig();
            let (x, y) = centre(&r, k);
            click_at(&mut r, x, y, 0x110);
            assert!(r.ui.dialog.is_none() && r.ui.menu.is_none(), "{what}: no layer");
            assert_eq!(one_holder(&r.ui), TERMINAL, "{what}: the terminal still has the keyboard");
            assert!(r.ui.term_keys() && r.ui.pane_focus_told, "{what}: the next key goes to the session");
        }
        // The Questions toggle opens a panel whose first field takes the keyboard itself (the one place where a button's
        // press does): then the toggle again closes the panel and the keyboard is the terminal's.
        let mut r = rig();
        click(&mut r, crate::ui::ask::button_key());
        assert!(r.ui.ask_keys(), "the panel's field has it while the panel shows");
        click(&mut r, crate::ui::ask::button_key());
        assert_eq!(one_holder(&r.ui), TERMINAL, "the panel closed: the terminal");
    }
    /// A click on a session row ends with that session's terminal holding the keyboard, and one on a project row leaves it
    /// where it was; Tab goes to the terminal while it holds the keyboard and walks the window's nodes after the search
    /// field gave them the keyboard.
    #[test]
    fn a_session_row_ends_with_its_terminal_and_the_tab_walk_starts_from_the_field() {
        let mut r = rig();
        click(&mut r, project_key(0));
        assert_eq!(one_holder(&r.ui), TERMINAL, "a click on the shown session's project row leaves the keyboard with the terminal");
        let before = r.ui.state.tree.focus;
        plain(&mut r, 0xff09);
        assert_eq!(r.ui.state.tree.focus, before, "Tab with the terminal holding the keyboard is the session's, not the walk's");
        // The walk: out of the search field.
        key(&mut r, 0x46, Modifiers { shift: true, ..ctrl() });
        plain(&mut r, 0xff09);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Window), "Tab out of the field: the walk");
        plain(&mut r, 0xff09);
        assert!(r.ui.state.tree.focus.is_some(), "the walk moves its focus");
        // A click on the row of another session with a terminal: that session's terminal has the keyboard.
        let (id, key_of) = [13u64, 14, 15].into_iter().map(|id| (id, crate::ui::view::session_key(id))).find(|(id, k)| r.ui.state.selected_session != Some(*id) && r.ui.laid.get(*k).is_some()).expect("another session row on screen");
        click(&mut r, key_of);
        assert_eq!(r.ui.state.selected_session, Some(id), "the row is chosen");
        assert!(r.ui.pane.is_some(), "it has a node");
        assert_eq!(one_holder(&r.ui), TERMINAL, "the chosen session's terminal holds the keyboard");
    }
    /// Losing the window's keyboard takes it from the search field (the old hub's entry lost its focus with the window);
    /// the terminal keeps it inside the window and is told the window has none.
    #[test]
    fn the_window_losing_the_keyboard_leaves_one_holder() {
        let mut r = rig();
        r.ui.event(InputEvent::KeyboardFocus(false), &mut r.cx);
        assert_eq!(one_holder(&r.ui), TERMINAL);
        assert!(!r.ui.pane_focus_told, "the node knows the window has no keyboard");
        r.ui.event(InputEvent::KeyboardFocus(true), &mut r.cx);
        key(&mut r, 0x46, Modifiers { shift: true, ..ctrl() });
        r.ui.event(InputEvent::KeyboardFocus(false), &mut r.cx);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Terminal), "the search field gives it up to the shown tab");
    }
}
