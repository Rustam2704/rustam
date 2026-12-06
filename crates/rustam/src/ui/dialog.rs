//! The dialogs: a question with buttons (`Alert`) and a question with a one-line field (`Prompt`).
//!
//! Who owns what:
//! - which dialog is open and everything it holds (the buttons, the focus, the text of the field and its undo): the
//!   one field `Ui.dialog`. The tree is made from it every time (`branch`): a modal branch "over" the root, no surface of
//!   its own, with the dimming of the whole window under it. The pointer and the keys below it go nowhere (`event_inner`
//!   in `mod.rs`), an open menu is closed when a dialog opens;
//! - the text of the field: `rustam_edit::Editor` (kept to one line). Its text, caret and selection are drawn as every
//!   field of the window draws them (`overview::edit_spans_with`, one text leaf with `TextSpec::caret`): the window's one
//!   text layout places them, and with the keyboard it scrolls the text to the caret (`Caret::scroll`). The editor keeps
//!   that scroll as laid out, and the input method stands at the caret of the same layout (`Ui::dialog_ime`);
//! - the answer: the dialog only says what the owner chose (`Reaction`); `Ui` closes it and runs the act (`run_dialog`).
use rustam_edit::Editor;
use rustam_tree::{Align, Anchor, AxisRule, Behave, Color, Cursor, Edges, Fills, Flex, Justify, Key, Kind, Leaf, Node, Overlay, Point, ScrollAxis, ScrollSpec, Side, SizePx, SizeRule, Span, Stroke, TextSpec, Wrap, logical_px};
use super::Ui;
use super::overview::edit_spans_with;
use super::menu::Target;
use super::new_session::{Field, Form, Program};
use super::widgets::{fill, fixed, text};
use crate::app::Cx;
use crate::wl::input::Modifiers;
use crate::i18n::{tr, tr_known};

pub const WIDTH: f32 = 420.0;
/// The form of a new session holds paths: it is wider.
const FORM_WIDTH: f32 = 560.0;
const PAD: f32 = 20.0;
const FIELD_PAD: f32 = 10.0;
const FIELD_H: f32 = 32.0;
/// The size of a field's text.
const FIELD_TEXT: f32 = 13.0;

/// What a button does when it is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogAct {
    /// Nothing: the dialog only closes (Cancel).
    Close,
    /// The new name of a row of the session column.
    Rename(Target),
    /// Move the conversation of a row of the session column to the trash.
    DeleteSession(Target),
    /// Delete the project of this id (`delete.rs`).
    DeleteProject(u64),
    /// Close the tabs of the project of this id that the question was asked about (`close_all.rs`).
    CloseProject(u64),
    /// Close the open tabs among the ticked rows, and delete the ticked rows (`multisel.rs`, `close_all.rs`, `delete.rs`).
    CloseMarked, DeleteMarked,
    /// The owner's choice for the sessions a close found still running more than their program (`close_all.rs`).
    Held(super::close_all::HeldAct),
    /// Keep the unreadable project registry beside itself and start with an empty one (`registry.rs`).
    SetAsideRegistry,
    /// Start the session the form describes (the checks and the start are `Ui::submit_new_session`; the dialog stays open on an error).
    NewSession,
    /// Empty the hub's trash (the page of settings stays open: see `settings_dialog.rs`).
    EmptyTrash,
    ListTrash,
    RestoreTrash,
    /// "Go back" of the question of the settings page: the window restarts on the previous build (`settings_dialog.rs`).
    GoBack,
    /// "Apply" of the settings page: everything pending is given to the window (`Ui::apply_settings`); the page stays.
    Apply,
    /// A choice of the settings page's section "Language": it is chosen and waits for "Apply" (`Ui::language_pick`).
    Language(crate::i18n::Lang),
    /// A button of the settings page's group "Style" (`settings_style.rs`); the page stays.
    Style(super::settings_style::StyleAct),
    /// The name asked by "New style…": the style is made and becomes the page's pending choice, and the settings page opens again.
    NewStyle,
    /// Make and register the project the form describes (`Ui::submit_new_project`; the dialog stays open on an error).
    NewProject,
    /// "Choose…" of a form's folder: the system's folder chooser (`Ui::dialog_choose`); the dialog stays.
    Choose,
    /// "Update now" of the question before an update: the download starts (`update.rs`).
    UpdateNow,
    /// The name asked by "New folder…": the folder is made, holding the project of this row when there is one (`folders.rs`).
    NewFolder(Option<u64>),
    /// The new name of the folder of this id (`folders.rs`).
    RenameFolder(u64),
}
/// The focus of "Choose…" in the forms of a new session and a new project (after their other places).
pub const FOCUS_CHOOSE: usize = 5;
/// The order Tab walks the places of those forms: the folder, its "Choose…", then the rest as they are drawn.
const FORM_ORDER: [usize; 6] = [0, FOCUS_CHOOSE, 1, 2, 3, 4];
fn walk(focus: usize, back: bool) -> usize {
    let at = FORM_ORDER.iter().position(|f| *f == focus).unwrap_or(0);
    FORM_ORDER[if back { (at + FORM_ORDER.len() - 1) % FORM_ORDER.len() } else { (at + 1) % FORM_ORDER.len() }]
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button { pub label: String, pub act: DialogAct, pub danger: bool }

#[derive(Clone, Debug)]
pub enum Dialog {
    /// `focus` is the button Enter presses.
    Alert { title: String, body: String, buttons: Vec<Button>, focus: usize },
    /// `focus`: 0 the field, 1 Cancel, 2 the OK button.
    Prompt { title: String, label: String, editor: Box<Editor>, ok_label: String, act: DialogAct, focus: usize },
    /// The new session: the folder, the name and the program (see `new_session.rs`).
    Form(Box<Form>),
    /// The settings: the trash of the old hub (see `settings_dialog.rs`). `focus`: 0 Empty, 1 Close.
    Settings(Box<super::settings_dialog::Page>),
    /// The new project: the parent folder, the name, "Start a session" (see `new_project.rs`).
    NewProject(Box<super::new_project::Form>),
}
/// What a key or a click did to the dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reaction {
    /// The dialog stays; true when it looks different.
    Stay(bool),
    /// Closed without an act.
    Close,
    /// Closed, and the act runs with the text of the field (for `Prompt`).
    Run(DialogAct, Option<String>),
    /// The dialog's page scrolls (the settings page, by the keys of its GtkScrolledWindow in the old hub).
    Scroll(ScrollTo),
}
/// Where a key scrolls a dialog's page: a page up or down (GTK's page increment, nine tenths of the view), its top or end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollTo { PageUp, PageDown, Top, End }

pub fn dialog_key() -> Key { Key::from_text("dialog") }
pub fn field_key() -> Key { Key::from_text("dialog-field") }
/// The `k`-th field of a dialog (the first is `field_key`).
pub fn field_n_key(k: usize) -> Key { if k == 0 { field_key() } else { Key::from_text("dialog-field").child_number(k as u64) } }
pub fn field_index(key: Key) -> Option<usize> { (0..2).find(|k| field_n_key(*k) == key) }
pub fn button_key(k: usize) -> Key { Key::from_text("dialog-button").child_number(k as u64) }
pub fn button_index(key: Key) -> Option<usize> { (0..16).find(|k| button_key(*k) == key) }

fn first_line(text: &str) -> &str { text.split(['\r', '\n']).next().unwrap_or("") }

impl Dialog {
    /// A question with buttons. Enter presses the last button; when one of them is dangerous it presses the first
    /// "Cancel" (an act that does nothing), so a stray Enter never destroys.
    pub fn alert(title: impl Into<String>, body: impl Into<String>, buttons: Vec<Button>) -> Self {
        let focus = if buttons.iter().any(|b| b.danger) { buttons.iter().position(|b| b.act == DialogAct::Close).unwrap_or(0) } else { buttons.len().saturating_sub(1) };
        Dialog::Alert { title: title.into(), body: body.into(), buttons, focus }
    }
    /// A question with a one-line field filled with `initial` and selected whole.
    pub fn prompt(title: impl Into<String>, label: impl Into<String>, initial: &str, ok_label: impl Into<String>, act: DialogAct) -> Self {
        let mut editor = Editor::new();
        editor.set_text(first_line(initial));
        editor.select_all();
        Dialog::Prompt { title: title.into(), label: label.into(), editor: Box::new(editor), ok_label: ok_label.into(), act, focus: 0 }
    }
    #[cfg(test)]
    pub fn editor(&self) -> Option<&Editor> { if let Dialog::Prompt { editor, .. } = self { Some(&**editor) } else { None } }
    #[cfg(test)]
    pub fn focus(&self) -> usize { match self { Dialog::Alert { focus, .. } | Dialog::Prompt { focus, .. } => *focus, Dialog::Form(form) => form.focus, Dialog::Settings(page) => page.focus, Dialog::NewProject(form) => form.focus } }
    /// The dialog holds text the owner typed and nothing has taken yet, which leaving now would lose: a prompt's field that is
    /// not empty, a new session whose fields were edited, a new project with a name, a settings page whose texts differ from
    /// the saved ones (`saved`: what the page was filled from). An alert has no field.
    pub fn holds_typed_text(&self, saved: &super::settings_dialog::PromptFields) -> bool {
        match self {
            Dialog::Alert { .. } => false,
            Dialog::Prompt { editor, .. } => !editor.text().is_empty(),
            Dialog::Form(form) => form.typed(),
            Dialog::NewProject(form) => !form.fields[1].editor.text().is_empty(),
            // what the page holds pending (a chosen language or style, colours, typed texts) would go with the window too
            Dialog::Settings(page) => page.prompts != *saved || page.is_pending(),
        }
    }
    /// The dialog has a text field (the input method goes with it).
    pub fn has_field(&self) -> bool { matches!(self, Dialog::Prompt { .. } | Dialog::Form(_) | Dialog::NewProject(_)) || matches!(self, Dialog::Settings(page) if page.field_focus().is_some()) }
    fn slots(&self) -> usize { match self { Dialog::Alert { buttons, .. } => buttons.len().max(1), Dialog::Prompt { .. } => 3, Dialog::Form(_) | Dialog::NewProject(_) => FORM_ORDER.len(), Dialog::Settings(page) => if page.listing.is_some() { 8 } else if page.asking.is_some() { 2 } else { 3 } } }
    /// The field the keys edit (the focused one); `any_focus`: the input method's text goes to a `Prompt`'s field whoever has the focus.
    fn editor_mut(&mut self, any_focus: bool) -> Option<&mut Editor> {
        match self {
            Dialog::Prompt { editor, focus, .. } => (any_focus || *focus == 0).then_some(&mut **editor),
            Dialog::Form(form) => { let k = form.focus; (k < 2).then(|| &mut form.fields[k].editor) }
            Dialog::NewProject(form) => { let k = form.focus; (k < 2).then(|| &mut form.fields[k].editor) }
            Dialog::Settings(page) => { let k = page.field_focus()?; page.prompts.0.get_mut(k) }
            Dialog::Alert { .. } => None,
        }
    }
    /// The editor of the field `k` (as `field_n_key` names it), whoever has the focus: the pointer's place in it
    /// (`field_mouse.rs`). `None` when the dialog has no such field.
    pub(super) fn field_editor_mut(&mut self, k: usize) -> Option<&mut Editor> {
        match self {
            Dialog::Prompt { editor, .. } => (k == 0).then_some(&mut **editor),
            Dialog::Form(form) => form.fields.get_mut(k).filter(|_| k < 2).map(|f| &mut f.editor),
            Dialog::NewProject(form) => form.fields.get_mut(k).filter(|_| k < 2).map(|f| &mut f.editor),
            Dialog::Settings(page) => page.prompts.0.get_mut(k).filter(|_| page.listing.is_none() && !page.list_busy),
            Dialog::Alert { .. } => None,
        }
    }
    /// After an edit of a form: its default name follows the folder, its error goes (a new project: the checks run again).
    fn edited(&mut self) {
        if let Dialog::Form(form) = self { form.sync(); }
        if let Dialog::NewProject(form) = self { form.sync(); }
    }

    fn activate(&mut self) -> Reaction {
        match self {
            Dialog::Alert { buttons, focus, .. } => match buttons.get(*focus) {
                Some(b) if b.act != DialogAct::Close => Reaction::Run(b.act, None),
                _ => Reaction::Close,
            },
            Dialog::Prompt { focus: 1, .. } => Reaction::Close,
            Dialog::Prompt { editor, act, .. } => Reaction::Run(*act, Some(first_line(&editor.text()).to_string())),
            Dialog::Form(form) => match form.focus { 3 => Reaction::Close, FOCUS_CHOOSE => Reaction::Run(DialogAct::Choose, None), _ => Reaction::Run(DialogAct::NewSession, None) },
            // Create is dimmed without the right to write: it does nothing then.
            Dialog::NewProject(form) => match form.focus {
                super::new_project::FOCUS_CANCEL => Reaction::Close,
                FOCUS_CHOOSE => Reaction::Run(DialogAct::Choose, None),
                super::new_project::FOCUS_CHECK => Reaction::Stay(false),
                _ if form.denied.is_some() => Reaction::Stay(false),
                _ => Reaction::Run(DialogAct::NewProject, None),
            },
            // "Empty…" asks first; the question's Cancel goes back to the page (see `settings_dialog.rs`).
            Dialog::Settings(page) => page.activate(),
        }
    }
    /// A click on button `k` (the buttons are in the order they are drawn: Cancel, OK for a `Prompt`; Cancel, Start, Claude Code,
    /// Codex, "Choose…" for a form).
    pub fn press(&mut self, k: usize) -> Reaction {
        match self {
            Dialog::Alert { buttons, focus, .. } => { if k >= buttons.len() { return Reaction::Stay(false); } *focus = k; }
            Dialog::Prompt { focus, .. } => { if k > 1 { return Reaction::Stay(false); } *focus = k + 1; }
            // 3 and 4: "Reset to default" of the section "Prompts".
            Dialog::Settings(page) => { let last = if page.listing.is_some() { 7 } else if k == super::settings_dialog::FOCUS_APPLY { k } else { super::settings_dialog::FOCUS_LANG + crate::i18n::Lang::ALL.len() - 1 }; if k > last { return Reaction::Stay(false); } page.focus = k; }
            Dialog::Form(form) => match k {
                0 | 1 => form.focus = k + 3,
                2 | 3 => { form.focus = 2; form.program = if k == 2 { Program::Claude } else { Program::Codex }; return Reaction::Stay(true); }
                4 => form.focus = FOCUS_CHOOSE,
                _ => return Reaction::Stay(false),
            },
            // Cancel, Create, the flag "Start a session", "Choose…" of the parent folder.
            Dialog::NewProject(form) => match k {
                0 | 1 => form.focus = k + 3,
                2 => { form.focus = 2; form.start_session = !form.start_session; return Reaction::Stay(true); }
                3 => form.focus = FOCUS_CHOOSE,
                _ => return Reaction::Stay(false),
            },
        }
        self.activate()
    }
    /// A click on field `k`: the keyboard goes to the text.
    pub fn focus_field(&mut self, k: usize) -> bool {
        match self {
            Dialog::Prompt { focus, .. } if k == 0 && *focus != 0 => { *focus = 0; true }
            Dialog::Form(form) if k < 2 && form.focus != k => { form.focus = k; true }
            Dialog::NewProject(form) if k < 2 && form.focus != k => { form.focus = k; true }
            Dialog::Settings(page) if k < page.prompts.0.len() && page.asking.is_none() && page.field_focus() != Some(k) => { page.focus = super::settings_dialog::FOCUS_FIELD + k; true }
            _ => false,
        }
    }
    /// The node of the settings page that has the keyboard (a prompt's field or a button of the page), for its scroll to
    /// bring it into view (`Ui::dialog_reveal`); `None` in the other dialogs, which do not scroll, and on the page's
    /// question or restore chooser.
    pub fn focused_node(&self) -> Option<Key> {
        let Dialog::Settings(page) = self else { return None };
        if page.asking.is_some() || page.listing.is_some() || page.list_busy { return None; }
        if super::settings_style::is_focus(page.focus) { return Some(super::settings_style::focus_key(page.focus)); }
        Some(page.field_focus().map_or_else(|| button_key(page.focus), field_n_key))
    }
    /// A key press (the dialog takes every key: Esc cancels, Enter presses the focused button, Tab walks the buttons).
    pub fn key(&mut self, keysym: u32, unshifted: u32, mods: Modifiers, text: Option<&str>, cx: &mut Cx) -> Reaction {
        // Ctrl+Enter anywhere on the page is "Apply" (dimmed: nothing pending, nothing happens); a question or the chooser answers by its buttons.
        if let Dialog::Settings(page) = self && mods.ctrl && matches!(keysym, 0xff0d | 0xff8d) && page.asking.is_none() && page.listing.is_none() && !page.list_busy {
            return if page.is_pending() { Reaction::Run(DialogAct::Apply, None) } else { Reaction::Stay(false) };
        }
        // The open palette of the group "Style" takes every key (Esc closes it, a second Esc the page).
        if let Dialog::Settings(page) = self && page.palette.is_some() { return page.palette_key(keysym, unshifted, mods, text, cx); }
        // A prompt of the settings is a text of lines: Enter, Up and Down are its own; Esc and Tab stay the dialog's.
        if let Dialog::Settings(page) = self && let Some(k) = page.field_focus() && !matches!(keysym, 0xff1b | 0xff09 | 0xfe20) {
            // a number of GB is one line: Enter does nothing there (the value is taken by "Apply")
            let prompt = k < super::settings_dialog::MEMORY_AT;
            if !prompt && matches!(keysym, 0xff0d | 0xff8d) { return Reaction::Stay(false); }
            return Reaction::Stay(super::overview::edit_key(&mut page.prompts.0[k], keysym, unshifted, mods, text, prompt, cx));
        }
        match keysym {
            // Esc on the question of the settings page answers Cancel: the page stays.
            0xff1b => return if let Dialog::Settings(page) = self { page.escape() } else { Reaction::Close },
            0xff09 | 0xfe20 => {
                let back = keysym == 0xfe20 || mods.shift;
                let n = self.slots();
                let (Dialog::Alert { focus, .. } | Dialog::Prompt { focus, .. }) = self else {
                    if let Dialog::Settings(page) = self { page.tab(back, n); return Reaction::Stay(true); }
                    if let Dialog::NewProject(form) = self { form.focus = walk(form.focus, back); return Reaction::Stay(true); }
                    let Dialog::Form(form) = self else { return Reaction::Stay(false) };
                    form.focus = walk(form.focus, back);
                    return Reaction::Stay(true);
                };
                *focus = if back { (*focus + n - 1) % n } else { (*focus + 1) % n };
                return Reaction::Stay(true);
            }
            // Enter on the flag of a new project does nothing, as in the old hub: only Space turns a GTK check button
            // over, and its dialog has no default button for Enter to press (`new_project.rs`: Enter is the fields').
            0xff0d | 0xff8d if !matches!(self, Dialog::NewProject(form) if form.focus == super::new_project::FOCUS_CHECK) => return self.activate(),
            // The old hub's Settings is GTK's: Space presses the focused button as Enter does, and the arrows move the
            // focus between its buttons (Left / Up back, Right / Down on). A prompt's field took its keys above.
            0x20 if matches!(self, Dialog::Settings(_)) => return self.activate(),
            0xff51..=0xff54 if matches!(self, Dialog::Settings(_)) => {
                let n = self.slots();
                if let Dialog::Settings(page) = self { page.tab(matches!(keysym, 0xff51 | 0xff52), n); }
                return Reaction::Stay(true);
            }
            // Its page is a GtkScrolledWindow, whose keys its buttons do not take: Page Up / Page Down scroll a page,
            // Home / End to the top and the end. On the question and the restore chooser the page does not scroll.
            0xff55 | 0xff56 | 0xff50 | 0xff57 if matches!(self, Dialog::Settings(page) if page.asking.is_none() && page.listing.is_none() && !page.list_busy) => {
                return Reaction::Scroll(match keysym { 0xff55 => ScrollTo::PageUp, 0xff56 => ScrollTo::PageDown, 0xff50 => ScrollTo::Top, _ => ScrollTo::End });
            }
            _ => {}
        }
        if let Dialog::NewProject(form) = self && form.focus >= super::new_project::FOCUS_CHECK {
            if form.focus == super::new_project::FOCUS_CHECK && keysym == 0x20 { form.start_session = !form.start_session; return Reaction::Stay(true); }
            if form.focus == FOCUS_CHOOSE && keysym == 0x20 { return Reaction::Run(DialogAct::Choose, None); }
            return Reaction::Stay(false);
        }
        // Space on "Choose…" presses it, as Enter does.
        if let Dialog::Form(form) = self && form.focus == FOCUS_CHOOSE { return if keysym == 0x20 { Reaction::Run(DialogAct::Choose, None) } else { Reaction::Stay(false) }; }
        // On the program switch of a form: Left / Right / Space choose.
        if let Dialog::Form(form) = self && form.focus == 2 {
            let next = match keysym { 0xff51 => Program::Claude, 0xff53 => Program::Codex, 0x20 => if form.program == Program::Claude { Program::Codex } else { Program::Claude }, _ => return Reaction::Stay(false) };
            form.program = next;
            return Reaction::Stay(true);
        }
        // A one-line field: the keys of every field of the window (`edit_key`), copy and cut among them. Enter was the
        // dialog's above, so the editor never takes it as a new line.
        let Some(editor) = self.editor_mut(false) else { return Reaction::Stay(false) };
        let before = editor.text();
        if !super::overview::edit_key(editor, keysym, unshifted, mods, text, false, cx) { return Reaction::Stay(false); }
        if editor.text() != before { self.edited(); }
        Reaction::Stay(true)
    }
    /// The answer to `Cx::paste`: only the first line goes into the field.
    pub fn paste(&mut self, content: &str) -> bool {
        // the palette's field is one line
        if let Dialog::Settings(page) = self && let Some(palette) = page.palette.as_mut() {
            let line = first_line(content);
            palette.hex.insert(line);
            return !line.is_empty();
        }
        // a prompt of the settings takes every line
        if let Dialog::Settings(page) = self && let Some(k) = page.field_focus() {
            // a memory field is one line: only the first of the pasted ones
            let content = if k < super::settings_dialog::MEMORY_AT { content } else { first_line(content) };
            page.prompts.0[k].insert(content);
            return !content.is_empty();
        }
        let Some(editor) = self.editor_mut(false) else { return false };
        let line = first_line(content);
        if line.is_empty() { return false; }
        editor.insert(line);
        self.edited();
        true
    }
    /// The input method's preview (an empty text clears it).
    pub fn preedit(&mut self, preview: &str, cursor: Option<(usize, usize)>) -> bool {
        let Some(editor) = self.editor_mut(true) else { return false };
        if preview.is_empty() { editor.clear_preedit(); } else { editor.set_preedit(first_line(preview), cursor.map(|c| c.0)); }
        true
    }
    /// Text the input method finished.
    pub fn commit(&mut self, finished: &str) -> bool {
        let Some(editor) = self.editor_mut(true) else { return false };
        editor.commit_preedit(first_line(finished));
        self.edited();
        true
    }

    /// The field the input method stands at: a `Prompt`'s, a form's focused one.
    pub fn ime_field(&self) -> Option<usize> { match self { Dialog::Prompt { .. } => Some(0), Dialog::Form(form) => (form.focus < 2).then_some(form.focus), Dialog::NewProject(form) => (form.focus < 2).then_some(form.focus), Dialog::Settings(page) => page.field_focus(), Dialog::Alert { .. } => None } }
}

/// A one-line field, its text drawn as every field of the window draws it (`edit_spans_with`, one text leaf `text`): with the
/// keyboard the caret's line stands at its place and the text scrolls to keep it in view (GTK's entry); without it the text
/// is shown from its start and shortened with "…". `placeholder`: the grey text shown while the field is empty, focused or
/// not, with the caret before it while it has the keyboard (as GTK's entry).
pub(super) fn field(key: Key, focused: bool, editor: &Editor, placeholder: &str) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(FIELD_H);
    n.flex.align = Align::Center;
    n.style.radius = 6.0;
    n.style.padding = Edges { left: FIELD_PAD, top: 0.0, right: FIELD_PAD, bottom: 0.0 };
    n.style.fill = Some(Fills { normal: rustam_style::Role::Panel.color(), hover: None, pressed: None, disabled: None, selected: None });
    n.style.stroke = Some(Stroke { color: if focused { rustam_style::Role::Accent.color() } else { rustam_style::Role::Edge.color() }, width: if focused { 2.0 } else { 1.0 } });
    n.behave = Behave { click: true, cursor: Cursor::Text, ..Behave::default() };
    // The caret's line is the text's colour (GTK's entry); a clear one (no keyboard) is not drawn and does not scroll.
    let (mut spans, caret) = if focused || !editor.text().is_empty() || editor.preedit().is_some() {
        let (spans, caret) = edit_spans_with(editor, FIELD_TEXT, if focused { rustam_style::Role::Text.color() } else { Color { r: 0, g: 0, b: 0, a: 0 } });
        (spans, Some(caret))
    } else { (Vec::new(), None) };
    if editor.text().is_empty() && editor.preedit().is_none() {
        spans.push(Span { text: placeholder.into(), color: rustam_style::Role::TextMuted.color(), size: FIELD_TEXT, weight: 400, italic: false, image: None, family: None });
    }
    let mut body = Node::new(key.child_text("text"), Kind::Leaf(Leaf::Text(TextSpec { spans, wrap: false, ellipsis: true, caret, ..TextSpec::default() })));
    body.size.w = fill();
    n.children.push(body);
    n
}
/// A field of lines (a prompt of the settings), drawn as `field` but wrapped and as tall as its text.
pub(super) fn text_box(key: Key, focused: bool, editor: &Editor) -> Node {
    let mut n = Node::new(key, Kind::Col);
    n.size.w = fill();
    n.style.radius = 6.0;
    n.style.padding = Edges { left: FIELD_PAD, top: 6.0, right: FIELD_PAD, bottom: 6.0 };
    n.style.fill = Some(Fills { normal: rustam_style::Role::Panel.color(), hover: None, pressed: None, disabled: None, selected: None });
    n.style.stroke = Some(Stroke { color: if focused { rustam_style::Role::Accent.color() } else { rustam_style::Role::Edge.color() }, width: if focused { 2.0 } else { 1.0 } });
    n.behave = Behave { click: true, cursor: Cursor::Text, ..Behave::default() };
    let (spans, caret) = edit_spans_with(editor, FIELD_TEXT, if focused { rustam_style::Role::Text.color() } else { Color { r: 0, g: 0, b: 0, a: 0 } });
    let mut body = Node::new(key.child_text("text"), Kind::Leaf(Leaf::Text(TextSpec { spans, wrap: true, caret: Some(caret), ..TextSpec::default() })));
    body.size.w = fill();
    n.children.push(body);
    n
}
fn button(k: usize, label: &str, danger: bool, focused: bool) -> Node { button_with(button_key(k), label, danger, focused) }
/// A button of a dialog under its own `key` (the buttons of the question over the settings page).
pub(super) fn button_with(key: Key, label: &str, danger: bool, focused: bool) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.h = fixed(32.0);
    n.flex.align = Align::Center;
    n.style.radius = 6.0;
    n.style.padding = Edges { left: 16.0, top: 0.0, right: 16.0, bottom: 0.0 };
    let (normal, hover, pressed) = if danger { (rustam_style::Role::DangerButton.color(), rustam_style::Role::DangerButtonHover.color(), rustam_style::Role::DangerButtonPressed.color()) } else { (rustam_style::Role::Button.color(), rustam_style::Role::Hover.color(), rustam_style::Role::Pressed.color()) };
    n.style.fill = Some(Fills { normal, hover: Some(hover), pressed: Some(pressed), disabled: None, selected: None });
    n.style.stroke = Some(Stroke { color: if focused { rustam_style::Role::Accent.color() } else { rustam_style::Role::Edge.color() }, width: if focused { 2.0 } else { 1.0 } });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
    // The label keeps its own width while the button has room and is shortened with "…" when the button is narrowed to
    // its box (a long conversation's name in the chooser, "Go back to rustam …" in a narrow window).
    let mut label = text(key.child_text("label"), label, if danger { rustam_style::Role::Danger.color() } else { rustam_style::Role::Text.color() }, 13.0, false);
    if let Kind::Leaf(Leaf::Text(spec)) = &mut label.kind { spec.ellipsis = true; }
    n.children.push(label);
    n
}
/// The old hub's `suggested-action` button (Create, Start, the reader's Send; `style.css:10-11`): the accent with black
/// text, lighter under the pointer.
pub(super) fn suggested(mut n: Node) -> Node {
    if let Some(fills) = &mut n.style.fill { fills.normal = rustam_style::Role::Accent.color(); fills.hover = Some(rustam_style::Role::AccentHover.color()); fills.disabled = Some(rustam_style::Role::AccentDisabled.color()); }
    for child in &mut n.children {
        if let Kind::Leaf(Leaf::Text(spec)) = &mut child.kind { for s in &mut spec.spans { s.color = rustam_style::Role::TextOnAccent.color(); } }
    }
    n
}
/// One of two buttons of a choice (the program of a new session): the chosen one is filled.
pub(super) fn choice(k: usize, label: &str, chosen: bool, focused: bool) -> Node { choice_with(button_key(k), label, chosen, focused) }
/// A choice under its own `key` (the styles of the settings page).
pub(super) fn choice_with(key: Key, label: &str, chosen: bool, focused: bool) -> Node {
    let mut n = button_with(key, label, false, focused);
    if chosen { n.style.fill = Some(Fills { normal: rustam_style::Role::Pressed.color(), hover: Some(rustam_style::Role::ChosenHover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None }); }
    n
}
/// A line of text across the dialog, wrapped.
fn wrapped(key: Key, value: &str, color: Color) -> Node { wrapped_sized(key, value, color, 12.0) }
/// A line of text of `size` across the dialog, wrapped: a title or a row's name that does not fit the box goes on to the
/// next line, not past its edge.
pub(super) fn wrapped_sized(key: Key, value: &str, color: Color, size: f32) -> Node {
    let mut n = text(key, value, color, size, false);
    if let Kind::Leaf(Leaf::Text(spec)) = &mut n.kind { spec.wrap = true; }
    n.size.w = fill();
    n
}
/// A check box with its label (button `k`): the box is filled when it is on.
fn check(k: usize, label: &str, on: bool, focused: bool) -> Node {
    let key = button_key(k);
    let mut n = Node::new(key, Kind::Row);
    n.size.h = fixed(28.0);
    n.flex = Flex { gap: 8.0, align: Align::Center, justify: Justify::Start, wrap: None };
    n.style.radius = 6.0;
    n.style.padding = Edges { left: 4.0, top: 0.0, right: 8.0, bottom: 0.0 };
    n.style.stroke = focused.then_some(Stroke { color: rustam_style::Role::Accent.color(), width: 2.0 });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
    let mut mark = Node::new(key.child_text("box"), Kind::Stack);
    mark.size.w = fixed(16.0); mark.size.h = fixed(16.0);
    mark.style.radius = 3.0;
    mark.style.fill = Some(Fills { normal: if on { rustam_style::Role::Accent.color() } else { rustam_style::Role::Panel.color() }, hover: None, pressed: None, disabled: None, selected: None });
    mark.style.stroke = Some(Stroke { color: if on { rustam_style::Role::Accent.color() } else { rustam_style::Role::CheckEdge.color() }, width: 1.0 });
    n.children.push(mark);
    n.children.push(text(key.child_text("label"), label, rustam_style::Role::Text.color(), 13.0, false));
    n
}
/// The first field of a form with its "Choose…" (button `k`) beside it.
fn chooser_row(f: &Field, focus: usize, k: usize) -> Node {
    let mut row = Node::new(dialog_key().child_text("field-row").child_number(0), Kind::Row);
    row.size.w = fill(); row.size.h = fixed(FIELD_H);
    row.flex = Flex { gap: 8.0, align: Align::Center, justify: Justify::Start, wrap: None };
    row.children.push(field(field_n_key(0), focus == 0, &f.editor, &tr(f.placeholder)));
    row.children.push(button(k, &tr("Choose…"), false, focus == FOCUS_CHOOSE));
    row
}
/// The dialog as a modal branch over the root, in the upper third of the window, centred across.
pub fn branch(dialog: &Dialog, viewport: SizePx, scale120: u32) -> Node {
    let width = if matches!(dialog, Dialog::Form(_) | Dialog::NewProject(_) | Dialog::Settings(_)) { FORM_WIDTH } else { WIDTH };
    let mut col = card(dialog_key(), width);
    let mut buttons: Vec<Node> = Vec::new();
    match dialog {
        Dialog::Alert { title, body, buttons: list, focus } => {
            col.children.push(text(dialog_key().child_text("title"), title.as_str(), rustam_style::Role::Text.color(), 16.0, true));
            let mut b = text(dialog_key().child_text("body"), body.as_str(), rustam_style::Role::Text.color(), 13.0, false);
            if let Kind::Leaf(Leaf::Text(spec)) = &mut b.kind { spec.wrap = true; }
            b.size.w = fill();
            col.children.push(b);
            buttons.extend(list.iter().enumerate().map(|(k, b)| button(k, &b.label, b.danger, *focus == k)));
        }
        Dialog::Prompt { title, label, ok_label, editor, focus, .. } => {
            col.children.push(text(dialog_key().child_text("title"), title.as_str(), rustam_style::Role::Text.color(), 16.0, true));
            col.children.push(wrapped(dialog_key().child_text("label"), label.as_str(), rustam_style::Role::TextMuted.color()));
            col.children.push(field(field_key(), *focus == 0, editor, ""));
            buttons.push(button(0, &tr("Cancel"), false, *focus == 1));
            buttons.push(button(1, ok_label, false, *focus == 2));
        }
        // The page stays drawn under the question "Empty the hub trash?" (`settings_dialog::question_branch`); while it is
        // asked, the focus is the question's.
        Dialog::Settings(page) => {
            let asking = page.asking.is_some();
            if page.list_busy || page.listing.is_some() {
                col.children.push(scrolled(super::settings_dialog::restore_content(page), viewport, scale120));
                buttons.push(button(0, &tr("Cancel"), false, page.focus == 0));
                let restore = button(1, &tr("Restore"), false, page.focus == 1);
                buttons.push(if page.selected.is_some() { restore } else { super::view::dimmed(restore) });
            } else {
                col.children.push(scrolled(super::settings_dialog::content(page), viewport, scale120));
                let apply = button(super::settings_dialog::FOCUS_APPLY, &tr("Apply"), false, !asking && page.focus == super::settings_dialog::FOCUS_APPLY);
                // What is chosen on the page looks as what is in force does (a selected button): these words beside "Apply" say
                // that the window has not taken it yet.
                if page.is_pending() { buttons.push(text(dialog_key().child_text("pending"), tr("Not applied yet"), rustam_style::Role::Accent.color(), 12.0, false)); }
                buttons.push(if page.is_pending() { suggested(apply) } else { super::view::dimmed(apply) });
                buttons.push(button(super::settings_dialog::FOCUS_CLOSE, &tr("Close"), false, !asking && page.focus == super::settings_dialog::FOCUS_CLOSE));
            }
        },
        Dialog::Form(form) => {
            col.children.push(text(dialog_key().child_text("title"), tr("New session"), rustam_style::Role::Text.color(), 16.0, false));
            for (k, f) in form.fields.iter().enumerate() {
                col.children.push(text(dialog_key().child_text("label").child_number(k as u64), tr(f.label), rustam_style::Role::TextMuted.color(), 12.0, false));
                // The folder and its "Choose…" (button 4) stand in one row.
                if k == 0 { col.children.push(chooser_row(f, form.focus, 4)); } else { col.children.push(field(field_n_key(k), form.focus == k, &f.editor, &tr(f.placeholder))); }
            }
            col.children.push(wrapped(dialog_key().child_text("hint"), &tr(super::new_session::HINT), rustam_style::Role::TextMuted.color()));
            col.children.push(text(dialog_key().child_text("label-program"), tr("Program"), rustam_style::Role::TextMuted.color(), 12.0, false));
            let mut choices = flow(dialog_key().child_text("program"), vec![
                choice(2, "Claude Code", form.program == Program::Claude, form.focus == 2 && form.program == Program::Claude),
                choice(3, "Codex", form.program == Program::Codex, form.focus == 2 && form.program == Program::Codex),
            ]);
            choices.size.w = fill(); choices.size.h = AxisRule { rule: SizeRule::Content, min: Some(BUTTONS_H), max: None };
            col.children.push(choices);
            if let Some(error) = &form.error {
                let mut e = text(dialog_key().child_text("error"), error.as_str(), rustam_style::Role::Danger.color(), 12.0, false);
                if let Kind::Leaf(Leaf::Text(spec)) = &mut e.kind { spec.wrap = true; }
                e.size.w = fill();
                col.children.push(e);
            }
            buttons.push(button(0, &tr("Cancel"), false, form.focus == 3));
            buttons.push(suggested(button(1, &tr(form.start_label()), false, form.focus == 4)));
        }
        Dialog::NewProject(form) => {
            col.children.push(text(dialog_key().child_text("title"), tr("New project"), rustam_style::Role::Text.color(), 16.0, false));
            for (k, f) in form.fields.iter().enumerate() {
                col.children.push(text(dialog_key().child_text("label").child_number(k as u64), tr(f.label), rustam_style::Role::TextMuted.color(), 12.0, false));
                // Each field stands in a row of its own: "Choose…" of the parent folder goes beside it.
                let mut row = Node::new(dialog_key().child_text("field-row").child_number(k as u64), Kind::Row);
                row.size.w = fill(); row.size.h = fixed(FIELD_H);
                row.flex = Flex { gap: 8.0, align: Align::Center, justify: Justify::Start, wrap: None };
                row.children.push(field(field_n_key(k), form.focus == k, &f.editor, &tr(f.placeholder)));
                if k == 0 { row.children.push(button(3, &tr("Choose…"), false, form.focus == FOCUS_CHOOSE)); }
                col.children.push(row);
            }
            col.children.push(wrapped(dialog_key().child_text("preview"), &form.preview, rustam_style::Role::TextMuted.color()));
            col.children.push(check(2, &tr("Start a session"), form.start_session, form.focus == 2));
            if let Some(note) = &form.note {
                col.children.push(wrapped(dialog_key().child_text("error"), &note.text, if note.error { rustam_style::Role::Danger.color() } else { rustam_style::Role::Text.color() }));
            }
            if let Some(why) = &form.denied {
                col.children.push(wrapped(dialog_key().child_text("denied"), &tr_known(why), rustam_style::Role::Warn.color()));
            }
            buttons.push(button(0, &tr("Cancel"), false, form.focus == 3));
            let create = suggested(button(1, &tr(form.create_label()), false, form.focus == 4));
            buttons.push(if form.denied.is_some() { super::view::dimmed(create) } else { create });
        }
    }
    // The settings are a dialog window of the old hub's (`Adw.Dialog` over the hub): it stands in the middle of the window.
    let anchor = if matches!(dialog, Dialog::Settings(_)) { Anchor::Centre } else { upper_third(width, viewport, scale120) };
    finish(col, dialog_key(), buttons, anchor)
}
/// The room left between a centred dialog and the window's edges, above and below, logical px.
pub const MARGIN: f32 = 24.0;
/// The buttons' row of `finish`, logical px.
const BUTTONS_H: f32 = 34.0;
/// Buttons side by side as a flow, each at its own width: a line that does not hold them all carries the rest on the next
/// line, and a button wider than the line is narrowed to it.
pub(super) fn flow(key: Key, children: Vec<Node>) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.flex = Flex { gap: 8.0, align: Align::Center, justify: Justify::Start, wrap: Some(Wrap { cell_w: 0.0, columns: 0, own_widths: true, whole: false }) };
    n.children = children;
    n
}
pub fn scroll_key() -> Key { dialog_key().child_text("scroll") }
/// The lines of a tall dialog (the settings) in a column that scrolls: it is as tall as they are, at most as tall as the
/// window leaves for it once the dialog's edges, its buttons and `MARGIN` above and below are taken.
fn scrolled(lines: Vec<Node>, viewport: SizePx, scale120: u32) -> Node {
    let mut inner = Node::new(scroll_key().child_text("lines"), Kind::Col);
    inner.size.w = fill();
    inner.flex = Flex { gap: 12.0, align: Align::Stretch, justify: Justify::Start, wrap: None };
    inner.children = lines;
    let window_h = viewport.h as f32 * 120.0 / scale120.max(1) as f32;
    let room = (window_h - 2.0 * MARGIN - 2.0 * PAD - 12.0 - BUTTONS_H).max(0.0);
    let mut scroll = Node::new(scroll_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
    scroll.size.w = fill();
    scroll.size.h = AxisRule { rule: SizeRule::Content, min: None, max: Some(room) };
    scroll.children.push(inner);
    scroll
}
/// The place of most dialogs: the upper third of the window, centred across.
pub(super) fn upper_third(width: f32, viewport: SizePx, scale120: u32) -> Anchor {
    Anchor::Point(Point { x: (viewport.w - logical_px(width, scale120)) / 2, y: viewport.h * 3 / 10 })
}
/// The frame of a dialog (`key`, `width` logical px): its fill, edge, corners and inner padding.
pub(super) fn card(key: Key, width: f32) -> Node {
    let mut col = Node::new(key, Kind::Col);
    col.size.w = fixed(width);
    col.flex = Flex { gap: 12.0, align: Align::Stretch, justify: Justify::Start, wrap: None };
    col.style.padding = Edges { left: PAD, top: PAD, right: PAD, bottom: PAD };
    col.style.radius = 10.0;
    col.style.fill = Some(Fills { normal: rustam_style::Role::Popup.color(), hover: None, pressed: None, disabled: None, selected: None });
    col.style.stroke = Some(Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 });
    col
}
/// The row of `buttons` at the bottom of the frame `col`, and the frame made a modal branch at `anchor` (`upper_third`,
/// or `Anchor::Centre`).
pub(super) fn finish(mut col: Node, key: Key, buttons: Vec<Node>, anchor: Anchor) -> Node {
    // The buttons are a flow in a column that keeps it at the right edge: they stand in one line at the right while they
    // fit, and a box too narrow for them puts the last ones on the next line instead of going past its edge.
    let mut row = Node::new(key.child_text("buttons"), Kind::Col);
    row.size.w = fill();
    row.size.h = AxisRule { rule: SizeRule::Content, min: Some(BUTTONS_H), max: None };
    row.flex = Flex { gap: 0.0, align: Align::End, justify: Justify::Center, wrap: None };
    row.children.push(flow(key.child_text("buttons-flow"), buttons));
    col.children.push(row);
    col.overlay = Some(Overlay { anchor, min_width_of_anchor: false, prefer: Side::Below, modal: true });
    col
}

impl Ui {
    /// Open a dialog: it is modal, an open menu closes, the terminal node is told it has no keyboard (see `sync_keys`).
    /// The dialog takes the keyboard, so the overview's field that had it is left and saved by its owner, as the old hub's
    /// entry saved on the leave of its focus (`project_page.rs:287`) — the same as when a popup or the search takes it.
    pub(super) fn open_dialog(&mut self, dialog: Dialog, cx: &mut Cx) {
        self.end_edit(true, cx);
        self.menu = None;
        self.dialog = Some(dialog);
        self.rebuild(cx);
    }
    /// Close the dialog (the input method goes with a field). True when one was open.
    pub(super) fn close_dialog(&mut self, cx: &mut Cx) -> bool {
        let Some(dialog) = self.dialog.take() else { return false };
        if dialog.has_field() { cx.ime(None); }
        true
    }
    /// What a key or a click did: the dialog stays, or it closes and its act runs.
    pub(super) fn dialog_reacted(&mut self, reaction: Reaction, cx: &mut Cx) {
        match reaction {
            Reaction::Stay(false) => {}
            // An edit: the rebuild runs the checks of the new session's form (`recheck_new_session`, their one path).
            Reaction::Stay(true) => { self.rebuild(cx); }
            // Esc on the window of sessions still running is its "Leave open" (`close_all.rs`): their choices are taken back.
            Reaction::Close => {
                let held = self.held_window_open();
                // The question of "New style…" closed the settings page to stand in its place; without an answer the page comes back.
                let style_name = matches!(&self.dialog, Some(Dialog::Prompt { act: DialogAct::NewStyle, .. }));
                self.close_dialog(cx);
                if style_name { self.reopen_settings(cx); }
                if held { self.held_answered(super::close_all::HeldAct::Leave, cx); }
                self.held_due(cx);
                self.rebuild(cx);
            }
            Reaction::Scroll(to) => { if self.dialog_scroll(to) { self.rebuild(cx); } }
            // The form checks first: on an error it stays open with the message, so it is not closed before.
            Reaction::Run(DialogAct::NewSession, _) => self.submit_new_session(cx),
            Reaction::Run(DialogAct::NewProject, _) => self.submit_new_project(cx),
            Reaction::Run(DialogAct::Choose, _) => self.dialog_choose(cx),
            // The settings page stays open: it shows the emptying and the new count.
            Reaction::Run(DialogAct::EmptyTrash, _) => self.empty_trash_now(cx),
            Reaction::Run(DialogAct::GoBack, _) => self.go_back_now(cx),
            Reaction::Run(DialogAct::Language(lang), _) => self.language_pick(lang, cx),
            Reaction::Run(DialogAct::Apply, _) => self.apply_settings(cx),
            // The page stays: the group's buttons act on the styles and the palette (`settings_style.rs`).
            Reaction::Run(DialogAct::Style(act), _) => { self.style_act(act, cx); }
            Reaction::Run(DialogAct::ListTrash, _) => self.list_trash_now(cx),
            Reaction::Run(DialogAct::RestoreTrash, _) => self.restore_trash_now(cx),
            Reaction::Run(act, answer) => { self.close_dialog(cx); self.run_dialog(act, answer, cx); self.held_due(cx); self.rebuild(cx); }
        }
    }
    fn run_dialog(&mut self, act: DialogAct, answer: Option<String>, cx: &mut Cx) {
        match act {
            DialogAct::Close | DialogAct::NewSession | DialogAct::EmptyTrash | DialogAct::GoBack | DialogAct::Apply | DialogAct::Language(_) | DialogAct::Style(_) | DialogAct::ListTrash | DialogAct::RestoreTrash | DialogAct::NewProject | DialogAct::Choose => {}
            DialogAct::NewStyle => match answer.filter(|name| !name.trim().is_empty()) {
                Some(name) => self.style_create(name.trim(), cx),
                // an empty name makes nothing; the page comes back as after Cancel
                None => self.reopen_settings(cx),
            },
            DialogAct::UpdateNow => self.update_download_now(cx),
            DialogAct::NewFolder(project) => if let Some(name) = answer.filter(|name| !name.trim().is_empty()) { self.create_folder(&name, project, cx); },
            DialogAct::RenameFolder(id) => if let Some(name) = answer.filter(|name| !name.trim().is_empty()) { self.rename_folder(id, &name, cx); },
            DialogAct::Rename(target) => if let Some(name) = answer.filter(|name| !name.trim().is_empty()) { self.rename_conversation(target, name.trim().to_owned(), cx); },
            DialogAct::DeleteSession(target) => self.delete_conversation(target, cx),
            DialogAct::DeleteProject(id) => self.delete_project_now(id, cx),
            DialogAct::CloseProject(id) => self.close_project_answered(id, cx),
            DialogAct::CloseMarked => self.close_marked_answered(cx),
            DialogAct::DeleteMarked => self.delete_marked_answered(cx),
            DialogAct::Held(act) => self.held_answered(act, cx),
            DialogAct::SetAsideRegistry => self.set_aside_now(cx),
        }
    }
    /// A click on the button `k` of the dialog.
    pub(super) fn dialog_button(&mut self, k: usize, cx: &mut Cx) -> bool {
        let Some(reaction) = self.dialog.as_mut().map(|d| d.press(k)) else { return false };
        self.dialog_reacted(reaction, cx);
        true
    }
    /// A click on the field.
    pub(super) fn dialog_field_clicked(&mut self, k: usize) -> bool { self.dialog.as_mut().is_some_and(|d| d.focus_field(k)) }
    /// Everything the keyboard and the input method bring while a dialog is open goes here and nowhere else. True when
    /// the event was taken (a key's release is taken too: the key was the dialog's).
    pub(super) fn dialog_event(&mut self, ev: &crate::wl::input::InputEvent, cx: &mut Cx) -> bool {
        use crate::wl::input::InputEvent;
        if self.dialog.is_none() { return false; }
        let before = self.dialog.as_ref().and_then(Dialog::focused_node);
        let reaction = match ev {
            InputEvent::Key { raw, keysym, unshifted, mods, text, pressed, .. } => {
                // The release of a key the dialog took must not reach the terminal when the dialog is gone by then.
                if !*pressed { if let Some(at) = self.swallowed.iter().position(|r| r == raw) { self.swallowed.remove(at); } return true; }
                if !self.swallowed.contains(raw) { self.swallowed.push(*raw); }
                self.dialog.as_mut().map(|d| d.key(*keysym, *unshifted, *mods, text.as_deref(), cx))
            }
            InputEvent::Pasted { content: crate::app::Pasted::Text(t), .. } => self.dialog.as_mut().map(|d| Reaction::Stay(d.paste(t))),
            InputEvent::Preedit { text, cursor } => self.dialog.as_mut().map(|d| Reaction::Stay(d.preedit(text, *cursor))),
            InputEvent::Commit(t) => self.dialog.as_mut().map(|d| Reaction::Stay(d.commit(t))),
            InputEvent::Pasted { .. } => return true,
            _ => return false,
        };
        if let Some(reaction) = reaction { self.dialog_reacted(reaction, cx); }
        self.dialog_reveal(before, cx);
        true
    }
    /// The keyboard moved to another node of a scrolled dialog (Tab, a script's step): the dialog's scroll brings that
    /// node into view (`rustam_tree::reveal`), as a GTK scrolled window follows its focused child, and the window is laid
    /// out again. Only on the move: the owner's own scrolling afterwards is left as it is.
    pub(super) fn dialog_reveal(&mut self, before: Option<Key>, cx: &mut Cx) {
        let Some(now) = self.dialog.as_ref().and_then(Dialog::focused_node).filter(|now| Some(*now) != before) else { return };
        if rustam_tree::reveal(&self.laid, &mut self.state.tree.scroll, now) { self.rebuild(cx); }
    }
    /// A key scrolls the dialog's page (`Reaction::Scroll`): its scroll's offset moves a page (nine tenths of its view, GTK's
    /// page increment) or to an end, kept inside the content. True when it moved.
    fn dialog_scroll(&mut self, to: ScrollTo) -> bool {
        let Some(item) = self.laid.get(scroll_key()) else { return false };
        let (Some(content), Some(view)) = (item.content_size, item.scroll_viewport) else { return false };
        let now = self.state.tree.scroll.get(&scroll_key()).copied().unwrap_or_default();
        let page = (view.h * 9 / 10).max(1);
        let y = match to { ScrollTo::PageUp => now.y - page, ScrollTo::PageDown => now.y + page, ScrollTo::Top => 0, ScrollTo::End => content.h };
        let next = rustam_tree::clamp_scroll(rustam_tree::Offset { x: now.x, y }, content, view, ScrollAxis::Vertical);
        if next == now { return false; }
        self.state.tree.scroll.insert(scroll_key(), next);
        true
    }
    /// After every layout: the field with the keyboard keeps the scroll its text is drawn with (`caret::scroll`), so the next
    /// layout moves the text from where it is on screen; the input method is asked to stand at the caret of the same layout
    /// (`caret::ime_area`).
    pub(super) fn dialog_ime(&mut self, cx: &mut Cx) {
        let Some(k) = self.dialog.as_ref().and_then(Dialog::ime_field) else { return };
        let text = field_n_key(k).child_text("text");
        let scale = self.state.scale120;
        if let Some(px) = super::caret::scroll(&self.root, &self.laid, text, scale, cx) && let Some(editor) = self.dialog.as_mut().and_then(|d| d.editor_mut(false)) { editor.set_scroll(px); }
        let Some(area) = super::caret::ime_area(&self.root, &self.laid, text, scale, cx) else { return };
        cx.ime(Some(area));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::text::rgba;
    use std::sync::Arc;
    use crate::app::{Board, Content, Cx, Pasted, Rect, Size};
    use crate::ui::model::{Model, OwnState, ProjectRow, SessionRow, Status};
    use crate::ui::menu::{Act, menu_key};
    use crate::ui::view::{project_key, session_key};
    use crate::ui::{ScriptAction, UiStats, parse_script};
    use crate::wl::input::InputEvent;
    use rustam_proto::ProgramState;

    fn rig() -> (Ui, Cx) {
        let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/tmp/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
        let row = |id: u64, terminal: Option<&str>, claude: Option<&str>| SessionRow { id, project_id: 0, name: format!("s{id}"), subtitle: String::new(), live: terminal.is_some(), status: Status::Idle, time: String::new(), terminal: terminal.map(str::to_string), card: None,
            own: terminal.map(|_| OwnState { state: Some(ProgramState::Running), agents: 0, tasks: 0, shell: None }), transcript: None, claude: claude.map(str::to_string), foreign_pid: None };
        let model = Model { projects: vec![project], sessions: vec![row(1, Some("s1"), None), row(2, None, Some("conv-2"))], ..Model::default() };
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        (ui, cx)
    }
    fn key(keysym: u32, text: Option<&str>, mods: Modifiers) -> InputEvent {
        let unshifted = if (0x41..=0x5a).contains(&keysym) { keysym + 32 } else { keysym };
        InputEvent::Key { raw: 7, keysym, unshifted, base: unshifted, keypad: false, text: text.map(str::to_string), mods, pressed: true, repeat: false }
    }
    fn press(r: &mut (Ui, Cx), keysym: u32) { r.0.event(key(keysym, None, Modifiers::default()), &mut r.1); }
    fn ctrl(r: &mut (Ui, Cx), ch: char, shift: bool) { r.0.event(key(ch as u32, None, Modifiers { ctrl: true, shift, ..Modifiers::default() }), &mut r.1); }
    fn typed(r: &mut (Ui, Cx), s: &str) { for c in s.chars() { r.0.event(key(c as u32, Some(&c.to_string()), Modifiers::default()), &mut r.1); } }
    fn field_text(r: &(Ui, Cx)) -> String { r.0.dialog.as_ref().and_then(Dialog::editor).map(Editor::text).unwrap_or_default() }
    fn left_click(r: &mut (Ui, Cx), x: f64, y: f64) {
        r.0.event(InputEvent::PointerMove { x, y }, &mut r.1);
        r.0.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut r.1);
        r.0.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut r.1);
    }
    fn centre(r: &(Ui, Cx), key: Key) -> (f64, f64) { let b = r.0.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect; (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2)) }
    fn rename_prompt(r: &mut (Ui, Cx)) { r.0.run_act(Act::Rename, Target::Session(1), &mut r.1); }
    fn delete_alert() -> Dialog {
        Dialog::alert("Delete project p?", "It cannot be undone.", vec![
            Button { label: "Delete".into(), act: DialogAct::Rename(Target::Project(0)), danger: true },
            Button { label: "Cancel".into(), act: DialogAct::Close, danger: false }])
    }

    #[test]
    fn the_button_that_does_the_dialogs_work_is_the_old_hubs_suggested_one() {
        fn find(n: &Node, key: Key) -> Option<&Node> { if n.key == key { Some(n) } else { n.children.iter().find_map(|c| find(c, key)) } }
        let look = |r: &(Ui, Cx), k: usize| {
            let n = find(&r.0.root, button_key(k)).unwrap_or_else(|| panic!("button {k}"));
            let label = match &n.children[0].kind { Kind::Leaf(Leaf::Text(spec)) => spec.spans[0].color, _ => panic!("a label") };
            // (A dimmed one, the project form without the right to create, has the dimmed label.)
            (n.style.fill.as_ref().map(|f| f.normal), if n.behave.disabled { rgba(0, 0, 0) } else { label })
        };
        for script in [ScriptAction::NewDialog, ScriptAction::NewProject] {
            let mut r = rig();
            r.0.run_script(script.clone(), &mut r.1);
            assert_eq!(look(&r, 1), (Some(rustam_style::Role::Accent.color()), rgba(0, 0, 0)), "{script:?}: Start / Create");
            assert_eq!(look(&r, 0), (Some(rustam_style::Role::Button.color()), rustam_style::Role::Text.color()), "{script:?}: Cancel is a plain button");
        }
    }
    #[test]
    fn rename_opens_a_prompt_with_the_name_selected_and_closes_the_menu() {
        let mut r = rig();
        let (x, y) = centre(&r, session_key(1));
        r.0.event(InputEvent::PointerMove { x, y }, &mut r.1);
        r.0.event(InputEvent::PointerButton { x, y, button: 0x111, pressed: true }, &mut r.1);
        r.0.event(InputEvent::PointerButton { x, y, button: 0x111, pressed: false }, &mut r.1);
        assert!(r.0.menu.is_some());
        let (mx, my) = centre(&r, crate::ui::menu::item_key(3));
        left_click(&mut r, mx, my);
        assert!(r.0.menu.is_none() && r.0.laid.get(menu_key()).is_none(), "opening a dialog closes the menu");
        assert!(matches!(&r.0.dialog, Some(Dialog::Prompt { title, .. }) if title == "Rename session"));
        assert_eq!(field_text(&r), "s1");
        assert_eq!(r.0.dialog.as_ref().and_then(Dialog::editor).and_then(Editor::selected_text), Some("s1".to_string()), "selected whole");
        assert!(r.0.laid.get(dialog_key()).is_some_and(|d| d.overlay.is_some_and(|o| o.modal)) && r.0.laid.get(field_key()).is_some());
        // The saved conversation: item 6 of its menu.
        r.0.dialog = None; r.0.rebuild(&mut r.1);
        r.0.run_act(Act::Rename, Target::Session(2), &mut r.1);
        assert_eq!(field_text(&r), "s2");
    }
    #[test]
    fn under_a_dialog_the_keys_and_the_clicks_reach_neither_the_list_nor_the_terminal() {
        let mut r = rig();
        r.0.give_keys(crate::ui::Holder::Search);
        rename_prompt(&mut r);
        let held = r.0.keys;
        let before = (r.0.state.selected_project, r.0.state.selected_session, r.0.state.projects_hidden);
        press(&mut r, 0xffc6); // F9, the window's own combination
        ctrl(&mut r, '2', false);
        typed(&mut r, "z");
        assert_eq!((r.0.state.selected_project, r.0.state.selected_session, r.0.state.projects_hidden), before);
        assert!(r.0.swallowed.len() <= 1 && r.0.dialog.is_some());
        let (x, y) = centre(&r, project_key(0));
        let shown = r.0.state.selected_session;
        left_click(&mut r, x, y);
        assert_eq!(r.0.state.selected_session, shown, "a click on a row under the dimming does nothing");
        assert!(r.0.dialog.is_some() && r.0.keys == held, "the click did not move the keyboard under the dialog either");
        r.0.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("q".into()) }, &mut r.1);
        assert_eq!(field_text(&r), "zq", "the typed letter and the paste went into the field");
    }
    #[test]
    fn esc_closes_without_an_act_and_enter_on_a_dangerous_alert_is_cancel() {
        let mut r = rig();
        rename_prompt(&mut r);
        press(&mut r, 0xff1b);
        assert!(r.0.dialog.is_none() && r.0.laid.get(dialog_key()).is_none() && !r.0.toasts.is_shown());
        assert!(!r.1.take_quit(), "Esc closed the dialog and did not quit the window");
        let alert = delete_alert();
        assert_eq!(alert.focus(), 1, "Cancel is the default of a dangerous question");
        r.0.open_dialog(alert, &mut r.1);
        press(&mut r, 0xff0d);
        assert!(r.0.dialog.is_none() && !r.0.toasts.is_shown(), "Enter pressed Cancel: no act ran");
        r.0.open_dialog(delete_alert(), &mut r.1);
        press(&mut r, 0xff09); // Tab: to the Delete button
        assert_eq!(r.0.dialog.as_ref().map(Dialog::focus), Some(0));
        press(&mut r, 0xff09);
        assert_eq!(r.0.dialog.as_ref().map(Dialog::focus), Some(1));
        // A click on a button presses it.
        let (x, y) = centre(&r, button_key(0));
        left_click(&mut r, x, y);
        assert!(r.0.dialog.is_none() && r.0.laid.get(dialog_key()).is_none(), "a click on a button presses it and the dialog closes");
    }
    #[test]
    fn the_prompt_types_deletes_selects_all_and_undoes() {
        let mut r = rig();
        rename_prompt(&mut r);
        ctrl(&mut r, 'a', false);
        typed(&mut r, "ab");
        assert_eq!(field_text(&r), "ab", "Ctrl+A then typing replaces everything");
        press(&mut r, 0xff08);
        assert_eq!(field_text(&r), "a");
        typed(&mut r, "cd");
        press(&mut r, 0xff51);
        press(&mut r, 0xff51);
        press(&mut r, 0xffff);
        assert_eq!(field_text(&r), "ad");
        press(&mut r, 0xff50);
        typed(&mut r, "X");
        assert_eq!(field_text(&r), "Xad");
        press(&mut r, 0xff57);
        r.0.event(key(0xff51, None, Modifiers { shift: true, ..Modifiers::default() }), &mut r.1);
        assert_eq!(r.0.dialog.as_ref().and_then(Dialog::editor).and_then(Editor::selected_text), Some("d".to_string()), "Shift+arrow selects");
        ctrl(&mut r, 'z', false);
        assert_ne!(field_text(&r), "Xad", "Ctrl+Z undid the last edit");
        ctrl(&mut r, 'z', true);
        assert_eq!(field_text(&r), "Xad", "Ctrl+Shift+Z brought it back");
        assert!(r.0.laid.get(dialog_key()).is_some());
    }
    /// KP_Home, KP_Right and KP_End (Num Lock off) move the caret of the dialog's field as Home, Right and End do.
    #[test]
    fn keypad_keys_move_the_caret_of_the_prompt() {
        let mut r = rig();
        rename_prompt(&mut r);
        let pad = |r: &mut (Ui, Cx), keysym: u32| r.0.event(InputEvent::Key { raw: 80, keysym, unshifted: keysym, base: keysym, keypad: true, text: None, mods: Modifiers::default(), pressed: true, repeat: false }, &mut r.1);
        pad(&mut r, 0xff95);
        pad(&mut r, 0xff98);
        typed(&mut r, "y");
        assert_eq!(field_text(&r), "sy1", "KP_Home then KP_Right put the caret after the first letter");
        pad(&mut r, 0xff9c);
        pad(&mut r, 0xff96);
        typed(&mut r, "z");
        assert_eq!(field_text(&r), "syz1", "KP_End then KP_Left");
    }
    /// The dialog's fields had their own key match without copy or cut (Ctrl+C did nothing, Shift+Delete deleted): they
    /// take the keys of every field of the window (`edit_key`), as the old hub's GtkText does.
    #[test]
    fn the_fields_of_a_dialog_copy_cut_and_paste_by_the_keys_of_every_field() {
        let mut r = rig();
        rename_prompt(&mut r);
        let k = |r: &mut (Ui, Cx), keysym: u32, ctrl: bool, shift: bool| r.0.event(key(keysym, None, Modifiers { ctrl, shift, ..Modifiers::default() }), &mut r.1);
        assert_eq!(field_text(&r), "s1");
        ctrl(&mut r, 'c', false);
        assert_eq!(r.1.take_copies(), vec![(Board::Clipboard, "s1".to_owned())], "Ctrl+C copies the selection");
        k(&mut r, 0xff63, true, false);
        assert_eq!(r.1.take_copies(), vec![(Board::Clipboard, "s1".to_owned())], "Ctrl+Insert");
        ctrl(&mut r, 'x', false);
        assert_eq!((r.1.take_copies(), field_text(&r)), (vec![(Board::Clipboard, "s1".to_owned())], String::new()), "Ctrl+X cuts");
        typed(&mut r, "abc");
        k(&mut r, 0xff51, false, true);
        k(&mut r, 0xffff, false, true);
        assert_eq!((r.1.take_copies(), field_text(&r)), (vec![(Board::Clipboard, "c".to_owned())], "ab".to_owned()), "Shift+Delete cuts");
        k(&mut r, 0xff63, false, true);
        ctrl(&mut r, 'v', false);
        assert_eq!(r.1.take_pastes(), vec![Board::Clipboard, Board::Clipboard], "Shift+Insert and Ctrl+V ask the board");
        // the form of a new session: its fields are edited the same way, and an edit keeps the form in step
        r.0.close_dialog(&mut r.1);
        r.0.run_script(ScriptAction::NewDialog, &mut r.1);
        let Some(Dialog::Form(form)) = &r.0.dialog else { panic!("the form") };
        let focus = form.focus;
        assert!(focus < 2, "a field has the keyboard");
        ctrl(&mut r, 'a', false);
        ctrl(&mut r, 'x', false);
        let Some(Dialog::Form(form)) = &r.0.dialog else { panic!("the form") };
        assert!(form.fields[focus].editor.text().is_empty(), "Ctrl+X cut the form's field");
        assert_eq!(r.1.take_copies().len(), 1);
    }
    #[test]
    fn a_paste_takes_the_first_line_and_the_input_method_goes_into_the_field() {
        let mut r = rig();
        rename_prompt(&mut r);
        ctrl(&mut r, 'v', false);
        assert_eq!(r.1.take_pastes(), vec![Board::Clipboard], "Ctrl+V asks the board");
        r.0.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("one\ntwo\nthree".replace("\\n", "\n")) }, &mut r.1);
        assert_eq!(field_text(&r), "one", "the selected name was replaced by the first line only");
        r.0.event(InputEvent::Preedit { text: "ね".into(), cursor: Some((3, 3)) }, &mut r.1);
        assert_eq!(r.0.dialog.as_ref().and_then(Dialog::editor).and_then(|e| e.preedit().map(|p| p.0.to_string())), Some("ね".to_string()));
        r.0.event(InputEvent::Commit("ね".into()), &mut r.1);
        assert_eq!(field_text(&r), "oneね");
        assert!(matches!(r.1.take_ime(), Some(Some(_))), "the input method is asked to stand at the caret while the dialog is open");
        press(&mut r, 0xff1b);
        assert_eq!(r.1.take_ime(), Some(None), "and is let go when it closes");
    }
    #[test]
    fn enter_gives_the_text_to_the_act() {
        let mut r = rig();
        rename_prompt(&mut r);
        ctrl(&mut r, 'a', false);
        typed(&mut r, "new");
        press(&mut r, 0xff0d);
        assert!(r.0.dialog.is_none());
        assert_eq!(r.0.toasts.current(), Some(("Renaming is off: this window may not change the project list", true)), "the act got a name and said the registry is not ours");
        // An empty name asks for nothing.
        let mut r2 = rig();
        rename_prompt(&mut r2);
        ctrl(&mut r2, 'a', false);
        press(&mut r2, 0xff08);
        press(&mut r2, 0xff0d);
        assert!(r2.0.dialog.is_none() && !r2.0.toasts.is_shown());
        // Tab walks Field, Cancel, OK; Enter on Cancel closes without the act.
        let mut r3 = rig();
        rename_prompt(&mut r3);
        press(&mut r3, 0xff09);
        assert_eq!(r3.0.dialog.as_ref().map(Dialog::focus), Some(1));
        press(&mut r3, 0xff0d);
        assert!(r3.0.dialog.is_none() && !r3.0.toasts.is_shown());
    }
    fn find(n: &Node, key: Key) -> Option<&Node> { if n.key == key { Some(n) } else { n.children.iter().find_map(|c| find(c, key)) } }
    fn spans(n: &Node) -> (String, Color) { match &n.kind { Kind::Leaf(Leaf::Text(s)) => (s.spans.iter().map(|s| s.text.as_str()).collect(), s.spans[0].color), _ => panic!("not a text") } }
    #[test]
    fn an_empty_field_of_a_form_shows_its_placeholder_and_the_new_session_has_the_old_hubs_hint() {
        let mut r = rig();
        r.0.open_new_dialog(&mut r.1);
        let Some(Dialog::Form(form)) = r.0.dialog.as_mut() else { panic!("no form") };
        form.fields[1].editor.set_text("");
        form.focus = 1;
        let view = SizePx { w: 1405, h: 942 };
        let node = branch(r.0.dialog.as_ref().unwrap(), view, 120);
        assert_eq!(find(&node, field_n_key(1).child_text("text")).map(spans), Some(("session name (for @mentions)".to_string(), rustam_style::Role::TextMuted.color())), "shown while empty, in focus too");
        let caret = find(&node, field_n_key(1).child_text("text")).and_then(|n| if let Kind::Leaf(Leaf::Text(s)) = &n.kind { s.caret } else { None });
        assert_eq!(caret.map(|c| (c.span, c.at, c.color)), Some((0, 0, rustam_style::Role::Text.color())), "the caret's line before the placeholder");
        assert_eq!(find(&node, dialog_key().child_text("hint")).map(|n| spans(n).0).as_deref(), Some(super::super::new_session::HINT));
        // A field with text shows the text.
        r.0.dialog = None;
        r.0.open_new_project(&mut r.1);
        let node = branch(r.0.dialog.as_ref().unwrap(), view, 120);
        assert_eq!(find(&node, field_n_key(1).child_text("text")).map(|n| spans(n).0).as_deref(), Some("project-folder"));
        let Some(Dialog::NewProject(form)) = r.0.dialog.as_ref() else { panic!("no form") };
        assert_eq!((form.fields[0].placeholder, form.fields[1].placeholder), ("/path/to/parent", "project-folder"));
        let parent = form.fields[0].editor.text();
        assert!(!parent.is_empty());
        assert_eq!(find(&node, field_n_key(0).child_text("text")).map(|n| spans(n).0), Some(parent));
    }
    /// The folder field of a new session with a long path and the caret at its end (a GtkEntry): with the keyboard the text is
    /// scrolled, not shortened, and the caret's line, the drawn one and the input method's, is inside the field; the editor
    /// keeps the scroll as laid out, and laying out again from it gives the same place. Without the keyboard the field shows
    /// the path from its start with "…".
    #[test]
    fn a_long_path_in_a_dialogs_field_keeps_the_caret_at_its_end_in_view() {
        use std::{cell::RefCell, path::Path, rc::Rc, time::Instant};
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let (mut ui, _) = rig();
        let mut cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.open_new_dialog(&mut cx);
        let path = "/home/someone/projects/".to_string() + &"a-rather-long-folder-name/".repeat(8) + "end";
        assert!(ui.dialog_set_field(0, &path));
        ui.rebuild(&mut cx);
        let text = field_n_key(0).child_text("text");
        let lay = |ui: &Ui, cx: &Cx| { let (spec, inner) = super::super::caret::laid_text(&ui.root, &ui.laid, text).unwrap(); (super::super::text::layout(spec, Some(inner.w), 120, |s: &str, st: &crate::panel_render::text::TextStyle| cx.measure_text(s, st)), inner) };
        let (lines, inner) = lay(&ui, &cx);
        assert!(lines.scroll > 0, "the text is scrolled: {}", lines.scroll);
        assert!(lines.pieces.iter().all(|p| !p.text.contains('…')), "not shortened");
        let caret = super::super::caret::line(&lines, (inner.x, inner.y), 120).expect("the caret is drawn");
        assert!(caret.x0 >= inner.x && caret.x1 <= inner.x + inner.w, "the caret {caret:?} is inside the field {inner:?}");
        let ime = super::super::caret::ime_area(&ui.root, &ui.laid, text, 120, &cx).expect("the input method's box").rect;
        assert_eq!(ime.x0, caret.x0, "the input method stands at the drawn caret");
        let Some(Dialog::Form(form)) = ui.dialog.as_ref() else { panic!("no form") };
        assert_eq!(form.fields[0].editor.scroll(), lines.scroll, "the editor keeps the scroll as laid out");
        ui.rebuild(&mut cx);
        assert_eq!(lay(&ui, &cx).0.scroll, lines.scroll, "laid out again from it: the same place");
        // The keyboard goes to the name: the folder shows its start, shortened.
        let Some(Dialog::Form(form)) = ui.dialog.as_mut() else { panic!("no form") };
        form.focus = 1;
        ui.rebuild(&mut cx);
        let (lines, _) = lay(&ui, &cx);
        assert_eq!(lines.scroll, 0);
        assert!(lines.pieces.first().is_some_and(|p| p.text.starts_with("/home/someone")) && lines.pieces.iter().any(|p| p.text.ends_with('…')), "from the start with \"…\"");
    }
    #[test]
    fn the_script_drives_toasts_and_dialogs() {
        let list = parse_script("toast Hello there;dialog-key Enter;dialog-key Esc;dialog-key tab;dialog-type ab\\n").unwrap();
        assert!(matches!(&list[0], ScriptAction::Toast(t) if t == "Hello there"));
        assert!(matches!(list[1], ScriptAction::DialogKey(0xff0d)) && matches!(list[2], ScriptAction::DialogKey(0xff1b)) && matches!(list[3], ScriptAction::DialogKey(0xff09)));
        assert!(matches!(&list[4], ScriptAction::DialogType(t) if t == "ab\n"));
        assert!(parse_script("dialog-key F5").is_err());
        let mut r = rig();
        rename_prompt(&mut r);
        r.0.run_script(ScriptAction::DialogType("x".into()), &mut r.1);
        assert_eq!(field_text(&r), "x");
        r.0.run_script(ScriptAction::DialogKey(0xff0d), &mut r.1);
        assert!(r.0.dialog.is_none() && r.0.toasts.is_shown());
    }
    #[test]
    fn the_move_chooser_and_the_quick_reference_keep_every_part_inside_the_box_in_a_window_of_200_to_500_px() {
        for width in [200, 350, 500] {
            for (open, popup) in [("move-open 0", super::super::move_picker::popup_key()), ("quick-open", super::super::quick_ref::popup_key())] {
                let mut r = rig();
                r.0.resize(Size { w: width, h: 800 }, 120, &mut r.1);
                for step in parse_script(open).unwrap() { r.0.run_script(step, &mut r.1); }
                r.0.rebuild(&mut r.1);
                let outside = super::narrow::off_the_edge(&r.0.laid, popup, width as i32);
                assert!(outside.is_empty(), "{open} at {width} px: parts outside the box: {outside:?}");
            }
        }
    }
    #[test]
    fn the_settings_and_the_forms_keep_every_part_inside_the_box_in_a_window_of_200_to_500_px() {
        for width in [200, 350, 500] {
            for open in ["settings-open", "new-dialog", "new-project"] {
                let mut r = rig();
                r.0.resize(Size { w: width, h: 800 }, 120, &mut r.1);
                for step in parse_script(open).unwrap() { r.0.run_script(step, &mut r.1); }
                r.0.rebuild(&mut r.1);
                let outside = super::narrow::off_the_edge(&r.0.laid, dialog_key(), width as i32);
                assert!(outside.is_empty(), "{open} at {width} px: parts outside the box: {outside:?}");
                // the buttons are reachable: their row stands in the box, below the content
                let buttons = r.0.laid.get(dialog_key().child_text("buttons")).unwrap_or_else(|| panic!("{open}: no buttons"));
                assert!(buttons.rect.bottom() <= 800, "{open} at {width} px: the buttons {:?} are in the window", buttons.rect);
            }
        }
    }
}

/// What the tests of the narrow window ask of a box (a dialog, a popup) that is laid out: nothing of it goes past its edges.
#[cfg(test)]
pub(super) mod narrow {
    use rustam_tree::{Key, Laid};
    /// The keys of the parts of the box `root` that stand outside it across, or past the window's `width`.
    pub(in crate::ui) fn off_the_edge(laid: &Laid, root: Key, width: i32) -> Vec<(Key, i32, i32)> {
        let Some(at) = laid.items.iter().position(|i| i.key == root) else { panic!("{root:?} is not laid out") };
        let outer = laid.items[at].rect;
        assert!(outer.x >= 0 && outer.right() <= width, "the box {outer:?} is inside the window of {width} px");
        let inside = |mut i: usize| loop { if i == at { return true; } match laid.items[i].parent { Some(p) => i = p, None => return false } };
        (0..laid.items.len()).filter(|i| *i != at && inside(*i)).map(|i| &laid.items[i])
            .filter(|i| i.rect.w > 0 && (i.rect.x < outer.x || i.rect.right() > outer.right()))
            .map(|i| (i.key, i.rect.x, i.rect.right())).collect()
    }
}
