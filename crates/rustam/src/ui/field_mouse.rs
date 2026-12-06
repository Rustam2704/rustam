//! The left button in the window's one-line fields, as a GtkEntry (GTK 4 `GtkText`) of the old hub takes it: a press puts the
//! caret at the place under the pointer in the text as it is drawn (scrolled while the field has the keyboard), and gives the
//! field the keyboard without selecting its text (`gtk_text_click_gesture_pressed`: the focus of a click does not select all);
//! Shift+press carries the selection there; two presses select the word, three the whole text; a drag with the button held
//! carries the selection on by the unit of the press to the place under the pointer — past the field's edge too, and the text
//! scrolls after the caret there (`gtk_text_adjust_scroll`), at each move of the pointer (GtkText has no timer for it either).
//! When the button goes up, what is selected goes to the primary selection.
//!
//! The fields: the dialogs' (`dialog::field_n_key`), the search of the project column, the overview's title while it is
//! edited, the search field of Quick reference, the icon chooser's two fields and the search of "Move to project…". The reader's
//! search field keeps its own pointer next to its editor (`reader::glue`); the fields of lines (the composer, the overview's
//! summary) keep a text view's (`reader::ViewPointer`) and read Shift from here. The clicks, the units and the drag are the one
//! logic of every field of the window (`reader::FieldPointer`), the place under the point is the one hit-test of the drawn
//! text (`reader::field_pos`); this module only says which field a press is in and where its editor is.
//!
//! Owner of the state: `FieldMouse` (one gesture at a time in the window): the pointer's clicks and press, the field the press
//! was in, and Shift as the last keyboard event said it. The caret and the selection are the field's editor's.
use rustam_edit::{Editor, Pos};
use rustam_tree::{Key, Point};
use crate::app::{Board, Cx};
use crate::wl::input::InputEvent;
use super::reader::{FieldPointer, field_pos};
use super::{Ui, dialog, icon_picker, move_picker, overview, quick_ref, search};

/// A one-line field of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FieldId { Dialog(usize), Search, Title, Quick, IconSearch, IconCustom, Move }
const FIELDS: [FieldId; 8] = [FieldId::Dialog(0), FieldId::Dialog(1), FieldId::Search, FieldId::Title, FieldId::Quick, FieldId::IconSearch, FieldId::IconCustom, FieldId::Move];
impl FieldId {
    /// The field's node (what a press hits).
    fn key(self) -> Key {
        match self {
            FieldId::Dialog(k) => dialog::field_n_key(k),
            FieldId::Search => search::field_key(),
            FieldId::Title => overview::title_key(),
            FieldId::Quick => quick_ref::search_key(),
            FieldId::IconSearch => icon_picker::search_key(),
            FieldId::IconCustom => icon_picker::custom_key(),
            FieldId::Move => move_picker::search_key(),
        }
    }
    /// Its text leaf (where the text, the caret and the selection are drawn).
    fn text_key(self) -> Key { self.key().child_text("text") }
}

/// The gesture of the left button in a one-line field.
#[derive(Default)]
pub struct FieldMouse { pointer: FieldPointer, field: Option<FieldId>, shift: bool, ctrl: bool }
impl FieldMouse {
    /// Shift as the last keyboard event said it: the window's one copy, followed here before anything takes an event. The
    /// reader's presses (its text, its search field, its composer) read it too.
    pub(super) fn shift(&self) -> bool { self.shift }
    /// Ctrl as the last keyboard event said it, followed as Shift is: a click with it on the reader's text or a message of
    /// the Chat panel opens the path or address under it.
    pub(super) fn ctrl(&self) -> bool { self.ctrl }
}

impl Ui {
    /// The editor of the field `f` while it is on screen, and whether it has the keyboard.
    fn field_editor(&mut self, f: FieldId) -> Option<(&mut Editor, bool)> {
        match f {
            FieldId::Dialog(k) => {
                let focused = self.dialog.as_ref().and_then(dialog::Dialog::ime_field) == Some(k);
                self.dialog.as_mut()?.field_editor_mut(k).map(|e| (e, focused))
            }
            FieldId::Search => Some((&mut self.search.editor, self.keys == super::Holder::Search)),
            FieldId::Title => self.overview_title_editor().map(|e| (e, true)),
            FieldId::Quick => self.quick_field().map(|e| (e, true)),
            FieldId::Move => self.move_field().map(|e| (e, true)),
            FieldId::IconSearch => self.icon_field(false),
            FieldId::IconCustom => self.icon_field(true),
        }
    }
    /// The field takes the keyboard by the same act as its click (each of them leaves a field that has it as it is).
    fn field_focus(&mut self, f: FieldId, cx: &mut Cx) {
        match f {
            // A field half under the edge of a scrolled page (Settings) comes into view when a click gives it the keyboard,
            // as when Tab does (`dialog_reveal`).
            FieldId::Dialog(k) => {
                let before = self.dialog.as_ref().and_then(dialog::Dialog::focused_node);
                self.dialog_field_clicked(k);
                self.dialog_reveal(before, cx);
            }
            FieldId::Search => { self.search_click(search::field_key(), cx); }
            FieldId::IconSearch | FieldId::IconCustom => { self.icon_click(f.key(), cx); }
            FieldId::Title | FieldId::Quick | FieldId::Move => {}
        }
    }
    /// The field under the device point `p`: the hit-test of the tree (a modal branch shuts off what is under it).
    fn field_at(&mut self, p: Point) -> Option<FieldId> {
        let hit = rustam_tree::hit(&self.laid, p);
        FIELDS.into_iter().find(|f| hit.contains(&f.key())).filter(|f| self.field_editor(*f).is_some())
    }
    /// The place of the field's editor under the device point `p`, in its text as laid out and drawn now (`field_pos`).
    fn field_place(&mut self, f: FieldId, p: Point, cx: &Cx) -> Option<Pos> {
        let (spec, inner) = super::caret::laid_text(&self.root, &self.laid, f.text_key()).map(|(s, r)| (s.clone(), r))?;
        let scale = self.state.scale120;
        let (editor, _) = self.field_editor(f)?;
        Some(field_pos(editor, &spec, inner.w, scale, cx, (p.x - inner.x, p.y - inner.y)))
    }
    /// The pointer of the window's fields with the editor of `f` (both are the window's; the pointer is lent for the call).
    fn with_field_pointer<R>(&mut self, f: FieldId, act: impl FnOnce(&mut FieldPointer, &mut Editor, bool) -> R) -> Option<R> {
        let mut pointer = std::mem::take(&mut self.fields.pointer);
        let out = self.field_editor(f).map(|(editor, focused)| act(&mut pointer, editor, focused));
        self.fields.pointer = pointer;
        out
    }
    /// What the left button and Shift do in a one-line field. A press in a field puts its caret (or selects) and gives it the
    /// keyboard, and goes on to the rest of the window (its click, a press outside another field that leaves it); the moves
    /// with the button held since are the field's; the release ends the gesture and goes on. True when the event was taken.
    pub(super) fn field_mouse_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        match ev {
            InputEvent::Modifiers(mods) | InputEvent::Key { mods, .. } => { (self.fields.shift, self.fields.ctrl) = (mods.shift, mods.ctrl); false }
            InputEvent::PointerButton { x, y, button: 0x110, pressed: true } => {
                let p = self.point(*x, *y);
                let Some(f) = self.field_at(p) else { return false };
                // The place in the text as it is drawn now, before the field takes the keyboard.
                let Some(pos) = self.field_place(f, p, cx) else { return false };
                let (now, shift) = (cx.now(), self.press_kind());
                self.with_field_pointer(f, |pointer, editor, focused| {
                    // A field without the keyboard is drawn from its start: the text it is given scrolls from there.
                    if !focused { editor.set_scroll(0); }
                    pointer.press(editor, pos, (*x, *y), now, shift);
                });
                self.fields.field = Some(f);
                self.field_focus(f, cx);
                self.rebuild(cx);
                false
            }
            InputEvent::PointerMove { x, y } if self.fields.pointer.held() => {
                let p = self.point(*x, *y);
                let Some(f) = self.fields.field else { return true };
                let moved = self.field_place(f, p, cx).and_then(|pos| self.with_field_pointer(f, |pointer, editor, _| pointer.drag(editor, pos)));
                if moved == Some(true) { self.rebuild(cx); }
                true
            }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if self.fields.pointer.held() => { self.field_let_go(cx); false }
            // The right button: the field takes the keyboard (its selection kept) and its menu opens at the point, as
            // GtkText's context menu in the old hub's entries.
            InputEvent::PointerButton { x, y, button: 0x111, pressed: true } => {
                let p = self.point(*x, *y);
                let Some(f) = self.field_at(p) else { return false };
                self.field_focus(f, cx);
                self.open_field_menu(f, p, cx)
            }
            _ => false,
        }
    }
    /// The one-line field that has the keyboard now: an open dialog's (only its own: nothing under a dialog has the keys),
    /// else a chooser's field, the overview's title while it is edited, the search of the project column.
    fn keyboard_field(&mut self) -> Option<FieldId> {
        if let Some(dialog) = &self.dialog { return dialog.ime_field().map(FieldId::Dialog); }
        [FieldId::Quick, FieldId::Move, FieldId::IconSearch, FieldId::IconCustom, FieldId::Title, FieldId::Search].into_iter()
            .find(|f| self.field_editor(*f).is_some_and(|(_, focused)| focused))
    }
    /// Shift+F10 and the Menu key open the menu of the field that has the keyboard at its caret, as GtkText's
    /// `popup-menu` keys open its context menu under the insertion point. True when one opened (the key is taken).
    pub(super) fn field_menu_key(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        let InputEvent::Key { keysym, mods, pressed: true, .. } = ev else { return false };
        let plain = !mods.ctrl && !mods.alt && !mods.logo;
        if !(plain && (*keysym == 0xff67 && !mods.shift || *keysym == 0xffc7 && mods.shift)) || self.menu.is_some() { return false; }
        let Some(f) = self.keyboard_field() else { return false };
        let Some(area) = super::caret::ime_area(&self.root, &self.laid, f.text_key(), self.state.scale120, cx) else { return false };
        let r = area.rect;
        self.open_field_menu(f, Point { x: r.x0, y: r.y1 }, cx)
    }
    /// The menu of the field `f` at the device point `at`: GtkText's Cut, Copy, Paste, Delete and Select All (its "Insert
    /// Emoji" has no chooser here). Cut, Copy and Delete are dimmed without a selection, Select All in an empty field.
    fn open_field_menu(&mut self, f: FieldId, at: Point, cx: &mut Cx) -> bool {
        let Some((editor, _)) = self.field_editor(f) else { return false };
        let (selected, any) = (editor.selected_text().is_some_and(|s| !s.is_empty()), !editor.text().is_empty());
        self.open_text_field_menu((selected, any), true, at, cx);
        true
    }
    /// The fields' menu at the device point `at`, for the field that has the keyboard: `selected` — it has a selection,
    /// `any` — it has text. A field of lines held by a finger gets it too (`touch_text.rs`).
    pub(super) fn open_text_field_menu(&mut self, (selected, any): (bool, bool), delete: bool, at: Point, cx: &mut Cx) {
        use super::menu::{Act, Menu, Target, WIDTH, item};
        use crate::i18n::tr_key;
        let mut items = vec![item(tr_key("Cut"), Act::FieldCut, selected), item(tr_key("Copy"), Act::FieldCopy, selected), item(tr_key("Paste"), Act::FieldPaste, true)];
        if delete { items.push(item(tr_key("Delete"), Act::FieldDelete, selected)); }
        items.push(item(tr_key("Select All"), Act::FieldSelectAll, any));
        self.show_menu(Menu { anchor: at, around: None, target: Target::Field, items, actions: false, sends: false, width: WIDTH, finger: false, sub: None });
        self.rebuild(cx);
    }
    /// The script's `field-menu`: the right button in the middle of the text of the search field (`None`) or of the dialog's
    /// field `k`, through the window's pointer path.
    pub(super) fn script_field_menu(&mut self, k: Option<usize>, cx: &mut Cx) -> (usize, u64) {
        let f = k.map_or(FieldId::Search, FieldId::Dialog);
        let Some(r) = self.laid.get(f.text_key()).map(|i| i.rect) else { return (0, 0) };
        let scale = f64::from(self.state.scale120) / 120.0;
        let (x, y) = (f64::from(r.x + r.w / 2) / scale, f64::from(r.y + r.h / 2) / scale);
        for ev in [InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x111, pressed: true }, InputEvent::PointerButton { x, y, button: 0x111, pressed: false }] {
            crate::app::Content::event(self, ev, cx);
        }
        self.rebuild(cx)
    }
    /// An item of a field's menu: the key it stands for (Ctrl+X, Ctrl+C, Ctrl+V, Delete, Ctrl+A) is given to the field
    /// that has the keyboard, through the window's own way of a key, so each field edits, copies and asks for the
    /// clipboard by its one path (`overview::edit_key`) and says it changed as on a typed key.
    pub(super) fn field_menu_act(&mut self, act: super::menu::Act, cx: &mut Cx) {
        use super::menu::Act;
        let (keysym, ctrl) = match act { Act::FieldCut => (0x78, true), Act::FieldCopy => (0x63, true), Act::FieldPaste => (0x76, true), Act::FieldDelete => (0xffff, false), Act::FieldSelectAll => (0x61, true), _ => return };
        let mods = crate::wl::input::Modifiers { ctrl, ..crate::wl::input::Modifiers::default() };
        // The menu is done (an open menu would take the key itself).
        self.close_menu();
        // No keyboard sends code 0 (evdev codes come shifted by 8): the press and its release are this act's alone.
        for pressed in [true, false] {
            self.event_inner(InputEvent::Key { raw: 0, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods, pressed, repeat: false }, cx);
        }
    }
    /// The button went up, or the window let the gesture go (the pointer left it, it lost the keyboard): the press is over and
    /// what the field has selected goes to the primary selection, as a GTK entry's does. False: nothing on screen changes.
    pub(super) fn field_let_go(&mut self, cx: &mut Cx) -> bool {
        if !self.fields.pointer.release() { return false; }
        let text = self.fields.field.and_then(|f| self.field_editor(f)).and_then(|(e, _)| e.selected_text());
        if let Some(text) = text { cx.copy(Board::Primary, text); }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use crate::app::{Content, Size};
    use crate::ui::model::Model;
    use crate::ui::{UiStats, parse_script};
    use crate::wl::input::Modifiers;

    /// The window on the sample data with a real font (the text has widths to put a place in), or `None` without the fonts.
    fn rig() -> Option<(Ui, Cx)> {
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return None; }
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        Some((ui, cx))
    }
    fn run(ui: &mut Ui, cx: &mut Cx, script: &str) { for step in parse_script(script).unwrap() { ui.run_script(step, cx); } }
    /// The new session dialog with "hello world" in its name field (field 1) and the keyboard in its folder field.
    fn dialog(ui: &mut Ui, cx: &mut Cx) {
        run(ui, cx, "new-dialog;dialog-field 1 hello world");
        ui.dialog_field_clicked(0);
        ui.rebuild(cx);
    }
    fn name(ui: &mut Ui) -> &mut Editor { ui.dialog.as_mut().and_then(|d| d.field_editor_mut(1)).unwrap() }
    /// The logical point of the caret's place before the character `col` of field `f`'s text, as the layout puts it while the
    /// field has the keyboard (the field takes it for the measure and the caret goes back to `back`).
    fn place_of(ui: &mut Ui, cx: &mut Cx, f: FieldId, col: usize, back: usize) -> (f64, f64) {
        ui.field_focus(f, cx);
        ui.field_editor(f).unwrap().0.set_caret(Pos { line: 0, col }, false);
        ui.rebuild(cx);
        let r = super::super::caret::ime_area(&ui.root, &ui.laid, f.text_key(), 120, cx).unwrap().rect;
        ui.field_editor(f).unwrap().0.set_caret(Pos { line: 0, col: back }, false);
        (f64::from(r.x0), f64::from(r.y0 + r.y1) / 2.0)
    }
    fn button(ui: &mut Ui, cx: &mut Cx, (x, y): (f64, f64), pressed: bool) { ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed }, cx); }
    fn click(ui: &mut Ui, cx: &mut Cx, at: (f64, f64)) { ui.event(InputEvent::PointerMove { x: at.0, y: at.1 }, cx); button(ui, cx, at, true); button(ui, cx, at, false); }
    fn later(cx: &mut Cx) { let t = cx.now() + Duration::from_millis(1000); cx.set_now(t); }

    /// The fields had no menu on the right button. As GtkText's in the old hub: the right button gives the field the
    /// keyboard and opens Cut, Copy, Paste, Delete, Select All over everything (over the dialog too); each item is the
    /// field's own key, so a dialog's field, the search field and the others edit by the one path.
    #[test]
    fn the_right_button_opens_the_fields_menu_over_a_dialog_and_its_items_are_the_fields_keys() {
        use super::super::menu::{Act, Target, item_key};
        let Some((mut ui, mut cx)) = rig() else { return };
        dialog(&mut ui, &mut cx);
        let at = place_of(&mut ui, &mut cx, FieldId::Dialog(1), 3, 11);
        ui.dialog_field_clicked(0);
        ui.rebuild(&mut cx);
        let right = |ui: &mut Ui, cx: &mut Cx, (x, y): (f64, f64)| for pressed in [true, false] { ui.event(InputEvent::PointerButton { x, y, button: 0x111, pressed }, cx); };
        right(&mut ui, &mut cx, at);
        assert_eq!(ui.dialog.as_ref().and_then(dialog::Dialog::ime_field), Some(1), "the right button gave the field the keyboard");
        let menu = ui.menu.clone().expect("the field's menu");
        assert_eq!(menu.target, Target::Field);
        let items: Vec<(&str, bool)> = menu.items.iter().map(|i| (i.label, i.act.is_some())).collect();
        assert_eq!(items, [("Cut", false), ("Copy", false), ("Paste", true), ("Delete", false), ("Select All", true)], "nothing selected");
        // the menu is over the modal dialog: its item is what the pointer hits
        let r = ui.laid.get(item_key(4)).expect("Select All laid").rect;
        let centre = (f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
        assert!(rustam_tree::hit(&ui.laid, Point { x: r.x + r.w / 2, y: r.y + r.h / 2 }).contains(&item_key(4)), "the menu is over the dialog");
        click(&mut ui, &mut cx, centre);
        assert!(ui.menu.is_none() && ui.dialog.is_some(), "the item closed the menu, the dialog stays");
        assert_eq!(name(&mut ui).selected_text().as_deref(), Some("hello world"), "Select All");
        right(&mut ui, &mut cx, at);
        assert_eq!(ui.menu.as_ref().map(|m| m.items.iter().filter(|i| i.act.is_some()).count()), Some(5), "with a selection every item works");
        ui.run_act(Act::FieldCut, Target::Field, &mut cx);
        assert!(ui.menu.is_none(), "the act closed its menu");
        assert_eq!((cx.take_copies(), name(&mut ui).text()), (vec![(Board::Clipboard, "hello world".to_owned())], String::new()), "Cut");
        ui.run_act(Act::FieldPaste, Target::Field, &mut cx);
        assert_eq!(cx.take_pastes(), vec![Board::Clipboard], "Paste asks the board");
        // Esc closes the menu over the dialog, not the dialog
        right(&mut ui, &mut cx, at);
        ui.event(InputEvent::Key { raw: 9, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: Modifiers::default(), pressed: true, repeat: false }, &mut cx);
        ui.event(InputEvent::Key { raw: 9, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: Modifiers::default(), pressed: false, repeat: false }, &mut cx);
        assert!(ui.menu.is_none() && ui.dialog.is_some(), "Esc closed the menu and left the dialog");
        // the search field: the same menu, its Copy is the field's
        ui.close_dialog(&mut cx);
        run(&mut ui, &mut cx, "search project");
        ui.search.editor.select_all();
        ui.search_blur();
        ui.rebuild(&mut cx);
        let f = ui.laid.get(search::field_key()).unwrap().rect;
        right(&mut ui, &mut cx, (f64::from(f.x + f.w / 2), f64::from(f.y + f.h / 2)));
        assert!((ui.keys == crate::ui::Holder::Search) && ui.menu.as_ref().is_some_and(|m| m.target == Target::Field), "the search field took the keyboard and has the menu");
        ui.run_act(Act::FieldCopy, Target::Field, &mut cx);
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "project".to_owned())], "Copy");
    }
    /// The field menu opened by the right button only. As GtkText's `popup-menu` keys: Shift+F10 and the Menu key open the
    /// menu of the field that has the keyboard under its caret; without a field with the keyboard they are not the window's.
    #[test]
    fn shift_f10_and_the_menu_key_open_the_menu_of_the_field_with_the_keyboard_at_its_caret() {
        use super::super::menu::Target;
        let Some((mut ui, mut cx)) = rig() else { return };
        let press = |ui: &mut Ui, cx: &mut Cx, keysym: u32, shift: bool| {
            let mods = Modifiers { shift, ..Modifiers::default() };
            for pressed in [true, false] { ui.event(InputEvent::Key { raw: 70, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods, pressed, repeat: false }, cx); }
        };
        press(&mut ui, &mut cx, 0xff67, false);
        assert!(ui.menu.is_none(), "no field has the keyboard: the Menu key opens nothing");
        dialog(&mut ui, &mut cx);
        let caret = place_of(&mut ui, &mut cx, FieldId::Dialog(1), 5, 5);
        press(&mut ui, &mut cx, 0xffc7, true);
        let menu = ui.menu.clone().expect("Shift+F10 opened the field's menu");
        assert_eq!(menu.target, Target::Field);
        assert_eq!(f64::from(menu.anchor.x), caret.0, "at the caret's place");
        assert!(ui.dialog.is_some(), "over the dialog");
        ui.close_menu();
        press(&mut ui, &mut cx, 0xffc7, false);
        assert!(ui.menu.is_none(), "F10 alone is not the menu's key");
        ui.close_dialog(&mut cx);
        run(&mut ui, &mut cx, "search project");
        press(&mut ui, &mut cx, 0xff67, false);
        assert!((ui.keys == crate::ui::Holder::Search) && ui.menu.as_ref().is_some_and(|m| m.target == Target::Field), "the Menu key in the search field: its menu");
        assert_eq!(ui.search.editor.text(), "project", "the key typed nothing");
    }
    /// A click in the middle of a word of a dialog field without the keyboard puts the caret there (not at the end, not with the
    /// text selected) and gives the field the keyboard; two clicks select the word, three the whole text, and each selection
    /// goes to the primary selection when the button goes up.
    #[test]
    fn a_click_in_a_dialog_field_puts_the_caret_at_the_place_and_more_clicks_select() {
        let Some((mut ui, mut cx)) = rig() else { return };
        dialog(&mut ui, &mut cx);
        let at = place_of(&mut ui, &mut cx, FieldId::Dialog(1), 8, 11);
        ui.dialog_field_clicked(0);
        ui.rebuild(&mut cx);
        cx.take_copies();
        click(&mut ui, &mut cx, at);
        assert_eq!(ui.dialog.as_ref().and_then(dialog::Dialog::ime_field), Some(1), "the field has the keyboard");
        assert_eq!((name(&mut ui).caret(), name(&mut ui).selection()), (Pos { line: 0, col: 8 }, None), "the caret between \"wo\" and \"rld\"");
        assert!(cx.take_copies().is_empty(), "nothing selected: the primary selection is left alone");
        click(&mut ui, &mut cx, at);
        assert_eq!(name(&mut ui).selected_text().as_deref(), Some("world"), "two clicks: the word");
        assert_eq!(cx.take_copies(), vec![(Board::Primary, "world".to_string())]);
        click(&mut ui, &mut cx, at);
        assert_eq!(name(&mut ui).selected_text().as_deref(), Some("hello world"), "three: all of it");
        later(&mut cx);
        click(&mut ui, &mut cx, at);
        assert_eq!((name(&mut ui).caret(), name(&mut ui).selection()), (Pos { line: 0, col: 8 }, None), "a click later: the caret again");
    }
    /// A drag selects from the press to the pointer and its text goes to the primary selection; Shift+click carries the
    /// selection's moving end to the place.
    #[test]
    fn a_drag_in_a_dialog_field_selects_and_shift_click_extends() {
        let Some((mut ui, mut cx)) = rig() else { return };
        dialog(&mut ui, &mut cx);
        let (from, to, shift_to) = (place_of(&mut ui, &mut cx, FieldId::Dialog(1), 2, 11), place_of(&mut ui, &mut cx, FieldId::Dialog(1), 8, 11), place_of(&mut ui, &mut cx, FieldId::Dialog(1), 10, 11));
        ui.rebuild(&mut cx);
        cx.take_copies();
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        button(&mut ui, &mut cx, from, true);
        ui.event(InputEvent::PointerMove { x: to.0, y: to.1 }, &mut cx);
        assert_eq!(name(&mut ui).selected_text().as_deref(), Some("llo wo"), "the selection follows the pointer");
        button(&mut ui, &mut cx, to, false);
        assert_eq!(cx.take_copies(), vec![(Board::Primary, "llo wo".to_string())]);
        ui.event(InputEvent::PointerMove { x: 0.0, y: 0.0 }, &mut cx);
        assert_eq!(name(&mut ui).selected_text().as_deref(), Some("llo wo"), "the button is up: a move selects nothing more");
        later(&mut cx);
        ui.event(InputEvent::Modifiers(Modifiers { shift: true, ..Modifiers::default() }), &mut cx);
        click(&mut ui, &mut cx, shift_to);
        ui.event(InputEvent::Modifiers(Modifiers::default()), &mut cx);
        assert_eq!(name(&mut ui).selected_text().as_deref(), Some("llo worl"), "Shift: from the anchor to the place");
    }
    /// A drag past the field's right edge selects on into the text not shown and the text scrolls after the caret, the caret
    /// inside the field; the drag back past the left edge scrolls it back.
    #[test]
    fn a_drag_past_the_edge_of_a_dialog_field_scrolls_its_text_after_the_pointer() {
        let Some((mut ui, mut cx)) = rig() else { return };
        run(&mut ui, &mut cx, &format!("new-dialog;dialog-field 1 {}", "word ".repeat(60)));
        ui.dialog_field_clicked(0);
        ui.rebuild(&mut cx);
        let start = place_of(&mut ui, &mut cx, FieldId::Dialog(1), 1, 0);
        ui.rebuild(&mut cx);
        let inner = ui.laid.get(FieldId::Dialog(1).text_key()).unwrap().inner;
        ui.event(InputEvent::PointerMove { x: start.0, y: start.1 }, &mut cx);
        button(&mut ui, &mut cx, start, true);
        let right = f64::from(inner.x + inner.w) + 60.0;
        ui.event(InputEvent::PointerMove { x: right, y: start.1 }, &mut cx);
        let first = (name(&mut ui).scroll(), name(&mut ui).caret().col);
        assert!(first.0 > 0 && first.1 > 1, "past the right edge: the text scrolls and the selection goes on: {first:?}");
        let caret = super::super::caret::ime_area(&ui.root, &ui.laid, FieldId::Dialog(1).text_key(), 120, &cx).unwrap().rect;
        assert!(caret.x0 >= inner.x && caret.x0 <= inner.x + inner.w, "the caret {caret:?} is inside the field {inner:?}");
        ui.event(InputEvent::PointerMove { x: right + 10.0, y: start.1 }, &mut cx);
        assert!(name(&mut ui).caret().col > first.1 && name(&mut ui).scroll() > first.0, "each move past the edge goes on");
        ui.event(InputEvent::PointerMove { x: f64::from(inner.x) - 200.0, y: start.1 }, &mut cx);
        button(&mut ui, &mut cx, (f64::from(inner.x) - 200.0, start.1), false);
        assert!(name(&mut ui).scroll() < first.0, "back past the left edge: the text scrolls back");
    }
    /// The search of the project column: a click in a word of its text puts the caret there and gives the field the keyboard;
    /// the window letting the gesture go (the pointer leaves) ends the drag with the selection in the primary selection.
    #[test]
    fn a_click_in_the_search_field_puts_the_caret_there_and_a_leave_ends_the_drag() {
        let Some((mut ui, mut cx)) = rig() else { return };
        run(&mut ui, &mut cx, "search sample");
        let (at, end) = (place_of(&mut ui, &mut cx, FieldId::Search, 3, 6), place_of(&mut ui, &mut cx, FieldId::Search, 6, 6));
        ui.search_blur();
        ui.rebuild(&mut cx);
        assert!(!(ui.keys == crate::ui::Holder::Search));
        click(&mut ui, &mut cx, at);
        assert!((ui.keys == crate::ui::Holder::Search), "the field has the keyboard");
        assert_eq!((ui.search.editor.caret(), ui.search.editor.selection()), (Pos { line: 0, col: 3 }, None), "\"sam|ple\"");
        later(&mut cx);
        cx.take_copies();
        button(&mut ui, &mut cx, at, true);
        ui.event(InputEvent::PointerMove { x: end.0, y: end.1 }, &mut cx);
        ui.event(InputEvent::PointerLeave, &mut cx);
        assert_eq!(cx.take_copies(), vec![(Board::Primary, "ple".to_string())]);
        ui.event(InputEvent::PointerMove { x: at.0, y: at.1 }, &mut cx);
        assert_eq!(ui.search.editor.selected_text().as_deref(), Some("ple"), "the gesture is over");
    }
    /// The popups' fields (Quick reference here; the icon chooser and "Move to project…" are found the same way): a click puts
    /// the caret at the place; a field under a dialog (a modal branch) takes no press.
    #[test]
    fn a_click_in_a_popups_field_puts_the_caret_there_and_a_field_under_a_dialog_takes_none() {
        let Some((mut ui, mut cx)) = rig() else { return };
        run(&mut ui, &mut cx, "quick-open;quick-search alpha beta");
        let at = place_of(&mut ui, &mut cx, FieldId::Quick, 2, 10);
        ui.rebuild(&mut cx);
        click(&mut ui, &mut cx, at);
        assert_eq!(ui.quick_field().map(|e| e.caret()), Some(Pos { line: 0, col: 2 }));
        ui.quick_close(&mut cx);
        // The icon chooser's custom field without the keyboard: the click gives it the keyboard with the caret at the place.
        run(&mut ui, &mut cx, "icon-open 0;icon-emoji abc");
        let at = place_of(&mut ui, &mut cx, FieldId::IconCustom, 1, 3);
        ui.icon_click(icon_picker::search_key(), &mut cx);
        ui.rebuild(&mut cx);
        assert_eq!(ui.icon_field(true).map(|(e, focused)| (e.caret(), focused)), Some((Pos { line: 0, col: 3 }, false)));
        later(&mut cx);
        click(&mut ui, &mut cx, at);
        assert_eq!(ui.icon_field(true).map(|(e, focused)| (e.caret(), focused)), Some((Pos { line: 0, col: 1 }, true)));
        ui.icon_close(&mut cx);
        run(&mut ui, &mut cx, "search sample");
        let at = place_of(&mut ui, &mut cx, FieldId::Search, 3, 6);
        run(&mut ui, &mut cx, "new-dialog");
        assert_eq!(ui.field_at(ui.point(at.0, at.1)), None, "the search field is under the dialog");
    }
    /// `key COMBO` reads its modifiers and key, and the key goes to what has the keyboard: Ctrl+A in the search field selects
    /// its text, Shift+Left takes one back.
    #[test]
    fn the_scripts_key_step_goes_to_the_field_with_the_keyboard() {
        assert!(parse_script("key ctrl+a;key shift+left;key ctrl+shift+end;key a;key enter").is_ok());
        assert!(parse_script("key ctrl+").is_err() && parse_script("key hyper+a").is_err() && parse_script("key nokey").is_err());
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        run(&mut ui, &mut cx, "search sample;key ctrl+a");
        assert_eq!(ui.search.editor.selected_text().as_deref(), Some("sample"));
        run(&mut ui, &mut cx, "key end;key shift+left;key shift+left");
        assert_eq!(ui.search.editor.selected_text().as_deref(), Some("le"));
        assert!(!ui.fields.shift, "Shift is up after the step");
    }
}
