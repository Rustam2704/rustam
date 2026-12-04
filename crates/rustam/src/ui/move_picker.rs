//! "Move to project…" of a conversation's menu: the old hub's `move_picker` (`workspace.rs:695`) — a popup at the
//! conversation's row with the field "Search projects" and the list of the projects the conversation can go to; a
//! choice moves it there (the store's `move_to_with_bg`), says "Moved to <new transcript>" or the store's own text, and
//! the popup closes either way, as the old hub's popover did.
//!
//! Who owns what:
//! - "the chooser is open, for this conversation": `MovePicker.open`, one field; the branch over the window is made
//!   from it at every rebuild (`move_branch`). It closes with Esc, a click outside, the window losing the keyboard and a
//!   choice (made or refused);
//! - the list: made from the model at every rebuild (`choices`), by the old rule: every project that is not archived
//!   and is not the conversation's own, in the store's order, narrowed by the field (title or folder, any case);
//! - the move and its right: the registry's one owner in the window (`Ui.registry`, `Sink::move_session`), the right to
//!   delete, which the registry checks again; the conversations a background agent holds are the window's list
//!   (`Data::running_bg_ids`). The rows follow when the window's watch brings the new model, as after a deletion.
use std::path::PathBuf;
use rustam_edit::Editor;
use rustam_tree::{Anchor, Behave, Color, Cursor, Edges, Fills, Flex, Justify, Key, Kind, Leaf, Node, Overlay, Point, ScrollAxis, ScrollSpec, Side, Span, Stroke, TextSpec};
use super::Ui;
use super::icon_picker::{clear_key, search_field};
use super::menu::NO_MOVE;
use super::model::Model;
use super::overview::edit_key;
use super::view::session_key;
use super::widgets::{fill, fixed};
use crate::app::{Cx, Pasted};
use crate::i18n::{tr, tr_key, tr_known, trf};
use crate::wl::input::InputEvent;

/// The text of the old hub.
const SEARCH_PLACEHOLDER: &str = tr_key("Search projects");
/// The old hub's popover: a body of 340 x 280, 5 between the field and the list.
const WIDTH: f32 = 340.0;
const HEIGHT: f32 = 280.0;
const PAD: f32 = 6.0;
const GAP: f32 = 5.0;
const LINE: f32 = 30.0;
/// A flat button with two lines: the title and the folder.
const ROW: f32 = 42.0;
const INNER: f32 = WIDTH - 2.0 * PAD;

/// The open chooser: the conversation (Claude Code's id; none on data that cannot be written, opened only to look),
/// what its own project is, where it stands and the search field.
pub struct Popup { conversation: Option<String>, own: Own, at: Point, search: Editor,
    /// The project row the keyboard stands on (an index into the list shown); `None`: the field has it. The old hub's
    /// popover moved the focus from the search entry into its buttons with Down and back with Up, and Enter pressed the
    /// focused button (in the field, nothing).
    cursor: Option<usize> }
/// The project a conversation is in, which the list leaves out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Own {
    /// The folder the store's list holds the conversation in (the original's `session.cwd`): the project of that folder.
    Folder(PathBuf),
    /// No folder known (the sample, a conversation the store does not list yet): the project the row is shown in.
    Project(u64),
}
#[derive(Default)]
pub struct MovePicker { open: Option<Popup> }
impl MovePicker {
    pub fn is_open(&self) -> bool { self.open.is_some() }
}

/// One project of the list: the title and the folder shown, the folder the conversation goes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice { pub project: u64, pub title: String, pub path: String, pub dir: PathBuf }
/// The projects a conversation can go to, by the old hub's rule (`workspace.rs:701`): not archived, not its own (`own`:
/// the one whose folder is the conversation's, `p.path != session.cwd`; a conversation shown in a project but held in
/// its subfolder keeps that project in the list), in the store's order; a query keeps those whose title or folder holds
/// it (lowercased, as typed).
pub fn choices(model: &Model, own: &Own, query: &str) -> Vec<Choice> {
    let q = query.to_lowercase();
    let is_own = |p: &&super::model::ProjectRow| match own { Own::Folder(dir) => p.dir == *dir, Own::Project(id) => p.id == *id };
    model.projects.iter().filter(|p| !p.archived && !is_own(p)).map(|p| {
        let path = if p.dir.as_os_str().is_empty() { p.path.clone() } else { p.dir.display().to_string() };
        Choice { project: p.id, title: p.name.clone(), path, dir: p.dir.clone() }
    }).filter(|c| q.is_empty() || c.title.to_lowercase().contains(&q) || c.path.to_lowercase().contains(&q)).collect()
}

pub fn popup_key() -> Key { Key::from_text("move-picker") }
pub fn search_key() -> Key { Key::from_text("move-search") }
pub fn list_key() -> Key { Key::from_text("move-list") }
pub fn row_key(project: u64) -> Key { Key::from_text("move-row").child_number(project) }

/// One line of a row, cut with an ellipsis when it is too long.
fn line(key: Key, text: &str, color: Color, size: f32) -> Node {
    let spans = vec![Span { text: text.into(), color, size, weight: 400, italic: false, image: None, family: None }];
    let mut n = Node::new(key, Kind::Leaf(Leaf::Text(TextSpec { spans, wrap: false, ellipsis: true, ..TextSpec::default() })));
    n.size.w = fill();
    n
}
fn row(c: &Choice, chosen: bool) -> Node {
    let key = row_key(c.project);
    let mut n = Node::new(key, Kind::Col);
    n.size.w = super::widgets::fill(); n.size.h = fixed(ROW);
    n.flex = Flex { justify: Justify::Center, gap: 2.0, ..Flex::default() };
    n.style.radius = 5.0;
    n.style.padding = Edges { left: 8.0, top: 0.0, right: 8.0, bottom: 0.0 };
    n.style.fill = Some(Fills { normal: Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: Some(rustam_style::Role::Selected.color()) });
    n.behave = Behave { hover: true, click: true, selected: chosen, cursor: Cursor::Arrow, ..Behave::default() };
    n.children.push(line(key.child_text("title"), &c.title, rustam_style::Role::Text.color(), 13.0));
    n.children.push(line(key.child_text("path"), &c.path, rustam_style::Role::TextMuted.color(), 11.0));
    n
}
/// The frame of a chooser over the window (this one and "Quick reference", `quick_ref.rs`): a column of `width` x
/// `height` (logical) standing at `at`, a modal branch of the tree (a click outside closes it).
pub(super) fn popup_frame(key: Key, width: f32, height: f32, at: Point) -> Node {
    let mut col = Node::new(key, Kind::Col);
    col.size.w = fixed(width); col.size.h = fixed(height);
    col.flex.gap = GAP;
    col.style.padding = Edges { left: PAD, top: PAD, right: PAD, bottom: PAD };
    col.style.radius = 8.0;
    col.style.fill = Some(Fills { normal: rustam_style::Role::Popup.color(), hover: None, pressed: None, disabled: None, selected: None });
    col.style.stroke = Some(Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 });
    col.overlay = Some(Overlay { anchor: Anchor::Point(at), min_width_of_anchor: false, prefer: Side::Below, modal: true });
    col
}
/// What a chooser's list shows when the typed text matches nothing: the side search's muted "Nothing found" line
/// (`search::rows`), so an empty box is not taken for a list still coming. `key` is the list's key.
pub(super) fn nothing_found(key: Key, width: f32) -> Node {
    let mut n = super::widgets::text(key.child_text("none"), tr(NOTHING_FOUND), rustam_style::Role::TextMuted.color(), 11.0, true);
    n.size.w = rustam_tree::AxisRule { rule: rustam_tree::SizeRule::Fill(1), min: None, max: Some(width) }; n.size.h = fixed(30.0);
    n.style.padding = Edges { left: 8.0, top: 10.0, right: 8.0, bottom: 0.0 };
    n
}
pub(super) const NOTHING_FOUND: &str = tr_key("Nothing found");
/// The editing of a chooser's search field by the keyboard, a paste and the input method (Esc and Enter are the
/// chooser's own). `None`: not such an event; `Some(true)`: the field may have changed; `Some(false)`: taken, nothing to do.
pub(super) fn field_input(editor: &mut Editor, ev: &InputEvent, cx: &mut Cx) -> Option<bool> {
    match ev {
        InputEvent::Key { keysym, unshifted, mods, text, pressed: true, .. } => { edit_key(editor, *keysym, *unshifted, *mods, text.as_deref(), false, cx); }
        InputEvent::Key { .. } => return Some(false),
        InputEvent::Pasted { content: Pasted::Text(t), .. } => editor.insert(first_line(t)),
        InputEvent::Pasted { .. } => return Some(false),
        InputEvent::Preedit { text, cursor } => { if text.is_empty() { editor.clear_preedit(); } else { editor.set_preedit(text, cursor.map(|c| c.0)); } }
        InputEvent::Commit(t) => editor.commit_preedit(first_line(t)),
        _ => return None,
    }
    Some(true)
}
/// The popup over the window, beside the conversation's row (the old hub's popover to the right of the row).
fn branch(p: &Popup, model: &Model) -> Node {
    let mut col = popup_frame(popup_key(), WIDTH, HEIGHT, p.at);
    col.children.push(search_field(search_key(), INNER, &p.search, true, &tr(SEARCH_PLACEHOLDER)));
    let mut content = Node::new(list_key().child_text("content"), Kind::Col);
    content.size.w = super::widgets::fill();
    content.flex.gap = 2.0;
    content.children = choices(model, &p.own, &p.search.text()).iter().enumerate().map(|(k, c)| row(c, p.cursor == Some(k))).collect();
    if content.children.is_empty() { content.children.push(nothing_found(list_key(), INNER)); }
    let mut scroll = Node::new(list_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
    scroll.size.w = super::widgets::fill(); scroll.size.h = fixed(HEIGHT - 2.0 * PAD - LINE - GAP);
    scroll.children.push(content);
    col.children.push(scroll);
    col
}

/// A step of the script.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// `move-open N`: the chooser of the N-th conversation of the selected project (from 0), as its menu item opens it.
    /// It opens on data that may not be moved too, to be looked at; a choice there is refused with the reason.
    Open(usize),
    /// `move-search TEXT` (`move-search` alone empties the field).
    Search(String),
    /// `move-pick K`: the K-th project (from 0) the list shows now.
    Pick(usize),
}
/// The step of a script part, when it is one of the chooser's.
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let part = part.trim();
    let (word, rest) = part.split_once(' ').map_or((part, ""), |(w, r)| (w, r));
    let rest_trimmed = rest.trim();
    Some(match word {
        "move-open" => rest_trimmed.parse().map(Step::Open).map_err(|_| format!("invalid session number: {rest_trimmed}")),
        "move-search" => Ok(Step::Search(rest.to_owned())),
        "move-pick" => rest_trimmed.parse().map(Step::Pick).map_err(|_| format!("invalid project number: {rest_trimmed}")),
        _ => return None,
    })
}

fn first_line(text: &str) -> &str { text.split(['\r', '\n']).next().unwrap_or("") }

impl Ui {
    /// "Move to project…" of the conversation row `row`: the chooser opens beside the row, the search field has the
    /// keyboard. `look`: the script's `move-open` while moving is off: the chooser opens to be looked at and every choice
    /// is refused with the reason. True when it opened.
    pub(super) fn move_open(&mut self, row: u64, look: bool, cx: &mut Cx) -> bool {
        let look = look && self.registry.why_delete_off().is_some();
        let Some((conversation, from)) = self.model.sessions.iter().find(|s| s.id == row).map(|s| (s.claude.clone(), s.project_id)) else { return false };
        if conversation.is_none() && !look { return false; }
        // The conversation's folder as the store lists it (the original's `session.cwd`); without it, the row's project.
        let own = conversation.as_deref().and_then(|c| self.data.as_ref().and_then(|d| d.conversation_cwd(c))).map_or(Own::Project(from), Own::Folder);
        // The menu opens on a row on screen only, so the row is laid out; a point of the window is kept for a row that
        // is not (the old hub has no such case: its popover is always opened from a row on screen).
        let at = self.laid.get(session_key(row)).map_or(Point { x: self.state.viewport.w / 4, y: self.state.viewport.h / 8 }, |r| Point { x: r.rect.x + r.rect.w, y: r.rect.y });
        self.close_menu();
        self.end_edit(true, cx);
        self.search_blur();
        self.icon_close(cx);
        // The modal branch dims the window by default; this one does not (a popover).
        self.state.tree.set_overlay_dim(popup_key(), Color { r: 0, g: 0, b: 0, a: 0 });
        self.state.tree.scroll.remove(&list_key());
        self.move_picker.open = Some(Popup { conversation, own, at, search: Editor::new(), cursor: None });
        true
    }
    /// The chooser closes (true when it was open); the input method is let go.
    pub(super) fn move_close(&mut self, cx: &mut Cx) -> bool {
        if self.move_picker.open.take().is_none() { return false; }
        cx.ime(None);
        true
    }
    /// For `compose`: the popup when it is open.
    pub(super) fn move_branch(&self) -> Option<Node> { self.move_picker.open.as_ref().map(|p| branch(p, &self.model)) }
    /// The conversations a running background agent holds, as the window's data knows them.
    fn running_bg_ids(&self) -> Vec<String> { self.data.as_ref().map(|d| d.running_bg_ids()).unwrap_or_default() }
    /// The project `project` chosen: the chooser closes and the conversation is moved there, the right checked first here
    /// and again by the registry. "Moved to <new transcript>", or the store's text. True: something changed.
    fn move_choose(&mut self, project: u64, cx: &mut Cx) -> bool {
        let Some(p) = self.move_picker.open.take() else { return false };
        cx.ime(None);
        let off = self.registry.why_off().map(str::to_owned).or_else(|| self.registry.why_delete_off().map(|_| NO_MOVE.to_owned())).map(|why| tr_known(&why).into_owned());
        if let Some(why) = off { self.toast_error(why, cx); return true; }
        let Some(conversation) = p.conversation else { self.toast_error(tr("The session has no conversation to move"), cx); return true };
        let Some(dir) = self.model.projects.iter().find(|q| q.id == project).map(|q| q.dir.clone()).filter(|d| !d.as_os_str().is_empty()) else { self.toast_error(tr("The project has no folder"), cx); return true };
        let bg = self.running_bg_ids();
        // The move copies the transcript and reads the store again: on the registry's worker; its answer is `move_done`
        // (at once when there is no worker: a test's registry, a window without a loop).
        let call = move |sink: &mut dyn super::registry::Sink| { let result = sink.move_session(&conversation, &dir, &bg).map_err(|e| e.to_string()); super::registry::Done::Moved { conversation, result } };
        match self.registry.run_call(call) {
            Ok(()) => self.take_registry(cx),
            Err(why) => self.toast_error(why.text(), cx),
        }
        true
    }
    /// The answer of a move (`move_choose`): "Moved to <new transcript>", or the store's text.
    pub(super) fn move_done(&mut self, conversation: &str, result: Result<PathBuf, String>, cx: &mut Cx) {
        match result {
            // The conversation's tabs that run nothing go (the original's `close_nonlive_session` after the move).
            Ok(dest) => {
                self.close_nonlive(Some(conversation), None, cx);
                if let Some(data) = self.data.as_mut() { data.transcripts_changed(); }
                self.toast(trf("Moved to {0}", &[&dest.display()]), cx)
            }
            Err(why) => self.toast_error(why, cx),
        }
    }
    /// A click in the popup; `None` when the key is not one of its parts.
    /// The editor of the chooser's search field (it always has the keyboard), for the pointer (`field_mouse.rs`).
    pub(super) fn move_field(&mut self) -> Option<&mut Editor> { self.move_picker.open.as_mut().map(|p| &mut p.search) }
    pub(super) fn move_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        let p = self.move_picker.open.as_ref()?;
        if key == search_key() { return Some(false); }
        if key == clear_key(search_key()) {
            if let Some(p) = self.move_picker.open.as_mut() { p.search.set_text(""); p.cursor = None; }
            self.state.tree.scroll.remove(&list_key());
            return Some(true);
        }
        let project = choices(&self.model, &p.own, &p.search.text()).into_iter().find(|c| row_key(c.project) == key)?.project;
        Some(self.move_choose(project, cx))
    }
    /// While the chooser is open it takes the keyboard and the input method whole: Esc closes it, Up and Down walk
    /// between the field and the rows, Enter presses the chosen row (in the field it does nothing, as in the old hub),
    /// the rest edits the search field. The pointer goes to the tree (the modal branch: a click
    /// outside closes it). True when the event was taken.
    pub(super) fn move_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        let Some(p) = self.move_picker.open.as_mut() else { return false };
        let before = p.search.text();
        match ev {
            InputEvent::Key { keysym: 0xff1b, pressed: true, .. } => { self.move_close(cx); self.rebuild(cx); return true; }
            // Enter presses the row the keyboard stands on; in the field it does nothing, as in the old hub.
            InputEvent::Key { keysym: 0xff0d | 0xff8d, pressed: true, .. } => {
                let project = p.cursor.and_then(|k| choices(&self.model, &p.own, &before).into_iter().nth(k)).map(|c| c.project);
                if let Some(project) = project && self.move_choose(project, cx) { self.rebuild(cx); }
                return true;
            }
            InputEvent::Key { keysym: 0xff0d | 0xff8d, .. } => return true,
            InputEvent::Key { keysym: delta @ (0xff52 | 0xff54), pressed: true, .. } => { let down = *delta == 0xff54; self.move_step(down); self.rebuild(cx); return true; }
            _ => match field_input(&mut p.search, ev, cx) { None => return false, Some(false) => return true, Some(true) => {} },
        }
        if p.search.text() != before { p.cursor = None; self.state.tree.scroll.remove(&list_key()); }
        self.rebuild(cx);
        true
    }
    /// Down: from the field to the first row, then one row on (stays at the last); Up: one row back, from the first to
    /// the field. The list scrolls to show the row.
    fn move_step(&mut self, down: bool) {
        let Some(p) = self.move_picker.open.as_mut() else { return };
        let count = choices(&self.model, &p.own, &p.search.text()).len();
        if count == 0 { p.cursor = None; return; }
        p.cursor = match (p.cursor.map(|k| k.min(count - 1)), down) {
            (None, true) => Some(0),
            (Some(k), true) => Some((k + 1).min(count - 1)),
            (None | Some(0), false) => None,
            (Some(k), false) => Some(k - 1),
        };
        let Some(k) = p.cursor else { return };
        let Some(view) = self.laid.get(list_key()).map(|item| item.rect.h) else { return };
        let scale = self.state.scale120;
        let top = rustam_tree::logical_px(k as f32 * (ROW + 2.0), scale);
        let bottom = rustam_tree::logical_px(k as f32 * (ROW + 2.0) + ROW, scale);
        let offset = self.state.tree.scroll.get(&list_key()).copied().unwrap_or_default().y;
        let wanted = if top < offset { top } else if bottom > offset + view { bottom - view } else { offset };
        if wanted != offset { self.state.tree.scroll.insert(list_key(), rustam_tree::Offset { x: 0, y: wanted }); }
    }
    /// After every layout: the input method stands at the search field's caret (`caret::ime_area`).
    /// The field keeps the scroll its text is drawn with (`caret::scroll`).
    pub(super) fn move_ime(&mut self, cx: &mut Cx) {
        let Some(p) = self.move_picker.open.as_mut() else { return };
        if let Some(px) = super::caret::scroll(&self.root, &self.laid, search_key().child_text("text"), self.state.scale120, cx) { p.search.set_scroll(px); }
        let Some(area) = super::caret::ime_area(&self.root, &self.laid, search_key().child_text("text"), self.state.scale120, cx) else { return };
        cx.ime(Some(area));
    }
    /// The script's steps.
    pub(super) fn script_move(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let changed = match step {
            Step::Open(n) => match self.model.sessions.iter().filter(|s| s.project_id == self.state.selected_project).nth(n).map(|s| s.id) {
                // The row's folds open first, so the chooser stands beside the row as its menu item opens it.
                Some(row) => { if self.unfold_for(row) { self.rebuild(cx); } self.move_open(row, true, cx) }
                None => false,
            },
            Step::Search(text) => match self.move_picker.open.as_mut() {
                Some(p) => { p.search.set_text(&text); p.cursor = None; self.state.tree.scroll.remove(&list_key()); true }
                None => false,
            },
            Step::Pick(k) => {
                let project = self.move_picker.open.as_ref().and_then(|p| choices(&self.model, &p.own, &p.search.text()).get(k).map(|c| c.project));
                match project { Some(project) => self.move_choose(project, cx), None => false }
            }
        };
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::rc::Rc;
    use rustam_data::load::{Paths, load};
    use rustam_data::store::sessions_fs::encode;
    use rustam_data::write::{self, Registry};
    use super::*;
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::menu::CLOSE_FIRST;
    use crate::app::Content;
    use super::super::model::{ProjectRow, SessionRow, Status};
    use super::super::registry::{Gate, Sink};
    use super::super::parse_script;

    type Calls = Rc<RefCell<Vec<String>>>;
    /// The registry replaced by a record of the moves asked for.
    struct Rec(Calls);
    impl Sink for Rec {
        fn set_pinned(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_archived(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_title(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn set_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn move_pinned(&mut self, _: &Path, _: usize) -> io::Result<()> { Ok(()) }
        fn set_session_name(&mut self, _: &str, _: String) -> io::Result<()> { Ok(()) }
        fn delete_session(&mut self, _: &str, _: bool, _: &[rustam_data::store::BgSession]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn project_delete_blocker(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> Option<String> { None }
        fn delete_project(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> io::Result<usize> { Ok(0) }
        fn move_session(&mut self, id: &str, p: &Path, bg: &[String]) -> io::Result<PathBuf> { self.0.borrow_mut().push(format!("{id} {} {bg:?}", p.display())); Ok(p.join(format!("{id}.jsonl"))) }
        fn apply_generated_summary(&mut self, _: &Path, _: &str, _: &str) -> io::Result<bool> { Ok(false) }
        fn set_claude_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>> { Ok(Vec::new()) }
        fn registration_blocker(&mut self, _: &Path) -> Option<String> { None }
        fn register_project(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
        fn set_icon(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn touch_opened(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
    }
    fn project(id: u64, name: &str, dir: &Path, archived: bool) -> ProjectRow {
        ProjectRow { id, name: name.into(), path: name.into(), dir: dir.to_path_buf(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived, status: Status::Idle, time: String::new(), icon: None }
    }
    /// The rig's window (project 0 with the open session 1, the conversation 2 running elsewhere and the saved
    /// conversation 3) and two more projects: `Quarry` (5) and the archived `Ruins` (6). `delete`: the right to move.
    fn window(name: &str, delete: bool) -> (Rig, Calls, PathBuf) {
        let mut r = rig(name);
        let q = r.dir.parent().unwrap().join("quarry");
        fs::create_dir_all(&q).unwrap();
        let mut model = r.ui.model.clone();
        model.projects.push(project(5, "Quarry", &q, false));
        model.projects.push(project(6, "Ruins", &r.dir.parent().unwrap().join("ruins"), true));
        r.ui.apply_model(model, &mut r.cx);
        let calls = Calls::default();
        let sink = calls.clone();
        let gate = Gate::granted(Box::new(move || Ok(Box::new(Rec(sink.clone())) as Box<dyn Sink>)));
        r.ui.registry = if delete { gate.with_delete() } else { gate };
        r.ui.rebuild(&mut r.cx);
        (r, calls, q)
    }
    fn run(r: &mut Rig, line: &str) { for a in parse_script(line).unwrap() { r.ui.run_script(a, &mut r.cx); } }
    fn toast(r: &mut Rig) -> Option<String> {
        while r.ui.toasts.waiting() > 0 { r.ui.toasts.dismiss(std::time::Instant::now()); }
        r.ui.toasts.current().map(|(t, _)| t.to_owned())
    }
    fn open(r: &Rig) -> bool { r.ui.move_picker.is_open() }
    fn shown(r: &Rig) -> Vec<u64> { [0, 5, 6].into_iter().filter(|id| r.ui.laid.get(row_key(*id)).is_some()).collect() }

    #[test]
    fn the_list_is_every_other_project_not_archived_in_order_and_the_search_narrows_it() {
        let (r, _, q) = window("m4-list", true);
        let home = Own::Folder(r.ui.model.projects.iter().find(|p| p.id == 0).unwrap().dir.clone());
        let all = choices(&r.ui.model, &home, "");
        assert_eq!(all, vec![Choice { project: 5, title: "Quarry".into(), path: q.display().to_string(), dir: q.clone() }]);
        assert_eq!(choices(&r.ui.model, &Own::Project(0), ""), all, "no folder known: the project the row is shown in");
        assert_eq!(choices(&r.ui.model, &Own::Folder(q.clone()), "").iter().map(|c| c.project).collect::<Vec<_>>(), [0], "its own project and the archived one are not listed");
        assert_eq!(choices(&r.ui.model, &home, "QUAR").len(), 1, "the title, any case");
        assert_eq!(choices(&r.ui.model, &home, "/quarry").len(), 1, "the folder");
        assert!(choices(&r.ui.model, &home, "zz").is_empty());
        assert!(choices(&r.ui.model, &home, " quarry").is_empty(), "the query is taken as typed");
    }
    #[test]
    fn its_own_project_is_the_one_of_the_conversations_folder_not_the_one_it_is_shown_in() {
        let (mut r, _, q) = window("m7-own", true);
        let home = r.ui.model.projects.iter().find(|p| p.id == 0).unwrap().dir.clone();
        let sub = home.join("sub");
        let mut model = r.ui.model.clone();
        model.projects.push(project(7, "Sub", &sub, false));
        r.ui.apply_model(model, &mut r.cx);
        // A conversation shown in project 0 but held in its subfolder (the project of the subfolder is "its own"):
        // the old hub lists project 0 and leaves out the subfolder's project.
        assert_eq!(choices(&r.ui.model, &Own::Folder(sub), "").iter().map(|c| c.project).collect::<Vec<_>>(), [0, 5]);
        assert_eq!(choices(&r.ui.model, &Own::Folder(home), "").iter().map(|c| c.project).collect::<Vec<_>>(), [5, 7]);
        // Without the store's list (no data) its own project is the one the row is shown in.
        run(&mut r, "move-open 2");
        assert!(open(&r));
        assert_eq!(r.ui.move_picker.open.as_ref().map(|p| p.own.clone()), Some(Own::Project(0)));
        assert_eq!(shown(&r), [5], "{:?}", q);
    }
    #[test]
    fn a_step_on_a_saved_row_in_the_folded_sessions_opens_the_fold_first() {
        let (mut r, _, _) = window("m7-fold", true);
        let mut model = r.ui.model.clone();
        model.sessions.iter_mut().filter(|s| s.id == 3).for_each(|s| s.live = false);
        r.ui.apply_model(model, &mut r.cx);
        r.ui.state.sessions_open = false;
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(session_key(3)).is_none(), "folded: the saved row is not laid out");
        run(&mut r, "menu session 2");
        assert!(r.ui.state.sessions_open && r.ui.menu.as_ref().is_some_and(|m| m.items[8].label == "Move to project…"), "the menu of the saved row");
        run(&mut r, "menu-close");
        r.ui.state.sessions_open = false;
        r.ui.rebuild(&mut r.cx);
        run(&mut r, "move-open 2");
        let (row, popup) = (r.ui.laid.get(session_key(3)).expect("unfolded").rect, r.ui.laid.get(popup_key()).expect("laid out").rect);
        assert!(popup.x >= row.x + row.w - 1, "beside its row: {popup:?} {row:?}");
    }
    /// The search field is the old hub's `gtk::SearchEntry`: the magnifier before the text, the clear icon at its right end
    /// only while it holds text, the field's width the same; a click on the icon empties it and the whole list is back.
    #[test]
    fn the_search_field_has_a_search_entrys_magnifier_and_clear_icon() {
        let (mut r, _, _) = window("m4-clear", true);
        run(&mut r, "menu session 2;menu-item 8");
        assert!(open(&r));
        let clear = clear_key(search_key());
        assert!(r.ui.laid.get(search_key().child_text("icon")).is_some(), "the magnifier");
        assert!(r.ui.laid.get(clear).is_none(), "no clear icon on an empty field");
        let width = r.ui.laid.get(search_key()).unwrap().rect.w;
        run(&mut r, "move-search zz");
        assert!(shown(&r).is_empty());
        assert!(r.ui.laid.get(list_key().child_text("none")).is_some(), "\"Nothing found\" instead of an empty box");
        let (icon, field) = (r.ui.laid.get(clear).expect("the clear icon").rect, r.ui.laid.get(search_key()).unwrap().rect);
        assert_eq!(field.w, width, "the field keeps its width");
        assert!(icon.x > field.x + field.w / 2 && icon.x + icon.w <= field.x + field.w, "{icon:?} at the right end of {field:?}");
        let k = f64::from(r.ui.state.scale120) / 120.0;
        let (x, y) = (f64::from(icon.x + icon.w / 2) / k, f64::from(icon.y + icon.h / 2) / k);
        for ev in [InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, InputEvent::PointerButton { x, y, button: 0x110, pressed: false }] {
            crate::app::Content::event(&mut r.ui, ev, &mut r.cx);
        }
        assert!(open(&r), "the chooser stays open");
        assert_eq!((r.ui.move_picker.open.as_ref().unwrap().search.text(), shown(&r)), (String::new(), vec![5]), "emptied, the list whole again");
        assert!(r.ui.laid.get(clear).is_none(), "the icon goes with the text");
    }
    #[test]
    fn the_saved_conversations_item_opens_the_chooser_beside_its_row_and_a_choice_moves_it() {
        let (mut r, calls, q) = window("m4-move", true);
        run(&mut r, "menu session 2");
        let item = r.ui.menu.as_ref().unwrap().items[8].clone();
        assert_eq!((item.label, item.act.is_some()), ("Move to project…", true));
        run(&mut r, "menu-item 8");
        assert!(open(&r) && r.ui.menu.is_none(), "the menu gave way to the chooser");
        let (row, popup) = (r.ui.laid.get(session_key(3)).unwrap().rect, r.ui.laid.get(popup_key()).expect("laid out").rect);
        assert!(popup.x >= row.x + row.w - 1 || popup.x + popup.w <= r.ui.state.viewport.w, "{popup:?} {row:?}");
        assert_eq!(shown(&r), [5]);
        run(&mut r, "move-search zz");
        assert!(shown(&r).is_empty());
        run(&mut r, "move-search;move-search quar;move-pick 0");
        assert!(!open(&r), "a choice closes the chooser");
        assert_eq!(*calls.borrow(), [format!("c3 {} []", q.display())]);
        assert_eq!(toast(&mut r), Some(format!("Moved to {}", q.join("c3.jsonl").display())));
        // A click on a row does the same; Esc, a click outside and the window losing the keyboard close it.
        run(&mut r, "menu session 2;menu-item 8");
        click(&mut r, row_key(5));
        assert!(!open(&r) && calls.borrow().len() == 2);
        run(&mut r, "menu session 2;menu-item 8");
        r.ui.event(InputEvent::Key { raw: 4, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut r.cx);
        assert!(!open(&r) && !r.cx.take_quit());
        run(&mut r, "menu session 2;menu-item 8");
        r.ui.event(InputEvent::KeyboardFocus(false), &mut r.cx);
        assert!(!open(&r));
        assert_eq!(calls.borrow().len(), 2);
    }
    /// The old hub's popover walked by the keyboard: Enter in the field does nothing, Down goes into the rows (the row is
    /// drawn chosen), Up from the first row goes back to the field, Enter on a row moves the conversation there.
    #[test]
    fn down_walks_into_the_rows_and_enter_moves_to_the_chosen_one() {
        let (mut r, calls, q) = window("m4-keys", true);
        let press = |r: &mut Rig, keysym: u32| r.ui.event(InputEvent::Key { raw: 5, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut r.cx);
        let chosen = |r: &Rig| r.ui.laid.get(row_key(5)).is_some_and(|i| i.behave.selected);
        run(&mut r, "menu session 2;menu-item 8");
        press(&mut r, 0xff0d);
        assert!(open(&r) && calls.borrow().is_empty() && !chosen(&r), "Enter in the field does nothing");
        press(&mut r, 0xff54);
        assert!(chosen(&r));
        press(&mut r, 0xff52);
        assert!(!chosen(&r), "Up from the first row: back to the field");
        press(&mut r, 0xff54);
        press(&mut r, 0xff0d);
        assert!(!open(&r));
        assert_eq!(*calls.borrow(), [format!("c3 {} []", q.display())]);
    }
    #[test]
    fn a_running_conversation_and_a_window_without_the_right_say_why_and_move_nothing() {
        let (mut r, calls, _) = window("m4-refuse", true);
        // The open session whose program runs, and the conversation running in another terminal.
        for (n, k) in [(0, 4), (1, 8)] {
            run(&mut r, &format!("menu session {n}"));
            let item = r.ui.menu.as_ref().unwrap().items[k].clone();
            assert_eq!((item.label, item.act, item.why), ("Move to project…", None, Some(CLOSE_FIRST)));
            run(&mut r, &format!("menu-item {k}"));
            assert!(!open(&r));
            assert_eq!(toast(&mut r).as_deref(), Some(CLOSE_FIRST));
            run(&mut r, "menu-close");
        }
        // Writing without deleting: dimmed with the reason; opened to look, a choice is refused and nothing is called.
        let (mut r, calls_w, _) = window("m4-nodelete", false);
        run(&mut r, "menu session 2");
        assert_eq!(r.ui.menu.as_ref().unwrap().items[8].why, Some(NO_MOVE));
        run(&mut r, "menu-item 8");
        assert!(!open(&r));
        run(&mut r, "menu-close;move-open 2");
        assert!(open(&r));
        run(&mut r, "move-pick 0");
        assert_eq!(toast(&mut r).as_deref(), Some(NO_MOVE));
        // The sample data: no right at all, the gate's reason.
        let (mut s, calls_s, _) = window("m4-sample", true);
        s.ui.registry = Gate::default();
        run(&mut s, "move-open 2");
        assert!(open(&s), "opened to look at");
        run(&mut s, "move-pick 0");
        assert!(calls_s.borrow().is_empty());
        assert_eq!(toast(&mut s).as_deref(), Some("sample data"));
        assert!(calls.borrow().is_empty() && calls_w.borrow().is_empty());
    }
    /// A5c-09: the move (a copy of the transcript, the store read again) runs on the registry's worker: the choice closes
    /// the chooser at once, the registry is away meanwhile, and "Moved to …" comes with the worker's answer.
    #[test]
    fn a_move_runs_on_the_registrys_worker_and_its_answer_is_an_event() {
        let (mut r, _, q) = window("w66-move", true);
        let (gate, slow) = super::super::registry::tests::slow_gate();
        r.ui.registry = gate.with_delete();
        r.ui.registry.start();
        slow.release.send(()).unwrap();
        slow.back(&mut r);
        run(&mut r, "menu session 2;menu-item 8;move-pick 0");
        assert!(!open(&r) && r.ui.registry.reading(), "chosen: the chooser is closed, the move is on the worker");
        assert!(r.ui.toasts.current().is_none(), "nothing said before the answer");
        slow.back(&mut r);
        assert_eq!(*slow.log.lock().unwrap(), ["move c3"]);
        assert_eq!(toast(&mut r), Some(format!("Moved to {}", q.join("c3.jsonl").display())));
        assert!(!r.ui.registry.reading());
    }
    #[test]
    fn the_script_steps_parse() {
        let steps: Vec<Step> = parse_script("move-open 1;move-search Hub X;move-pick 2;move-search").unwrap().into_iter().map(|s| match s { super::super::ScriptAction::Move(step) => step, other => panic!("{other:?}") }).collect();
        assert_eq!(steps, vec![Step::Open(1), Step::Search("Hub X".into()), Step::Pick(2), Step::Search(String::new())]);
        assert!(parse_script("move-open x").is_err() && parse_script("move-pick").is_err());
    }

    // ---- the store's own move, on a copy of the folders ----
    /// Set (to the copy's root) only in the child process `in_copy` starts.
    const COPY: &str = "RUSTAM_TEST_MOVE_COPY";
    /// Runs the test `name` of this module again in a child process whose settings, cache, data and Claude folders are
    /// copies under a folder of the test (the registry takes its folders from the environment; this process's
    /// environment is not changed).
    fn in_copy(name: &str) {
        let root = super::super::test_dir::TestDir::new("m4", name);
        for dir in ["cfg/rustam", "cache", "data", "claude/projects", "work"] { fs::create_dir_all(root.join(dir)).unwrap(); }
        fs::write(root.join("cfg/rustam/config.toml"), "roots = []\n").unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args([format!("ui::move_picker::tests::{name}").as_str(), "--exact", "--ignored", "--nocapture", "--test-threads=1"])
            .env(COPY, &*root).env("XDG_CONFIG_HOME", root.join("cfg")).env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_DATA_HOME", root.join("data")).env("RUSTAM_CLAUDE_DIR", root.join("claude"))
            .output().unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && stdout.contains("1 passed"), "{name} in the copy:\n{stdout}\n{stderr}");
    }
    fn listed(paths: &Paths, project: &Path, id: &str) -> bool {
        load(paths, false).projects.iter().find(|p| p.path == project).is_some_and(|p| p.sessions.iter().any(|s| s.id == id))
    }

    #[test]
    fn a_move_in_a_copy_carries_the_transcript_and_the_refusals_touch_nothing() { in_copy("move_in_the_copy"); }
    #[test]
    #[ignore = "run by a_move_in_a_copy_carries_the_transcript_and_the_refusals_touch_nothing in a child process with copied folders"]
    fn move_in_the_copy() {
        let Some(root) = std::env::var_os(COPY).map(PathBuf::from) else { return };
        let places = crate::ui::Ui::copy_places(&root);
        let paths = places.paths.clone();
        assert!(paths.config.starts_with(&root) && paths.cache.starts_with(&root) && paths.claude.starts_with(&root), "only the copy is written");
        let work = root.join("work").canonicalize().unwrap();
        let (b, c) = (work.join("b"), work.join("c"));
        for p in [&b, &c] { fs::create_dir_all(p).unwrap(); }
        let mut seed = Registry::open(&places, &write::access(&paths, false)).expect("the copy may be written");
        for p in [&b, &c] { seed.register_project(p).unwrap(); }
        drop(seed);
        // The conversation `conv-m` of project b, last written two minutes ago (a newer one is refused as active).
        let from = paths.claude.join("projects").join(encode(&b));
        fs::create_dir_all(&from).unwrap();
        let file = from.join("conv-m.jsonl");
        fs::write(&file, format!("{{\"cwd\":\"{}\",\"type\":\"user\",\"timestamp\":\"2026-11-18T00:00:00Z\",\"message\":{{\"content\":\"hello\"}}}}\n", b.display())).unwrap();
        fs::File::options().write(true).open(&file).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120)).unwrap();
        assert!(listed(&paths, &b, "conv-m"));
        // The window: projects b and c, the saved conversation in b, the one owner made as at start.
        let mut r = rig("m4-copy");
        let mut model = r.ui.model.clone();
        model.projects = vec![project(1, "b", &b, false), project(2, "c", &c, false)];
        model.sessions = vec![SessionRow { id: 7, project_id: 1, name: "m".into(), subtitle: String::new(), live: false, status: Status::Idle, time: String::new(), terminal: None, card: None, own: None, claude: Some("conv-m".into()), transcript: Some(file.clone()), foreign_pid: None }];
        model.background.clear();
        r.ui.apply_model(model, &mut r.cx);
        let places = std::sync::Arc::new(places);
        r.ui.set_places(places.clone());
        r.ui.registry = Gate::real(places, false);
        assert_eq!(r.ui.registry.why_delete_off(), None, "copies of every folder: moving is allowed");
        r.ui.state.selected_project = 1;
        r.ui.state.selected_session = None;
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.open_menu(session_key(7), Point { x: 300, y: 200 }));
        run(&mut r, "menu-item 8");
        assert!(open(&r), "the chooser is open: menu {:?}, message {:?}", r.ui.menu, r.ui.toasts.current());
        assert_eq!(shown_ids(&r), [2], "only the other project");
        run(&mut r, "move-search C;move-pick 0");
        let dest = paths.claude.join("projects").join(encode(&c)).join("conv-m.jsonl");
        assert_eq!(toast(&mut r), Some(format!("Moved to {}", dest.display())));
        assert!(dest.is_file() && !file.exists(), "the transcript went to the other project's folder");
        assert!(fs::read_to_string(&dest).unwrap().contains(&format!("\"cwd\":\"{}\"", c.display())), "its lines name the new folder");
        let trash = root.join("data/rustam/trash");
        assert_eq!(fs::read_dir(&trash).map(|d| d.count()).unwrap_or(0), 1, "a copy stays in the hub's trash");
        assert!(!listed(&paths, &b, "conv-m") && listed(&paths, &c, "conv-m"), "the list: gone from b, in c");
        // The refusals of the store, with its texts; nothing moves. (The moved file is new: the store refuses a
        // conversation written less than a minute ago before anything else, so it is made older.)
        fs::File::options().write(true).open(&dest).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120)).unwrap();
        let refuse = |r: &mut Rig, target: &Path, bg: &[String]| r.ui.registry.sink().unwrap().move_session("conv-m", target, bg).expect_err("refused").to_string();
        assert_eq!(refuse(&mut r, &c, &[]), "Choose another project");
        assert_eq!(refuse(&mut r, &b, &["conv-m".to_owned()]), "Close the session first", "a background agent holds it");
        let live = paths.claude.join("sessions");
        fs::create_dir_all(&live).unwrap();
        let record = live.join(format!("{}.json", std::process::id()));
        fs::write(&record, format!("{{\"sessionId\":\"conv-m\",\"pid\":{}}}", std::process::id())).unwrap();
        assert_eq!(refuse(&mut r, &b, &[]), "Close the session first", "it runs");
        fs::remove_file(&record).unwrap();
        assert!(dest.is_file() && listed(&paths, &c, "conv-m") && !listed(&paths, &b, "conv-m"));
        assert_eq!(fs::read_dir(&trash).map(|d| d.count()).unwrap_or(0), 1);
    }
    fn shown_ids(r: &Rig) -> Vec<u64> { [1, 2].into_iter().filter(|id| r.ui.laid.get(row_key(*id)).is_some()).collect() }
}
