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
pub struct FieldMouse { pointer: FieldPointer, field: Option<FieldId>, shift: bool }
impl FieldMouse {
    /// Shift as the last keyboard event said it: the window's one copy, followed here before anything takes an event. The
    /// reader's presses (its text, its search field, its composer) read it too.
    pub(super) fn shift(&self) -> bool { self.shift }
}

impl Ui {
    /// The editor of the field `f` while it is on screen, and whether it has the keyboard.
    fn field_editor(&mut self, f: FieldId) -> Option<(&mut Editor, bool)> {
        match f {
            FieldId::Dialog(k) => {
                let focused = self.dialog.as_ref().and_then(dialog::Dialog::ime_field) == Some(k);
                self.dialog.as_mut()?.field_editor_mut(k).map(|e| (e, focused))
            }
            FieldId::Search => Some((&mut self.search.editor, self.search.focused)),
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
            FieldId::Dialog(k) => { self.dialog_field_clicked(k); }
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
            InputEvent::Modifiers(mods) | InputEvent::Key { mods, .. } => { self.fields.shift = mods.shift; false }
            InputEvent::PointerButton { x, y, button: 0x110, pressed: true } => {
                let p = self.point(*x, *y);
                let Some(f) = self.field_at(p) else { return false };
                // The place in the text as it is drawn now, before the field takes the keyboard.
                let Some(pos) = self.field_place(f, p, cx) else { return false };
                let (now, shift) = (cx.now(), self.fields.shift);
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
            _ => false,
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
        ui.search_blur(&mut cx);
        ui.rebuild(&mut cx);
        assert!(!ui.search.focused);
        click(&mut ui, &mut cx, at);
        assert!(ui.search.focused, "the field has the keyboard");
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
