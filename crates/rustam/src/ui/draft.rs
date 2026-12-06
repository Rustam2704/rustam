//! The draft panel (owner 1.12): a text editor at the bottom of the window for writing long replies to a session, and sending
//! them into it.
//!
//! What the owner sees: a strip at the very bottom of the window, as thick as the notice lane at the top, always there — "✎
//! Draft", the start of the selected session's draft, the key. A click on it (or Ctrl+Shift+D) opens the panel: it grows up
//! from the strip over the whole width of the window and the columns end above it (`ViewState::draft_h`), so the terminal
//! gets shorter and keeps its newest rows and its program's input box in sight over the panel, as at any change of the
//! window's size; its top edge drags its height (both heights), and the columns always keep [`MIN_ABOVE`]. In it the window's field of lines (`lines::LinesField`: the editor of `rustam-edit`, the
//! pointer of a text view) and two commands: Send (Ctrl+Enter) — the text goes into the session as a paste and Enter is
//! pressed, the draft empties and the editor keeps the keyboard; Insert (Ctrl+Shift+Enter) — the text goes into the session's
//! input without Enter, the draft empties and the terminal takes the keyboard. Esc, a click on the strip and Ctrl+Shift+D
//! close it; the text stays. The panel says nothing of whose draft it is (the selected row does) and keeps its hint of keys
//! in the foot; a right click in the editor (a long touch is the same) opens the menu of a text field, Cut, Copy, Paste and
//! Select All, whose items are the editor's own keys (`field_mouse.rs`).
//!
//! Who owns what:
//! - which session the draft is for: the selected row's session (`target`), live or ended; for a "Read-only" row, the
//!   running session of its conversation, else its dead tab (the draft waits there and a resume carries it); for the tab
//!   of a start on its way that resumes a tab, that tab, until the session is up (`Ui::starting_draft_tab`); none on a
//!   project's page. A pasted picture is saved in the paste folder and its path goes in at the caret (`ask/picture.rs`);
//! - each session's text: the state file (`WindowState::drafts`, by session id), the one lasting copy, written at every edit
//!   through the window's one change of the state (`Ui::write`: in memory at once, in the file at the save time, the batch
//!   of `window.json`); it goes with its tab (`WindowState::remove_tab`) and goes over to the session that resumes the tab
//!   (`Ui::draft_carry`, the one place: text, editor and a running dictation go together). The editor of a session
//!   (`Drafts::fields`: caret, selection, undo) is made from that text when the session's draft is first shown in this
//!   run and dropped when the session's unit goes (`session_gone`);
//! - open or not and the height: `Drafts::open`, `Drafts::height` (the height in the state file, `draft_height`);
//! - the keyboard: `Holder::Draft` (`keyboard.rs`), only while the panel is open;
//! - the sending: the window's one way into a session (`ask.rs` sends the answers the same way): Claude Code gets the text
//!   in its input box as a paste its session makes (`Ui::paste_to`, refused when the box is not on screen) and Enter is
//!   pressed when the session says it went in (`draft_pasted`); any other program gets it as the shown terminal's own paste.
//!   One message at a time (`Drafts::sending`); a refusal keeps the draft and the toast says why.
use std::collections::HashMap;
use rustam_tree::{Align, AxisRule, Behave, Cursor, Edges, Fills, Flex, Key, Kind, Leaf, Node, SizeRule, Stroke, logical_px};
use super::Ui;
use super::icons::Chevron;
use super::ask::VoiceTarget;
use super::keyboard::Holder;
use super::lines::{LinesField, PAD_X};
use super::widgets::{fill, fixed, text, text_button};
use crate::app::{Board, Content, Cx, Pasted};
use crate::i18n::{tr, trf};
use crate::wl::input::InputEvent;

/// The strip's height: the notice lane's at the top of the window (owner: "as thick as the notifications strip").
pub const STRIP_H: f32 = super::permission::STRIP_H;
/// The panel's height until the owner drags it, and the least it takes.
const DEFAULT_H: f32 = 320.0;
const MIN_H: f32 = 140.0;
/// What the open panel always leaves the columns above it, logical points: the session column's head, the tab bar and
/// about ten rows of the terminal at the default font, so a dragged panel never squeezes the terminal to a few rows.
const MIN_ABOVE: f32 = 300.0;
/// The panel's parts: the edge that drags its height, the row of its buttons.
const EDGE_H: f32 = 6.0;
const FOOT_H: f32 = 44.0;
const PAD: f32 = 12.0;
const BUTTON_W: f32 = 76.0;
const TEXT_SIZE: f32 = 13.0;
/// The strip's ground: the notice lane's, so the window has the same band at its top and its bottom.
const KEY_HINT: &str = "Ctrl+Shift+D";

pub fn strip_key() -> Key { Key::from_text("draft-strip") }
pub fn panel_key() -> Key { Key::from_text("draft-panel") }
pub fn edge_key() -> Key { panel_key().child_text("edge") }
pub fn field_key() -> Key { Key::from_text("draft-field") }
pub fn send_key() -> Key { panel_key().child_text("send") }
pub fn insert_key() -> Key { panel_key().child_text("insert") }

/// A message on its way: the session, the number of its paste request, and whether Enter follows it (Send) or not (Insert).
#[derive(Clone, Debug, PartialEq)]
struct Sending { session: String, ask: u64, submit: bool }

/// The panel's own state (see the module's head for what lives elsewhere).
#[derive(Default)]
pub(super) struct Drafts {
    open: bool,
    /// The owner's height, logical points; 0 until the state file or a drag gives one.
    height: f32,
    fields: HashMap<String, LinesField>,
    /// The edge held: the pointer's y where the drag started (device pixels) and the height then (logical points).
    resize: Option<(i32, f32)>,
    sending: Option<Sending>,
}
impl Drafts {
    pub(super) fn is_open(&self) -> bool { self.open }
    /// The height the state file kept (none or a bad number: the default).
    pub(super) fn restore(&mut self, height: Option<f32>) { self.height = height.filter(|h| h.is_finite() && *h >= MIN_H).unwrap_or(0.0); }
    /// The unit of `session` went: its editor goes (its text stays in the state file while its tab stays).
    pub(super) fn session_gone(&mut self, session: &str) {
        self.fields.remove(session);
        if self.sending.as_ref().is_some_and(|s| s.session == session) { self.sending = None; }
    }
    fn height(&self) -> f32 { if self.height > 0.0 { self.height } else { DEFAULT_H } }
}

/// The session a draft is for: the selected row's.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Target { pub session: String, pub name: String, pub live: bool, pub claude: bool, pub busy: Option<String>,
    /// A "Read-only" row's dead tab: the draft is written, it goes once the conversation is resumed.
    pub read_only: bool,
    /// The tab a start on its way resumes (`name` is the starting tab's): the draft is written, it goes once the session is up.
    pub starting: bool }

/// What the strip shows: the panel open or not, and the start of the selected session's draft.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StripLook { pub open: bool, pub preview: Option<String>,
    /// The window is narrow enough that its columns hide (`fold.rs`): the keys' hint goes (its tooltip still says them).
    pub narrow: bool }

/// The strip at the bottom of the window (`view::view_with` puts it under the columns).
pub fn strip(look: &StripLook) -> Node {
    let mut n = Node::new(strip_key(), Kind::Row);
    n.size.w = fill(); n.size.h = fixed(STRIP_H);
    n.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
    n.style.padding = Edges { left: 12.0, top: 0.0, right: 10.0, bottom: 0.0 };
    n.style.fill = Some(Fills { normal: rustam_style::Role::Lane.color(), hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(if look.open { tr("Hide the draft editor (Ctrl+Shift+D)") } else { tr("Open the draft editor (Ctrl+Shift+D)") }.into_owned()), ..Behave::default() };
    let content = |mut node: Node| { node.size.w = AxisRule::new(SizeRule::Content); node };
    n.children.push(content(text(strip_key().child_text("sign"), "✎", rustam_style::Role::Accent.color(), 14.0, false)));
    let mut label = content(text(strip_key().child_text("label"), tr("Draft"), rustam_style::Role::Text.color(), 13.0, false));
    if let Kind::Leaf(Leaf::Text(spec)) = &mut label.kind { for s in &mut spec.spans { s.weight = 700; } }
    n.children.push(label);
    // The start of the draft's text when it has text; an empty draft says nothing (the field's own hint is in the panel).
    let mut preview = text(strip_key().child_text("preview"), look.preview.clone().unwrap_or_default(), rustam_style::Role::Text.color(), 12.0, true);
    preview.size.w = fill();
    n.children.push(preview);
    let muted = rustam_style::Role::TextMuted.color();
    if !look.narrow { n.children.push(content(text(strip_key().child_text("keys"), KEY_HINT, muted, 11.0, false))); }
    // The drawn chevron of the column toggles (`icons::Chevron`), as a menu's item that opens a list ends in one.
    n.children.push(super::widgets::chevron(strip_key().child_text("arrow"), if look.open { Chevron::Down } else { Chevron::Up }, 12.0, muted));
    n
}

/// Why Send did not go: the input box of the session `name` has text already.
fn box_has_text(name: &str) -> String {
    trf("Not sent: the input of «{0}» already has text; Insert adds the draft at its caret, or clear it first", &[&name])
}

/// The first line of a draft with text, cut for the strip.
fn preview_of(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let more = text.trim().lines().count() > 1;
    let cut: String = line.chars().take(200).collect();
    Some(if more { format!("{cut} …") } else { cut })
}

fn button(key: Key, label: &str, tooltip: String, enabled: bool, suggested: bool) -> Node {
    let mut b = text_button(key, label);
    if suggested { b = super::dialog::suggested(b); } else {
        b.style.fill = Some(Fills { normal: rustam_style::Role::Button.color(), hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
        b.style.stroke = Some(Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 });
    }
    // At least `BUTTON_W`, wider when the label is (another language): the label is never cut.
    let mut b = super::widgets::fit_label(b, BUTTON_W); b.size.h = fixed(30.0);
    b.flex.justify = rustam_tree::Justify::Center;
    b.behave.tooltip = Some(tooltip);
    if enabled { b } else { super::view::dimmed(b) }
}

impl Ui {
    /// The session the draft panel writes for: the selected row's, when it has one (a running tab or the card of one that
    /// ended). A "Read-only" row (a reader tab of a conversation) writes for the running session of that conversation
    /// when there is one, else for its dead tab: the draft is kept under that tab and goes over to the session that
    /// resumes it (`draft_carry`). The session of a start on its way that resumes a tab (the chosen row from the click
    /// on Resume until the session is up) writes for that tab too: the draft stays the tab's until the session has come,
    /// so a start that fails leaves it where it was. `busy`: a shell holds a command (its output would get the text).
    pub(super) fn draft_target(&self) -> Option<Target> {
        let id = self.state.selected_session?;
        let mut row = self.model.sessions.iter().find(|s| s.id == id && s.project_id == self.state.selected_project)?;
        if let Some(card) = &row.card { return Some(Target { session: card.session.clone(), name: row.name.clone(), live: false, claude: false, busy: None, read_only: false, starting: false }); }
        if row.terminal.is_none() {
            let conversation = row.claude.as_deref().filter(|_| row.transcript.is_some())?;
            match self.model.sessions.iter().find(|s| s.terminal.is_some() && s.claude.as_deref() == Some(conversation)) {
                Some(live) => row = live,
                None => return Some(Target { session: self.row_tab(row)?, name: row.name.clone(), live: false, claude: true, busy: None, read_only: true, starting: false }),
            }
        }
        let session = row.terminal.clone()?;
        if let Some(resumed) = self.starting_draft_tab(&session) { return Some(Target { session: resumed, name: row.name.clone(), live: false, claude: true, busy: None, read_only: false, starting: true }); }
        let live = row.live && !super::view::ended(row);
        let busy = row.own.as_ref().and_then(|o| o.shell.as_ref()).filter(|a| a.working).and_then(|a| a.command.clone());
        Some(Target { session, name: row.name.clone(), live, claude: row.claude.is_some(), busy, read_only: false, starting: false })
    }
    /// The text of `session`'s draft: its editor's when it has one, else the state file's.
    pub(super) fn draft_text(&self, session: &str) -> String {
        if let Some(field) = self.drafts.fields.get(session) { return field.text(); }
        self.saved_draft(session).unwrap_or_default()
    }
    /// The session `to` is up in the place of the tab `from`: the draft of `from` is its draft now, whole — the text in
    /// the state file, its editor (caret, selection, undo) and a dictation that speaks into it. A tab without a draft
    /// carries nothing. The tab `from` leaves the file right after (`WindowState::remove_tab`).
    pub(super) fn draft_carry(&mut self, from: &str, to: &str) {
        let editor = self.drafts.fields.remove(from);
        if editor.is_none() && self.saved_draft(from).is_none() { return; }
        // The editor of `to` is the one that wrote the text, or is made from the text when the draft is next shown.
        match editor {
            Some(field) => { self.drafts.fields.insert(to.to_owned(), field); }
            None => { self.drafts.fields.remove(to); }
        }
        self.voice_draft_moved(from, to);
        self.write(|w| w.carry_draft(from, to));
    }
    /// The editor of `session`'s draft, made from the state file's text the first time.
    pub(super) fn draft_field(&mut self, session: &str) -> &mut LinesField {
        if !self.drafts.fields.contains_key(session) {
            let text = self.draft_text(session);
            self.drafts.fields.insert(session.to_owned(), LinesField::new(&text));
        }
        self.drafts.fields.get_mut(session).expect("made above")
    }
    /// The draft of `session` is being written in this run: its editor is there (made when the draft was shown, dropped
    /// with the session or its tab).
    pub(super) fn draft_editing(&self, session: &str) -> bool { self.drafts.fields.contains_key(session) }
    /// The editor's text goes to the state file (the save time writes it).
    pub(super) fn draft_save(&mut self, session: &str) {
        let Some(text) = self.drafts.fields.get(session).map(LinesField::text) else { return };
        self.write(|w| w.set_draft(session, &text));
    }
    pub(super) fn draft_keys(&self) -> bool { self.keys == Holder::Draft && self.drafts.open && self.dialog.is_none() }
    /// The strip's look for this layout.
    pub(super) fn draft_strip(&self) -> Node {
        let target = self.draft_target();
        let preview = target.as_ref().and_then(|t| preview_of(&self.draft_text(&t.session)));
        strip(&StripLook { open: self.drafts.open, preview, narrow: self.state.room().hidden })
    }
    /// The panel opens (the editor takes the keyboard) or closes (the terminal takes it back when the editor had it).
    pub(super) fn draft_toggle(&mut self) -> bool {
        if self.drafts.open { self.draft_close(); } else { self.drafts.open = true; self.give_keys(Holder::Draft); }
        true
    }
    fn draft_close(&mut self) {
        self.drafts.open = false;
        self.drafts.resize = None;
        if self.keys == Holder::Draft { self.give_keys(Holder::Window); self.tab_keys(); }
    }
    /// Ctrl+Shift+D: closed — it opens with the keyboard; open with the keyboard — it closes; open without — the editor takes it.
    pub(super) fn draft_chord(&mut self) -> bool {
        if self.drafts.open && self.keys != Holder::Draft { self.give_keys(Holder::Draft); return true; }
        self.draft_toggle()
    }
    /// Before the layout: the open panel's editor is measured for the window as it is now.
    pub(super) fn draft_prepare(&mut self, cx: &mut Cx) {
        if !self.drafts.open { return; }
        let Some(target) = self.draft_target() else { return };
        let scale = self.state.scale120.max(1);
        let width = self.state.logical_width();
        let height = self.draft_height_now();
        let box_h = (height - EDGE_H - FOOT_H).max(1.0);
        let text_w = (logical_px(width - 2.0 * PAD, scale) - 2 * logical_px(PAD_X, scale)).max(1);
        self.draft_field(&target.session);
        let measure = |s: &str, st: &crate::panel_render::text::TextStyle| cx.measure_text(s, st);
        if let Some(field) = self.drafts.fields.get_mut(&target.session) {
            field.fit_in(field_key(), text_w, box_h, scale, TEXT_SIZE, &mut self.state.tree.scroll, measure);
        }
    }
    /// The height the panel has now: the owner's, within the window (it always leaves the notice lane and [`MIN_ABOVE`] of
    /// the columns above it).
    fn draft_height_now(&self) -> f32 {
        let window = self.state.viewport.h as f32 * 120.0 / self.state.scale120.max(1) as f32;
        let most = (window - 2.0 * STRIP_H - MIN_ABOVE).max(EDGE_H + FOOT_H + 20.0);
        self.drafts.height().clamp(MIN_H.min(most), most)
    }
    /// The open panel's height in device pixels, 0 while it is closed: what the columns give up (`ViewState::draft_h`).
    pub(super) fn draft_open_px(&self) -> i32 {
        if self.drafts.open { logical_px(self.draft_height_now(), self.state.scale120) } else { 0 }
    }
    /// The open panel at the bottom of the window, standing on the strip, the columns above it (`view::view_with`).
    pub(super) fn draft_branch(&self) -> Option<Node> {
        if !self.drafts.open { return None; }
        let target = self.draft_target();
        let height = self.draft_height_now();
        let focused = self.draft_keys();
        let mut panel = Node::new(panel_key(), Kind::Col);
        panel.size.w = fill(); panel.size.h = fixed(height);
        panel.style.fill = Some(Fills { normal: rustam_style::Role::Panel.color(), hover: None, pressed: None, disabled: None, selected: None });
        let mut edge = Node::new(edge_key(), Kind::Row);
        edge.size.w = fill(); edge.size.h = fixed(EDGE_H);
        edge.style.fill = Some(Fills { normal: rustam_style::Role::Edge.color(), hover: Some(rustam_style::Role::Accent.color()), pressed: Some(rustam_style::Role::Accent.color()), disabled: None, selected: None });
        // A node only for dragging, as the dividers of the columns: the tree's drag moves it (`draft_drag_*`), for the
        // pointer and for a finger alike (`touch.rs` takes such a node by its properties).
        edge.behave = Behave { hover: true, drag: true, cursor: Cursor::ResizeVertical, tooltip: Some(tr("Drag to change the height of the draft editor").into_owned()), ..Behave::default() };
        panel.children.push(edge);
        let mut body = Node::new(panel_key().child_text("body"), Kind::Col);
        body.size.w = fill(); body.size.h = fill();
        body.style.padding = Edges { left: PAD, top: 0.0, right: PAD, bottom: 0.0 };
        match target.as_ref().and_then(|t| self.drafts.fields.get(&t.session).map(|f| (t, f))) {
            Some((t, field)) => {
                let node = field.node(field_key(), focused, &tr("Your draft goes here…"), TEXT_SIZE);
                body.children.push(self.questions.voice_meter(&t.session, &VoiceTarget::Draft, node));
            }
            None => {
                let mut none = text(panel_key().child_text("none"), tr("No session is selected: choose a session in the list to write a draft for it."), rustam_style::Role::TextMuted.color(), 13.0, false);
                if let Kind::Leaf(Leaf::Text(spec)) = &mut none.kind { spec.wrap = true; }
                none.size.w = fill();
                body.children.push(none);
            }
        }
        panel.children.push(body);
        let mut foot = Node::new(panel_key().child_text("foot"), Kind::Row);
        foot.size.w = fill(); foot.size.h = fixed(FOOT_H);
        foot.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
        foot.style.padding = Edges { left: PAD, top: 4.0, right: PAD, bottom: 6.0 };
        let has_text = target.as_ref().is_some_and(|t| !self.draft_text(&t.session).trim().is_empty());
        let sending = self.drafts.sending.is_some();
        // The selected row says whose draft it is: a name is in the line only when the draft goes to another session than the
        // one shown (a reader tab of a conversation that runs in a tab of its own). The sessions are compared, not their
        // names: two tabs may share a name, and a reader has its conversation's.
        let shown = self.state.selected_session.and_then(|id| self.model.sessions.iter().find(|s| s.id == id));
        let elsewhere = |t: &Target| t.live && shown.is_some_and(|row| row.terminal.as_deref() != Some(t.session.as_str()) && row.card.as_ref().is_none_or(|c| c.session != t.session));
        let keys = match &target {
            Some(t) if elsewhere(t) => trf("Goes to «{0}» · Ctrl+Enter send · Ctrl+Shift+Enter insert", &[&t.name]),
            _ => tr("Ctrl+Enter send · Ctrl+Shift+Enter insert · hold Space to dictate").into_owned(),
        };
        let (status, can) = match &target {
            None => (tr("Nothing to send to").into_owned(), false),
            Some(t) if t.read_only => (tr("Read-only: Resume it to send; the draft goes with it").into_owned(), false),
            Some(t) if t.starting => (tr("Starting: the draft goes with it; send when it is up").into_owned(), false),
            Some(t) if !t.live => (tr("Ended: the draft stays here").into_owned(), false),
            Some(_) if sending => (tr("Sending…").into_owned(), false),
            Some(_) if !has_text => (keys, false),
            Some(t) if self.draft_box_has_text(t) => (tr("The input already has text: clear it to Send, or Insert at its caret (Ctrl+Shift+Enter)").into_owned(), true),
            Some(_) => (keys, true),
        };
        // The dictation button first, so it keeps its place whatever the status line says; «×» while a hold runs.
        if let Some(t) = &target { foot.children.extend(self.questions.voice_buttons(&t.session, &VoiceTarget::Draft)); }
        let mut line = text(panel_key().child_text("status"), status.as_str(), rustam_style::Role::TextMuted.color(), 12.0, true);
        // Its keys apart from its words (`hints`).
        if let Kind::Leaf(Leaf::Text(spec)) = &mut line.kind { spec.spans = super::hints::spans(&status, rustam_style::Role::TextMuted.color(), 12.0); }
        line.size.w = fill();
        foot.children.push(line);
        foot.children.push(button(insert_key(), &tr("Insert"), tr("Paste the draft into the session's input without Enter (Ctrl+Shift+Enter)").into_owned(), can, false));
        foot.children.push(button(send_key(), &tr("Send"), tr("Paste the draft into the session and press Enter (Ctrl+Enter)").into_owned(), can, true));
        panel.children.push(foot);
        Some(panel)
    }
    /// The input method stands at the editor's caret while it has the keyboard.
    pub(super) fn draft_ime(&mut self, cx: &mut Cx) {
        if !self.draft_keys() { return; }
        let Some(target) = self.draft_target() else { return };
        if let Some(area) = self.drafts.fields.get(&target.session).and_then(|f| f.ime_area(&self.root, &self.laid, field_key(), self.state.scale120, cx)) { cx.ime(Some(area)); }
    }
    /// The edge taken, moved, let go (the tree's drag, `apply`): the panel is as high as the pointer makes it, within what
    /// the window leaves (`draft_height_now`); the height is written when the drag ends. `y` is in device pixels.
    pub(super) fn draft_drag_start(&mut self, key: Key, y: i32) -> bool {
        if key != edge_key() { return false; }
        self.drafts.resize = Some((y, self.draft_height_now()));
        true
    }
    pub(super) fn draft_drag_move(&mut self, y: i32) -> bool {
        let Some((from, height)) = self.drafts.resize else { return false };
        let dy = (from - y) as f32 * 120.0 / self.state.scale120.max(1) as f32;
        let wanted = (height + dy).max(MIN_H);
        if (wanted - self.drafts.height()).abs() < 0.5 { return false; }
        self.drafts.height = wanted;
        true
    }
    pub(super) fn draft_drag_end(&mut self) {
        if self.drafts.resize.take().is_none() { return; }
        self.drafts.height = self.draft_height_now();
        let height = self.drafts.height;
        self.write(|w| w.draft_height = Some(height));
    }
    /// A click on the strip or the panel's buttons.
    pub(super) fn draft_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        if key == strip_key() { return Some(self.draft_toggle()); }
        if key == send_key() { return Some(self.draft_send(true, cx)); }
        if key == insert_key() { return Some(self.draft_send(false, cx)); }
        let discard = key == VoiceTarget::Draft.discard_key();
        if discard || key == VoiceTarget::Draft.mic_key() {
            let session = self.draft_target()?.session;
            // The hold speaks into the editor, which has the keyboard from now on.
            if !discard { self.give_keys(Holder::Draft); }
            self.voice_press(&session, VoiceTarget::Draft, discard, cx);
            return Some(true);
        }
        None
    }
    /// The pointer on the panel (its edge, its editor), the keys, the paste and the input method while the editor has the
    /// keyboard. True when taken.
    pub(super) fn draft_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        if !self.drafts.open { return false; }
        let session = self.draft_target().map(|t| t.session);
        let held = session.as_deref().is_some_and(|s| self.drafts.fields.get(s).is_some_and(|f| f.pointer.held()));
        // Space held in the editor speaks into it, by the window's one code of dictation (`ask/voice.rs`).
        if self.draft_keys() && matches!(ev, InputEvent::Key { .. }) && let Some(s) = session.as_deref() && self.voice_key(s, VoiceTarget::Draft, ev, cx) { return true; }
        match ev {
            InputEvent::PointerButton { x, y, button: 0x110..=0x112, pressed: true } => {
                let p = self.point(*x, *y);
                let hits = rustam_tree::hit(&self.laid, p);
                if !hits.contains(&panel_key()) {
                    // A press elsewhere takes the keyboard from the editor only where the pressed thing takes it itself (the
                    // terminal, a field, a layer), as with the terminal: a button or a blank place leaves the draft being typed.
                    return false;
                }
                if !hits.contains(&field_key()) { return false; }
                let Some(session) = session else { return true };
                self.give_keys(Holder::Draft);
                match ev {
                    InputEvent::PointerButton { button: 0x110, .. } => {
                        let (now, shift, scale) = (cx.now(), self.press_kind(), self.state.scale120);
                        let (root, laid) = (&self.root, &self.laid);
                        if let Some(field) = self.drafts.fields.get_mut(&session) { field.press(root, laid, field_key(), p, (*x, *y), now, shift, scale, cx); }
                    }
                    // The right button (a finger's hold comes here too, `touch.rs`): the editor takes the keyboard with its
                    // caret and selection as they are, and the menu of a text field opens at the point, without Delete.
                    InputEvent::PointerButton { button: 0x111, .. } => {
                        let field = self.draft_field(&session);
                        let state = (field.editor.selected_text().is_some_and(|s| !s.is_empty()), !field.editor.text().is_empty());
                        self.open_text_field_menu(state, false, p, cx);
                        return true;
                    }
                    _ => {}
                }
                self.rebuild(cx);
                true
            }
            InputEvent::PointerMove { x, y } if held => {
                let Some(session) = session else { return true };
                let (p, scale) = (self.point(*x, *y), self.state.scale120);
                let (root, laid) = (&self.root, &self.laid);
                let moved = self.drafts.fields.get_mut(&session).is_some_and(|f| f.drag(root, laid, field_key(), p, scale, cx));
                if moved { self.rebuild(cx); }
                true
            }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if held => {
                let Some(session) = session else { return true };
                if let Some(text) = self.drafts.fields.get_mut(&session).and_then(LinesField::release) { cx.copy(Board::Primary, text); }
                true
            }
            InputEvent::Key { keysym, unshifted, mods, text, pressed: true, .. } if self.draft_keys() => {
                let enter = matches!(keysym, 0xff0d | 0xff8d);
                if enter && mods.ctrl { self.draft_send(!mods.shift, cx); self.rebuild(cx); return true; }
                let Some(session) = session else {
                    if *keysym == 0xff1b { self.draft_close(); self.rebuild(cx); }
                    return true;
                };
                if *keysym == 0xff1b {
                    let field = self.draft_field(&session);
                    match field.editor.selection() {
                        // Esc lets a selection go first, then hides the panel.
                        Some(_) => { let at = field.editor.caret(); field.editor.set_caret(at, false); }
                        None => self.draft_close(),
                    }
                    self.rebuild(cx);
                    return true;
                }
                let field = self.draft_field(&session);
                let before = field.editor.revision();
                let taken = field.key(*keysym, *unshifted, *mods, text.as_deref(), cx);
                let edited = field.editor.revision() != before;
                if edited { self.draft_save(&session); }
                if taken { self.rebuild(cx); }
                true
            }
            InputEvent::Pasted { board, content } if self.draft_keys() => {
                let Some(session) = session else { return true };
                let text = match content {
                    Pasted::Text(t) => Some(t.clone()),
                    Pasted::Files(files) => crate::term::files_path_text(files),
                    // A picture is saved in the paste folder and its path goes in at the caret, as in the questions
                    // panel's fields; the program reads the picture by that path when the draft is sent.
                    Pasted::Image | Pasted::Picture { .. } => { self.paste_other_into(&session, Some(VoiceTarget::Draft), *board, content, cx); return true; }
                    Pasted::Empty => None,
                };
                if let Some(text) = text { self.draft_field(&session).paste(&text); self.draft_save(&session); self.rebuild(cx); }
                true
            }
            InputEvent::Preedit { text, cursor } if self.draft_keys() => {
                let Some(session) = session else { return true };
                let field = self.draft_field(&session);
                if text.is_empty() { field.editor.clear_preedit(); } else { field.editor.set_preedit(text, cursor.map(|c| c.0)); }
                self.rebuild(cx);
                true
            }
            InputEvent::Commit(t) if self.draft_keys() => {
                let Some(session) = session else { return true };
                self.draft_field(&session).editor.commit_preedit(t);
                self.draft_save(&session);
                self.rebuild(cx);
                true
            }
            _ => false,
        }
    }
    /// Send (`submit`: Enter follows the text) or Insert. The text goes into the selected session, see the module's head.
    /// Nothing goes while the draft is blank or a message is on its way; a session that ended, a shell that runs a command
    /// and a terminal not shown say so, and the draft stays. True when something changed on screen.
    pub(super) fn draft_send(&mut self, submit: bool, cx: &mut Cx) -> bool {
        let Some(target) = self.draft_target() else { self.toast_error(tr("Not sent: no session is selected").into_owned(), cx); return true };
        if self.drafts.sending.is_some() { return false; }
        let text = self.draft_text(&target.session).trim_end().to_owned();
        if text.trim().is_empty() { return false; }
        let name = target.name.clone();
        if target.read_only { self.toast_error(trf("Not sent: «{0}» is read-only; Resume it and the draft goes with it", &[&name]), cx); return true; }
        if target.starting { self.toast_error(trf("Not sent: «{0}» is still starting; the draft stays here", &[&name]), cx); return true; }
        if !target.live { self.toast_error(trf("Not sent: «{0}» has ended; the draft stays here", &[&name]), cx); return true; }
        if let Some(command) = &target.busy { self.toast_error(trf("Not sent: «{0}» is running {1}; the draft stays here", &[&name, &command]), cx); return true; }
        // Send would press Enter on what the owner already typed there too: one message of both he did not mean.
        if submit && self.draft_box_has_text(&target) { self.toast_error(box_has_text(&name), cx); return true; }
        if target.claude {
            match self.paste_to(&target.session, &name, text, false) {
                Ok(ask) => self.drafts.sending = Some(Sending { session: target.session, ask, submit }),
                Err(why) => self.toast_error(why, cx),
            }
            return true;
        }
        let shown = self.pane.as_ref().is_some_and(|o| o.session == target.session);
        let pasted = shown && self.with_pane(cx, |pane, cx| {
            pane.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text(text) }, cx);
            if submit { pane.press_enter(cx); }
        }).is_some();
        if !pasted { self.toast_error(trf("Not sent: the terminal of «{0}» is not shown; the draft stays here", &[&name]), cx); return true; }
        self.draft_sent(&target.session, submit);
        true
    }
    /// Claude Code's input box in the target's shown terminal has text the owner typed, for certain (`Pane::typed_in_box`).
    /// A terminal not shown or a box the screen does not show for certain count as empty. The screen is the witness, not
    /// the row's program: Claude Code started by hand in a shell, or a tab started from outside the window, has the same
    /// box, and no other program draws a ❯ row over a rule.
    fn draft_box_has_text(&self, target: &Target) -> bool {
        self.pane.as_ref().is_some_and(|o| o.session == target.session && o.pane.typed_in_box().is_some())
    }
    /// The text went into `session`: the draft empties (an edit the editor can undo); after Insert the terminal takes the
    /// keyboard to go on writing there, after Send the editor keeps it.
    fn draft_sent(&mut self, session: &str, submit: bool) {
        let field = self.draft_field(session);
        field.editor.select_all();
        field.editor.delete();
        self.draft_save(session);
        if !submit && self.keys == Holder::Draft { self.give_keys(Holder::Window); self.tab_keys(); }
    }
    /// The session's answer to the draft's paste: in, Enter is pressed (Send) and the draft empties; refused, the draft stays
    /// (`paste_answered` tells why).
    pub(super) fn draft_pasted(&mut self, session: &str, answer: &rustam_proto::Pasted, cx: &mut Cx) {
        let Some(sending) = self.drafts.sending.take_if(|s| s.session == session && s.ask == answer.id) else { return };
        if answer.refused.is_none() {
            if sending.submit {
                if self.pane.as_ref().is_some_and(|o| o.session == session) { self.with_pane(cx, |pane, cx| pane.press_enter(cx)); }
                else { self.toast_error(tr("The draft is in the session's input but was not sent: its tab is no longer shown").into_owned(), cx); }
            }
            self.draft_sent(session, sending.submit);
        }
        self.rebuild(cx);
    }
    /// A step of `--script`.
    pub(super) fn script_draft(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let changed = match step {
            Step::Toggle => self.draft_toggle(),
            Step::Type(text) | Step::Paste(text) => {
                if !self.drafts.open { self.drafts.open = true; }
                self.give_keys(Holder::Draft);
                let Some(target) = self.draft_target() else { return (0, 0) };
                self.draft_field(&target.session).paste(&text);
                self.draft_save(&target.session);
                true
            }
            Step::Lines(n) => {
                let text = (1..=n).map(|i| format!("Line {i} of a long draft: the owner writes his answer here, at length, before it goes to the session.")).collect::<Vec<_>>().join("\n");
                return self.script_draft(Step::Paste(text), cx);
            }
            Step::Send => self.draft_send(true, cx),
            Step::Insert => self.draft_send(false, cx),
            Step::Height(h) => { self.drafts.height = h.max(MIN_H); let h = self.drafts.height; self.write(|w| w.draft_height = Some(h)); true }
            Step::VoiceHold => {
                if !self.drafts.open { self.drafts.open = true; }
                self.give_keys(Holder::Draft);
                let Some(target) = self.draft_target() else { return (0, 0) };
                self.voice_hold_inert(&target.session, VoiceTarget::Draft, cx);
                true
            }
            // The click on the editor's dictation button (or its «×»), by the key the real click has.
            Step::Mic | Step::MicDiscard => {
                let key = if step == Step::Mic { VoiceTarget::Draft.mic_key() } else { VoiceTarget::Draft.discard_key() };
                self.laid.get(key).is_some() && self.draft_click(key, cx).is_some()
            }
        };
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
}

/// The steps of `--script`: `draft-toggle` (the strip's click), `draft TEXT` (the panel opens, the editor takes the keyboard
/// and the text is put at the caret, `\n` a new line), `draft-lines N` (N long lines pasted), `draft-send`, `draft-insert`,
/// `draft-height H` (logical points), `draft-voice-hold` (Space held in the editor with no microphone and no connection: what
/// it hears comes from `ask-voice-heard`), `draft-mic` and `draft-mic-discard` (a press on the editor's dictation button and
/// on the «×» beside it; `ask-voice-inert` first opens no microphone).
#[derive(Clone, Debug, PartialEq)]
pub enum Step { Toggle, Type(String), Paste(String), Lines(usize), Send, Insert, Height(f32), VoiceHold, Mic, MicDiscard }
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let part = part.trim();
    match part {
        "draft-toggle" => return Some(Ok(Step::Toggle)),
        "draft-voice-hold" => return Some(Ok(Step::VoiceHold)),
        "draft-mic" => return Some(Ok(Step::Mic)),
        "draft-mic-discard" => return Some(Ok(Step::MicDiscard)),
        "draft-send" => return Some(Ok(Step::Send)),
        "draft-insert" => return Some(Ok(Step::Insert)),
        _ => {}
    }
    if let Some(n) = part.strip_prefix("draft-lines ") { return Some(n.trim().parse().map(Step::Lines).map_err(|_| format!("draft-lines wants a number: {part:?}"))); }
    if let Some(h) = part.strip_prefix("draft-height ") { return Some(h.trim().parse().map(Step::Height).map_err(|_| format!("draft-height wants a number: {part:?}"))); }
    part.strip_prefix("draft ").map(|text| Ok(Step::Type(text.replace("\\n", "\n"))))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use super::*;
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::model::SessionRow;
    use super::super::script::ScriptAction;
    use super::super::view::session_key;
    use crate::wl::input::Modifiers;
    use rustam_client::sessions::SessionEvent;
    use rustam_proto::frame::Message;

    type Sent = Rc<RefCell<Vec<(String, String)>>>;
    /// The window of `foreign::tests::rig` (a state file in its folder; row 1 runs Claude Code in session s1) with a shell
    /// row 4 (session s4) and the pastes it asks of sessions recorded; row 1 is chosen.
    fn window(name: &str) -> (Rig, Sent) {
        let mut r = rig(name);
        let mut model = r.ui.model.clone();
        let shell = SessionRow { id: 4, name: "shell".into(), terminal: Some("s4".into()), claude: None, ..model.sessions[0].clone() };
        model.sessions.push(shell);
        r.ui.apply_model(model, &mut r.cx);
        let sent = Sent::default();
        let log = sent.clone();
        r.ui.link.hooks.send = Some(Box::new(move |session, message| {
            if let Message::Paste(p) = message { log.borrow_mut().push((session.to_owned(), p.text)); }
            Ok(())
        }));
        click(&mut r, session_key(1));
        (r, sent)
    }
    fn key(r: &mut Rig, keysym: u32, text: Option<&str>, mods: Modifiers) {
        let unshifted = if (0x41..=0x5a).contains(&keysym) { keysym + 0x20 } else { keysym };
        for pressed in [true, false] {
            r.ui.event(InputEvent::Key { raw: 30, keysym, unshifted, base: unshifted, keypad: false, text: if pressed { text.map(str::to_string) } else { None }, mods, pressed, repeat: false }, &mut r.cx);
        }
    }
    fn type_in(r: &mut Rig, s: &str) { for c in s.chars() { key(r, c as u32, Some(&c.to_string()), Modifiers::default()); } }
    const CTRL: Modifiers = Modifiers { shift: false, ctrl: true, alt: false, logo: false, caps_lock: false, num_lock: false };
    const CTRL_SHIFT: Modifiers = Modifiers { shift: true, ctrl: true, alt: false, logo: false, caps_lock: false, num_lock: false };
    fn rect(r: &Rig, k: Key) -> rustam_tree::RectPx { r.ui.laid.get(k).unwrap_or_else(|| panic!("{k:?} is not laid out")).rect }
    fn saved(r: &Rig, session: &str) -> Option<String> { r.ui.saved_draft(session) }
    fn toast(r: &mut Rig) -> Option<String> {
        while r.ui.toasts.waiting() > 0 { r.ui.toasts.dismiss(std::time::Instant::now()); }
        r.ui.toasts.current().map(|(t, _)| t.to_owned())
    }
    fn strip_words(r: &Rig) -> String {
        fn texts(n: &Node, out: &mut String) { if let Kind::Leaf(Leaf::Text(spec)) = &n.kind { for s in &spec.spans { out.push_str(&s.text); out.push('|'); } } for c in &n.children { texts(c, out); } }
        fn find(n: &Node, k: Key) -> Option<&Node> { if n.key == k { return Some(n); } n.children.iter().find_map(|c| find(c, k)) }
        let mut out = String::new();
        texts(find(&r.ui.root, strip_key()).expect("the strip"), &mut out);
        out
    }

    /// The strip is the window's last row, as thick as the notice lane, the columns end above it; a click opens the panel over
    /// the whole width of the window standing on the strip, and the columns end above the panel: the terminal gets shorter.
    #[test]
    fn the_strip_is_always_at_the_bottom_and_opens_the_panel_over_the_whole_window() {
        let (mut r, _) = window("draft-strip");
        let strip = rect(&r, strip_key());
        let lane = rect(&r, super::super::permission::lane_key());
        assert_eq!((strip.bottom(), strip.w, strip.h), (r.ui.state.viewport.h, r.ui.state.viewport.w, lane.h), "{strip:?}");
        let term = rect(&r, super::super::view::TERM_VIEW);
        assert!(term.bottom() <= strip.y, "the terminal {term:?} ends above the strip {strip:?}");
        assert!(r.ui.laid.get(panel_key()).is_none());
        assert!(strip_words(&r).contains("Draft") && strip_words(&r).contains(KEY_HINT));
        click(&mut r, strip_key());
        let panel = rect(&r, panel_key());
        assert_eq!((panel.x, panel.w, panel.bottom()), (0, r.ui.state.viewport.w, strip.y), "{panel:?}");
        // B1: the terminal is not covered: it ends above the panel, shorter by the panel's height, its top where it was.
        let shorter = rect(&r, super::super::view::TERM_VIEW);
        assert!(shorter.bottom() <= panel.y, "the terminal {shorter:?} ends above the panel {panel:?}");
        assert_eq!((shorter.x, shorter.y, shorter.w, shorter.h), (term.x, term.y, term.w, term.h - panel.h), "{term:?} → {shorter:?}");
        // Dragged up as far as it goes, the panel leaves the columns their least height.
        r.ui.drafts.height = 5000.0;
        r.ui.rebuild(&mut r.cx);
        let (panel, term_now) = (rect(&r, panel_key()), rect(&r, super::super::view::TERM_VIEW));
        let lane = rect(&r, super::super::permission::lane_key());
        assert!(panel.y - lane.bottom() >= logical_px(MIN_ABOVE, r.ui.state.scale120) - 1, "{panel:?} {lane:?} {:?} {}", r.ui.state.viewport, r.ui.state.scale120);
        assert!(term_now.h > 0 && term_now.bottom() <= panel.y, "{term_now:?}");
        r.ui.drafts.height = 0.0;
        r.ui.rebuild(&mut r.cx);
        assert_eq!(r.ui.keys, Holder::Draft, "the editor has the keyboard");
        assert!(r.ui.laid.get(strip_key().child_text("preview")).is_some() && r.ui.laid.get(panel_key().child_text("head")).is_none(), "the panel has no head");
        click(&mut r, strip_key());
        assert!(r.ui.laid.get(panel_key()).is_none(), "a click on the strip hides it");
        assert!(r.ui.term_keys(), "and the terminal has the keyboard again");
        // Ctrl+Shift+D: open with the keyboard, then closed again; on a Cyrillic layout by the key, not the letter.
        key(&mut r, 0x44, None, CTRL_SHIFT);
        assert!(r.ui.drafts.is_open() && r.ui.keys == Holder::Draft);
        r.ui.event(InputEvent::Key { raw: 40, keysym: 0x6c2, unshifted: 0x6c2, base: 0x64, keypad: false, text: None, mods: CTRL_SHIFT, pressed: true, repeat: false }, &mut r.cx);
        assert!(!r.ui.drafts.is_open() && r.ui.term_keys(), "Ctrl+Shift+В on the Russian layout closes it");
    }

    /// Typing goes into the selected session's draft, which the state file keeps at once (its save time writes it); Esc hides
    /// the panel and the text stays, the strip shows its start; another session has its own draft; a window started again on
    /// the same file shows the text, and the height the edge was dragged to.
    #[test]
    fn each_session_has_its_own_draft_which_outlives_the_panel_and_the_window() {
        let (mut r, _) = window("draft-own");
        click(&mut r, strip_key());
        type_in(&mut r, "first line");
        key(&mut r, 0xff0d, None, Modifiers::default());
        type_in(&mut r, "second");
        assert_eq!(saved(&r, "s1").as_deref(), Some("first line\nsecond"));
        key(&mut r, 0xff1b, None, Modifiers::default());
        assert!(!r.ui.drafts.is_open() && r.ui.term_keys(), "Esc hides it");
        assert!(strip_words(&r).contains("first line …"), "{}", strip_words(&r));
        click(&mut r, session_key(4));
        assert!(!strip_words(&r).contains("shell") && !strip_words(&r).contains("Write"), "an empty draft says nothing on the strip: {}", strip_words(&r));
        click(&mut r, strip_key());
        type_in(&mut r, "for the shell");
        assert_eq!((saved(&r, "s1").as_deref(), saved(&r, "s4").as_deref()), (Some("first line\nsecond"), Some("for the shell")));
        click(&mut r, session_key(1));
        let field = r.ui.drafts.fields.get("s1").expect("the editor of s1");
        assert_eq!(field.text(), "first line\nsecond", "the other session's draft shows");
        // The edge dragged up by 100 points.
        let edge = rect(&r, edge_key());
        let (x, y) = (f64::from(edge.x + 40), f64::from(edge.y + 2));
        let before = rect(&r, panel_key()).h;
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut r.cx);
        // the tree's drag: the first move past its threshold takes the edge, the next ones move it
        r.ui.event(InputEvent::PointerMove { x, y: y - 10.0 }, &mut r.cx);
        r.ui.event(InputEvent::PointerMove { x, y: y - 100.0 }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y: y - 100.0, button: 0x110, pressed: false }, &mut r.cx);
        assert_eq!(rect(&r, panel_key()).h, before + 100);
        r.ui.flush_state();
        let file = r.scratch.join("window.json");
        // A second window reads the file (the first one keeps its lock: the second only reads, which is all this needs).
        let mut again = Ui::new(r.ui.model.clone(), std::sync::Arc::default(), std::sync::Arc::default(), Vec::new());
        again.open_state(file);
        assert_eq!((again.saved_draft("s1").as_deref(), again.saved_draft("s4").as_deref()), (Some("first line\nsecond"), Some("for the shell")));
        assert_eq!(again.drafts.height(), (DEFAULT_H + 100.0), "the height the owner dragged");
    }

    /// Send into Claude Code: the session is asked to paste the text into its input box; refused, the draft stays and the
    /// toast says why; taken, Enter is pressed in the terminal and the draft empties (Ctrl+Z brings it back), the editor keeps
    /// the keyboard. Nothing goes while a message is on its way or the draft is blank.
    #[test]
    fn send_pastes_into_claude_code_presses_enter_when_it_went_in_and_keeps_the_draft_when_refused() {
        let (mut r, sent) = window("draft-send");
        click(&mut r, strip_key());
        type_in(&mut r, "please fix it  ");
        key(&mut r, 0xff0d, None, Modifiers::default());
        key(&mut r, 0xff0d, None, CTRL);
        assert_eq!(sent.borrow().as_slice(), [("s1".to_owned(), "please fix it".to_owned())], "the text without its blank end");
        let ask = r.ui.drafts.sending.as_ref().expect("waits for the session").ask;
        key(&mut r, 0xff0d, None, CTRL);
        assert_eq!(sent.borrow().len(), 1, "one message at a time");
        r.ui.session_event(SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: ask, refused: Some("Claude is not at its input box".into()) }), &mut r.cx);
        assert_eq!(toast(&mut r).as_deref(), Some("Claude is not at its input box"));
        assert_eq!(saved(&r, "s1").as_deref(), Some("please fix it  \n"), "the draft stays");
        let seen = |r: &mut Rig| r.ui.with_pane(&mut r.cx, |pane, _| pane.input_seen()).unwrap();
        let before = seen(&mut r);
        click(&mut r, send_key());
        let ask = r.ui.drafts.sending.as_ref().unwrap().ask;
        r.ui.session_event(SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: ask, refused: None }), &mut r.cx);
        assert_eq!(seen(&mut r), before + 1, "Enter went to the terminal");
        assert_eq!(saved(&r, "s1"), None, "the draft is empty");
        assert_eq!(r.ui.keys, Holder::Draft, "the editor keeps the keyboard after Send");
        key(&mut r, 0x5a, None, CTRL);
        assert_eq!(saved(&r, "s1").as_deref(), Some("please fix it  \n"), "Ctrl+Z brings the sent text back");
        r.ui.drafts.fields.get_mut("s1").unwrap().editor.set_text(" \n ");
        key(&mut r, 0xff0d, None, CTRL);
        assert_eq!(sent.borrow().len(), 2, "a blank draft is not sent");
    }

    /// B2: Claude Code's input box already holds typed text: Send does not go (it would send both as one message), the toast
    /// and the status line say why and the draft stays; Insert still goes. Critic 1.12: the caret at the start of the
    /// typed text (Home) changes nothing. A box that shows only its faint suggestion (SGR 2) takes Send.
    #[test]
    fn send_does_not_go_while_claude_codes_input_box_has_text_and_insert_does() {
        let (mut r, sent) = window("draft-box-text");
        // The row says Claude Code; the node is not marked as the window's own Claude Code tab (a tab started from
        // outside the window): the box is read all the same.
        r.ui.with_pane(&mut r.cx, |pane, _| pane.set_claude(false));
        let border = "─".repeat(40);
        let screen = |typed: &str, col: usize| ScriptAction::TermText(format!("\x1b[2J\x1b[Houtput\r\n{border}\r\n\u{276F} {typed}\r\n{border}\r\n\x1b[3;{col}H"));
        r.ui.run_script(screen("alpha bravo", 14), &mut r.cx);
        click(&mut r, strip_key());
        type_in(&mut r, "the reply");
        let name = r.ui.draft_target().unwrap().name;
        key(&mut r, 0xff0d, None, CTRL);
        assert!(sent.borrow().is_empty(), "nothing is pasted");
        assert_eq!(toast(&mut r), Some(box_has_text(&name)));
        assert_eq!(saved(&r, "s1").as_deref(), Some("the reply"), "the draft stays");
        key(&mut r, 0xff0d, None, CTRL_SHIFT);
        assert_eq!(sent.borrow().as_slice(), [("s1".to_owned(), "the reply".to_owned())], "Insert goes");
        assert!(!r.ui.drafts.sending.as_ref().unwrap().submit);
        r.ui.drafts.sending = None;
        r.ui.draft_field("s1").paste("again");
        // The caret at the start of the typed text: still typed text, Send is refused.
        r.ui.run_script(screen("alpha bravo", 3), &mut r.cx);
        key(&mut r, 0xff0d, None, CTRL);
        assert_eq!(sent.borrow().len(), 1, "Send does not glue the draft to the typed text before it");
        assert_eq!(toast(&mut r), Some(box_has_text(&name)));
        // A faint suggestion in an empty box, the caret before it: the box counts as empty.
        r.ui.run_script(screen("\x1b[2mTry \"fix the tests\"\x1b[22m", 3), &mut r.cx);
        key(&mut r, 0xff0d, None, CTRL);
        assert_eq!(sent.borrow().len(), 2, "Send goes into a box that shows only a suggestion");
        assert!(r.ui.drafts.sending.as_ref().unwrap().submit);
    }

    /// Insert into a shell: the shown terminal's own paste, no Enter; the draft empties and the terminal takes the keyboard.
    /// A shell that runs a command and a session that ended say why nothing went, and the draft stays.
    #[test]
    fn insert_pastes_into_the_shell_without_enter_and_gives_the_terminal_the_keyboard() {
        let (mut r, sent) = window("draft-insert");
        click(&mut r, session_key(4));
        r.ui.run_script(ScriptAction::Draft(Step::Type("ls -la".into())), &mut r.cx);
        let seen = |r: &mut Rig| r.ui.with_pane(&mut r.cx, |pane, _| pane.input_seen()).unwrap();
        let before = seen(&mut r);
        key(&mut r, 0xff0d, None, CTRL_SHIFT);
        // A paste of the node counts twice here (counted, and queued while the test's node connects); Enter would be a third.
        assert_eq!(seen(&mut r), before + 2, "one paste, no Enter");
        assert!(sent.borrow().is_empty(), "the terminal's own paste, not a session's");
        assert_eq!(saved(&r, "s4"), None);
        assert!(r.ui.term_keys(), "the terminal has the keyboard after Insert");
        // A shell that runs a command.
        let mut model = r.ui.model.clone();
        let row = model.sessions.iter_mut().find(|s| s.id == 4).unwrap();
        row.own = Some(super::super::model::OwnState { state: None, agents: 0, tasks: 0, shell: Some(rustam_proto::Activity { working: true, command: Some("make".into()) }) });
        r.ui.apply_model(model, &mut r.cx);
        r.ui.run_script(ScriptAction::Draft(Step::Type("echo".into())), &mut r.cx);
        r.ui.run_script(ScriptAction::Draft(Step::Send), &mut r.cx);
        assert_eq!(toast(&mut r).as_deref(), Some("Not sent: «shell» is running make; the draft stays here"));
        assert_eq!(saved(&r, "s4").as_deref(), Some("echo"));
        // The session ended: its draft stays, the buttons are dimmed.
        let mut model = r.ui.model.clone();
        model.sessions.iter_mut().find(|s| s.id == 4).unwrap().live = false;
        r.ui.apply_model(model, &mut r.cx);
        let dimmed = |r: &Rig, k: Key| { fn find(n: &Node, k: Key) -> Option<&Node> { if n.key == k { return Some(n); } n.children.iter().find_map(|c| find(c, k)) } find(&r.ui.root, k).is_some_and(|b| b.behave.disabled) };
        assert!(dimmed(&r, send_key()) && dimmed(&r, insert_key()));
    }

    #[test]
    fn the_script_steps_parse() {
        let list = crate::ui::parse_script("draft-toggle;draft two\\nlines;draft-lines 3000;draft-send;draft-insert;draft-height 400;draft-voice-hold").unwrap();
        let steps: Vec<Step> = list.into_iter().map(|a| match a { ScriptAction::Draft(step) => step, other => panic!("{other:?}") }).collect();
        assert_eq!(steps, vec![Step::Toggle, Step::Type("two\nlines".into()), Step::Lines(3000), Step::Send, Step::Insert, Step::Height(400.0), Step::VoiceHold]);
    }

    /// Space in the draft editor, by the window's one code of dictation (the questions panel's): a tap types a space; held
    /// (the compositor's repeat), it starts a hold that shows "…" at the caret, then what is heard, and the final words go
    /// in at the caret (with a space before them after a word) and into the state file when the key is up; the editor
    /// losing the keyboard ends a hold and nothing goes in.
    #[test]
    fn space_held_in_the_draft_editor_dictates_at_the_caret_and_a_tap_is_a_space() {
        let (mut r, _) = window("draft-voice");
        let log = r.ui.voice_mut().fake();
        click(&mut r, strip_key());
        type_in(&mut r, "hello");
        key(&mut r, 0x20, Some(" "), Modifiers::default());
        assert_eq!(saved(&r, "s1").as_deref(), Some("hello "), "a tap is a space");
        key(&mut r, 0xff08, None, Modifiers::default());
        let space = |r: &mut Rig, pressed: bool, repeat: bool| r.ui.event(InputEvent::Key { raw: 65, keysym: 0x20, unshifted: 0x20, base: 0x20, keypad: false, text: pressed.then(|| " ".to_string()), mods: Modifiers::default(), pressed, repeat }, &mut r.cx);
        let preview = |r: &Rig| r.ui.drafts.fields.get("s1").and_then(|f| f.editor.preedit().map(|(p, _)| p.to_owned()));
        space(&mut r, true, false);
        assert!(log.borrow().is_empty() && preview(&r).is_none(), "a press alone starts nothing");
        space(&mut r, true, true);
        assert!(log.borrow().first().is_some_and(|l| l.starts_with("start")), "{:?}", log.borrow());
        assert_eq!(preview(&r).as_deref(), Some("…"), "listening");
        r.ui.voice_mut().push(rustam_voice::Event::Interim("big world".into()), false);
        r.ui.take_voice(&mut r.cx);
        assert_eq!(preview(&r).as_deref(), Some(" big world"));
        space(&mut r, false, false);
        assert!(log.borrow().contains(&"release".to_string()));
        r.ui.voice_mut().push(rustam_voice::Event::Done(Some("big world".into())), false);
        r.ui.take_voice(&mut r.cx);
        assert_eq!((saved(&r, "s1").as_deref(), preview(&r)), (Some("hello big world"), None), "the words at the caret, kept");
        space(&mut r, true, false);
        space(&mut r, true, true);
        assert_eq!(preview(&r).as_deref(), Some("…"));
        click(&mut r, strip_key());
        assert_eq!(preview(&r), None, "the panel closed with the keyboard: the hold is gone");
        r.ui.voice_mut().push(rustam_voice::Event::Done(Some("lost".into())), false);
        r.ui.take_voice(&mut r.cx);
        assert_eq!(saved(&r, "s1").as_deref(), Some("hello big world"), "its late words go nowhere");
    }

    /// The button in the panel's foot dictates without a key held: a press starts, the next inserts, the cross discards.
    #[test]
    fn the_button_in_the_drafts_foot_starts_a_hold_the_second_press_inserts_and_the_cross_discards() {
        let (mut r, _) = window("draft-mic");
        let log = r.ui.voice_mut().fake();
        click(&mut r, strip_key());
        type_in(&mut r, "hello");
        let preview = |r: &Rig| r.ui.drafts.fields.get("s1").and_then(|f| f.editor.preedit().map(|(p, _)| p.to_owned()));
        let (mic, cross) = (VoiceTarget::Draft.mic_key(), VoiceTarget::Draft.discard_key());
        assert!(r.ui.laid.get(mic).is_some() && r.ui.laid.get(cross).is_none(), "the button is in the foot, its cross is not");
        // The keyboard is somewhere else: the press puts it in the editor.
        r.ui.give_keys(Holder::Window);
        assert!(!r.ui.draft_keys());
        click(&mut r, mic);
        assert!(r.ui.draft_keys(), "the editor has the keyboard");
        assert!(log.borrow().first().is_some_and(|l| l.starts_with("start")), "{:?}", log.borrow());
        assert_eq!(preview(&r).as_deref(), Some("…"), "listening");
        assert!(r.ui.laid.get(cross).is_some(), "the cross is drawn while it listens");
        click(&mut r, mic);
        assert!(log.borrow().contains(&"release".to_string()), "the second press releases it");
        r.ui.voice_mut().push(rustam_voice::Event::Done(Some("big world".into())), false);
        r.ui.take_voice(&mut r.cx);
        assert_eq!((saved(&r, "s1").as_deref(), preview(&r)), (Some("hello big world"), None), "the words at the caret, kept");
        assert!(r.ui.laid.get(cross).is_none());
        click(&mut r, mic);
        r.ui.voice_mut().push(rustam_voice::Event::Interim("gone".into()), false);
        r.ui.take_voice(&mut r.cx);
        click(&mut r, cross);
        assert_eq!(log.borrow().last().map(String::as_str), Some("drop"), "the cross discards the hold");
        assert_eq!((saved(&r, "s1").as_deref(), preview(&r)), (Some("hello big world"), None), "nothing is inserted");
        assert!(r.ui.draft_keys(), "the editor keeps the keyboard");
        for (text, step) in [("draft-mic", Step::Mic), ("draft-mic-discard", Step::MicDiscard)] { assert_eq!(parse_step(text), Some(Ok(step))); }
        let before = log.borrow().len();
        r.ui.run_script(ScriptAction::Draft(Step::Mic), &mut r.cx);
        assert_eq!(log.borrow().len(), before + 1, "the script step is a press of the button");
        r.ui.run_script(ScriptAction::Draft(Step::MicDiscard), &mut r.cx);
        assert_eq!(log.borrow().last().map(String::as_str), Some("drop"));
    }

    fn all_words(r: &Rig) -> Vec<String> {
        fn texts(n: &Node, out: &mut Vec<String>) { if let Kind::Leaf(Leaf::Text(spec)) = &n.kind { out.push(spec.spans.iter().map(|s| s.text.as_str()).collect()); } for c in &n.children { texts(c, out); } }
        fn find(n: &Node, k: Key) -> Option<&Node> { if n.key == k { return Some(n); } n.children.iter().find_map(|c| find(c, k)) }
        let mut out = Vec::new();
        texts(find(&r.ui.root, panel_key()).expect("the panel"), &mut out);
        out
    }
    fn strip_arrow(r: &Rig) -> Option<Chevron> {
        fn find(n: &Node, k: Key) -> Option<&Node> { if n.key == k { return Some(n); } n.children.iter().find_map(|c| find(c, k)) }
        match &find(&r.ui.root, strip_key().child_text("arrow"))?.kind { Kind::Leaf(Leaf::Image(spec)) => Chevron::of(&spec.source), _ => None }
    }
    fn right_click_field(r: &mut Rig) {
        let (x, y) = field_at(r);
        for ev in [InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x111, pressed: true }, InputEvent::PointerButton { x, y, button: 0x111, pressed: false }] { r.ui.event(ev, &mut r.cx); }
    }
    /// The middle of the field's box (logical points: the rig's scale is 1).
    fn field_at(r: &Rig) -> (f64, f64) { let f = rect(r, field_key()); (f64::from(f.x + f.w / 2), f64::from(f.y + f.h / 2)) }
    fn menu_acts(r: &Rig) -> Vec<Option<crate::ui::menu::Act>> { r.ui.menu.as_ref().expect("the menu").items.iter().map(|i| i.act).collect() }

    /// The open panel is its edge, the field and the foot: no head, no "Hide", no session name anywhere in it; the empty field
    /// says "Your draft goes here…", the foot the keys and nothing else; Send and Insert say what they do in their tooltips.
    #[test]
    fn the_open_panel_says_each_thing_once_and_never_the_sessions_name() {
        let (mut r, _) = window("draft-once");
        click(&mut r, strip_key());
        let name = r.ui.draft_target().unwrap().name;
        let words = all_words(&r);
        assert!(words.iter().any(|w| w == "Your draft goes here…"), "{words:?}");
        assert!(words.iter().any(|w| w == "Ctrl+Enter = send · Ctrl+Shift+Enter = insert · hold Space to dictate"), "{words:?}");
        assert!(words.iter().all(|w| !w.contains(&name) && !w.contains("Hide") && !w.contains("Draft for") && !w.contains("Esc")), "{words:?}");
        assert!(r.ui.laid.get(panel_key().child_text("head")).is_none());
        assert_eq!(strip_words(&r), "✎|Draft||Ctrl+Shift+D|", "the strip: the sign, the word, nothing for an empty draft, the key");
        let tip = |r: &Rig, k: Key| r.ui.laid.get(k).and_then(|i| i.behave.tooltip.clone());
        assert_eq!(tip(&r, send_key()).as_deref(), Some("Paste the draft into the session and press Enter (Ctrl+Enter)"));
        assert_eq!(tip(&r, insert_key()).as_deref(), Some("Paste the draft into the session's input without Enter (Ctrl+Shift+Enter)"));
    }

    /// The strip: an empty draft shows nothing between "Draft" and the key, open or closed; a draft with text shows its start
    /// when the panel is closed; the arrow is the drawn chevron, down while open, up while closed.
    #[test]
    fn the_strip_shows_no_hint_for_an_empty_draft_and_the_start_of_a_written_one() {
        let (mut r, _) = window("draft-strip-words");
        assert_eq!((strip_words(&r).as_str(), strip_arrow(&r)), ("✎|Draft||Ctrl+Shift+D|", Some(Chevron::Up)), "closed and empty");
        click(&mut r, strip_key());
        assert_eq!((strip_words(&r).as_str(), strip_arrow(&r)), ("✎|Draft||Ctrl+Shift+D|", Some(Chevron::Down)), "open and empty");
        type_in(&mut r, "hello");
        key(&mut r, 0xff1b, None, Modifiers::default());
        assert!(!r.ui.drafts.is_open());
        assert_eq!((strip_words(&r).as_str(), strip_arrow(&r)), ("✎|Draft|hello|Ctrl+Shift+D|", Some(Chevron::Up)));
    }

    /// Without the head the field's box is as tall as the panel less its edge and its foot.
    #[test]
    fn the_fields_box_is_the_panel_less_its_edge_and_foot() {
        let (mut r, _) = window("draft-heights");
        click(&mut r, strip_key());
        let (panel, body, foot) = (rect(&r, panel_key()), rect(&r, panel_key().child_text("body")), rect(&r, panel_key().child_text("foot")));
        let scale = r.ui.state.scale120;
        assert_eq!(body.h, panel.h - logical_px(EDGE_H, scale) - logical_px(FOOT_H, scale), "{panel:?} {body:?}");
        assert_eq!((body.y, foot.y), (panel.y + logical_px(EDGE_H, scale), body.bottom()), "the edge, the field, the foot");
    }

    /// A right click on the field opens the menu of a text field at the pointer: Cut, Copy, Paste, Select All, Cut and Copy
    /// dimmed without a selection. The press moves no caret and drops no selection. Each item does what its key does.
    #[test]
    fn a_right_click_on_the_field_opens_the_menu_of_a_text_field_whose_items_are_the_editors_keys() {
        use crate::ui::menu::{Act, Target, item_key};
        let (mut r, _) = window("draft-menu");
        click(&mut r, strip_key());
        type_in(&mut r, "abc");
        right_click_field(&mut r);
        let menu = r.ui.menu.clone().expect("the menu opens");
        assert_eq!(menu.target, Target::Field);
        assert_eq!(menu.items.iter().map(|i| i.label).collect::<Vec<_>>(), ["Cut", "Copy", "Paste", "Select All"]);
        assert_eq!(menu_acts(&r), [None, None, Some(Act::FieldPaste), Some(Act::FieldSelectAll)], "Cut and Copy dimmed without a selection");
        assert!(!menu.finger, "the pointer's menu keeps its own rows");
        assert_eq!(r.ui.drafts.fields["s1"].editor.caret().col, 3, "the caret stays where it was");
        // Select All: the editor selects the text.
        click(&mut r, item_key(3));
        assert!(r.ui.menu.is_none());
        assert_eq!(r.ui.drafts.fields["s1"].editor.selected_text().as_deref(), Some("abc"));
        // The right press keeps that selection; the items are lit now. Copy puts it on the clipboard.
        right_click_field(&mut r);
        assert_eq!(r.ui.drafts.fields["s1"].editor.selected_text().as_deref(), Some("abc"), "the right press keeps the selection");
        assert_eq!(menu_acts(&r), [Some(Act::FieldCut), Some(Act::FieldCopy), Some(Act::FieldPaste), Some(Act::FieldSelectAll)]);
        r.cx.take_copies();
        click(&mut r, item_key(1));
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, "abc".to_string())]);
        assert_eq!(saved(&r, "s1").as_deref(), Some("abc"), "Copy keeps the text");
        // Cut: on the clipboard and out of the draft (the state file too).
        right_click_field(&mut r);
        click(&mut r, item_key(0));
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, "abc".to_string())]);
        assert_eq!(saved(&r, "s1"), None);
        // Paste: the clipboard is asked, what comes goes in at the caret, as a Ctrl+V does.
        r.cx.take_pastes();
        right_click_field(&mut r);
        click(&mut r, item_key(2));
        assert_eq!(r.cx.take_pastes(), vec![Board::Clipboard], "Paste asks the board");
        r.ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("xyz".into()) }, &mut r.cx);
        assert_eq!(saved(&r, "s1").as_deref(), Some("xyz"));
        assert!(r.ui.draft_keys(), "the editor has the keyboard after the menu");
    }

    /// A finger held on the field opens the same menu, made for a finger (rows a fingertip high), with the same items; its
    /// lift leaves what it selected.
    #[test]
    fn a_finger_held_on_the_field_opens_the_same_menu_with_finger_high_rows() {
        use crate::ui::menu::{Act, FINGER_ROW, Target, item_key};
        use crate::ui::touch::{LONG_PRESS, Sample};
        use crate::wl::input::TouchPhase;
        let (mut r, _) = window("draft-finger");
        click(&mut r, strip_key());
        type_in(&mut r, "abc");
        let f = rect(&r, field_key());
        let at = (f64::from(f.x + 4), field_at(&r).1);
        let t0 = r.cx.now();
        r.ui.finger_event(Sample { id: 0, phase: TouchPhase::Down, x: at.0, y: at.1, time_ms: 0 }, t0, &mut r.cx);
        r.ui.timer(t0 + LONG_PRESS, &mut r.cx);
        r.ui.finger_event(Sample { id: 0, phase: TouchPhase::Up, x: at.0, y: at.1, time_ms: 700 }, t0 + std::time::Duration::from_millis(700), &mut r.cx);
        let menu = r.ui.menu.clone().expect("the hold opens the field's menu");
        assert!(menu.finger && menu.target == Target::Field, "{menu:?}");
        assert_eq!(menu.items.iter().map(|i| i.label).collect::<Vec<_>>(), ["Cut", "Copy", "Paste", "Select All"], "the right click's items");
        assert_eq!(r.ui.laid.get(item_key(0)).unwrap().rect.h, FINGER_ROW as i32);
        assert_eq!(menu.items[2].act, Some(Act::FieldPaste));
    }

    /// The strip's arrow is the column toggles' stroke turned: `v`'s tip is at the bottom, `^`'s at the top, centred.
    #[test]
    fn the_strips_chevrons_point_down_and_up() {
        let mut cache = crate::ui::icons::Cache::default();
        let down = cache.chevron(Chevron::Down, 20, [216, 216, 216]).cloned().expect("drawn");
        let up = cache.chevron(Chevron::Up, 20, [216, 216, 216]).cloned().expect("drawn");
        let ink = |p: &tiny_skia::Pixmap, x: u32, y: u32| p.pixel(x, y).map_or(0, |c| c.alpha());
        assert!(ink(&down, 10, 13) > 128 && ink(&down, 10, 7) == 0, "v");
        assert!(ink(&up, 10, 7) > 128 && ink(&up, 10, 13) == 0, "^");
    }
}
