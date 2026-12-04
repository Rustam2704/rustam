//! "Quick reference" (Ctrl+Shift+R): the old hub's popover of the header (`window.rs:305-340`) — the field "Search
//! projects and sessions", up to 30 results "{title} — {project path}"; a choice sends the reference of the
//! conversation or of the project to the current session, says "Sent to {name}" or why not, and the popup closes.
//!
//! Who owns what:
//! - "the popup is open" and its field: `Ui.quick.open`, one field; the branch is made from it at every rebuild
//!   (`quick_branch`). It closes with Esc, a click outside, the window losing the keyboard and a choice;
//! - the results: made from the model and the field at every rebuild (`hits`), by the search's own rule
//!   (`search::Index::find`, the old store's `search`): the projects, then the conversations, the first 30;
//! - the sending: `Ui::paste_reference` (`conversation.rs`), the one root of "send a reference to the current
//!   session"; the session answers, and its answer is the toast.
use std::collections::HashMap;
use rustam_edit::Editor;
use rustam_tree::{Behave, Color, Cursor, Edges, Fills, Key, Kind, Leaf, Node, Offset, Point, ScrollAxis, ScrollSpec, Span, TextSpec, logical_px};
use super::Ui;
use super::icon_picker::{clear_key, search_field};
use super::menu::Target;
use super::model::{Model, ProjectRow};
use super::move_picker::{field_input, nothing_found, popup_frame};
use super::widgets::{fill, fixed};
use crate::app::Cx;
use crate::wl::input::InputEvent;

/// The old hub's texts and numbers: a body of 420 x 250, at most 30 results.
const PLACEHOLDER: &str = crate::i18n::tr_key("Search projects and sessions");
const WIDTH: f32 = 420.0;
const HEIGHT: f32 = 250.0;
pub const LIMIT: usize = 30;
/// `move_picker`'s frame: its padding and the gap between the field and the list; the field's height.
const PAD: f32 = 6.0;
const GAP: f32 = 5.0;
const LINE: f32 = 30.0;
/// A flat button with one line.
const ROW: f32 = 32.0;
const INNER: f32 = WIDTH - 2.0 * PAD;
/// The header's height in the view (the top rows of the columns), where the popup hangs when the session column is hidden.
const HEADER: f32 = super::widgets::TOP_H;

/// One result: the line shown and what its reference is of.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit { pub label: String, pub target: Target }

fn folder(p: &ProjectRow) -> String { if p.dir.as_os_str().is_empty() { p.path.clone() } else { p.dir.display().to_string() } }
/// The results for `query`: the search's rule, the projects then the conversations the model has rows for,
/// "{title} — {project path}", the first 30. An empty query is every project and conversation (the old hub's popover
/// opened with an empty list, which says nothing; the first 30 of the lists are shown at once).
pub fn hits(model: &Model, query: &str) -> Vec<Hit> {
    let found = if query.trim().is_empty() { model.index.all() } else { model.index.find(query) };
    let projects: HashMap<u64, &ProjectRow> = model.projects.iter().map(|p| (p.id, p)).collect();
    let sessions: HashMap<(u64, u64), &str> = model.sessions.iter().map(|s| ((s.id, s.project_id), s.name.as_str())).collect();
    let project_hits = found.projects.iter().filter_map(|id| projects.get(id)).map(|p| Hit { label: format!("{} — {}", p.name, folder(p)), target: Target::Project(p.id) });
    let session_hits = found.sessions.iter().filter_map(|&(row, project)| {
        let (name, p) = (sessions.get(&(row, project))?, projects.get(&project)?);
        Some(Hit { label: format!("{name} — {}", folder(p)), target: Target::Session(row) })
    });
    project_hits.chain(session_hits).take(LIMIT).collect()
}

pub fn popup_key() -> Key { Key::from_text("quick-ref") }
pub fn search_key() -> Key { Key::from_text("quick-search") }
pub fn list_key() -> Key { Key::from_text("quick-list") }
pub fn row_key(k: usize) -> Key { Key::from_text("quick-row").child_number(k as u64) }

/// The open popup: where it stands and its field.
pub struct Popup { at: Point, search: Editor, /// The result Enter takes (an index into the list shown); back to the first when the text changes.
    cursor: usize }
#[derive(Default)]
pub struct QuickRef { open: Option<Popup> }
impl QuickRef {
    pub fn is_open(&self) -> bool { self.open.is_some() }
}

fn row(k: usize, hit: &Hit, chosen: bool) -> Node {
    let key = row_key(k);
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(ROW);
    n.flex.align = rustam_tree::Align::Center;
    n.style.radius = 5.0;
    n.style.padding = Edges { left: 8.0, top: 0.0, right: 8.0, bottom: 0.0 };
    n.style.fill = Some(Fills { normal: Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: Some(rustam_style::Role::Selected.color()) });
    n.behave = Behave { hover: true, click: true, selected: chosen, cursor: Cursor::Arrow, tooltip: Some(hit.label.clone()), ..Behave::default() };
    let spans = vec![Span { text: hit.label.clone(), color: rustam_style::Role::Text.color(), size: 13.0, weight: 400, italic: false, image: None, family: None }];
    let mut text = Node::new(key.child_text("label"), Kind::Leaf(Leaf::Text(TextSpec { spans, wrap: false, ellipsis: true, ..TextSpec::default() })));
    text.size.w = fill();
    n.children.push(text);
    n
}
fn branch(p: &Popup, model: &Model) -> Node {
    let mut col = popup_frame(popup_key(), WIDTH, HEIGHT, p.at);
    col.children.push(search_field(search_key(), INNER, &p.search, true, &crate::i18n::tr(PLACEHOLDER)));
    let mut content = Node::new(list_key().child_text("content"), Kind::Col);
    content.size.w = fill();
    content.flex.gap = 2.0;
    // The list may have shrunk under the cursor (a new model, the same text): the chosen row is then the last one.
    let found = hits(model, &p.search.text());
    let chosen = p.cursor.min(found.len().saturating_sub(1));
    content.children = found.iter().enumerate().map(|(k, h)| row(k, h, k == chosen)).collect();
    if content.children.is_empty() { content.children.push(nothing_found(list_key(), INNER)); }
    let mut scroll = Node::new(list_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
    scroll.size.w = fill(); scroll.size.h = fixed(HEIGHT - 2.0 * PAD - LINE - GAP);
    scroll.children.push(content);
    col.children.push(scroll);
    col
}

/// A step of the script.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// `quick-open`: Ctrl+Shift+R.
    Open,
    /// `quick-search TEXT` (`quick-search` alone empties the field).
    Search(String),
    /// `quick-pick K`: the K-th result (from 0) the list shows now.
    Pick(usize),
}
/// The step of a script part, when it is one of the popup's.
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let part = part.trim();
    let (word, rest) = part.split_once(' ').map_or((part, ""), |(w, r)| (w, r));
    Some(match word {
        "quick-open" => Ok(Step::Open),
        "quick-search" => Ok(Step::Search(rest.to_owned())),
        "quick-pick" => rest.trim().parse().map(Step::Pick).map_err(|_| format!("invalid result number: {}", rest.trim())),
        _ => return None,
    })
}

impl Ui {
    /// Ctrl+Shift+R: the popup opens under the header, in the middle of the window, its field has the keyboard (the
    /// terminal, the menus and the other fields give it up). True when it opened.
    pub(super) fn quick_open(&mut self, cx: &mut Cx) -> bool {
        if self.quick.is_open() { return false; }
        let scale = self.state.scale120;
        // Under the head of the session column (the old hub's popover hung under its header bar).
        let top = self.laid.get(Key::from_text("session-top")).map_or(logical_px(HEADER, scale), |b| b.rect.y + b.rect.h);
        let at = Point { x: ((self.state.viewport.w - logical_px(WIDTH, scale)) / 2).max(0), y: top };
        self.close_menu();
        self.end_edit(true, cx);
        self.search_blur();
        self.icon_close(cx);
        self.move_close(cx);
        // The modal branch dims the window by default; this one does not (a popover).
        self.state.tree.set_overlay_dim(popup_key(), Color { r: 0, g: 0, b: 0, a: 0 });
        self.state.tree.scroll.remove(&list_key());
        self.quick.open = Some(Popup { at, search: Editor::new(), cursor: 0 });
        true
    }
    /// The popup closes (true when it was open); the input method is let go.
    pub(super) fn quick_close(&mut self, cx: &mut Cx) -> bool {
        if self.quick.open.take().is_none() { return false; }
        cx.ime(None);
        true
    }
    /// For `compose`: the popup when it is open.
    pub(super) fn quick_branch(&self) -> Option<Node> { self.quick.open.as_ref().map(|p| branch(p, &self.model)) }
    /// The result `k` of the list shown now chosen: the popup closes and the reference goes to the current session;
    /// "Sent to {name}" comes with the session's answer, a refusal is told now. False when there is no such result.
    fn quick_choose(&mut self, k: usize, cx: &mut Cx) -> bool {
        let Some(hit) = self.quick.open.as_ref().and_then(|p| hits(&self.model, &p.search.text()).into_iter().nth(k)) else { return false };
        self.quick_close(cx);
        if let Err(why) = self.paste_reference(hit.target, true) { self.toast_error(why, cx); }
        true
    }
    /// A click in the popup; `None` when the key is not one of its parts.
    /// The editor of the popup's search field (it always has the keyboard), for the pointer (`field_mouse.rs`).
    pub(super) fn quick_field(&mut self) -> Option<&mut Editor> { self.quick.open.as_mut().map(|p| &mut p.search) }
    pub(super) fn quick_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        let p = self.quick.open.as_ref()?;
        if key == search_key() { return Some(false); }
        if key == clear_key(search_key()) {
            if let Some(p) = self.quick.open.as_mut() { p.search.set_text(""); p.cursor = 0; }
            self.state.tree.scroll.remove(&list_key());
            return Some(true);
        }
        let k = (0..hits(&self.model, &p.search.text()).len()).find(|k| row_key(*k) == key)?;
        Some(self.quick_choose(k, cx))
    }
    /// While the popup is open it takes the keyboard and the input method whole: Esc closes it, Enter chooses the first
    /// result, the rest edits the field. The pointer goes to the tree (the modal branch: a click outside closes it).
    /// True when the event was taken.
    pub(super) fn quick_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        let Some(p) = self.quick.open.as_mut() else { return false };
        let before = p.search.text();
        match ev {
            // The release of Ctrl+Shift+R that opened it (the window's combinations take their releases too).
            InputEvent::Key { raw, pressed: false, .. } => { self.swallowed.retain(|r| r != raw); return true; }
            InputEvent::Key { keysym: 0xff1b, pressed: true, .. } => { self.quick_close(cx); self.rebuild(cx); return true; }
            InputEvent::Key { keysym: 0xff0d | 0xff8d, pressed: true, .. } => { let k = p.cursor.min(hits(&self.model, &before).len().saturating_sub(1)); if self.quick_choose(k, cx) { self.rebuild(cx); } return true; }
            InputEvent::Key { keysym: delta @ (0xff52 | 0xff54), pressed: true, .. } => { let down = *delta == 0xff54; self.quick_step(down); self.rebuild(cx); return true; }
            _ => match field_input(&mut p.search, ev, cx) { None => return false, Some(false) => return true, Some(true) => {} },
        }
        if p.search.text() != before { p.cursor = 0; self.state.tree.scroll.remove(&list_key()); }
        self.rebuild(cx);
        true
    }
    /// Up / Down: the chosen result one step on (stays at the ends); the list scrolls to show it.
    fn quick_step(&mut self, down: bool) {
        let Some(p) = self.quick.open.as_mut() else { return };
        let last = hits(&self.model, &p.search.text()).len().saturating_sub(1);
        p.cursor = if down { (p.cursor + 1).min(last) } else { p.cursor.min(last).saturating_sub(1) };
        let Some(view) = self.laid.get(list_key()).map(|item| item.rect.h) else { return };
        let scale = self.state.scale120;
        let top = logical_px(p.cursor as f32 * (ROW + 2.0), scale);
        let bottom = logical_px(p.cursor as f32 * (ROW + 2.0) + ROW, scale);
        let offset = self.state.tree.scroll.get(&list_key()).copied().unwrap_or_default().y;
        let wanted = if top < offset { top } else if bottom > offset + view { bottom - view } else { offset };
        if wanted != offset { self.state.tree.scroll.insert(list_key(), Offset { x: 0, y: wanted }); }
    }
    /// After every layout: the input method stands at the field's caret (`caret::ime_area`).
    /// The field keeps the scroll its text is drawn with (`caret::scroll`).
    pub(super) fn quick_ime(&mut self, cx: &mut Cx) {
        let Some(p) = self.quick.open.as_mut() else { return };
        if let Some(px) = super::caret::scroll(&self.root, &self.laid, search_key().child_text("text"), self.state.scale120, cx) { p.search.set_scroll(px); }
        let Some(area) = super::caret::ime_area(&self.root, &self.laid, search_key().child_text("text"), self.state.scale120, cx) else { return };
        cx.ime(Some(area));
    }
    /// Ctrl+Shift+R.
    pub(super) fn quick_chord(&mut self, cx: &mut Cx) -> (usize, u64) {
        if self.quick_open(cx) { self.rebuild(cx) } else { (0, 0) }
    }
    /// The script's steps.
    pub(super) fn script_quick(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let changed = match step {
            Step::Open => self.quick_open(cx),
            Step::Search(text) => match self.quick.open.as_mut() {
                Some(p) => { p.search.set_text(&text); p.cursor = 0; self.state.tree.scroll.remove(&list_key()); true }
                None => false,
            },
            Step::Pick(k) => self.quick_choose(k, cx),
        };
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use rustam_proto::frame::Message;
    use super::*;
    use super::super::conversation::{NO_SESSION, Subject};
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::search::{Index, ProjectText, SessionText};
    use super::super::{ScriptAction, parse_script};
    use crate::app::Content;
    use crate::wl::input::Modifiers;

    type Sent = Rc<RefCell<Vec<(String, String)>>>;
    /// The rig's window (project 0 "p" with the live session 1 and the saved conversations 2 and 3) with 40 more
    /// projects "proj N" for the limit, a search index, the references and the sending replaced by records.
    fn window(name: &str) -> (Rig, Sent) {
        let mut r = rig(name);
        let mut model = r.ui.model.clone();
        let base = model.projects[0].clone();
        for i in 1..=40u64 { model.projects.push(ProjectRow { id: 100 + i, name: format!("proj {i}"), path: format!("proj{i}"), dir: std::path::PathBuf::from(format!("/proj{i}")), ..base.clone() }); }
        model.index = Index {
            projects: model.projects.iter().map(|p| ProjectText { id: p.id, name: p.name.clone(), path: p.path.clone(), ..ProjectText::default() }).collect(),
            sessions: vec![SessionText { id: 3, project_id: 0, name: String::new(), title: "Fix the tray".into(), first_prompt: String::new() }],
        };
        r.ui.apply_model(model, &mut r.cx);
        r.ui.link.hooks.reference = Box::new(|subject| Ok(match subject { Subject::Project(dir) => format!("project {}", dir.display()), Subject::Session(id) => format!("conversation {id}") }));
        let sent = Sent::default();
        let log = sent.clone();
        r.ui.link.hooks.send = Some(Box::new(move |session, message| {
            if let Message::Paste(p) = message { log.borrow_mut().push((session.to_owned(), p.text)); }
            Ok(())
        }));
        r.ui.rebuild(&mut r.cx);
        (r, sent)
    }
    fn run(r: &mut Rig, line: &str) { for a in parse_script(line).unwrap() { r.ui.run_script(a, &mut r.cx); } }
    fn key(r: &mut Rig, keysym: u32, text: Option<&str>, mods: Modifiers) {
        let unshifted = if (0x41..=0x5a).contains(&keysym) { keysym + 0x20 } else { keysym };
        for pressed in [true, false] {
            r.ui.event(InputEvent::Key { raw: 27, keysym, unshifted, base: unshifted, keypad: false, text: if pressed { text.map(str::to_string) } else { None }, mods, pressed, repeat: false }, &mut r.cx);
        }
    }
    fn typed(r: &mut Rig, s: &str) { for c in s.chars() { key(r, c as u32, Some(&c.to_string()), Modifiers::default()); } }
    fn toast(r: &mut Rig) -> Option<String> {
        while r.ui.toasts.waiting() > 0 { r.ui.toasts.dismiss(std::time::Instant::now()); }
        r.ui.toasts.current().map(|(t, _)| t.to_owned())
    }
    fn open(r: &Rig) -> bool { r.ui.quick.is_open() }
    fn shown(r: &Rig) -> usize { (0..60).filter(|k| r.ui.laid.get(row_key(*k)).is_some()).count() }

    #[test]
    fn ctrl_shift_r_opens_the_popup_over_the_terminal_and_the_typing_goes_to_its_field() {
        let (mut r, _) = window("k2-chord");
        run(&mut r, "select-session 0");
        r.ui.give_keys(crate::ui::Holder::Terminal);
        key(&mut r, 0x52, None, Modifiers { ctrl: true, shift: true, ..Modifiers::default() });
        assert!(open(&r), "open with the terminal holding the keyboard");
        assert!(r.ui.swallowed.is_empty(), "the combination's release was taken too");
        typed(&mut r, "tray");
        assert_eq!(r.ui.quick.open.as_ref().unwrap().search.text(), "tray");
        let (popup, field) = (r.ui.laid.get(popup_key()).expect("laid out").rect, r.ui.laid.get(search_key()).unwrap().rect);
        assert_eq!((popup.w, popup.h), (420, 250), "the old hub's size");
        assert!(field.y > popup.y && field.y < popup.y + 40);
        // On another layout the key's Latin letter counts (the window reads `unshifted`).
        key(&mut r, 0xff1b, None, Modifiers::default());
        assert!(!open(&r) && !r.cx.take_quit(), "Esc closes it and does not quit");
        r.ui.event(InputEvent::Key { raw: 27, keysym: 0x6ca, unshifted: 0x72, base: 0x72, keypad: false, text: None, mods: Modifiers { ctrl: true, shift: true, ..Modifiers::default() }, pressed: true, repeat: false }, &mut r.cx);
        assert!(open(&r), "Ctrl+Shift+К on the Russian layout");
        r.ui.event(InputEvent::KeyboardFocus(false), &mut r.cx);
        assert!(!open(&r), "the window losing the keyboard closes it");
        run(&mut r, "quick-open");
        r.ui.event(InputEvent::PointerMove { x: 5.0, y: 900.0 }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x: 5.0, y: 900.0, button: 0x110, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x: 5.0, y: 900.0, button: 0x110, pressed: false }, &mut r.cx);
        assert!(!open(&r), "a click outside closes it");
    }
    #[test]
    fn the_results_are_at_most_thirty_lines_title_and_project_path() {
        let (mut r, _) = window("k2-hits");
        let all = hits(&r.ui.model, "proj");
        assert_eq!(all.len(), LIMIT, "41 projects match, 30 are shown");
        assert_eq!(all[0], Hit { label: "proj 1 — /proj1".into(), target: Target::Project(101) }, "the title and the project's folder");
        assert_eq!((hits(&r.ui.model, "").len(), hits(&r.ui.model, "   ").len()), (LIMIT, LIMIT), "an empty query is the whole list, the first 30");
        let dir = r.dir.display().to_string();
        assert_eq!(hits(&r.ui.model, "TRAY"), [Hit { label: format!("s3 — {dir}"), target: Target::Session(3) }]);
        run(&mut r, "quick-open;quick-search proj");
        assert_eq!(shown(&r), LIMIT);
        run(&mut r, "quick-search zz");
        assert_eq!(shown(&r), 0);
    }
    /// Opened with no query the popup shows the list at once (the first one chosen, Enter takes it); a typed letter
    /// narrows it and erasing the letter brings the whole list back.
    #[test]
    fn opened_with_no_query_it_shows_the_list_and_erasing_the_text_brings_it_back() {
        let (mut r, sent) = window("k2-open");
        run(&mut r, "select-session 0;quick-open");
        assert_eq!(shown(&r), LIMIT, "rows with no letter typed");
        let chosen = |r: &Rig| r.ui.quick_branch().unwrap().children[1].children[0].children.iter().enumerate().filter(|(_, n)| n.behave.selected).map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(chosen(&r), [0]);
        typed(&mut r, "7");
        assert_eq!(shown(&r), 4, "proj 7, 17, 27, 37");
        key(&mut r, 0xff08, None, Modifiers::default());
        assert_eq!((r.ui.quick.open.as_ref().unwrap().search.text(), shown(&r)), (String::new(), LIMIT), "the letter erased: the whole list again");
        key(&mut r, 0xff0d, None, Modifiers::default());
        assert_eq!(sent.borrow().len(), 1, "Enter takes the first row of the opened list");
        assert!(!open(&r));
    }
    /// A text that matches nothing says so under the field instead of an empty box; Enter then sends nothing and the
    /// popup stays.
    #[test]
    fn a_query_with_no_results_says_nothing_found() {
        let (mut r, sent) = window("k2-none");
        run(&mut r, "select-session 0;quick-open;quick-search zzqqxx");
        assert_eq!(shown(&r), 0);
        let none = list_key().child_text("none");
        assert!(r.ui.laid.get(none).is_some(), "the line is laid out");
        let text = |n: &Node| match &n.kind { Kind::Leaf(Leaf::Text(t)) => t.spans.iter().map(|s| s.text.clone()).collect::<String>(), _ => String::new() };
        assert_eq!(text(&r.ui.quick_branch().unwrap().children[1].children[0].children[0]), "Nothing found");
        key(&mut r, 0xff0d, None, Modifiers::default());
        assert!(open(&r) && sent.borrow().is_empty());
        run(&mut r, "quick-search");
        assert!(r.ui.laid.get(none).is_none() && shown(&r) == LIMIT, "the list again, without the line");
    }
    #[test]
    fn a_conversation_sends_its_reference_a_project_its_own_and_the_answer_is_told() {
        let (mut r, sent) = window("k2-send");
        run(&mut r, "select-session 0;quick-open;quick-search tray;quick-pick 0");
        assert!(!open(&r), "a choice closes the popup");
        assert_eq!(*sent.borrow(), [("s1".to_owned(), "conversation c3".to_owned())]);
        r.ui.paste_answered("s1", rustam_proto::Pasted { id: 1, refused: None }, &mut r.cx);
        assert_eq!(toast(&mut r), Some(format!("Sent to s1 — {}", r.dir.display())));
        // A click on a project's row, and Enter on the first result.
        run(&mut r, "quick-open;quick-search proj 7");
        click(&mut r, row_key(0));
        typed_enter(&mut r, "p");
        let dir = r.dir.display().to_string();
        assert_eq!(sent.borrow()[1..], [("s1".to_owned(), "project /proj7".to_owned()), ("s1".to_owned(), format!("project {dir}"))]);
        r.ui.paste_answered("s1", rustam_proto::Pasted { id: 2, refused: Some("The input box is not ready".into()) }, &mut r.cx);
        assert_eq!(toast(&mut r).as_deref(), Some("The input box is not ready"), "a refusal is the session's reason");
    }
    #[test]
    fn the_row_enter_takes_is_drawn_chosen_and_the_arrows_move_it() {
        let (mut r, sent) = window("k2-cursor");
        // The rows as drawn: the scroll's content, the rows whose `selected` is set.
        let chosen = |r: &Rig| r.ui.quick_branch().unwrap().children[1].children[0].children.iter().enumerate().filter(|(_, n)| n.behave.selected).map(|(k, _)| k).collect::<Vec<_>>();
        run(&mut r, "select-session 0;quick-open;quick-search proj");
        assert_eq!(chosen(&r), [0], "the first result is the chosen one");
        key(&mut r, 0xff54, None, Modifiers::default());
        key(&mut r, 0xff54, None, Modifiers::default());
        assert_eq!(chosen(&r), [2], "Down twice");
        key(&mut r, 0xff52, None, Modifiers::default());
        assert_eq!(chosen(&r), [1], "Up once");
        run(&mut r, "quick-search proj 1");
        assert_eq!(chosen(&r), [0], "a new text goes back to the first");
        key(&mut r, 0xff54, None, Modifiers::default());
        key(&mut r, 0xff0d, None, Modifiers::default());
        assert_eq!(sent.borrow().len(), 1);
        assert_eq!(sent.borrow()[0].1, "project /proj10", "Enter took the row that was drawn chosen, the second of 'proj 1', 'proj 10'..");
    }
    /// The list shrinks under the cursor (a new model, the same text): the last row is the chosen one and Enter takes it.
    #[test]
    fn a_list_that_shrinks_under_the_cursor_keeps_a_chosen_row() {
        let (mut r, sent) = window("k2-shrink");
        let chosen = |r: &Rig| r.ui.quick_branch().unwrap().children[1].children[0].children.iter().enumerate().filter(|(_, n)| n.behave.selected).map(|(k, _)| k).collect::<Vec<_>>();
        run(&mut r, "select-session 0;quick-open;quick-search proj 1");
        for _ in 0..5 { key(&mut r, 0xff54, None, Modifiers::default()); }
        assert_eq!(chosen(&r), [5]);
        let mut model = r.ui.model.clone();
        model.projects.retain(|p| p.id <= 110);
        model.index.projects.retain(|p| p.id <= 110);
        r.ui.apply_model(model, &mut r.cx);
        r.ui.rebuild(&mut r.cx);
        assert_eq!(chosen(&r), [1], "'proj 1' and 'proj 10' are left: the last is chosen");
        key(&mut r, 0xff0d, None, Modifiers::default());
        assert_eq!(sent.borrow().len(), 1, "Enter takes it");
    }
    fn typed_enter(r: &mut Rig, s: &str) {
        r.ui.run_script(ScriptAction::Quick(Step::Open), &mut r.cx);
        typed(r, s);
        key(r, 0xff0d, None, Modifiers::default());
        assert!(!open(r));
    }
    #[test]
    fn with_no_live_session_the_refusal_is_told_and_nothing_is_sent() {
        let (mut r, sent) = window("k2-none");
        r.ui.state.selected_session = None;
        run(&mut r, "quick-open;quick-search tray;quick-pick 0");
        assert!(!open(&r) && sent.borrow().is_empty());
        assert_eq!(toast(&mut r).as_deref(), Some(NO_SESSION));
        assert_eq!(r.ui.run_script(ScriptAction::Quick(Step::Pick(0)), &mut r.cx), (0, 0), "closed: nothing to pick");
    }
    #[test]
    fn the_script_steps_parse() {
        let steps: Vec<Step> = parse_script("quick-open;quick-search Hub X;quick-pick 2;quick-search").unwrap().into_iter().map(|s| match s { ScriptAction::Quick(step) => step, other => panic!("{other:?}") }).collect();
        assert_eq!(steps, vec![Step::Open, Step::Search("Hub X".into()), Step::Pick(2), Step::Search(String::new())]);
        assert!(parse_script("quick-pick x").is_err());
        assert!(matches!(parse_script("account-item 3").unwrap()[..], [ScriptAction::AccountItem(3)]));
    }
}
