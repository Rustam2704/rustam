//! The search of the project column: the field at its top and the results that take the place of the sections.
//!
//! Who owns what:
//! - the texts searched: `Model.index`, made together with the rows by `World::model` from the loaded data (the tags, the
//!   title and first message of a conversation are not in the rows). The rule is the old hub's `Store::search`;
//! - the query and who has the keyboard (the field): `Ui.search`, one copy. The query is the editor's text; there is no
//!   copy of it anywhere else and no timer: the results are made from the model and the query at every rebuild;
//! - the choice among the results (the highlighted row): `Search.cursor`, an index into the results; it goes back to
//!   "none" when the text changes. The selected project and conversation stay the window's (`ViewState`): a choice from
//!   the results is made through the same steps as a click on a row of the lists.
use std::collections::HashMap;
use rustam_edit::Editor;
use rustam_tree::{Align, Color, Edges, Fills, Key, Kind, Node, Offset, logical_px};
use super::overview::{edit_key, edit_spans_with};
use super::columns::Column;
use super::model::{Model, ProjectRow, SessionRow};
use super::view::{SEARCH_SCROLL, plain_row};
use super::widgets::{fill, fixed, project_row, row_item, text};
use super::{Holder, Ui};
use crate::app::{Cx, Pasted};
use crate::i18n::{tr, trf, tr_key};
use crate::wl::input::InputEvent;

const PLACEHOLDER: &str = tr_key("Search projects and sessions");
/// The height of a result row and of a group header (the rows of the lists).
const ROW: f32 = 40.0;
const HEADER: f32 = 28.0;

/// What the search reads of one project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectText { pub id: u64, pub name: String, pub path: String, pub title: String, pub summary: String, pub tags: Vec<String> }
/// What the search reads of one saved conversation (`id` is the id of its row in the session column): the name it is
/// shown by (`SessionMeta::shown_name`), Claude Code's title and the first request — a named one is found by both.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionText { pub id: u64, pub project_id: u64, pub name: String, pub title: String, pub first_prompt: String }
/// All the texts the search looks through, in the order of the lists.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Index { pub projects: Vec<ProjectText>, pub sessions: Vec<SessionText> }
/// The ids found: projects, and conversations as (row id, project id).
#[derive(Debug, Default, PartialEq)]
pub struct Hits { pub projects: Vec<u64>, pub sessions: Vec<(u64, u64)> }

impl Index {
    /// The old hub's rule: the query is trimmed and lowercased; empty finds nothing. A project matches when the query is
    /// in its name, path, title, summary or one of its tags; a conversation when it is in its title or first message.
    /// Every project and conversation the index has, in the order of the lists: what a field with no query stands for in
    /// a list that shows its whole contents (the quick reference; the sidebar's search shows nothing for an empty query).
    pub fn all(&self) -> Hits {
        Hits { projects: self.projects.iter().map(|p| p.id).collect(), sessions: self.sessions.iter().map(|s| (s.id, s.project_id)).collect() }
    }
    pub fn find(&self, query: &str) -> Hits {
        let q = query.trim().to_lowercase();
        if q.is_empty() { return Hits::default(); }
        let has = |s: &str| s.to_lowercase().contains(&q);
        Hits {
            projects: self.projects.iter().filter(|p| [&p.name, &p.path, &p.title, &p.summary].into_iter().any(|s| has(s)) || p.tags.iter().any(|t| has(t))).map(|p| p.id).collect(),
            sessions: self.sessions.iter().filter(|s| has(&s.name) || has(&s.title) || has(&s.first_prompt)).map(|s| (s.id, s.project_id)).collect(),
        }
    }
}

/// One row of the results: the project, or the conversation (with the project it is in).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pick { Project(u64), Session { project: u64, row: u64 } }
impl Pick {
    fn key(self) -> Key {
        match self { Pick::Project(id) => project_hit_key(id), Pick::Session { row, .. } => session_hit_key(row) }
    }
}
pub fn field_key() -> Key { Key::from_text("search-projects") }
pub fn project_hit_key(id: u64) -> Key { Key::from_text("search-project").child_number(id) }
pub fn session_hit_key(id: u64) -> Key { Key::from_text("search-session").child_number(id) }

/// The fold of the delegates' runs found, and one of its rows.
pub fn delegates_group_key() -> Key { Key::from_text("search-delegates") }
pub fn delegate_hit_key(id: u64) -> Key { Key::from_text("search-delegate").child_number(id) }

/// The results for `query`, those the model has rows for: the rows walked by the arrows (the projects, then the
/// conversations) and, apart, the delegates' runs found as (project id, row id). The old hub's rule: a delegate's run is
/// not a row of "Sessions" but sits under the fold "Delegate runs (N)" after them.
pub fn found(model: &Model, query: &str) -> (Vec<Pick>, Vec<(u64, u64)>) {
    let hits = model.index.find(query);
    if hits.projects.is_empty() && hits.sessions.is_empty() { return (Vec::new(), Vec::new()); }
    let projects: std::collections::HashSet<u64> = model.projects.iter().map(|p| p.id).collect();
    let sessions: std::collections::HashSet<(u64, u64)> = model.sessions.iter().map(|s| (s.id, s.project_id)).collect();
    let (delegates, conversations): (Vec<_>, Vec<_>) = hits.sessions.into_iter().filter(|hit| sessions.contains(hit)).partition(|(row, _)| model.delegates.contains(row));
    let found = hits.projects.into_iter().filter(|id| projects.contains(id)).map(Pick::Project);
    let picks = found.chain(conversations.into_iter().map(|(row, project)| Pick::Session { project, row })).collect();
    (picks, delegates.into_iter().map(|(row, project)| (project, row)).collect())
}
/// The rows the arrows walk (see `found`).
pub fn picks(model: &Model, query: &str) -> Vec<Pick> { found(model, query).0 }

fn header(key: &str, label: &str) -> (f32, Node) {
    let mut n = text(Key::from_text(key), label, rustam_style::Role::TextMuted.color(), 11.0, true);
    n.size.h = fixed(HEADER); n.style.padding = Edges { left: 12.0, top: 8.0, right: 8.0, bottom: 0.0 };
    (HEADER, n)
}
/// The rows of the list for the results `picks`: "Projects" and its rows, "Sessions" and its rows, then the fold of the
/// delegates' runs `delegates` (under "Sessions" too) and, when `open`, their rows: the title alone, the project's folder
/// as the tooltip (a flat button in the old hub).
pub fn rows(model: &Model, picks: &[Pick], cursor: Option<usize>, delegates: &[(u64, u64)], open: bool) -> Vec<(f32, Node)> {
    if picks.is_empty() && delegates.is_empty() {
        // The data is still coming: nothing is known to be missing yet. The model arriving rebuilds these rows from the query held.
        let (key, label) = if model.loading { ("search-loading", tr("Loading…")) } else { ("search-none", tr("Nothing found")) };
        let mut n = text(Key::from_text(key), label, rustam_style::Role::TextMuted.color(), 11.0, true);
        n.size.h = fixed(ROW); n.style.padding = Edges { left: 12.0, top: 12.0, right: 8.0, bottom: 0.0 };
        return vec![(ROW, n)];
    }
    let projects: HashMap<u64, &ProjectRow> = model.projects.iter().map(|p| (p.id, p)).collect();
    let sessions: HashMap<u64, &SessionRow> = model.sessions.iter().map(|s| (s.id, s)).collect();
    let mut out = Vec::new();
    let mut shown = (false, false);
    for (i, pick) in picks.iter().enumerate() {
        let selected = cursor == Some(i);
        match *pick {
            Pick::Project(id) => {
                let Some(p) = projects.get(&id) else { continue };
                if !std::mem::replace(&mut shown.0, true) { out.push(header("search-projects-header", &tr("Projects"))); }
                // The badge of the project's own row in the list (same function), so the picture / initials match.
                out.push((ROW, project_row(pick.key(), p, selected)));
            }
            Pick::Session { project, row } => {
                let Some(s) = sessions.get(&row) else { continue };
                if !std::mem::replace(&mut shown.1, true) { out.push(header("search-sessions-header", &tr("Sessions"))); }
                let place = projects.get(&project).map_or("", |p| p.name.as_str());
                let subtitle = if s.time.is_empty() { place.to_string() } else { format!("{place} · {}", s.time) };
                out.push((ROW, row_item(pick.key(), &s.name, &subtitle, "", s.status, selected, false)));
            }
        }
    }
    if delegates.is_empty() { return out; }
    if !shown.1 { out.push(header("search-sessions-header", &tr("Sessions"))); }
    // The old hub's fold here is a `gtk::Expander` (`sidebar.rs:525`): its arrow before the words, drawn as the window's
    // other folds' (the owner 6.12: one chevron everywhere, not a theme's icon or a letter of the font).
    let mut fold = plain_row(delegates_group_key(), &trf("Delegate runs ({0})", &[&delegates.len()]), None);
    fold.children.insert(0, super::widgets::fold_chevron(delegates_group_key().child_text("arrow"), open, 13.0, rustam_style::Role::Text.color()));
    fold.flex.gap = 6.0;
    out.push((ROW, fold));
    if open {
        for &(project, row) in delegates {
            let Some(s) = sessions.get(&row) else { continue };
            let place = projects.get(&project).map(|p| p.dir.display().to_string());
            out.push((ROW, plain_row(delegate_hit_key(row), &s.name, place)));
        }
    }
    out
}
/// Where the row `at` starts in the list (logical pixels), and the top of its group's header when it is the group's first row.
fn row_span(picks: &[Pick], at: usize) -> (f32, f32) {
    let projects = picks.iter().filter(|p| matches!(p, Pick::Project(_))).count();
    let (group_start, index_in_group) = if at < projects { (0.0, at) } else { (if projects > 0 { HEADER + projects as f32 * ROW } else { 0.0 }, at - projects) };
    let top = group_start + HEADER + index_in_group as f32 * ROW;
    (if index_in_group == 0 { group_start } else { top }, top + ROW)
}

/// The field and what it holds. `delegates_open`: the delegates' runs found when their fold was opened. The fold is open
/// while the same runs are found: in the old hub the fold is a widget made anew (folded) whenever the runs found change.
/// `list`: the list of the results has the keyboard (Tab from the field, as from the old hub's GtkSearchEntry to its
/// GtkListBox): the keys walk and open its rows. The field and the list never both have it.
pub struct Search { pub(super) editor: Editor, cursor: Option<usize>, delegates_open: Option<Vec<u64>> }
impl Default for Search {
    fn default() -> Self { Self { editor: Editor::new(), cursor: None, delegates_open: None } }
}
fn delegate_rows(delegates: &[(u64, u64)]) -> Vec<u64> { delegates.iter().map(|&(_, row)| row).collect() }
impl Search {
    /// The query as the rule reads it.
    pub fn query(&self) -> String { self.editor.text().trim().to_string() }
    /// With a query the results replace the sections.
    pub fn active(&self) -> bool { !self.query().is_empty() }
}

/// The field: a box with the label while it is empty and has no keyboard, the text and the caret otherwise.
pub fn field_node(search: &Search, focused: bool) -> Node {
    let mut n = Node::new(field_key(), Kind::Row);
    n.size.w = fill(); n.size.h = fixed(30.0);
    n.flex.align = Align::Center;
    n.style.radius = 5.0;
    n.style.padding = Edges { left: 7.0, top: 0.0, right: 7.0, bottom: 0.0 };
    n.style.fill = Some(Fills { normal: rustam_style::Role::Field.color(), hover: Some(rustam_style::Role::FieldHover.color()), pressed: None, disabled: None, selected: None });
    // With the keyboard, libadwaita's `entry:focus-within` outline (the old hub's style.css has no rule of its own for its
    // GtkSearchEntry): 2 px, the accent at 50 %, inside the edge — the ring of the window's walk (`FOCUS_RING`).
    if focused { n.style.stroke = Some(super::widgets::focus_ring()); }
    n.behave.click = true; n.behave.hover = true; n.behave.cursor = rustam_tree::Cursor::Text;
    // A stop of the window's Tab walk that takes the keyboard when the walk reaches it, as GTK's focus goes into an entry.
    n.behave.tab_stop = true; n.behave.takes_keys = true;
    // The hint stays while the field is empty, with the keyboard or without it (GTK 4's entry hides it only for text or
    // an input method's preview); with the keyboard the caret stands before it.
    let empty = search.editor.text().is_empty() && search.editor.preedit().is_none();
    let (spans, caret) = if empty {
        (Vec::new(), focused.then_some(rustam_tree::Caret { span: 0, at: 0, color: rustam_style::Role::Accent.color(), size: 11.0, scroll: None, selection: None }))
    } else {
        let (spans, caret) = edit_spans_with(&search.editor, 11.0, if focused { rustam_style::Role::Accent.color() } else { Color { r: 0, g: 0, b: 0, a: 0 } });
        (spans, Some(caret))
    };
    let placeholder = tr(PLACEHOLDER);
    n.children.push(super::caret::one_line(field_key(), spans, caret, empty.then_some((placeholder.as_ref(), 11.0))));
    // The old hub's field is a GTK search entry (`sidebar.rs`): its magnifier, and its clear icon while it holds text.
    super::icon_picker::search_icons(&mut n, field_key(), !search.editor.text().is_empty());
    n
}

fn first_line(text: &str) -> &str { text.split(['\r', '\n']).next().unwrap_or("") }

impl Ui {
    /// The results of the query held now.
    fn search_picks(&self) -> Vec<Pick> { picks(&self.model, &self.search.query()) }
    /// For `compose`: the field and, with a query, the rows of the results.
    pub(super) fn search_parts(&self) -> (Node, Option<Vec<(f32, Node)>>) {
        let rows = self.search.active().then(|| {
            let (picks, delegates) = found(&self.model, &self.search.query());
            let open = self.search.delegates_open.as_ref() == Some(&delegate_rows(&delegates));
            rows(&self.model, &picks, self.search.cursor, &delegates, open)
        });
        (field_node(&self.search, self.keys == Holder::Search), rows)
    }
    /// A click on the fold of the delegates' runs found: it opens or folds. False when none are found.
    fn search_toggle_delegates(&mut self) -> bool {
        let delegates = delegate_rows(&found(&self.model, &self.search.query()).1);
        if delegates.is_empty() { return false; }
        self.search.delegates_open = if self.search.delegates_open.as_ref() == Some(&delegates) { None } else { Some(delegates) };
        true
    }
    /// The script's `search-delegates`: the click on the fold.
    pub(super) fn script_search_delegates(&mut self, cx: &mut Cx) -> (usize, u64) {
        if self.search_toggle_delegates() { self.rebuild(cx) } else { (0, 0) }
    }
    /// The field has the keyboard; it is shown (the panel back, the rail widened) and the terminal and the page's fields
    /// give the keyboard up. Whatever was typed stays, selected, so that typing replaces it.
    pub(super) fn search_open(&mut self, cx: &mut Cx) {
        self.end_edit(true, cx);
        if self.state.projects_hidden { self.state.projects_hidden = false; self.persist_columns(); }
        // A rail the right panel folded (`ViewState::room`) is taken back from it (`ask_yield`).
        // A rail the window's room folded opens as its «›» opens it (`Ui::rail_asked_open`).
        if self.state.shown_columns().0.folded && !self.state.project_folded { self.rail_asked_open(super::Side::Projects); }
        if self.state.project_folded { let column = Column { folded: false, ..self.state.projects_column() }; self.state.set_projects_column(column); self.persist_columns(); }
        self.give_keys(Holder::Search);
        self.search.editor.select_all();
    }
    /// The field, or the list of its results, gives the keyboard up. True when one had it.
    /// The input method goes where the event ends (`Ui::sync_keys`).
    pub(super) fn search_blur(&mut self) -> bool {
        if !self.search_keys() { return false; }
        self.rest_keys();
        true
    }
    /// The field or the list of its results has the keyboard.
    pub(super) fn search_keys(&self) -> bool { matches!(self.keys, Holder::Search | Holder::Results) }
    /// The node the window's walk goes on from when it takes the keyboard from the search (`Ui::walk_keys`): the field, or,
    /// from the list of its results, the list's last row, so that Tab leaves the list as GTK's focus leaves a GtkListBox.
    pub(super) fn search_walk_from(&self) -> Key {
        if self.keys == Holder::Results && let Some(last) = self.search_picks().last() { last.key() } else { field_key() }
    }
    /// Before each layout: a field that does not stand (F9 took the project panel away, the project column is a rail)
    /// holds no keyboard, nor do its results: they give it to the window's nodes, as a hidden GTK widget loses the focus
    /// and as the questions panel's place does (`ask_prepare`).
    pub(super) fn search_prepare(&mut self) {
        let stands = !self.state.projects_hidden && !self.state.shown_columns().0.folded;
        if !stands && self.search_keys() { self.rest_keys(); }
    }
    /// Tab in the field: the keyboard goes to the list of the results, as GTK's focus goes from the old hub's search entry
    /// to the list box whose rows the results are; its highlighted row (the first when none is) is shown. False when there
    /// are no results to go to (the keyboard then leaves the field for the window's walk).
    fn search_to_list(&mut self) -> bool {
        if !self.search.active() || self.search_picks().is_empty() { return false; }
        self.give_keys(Holder::Results);
        self.search.cursor.get_or_insert(0);
        self.search_step(0);
        true
    }
    /// Back from the list to the field (Esc, Shift+Tab): the field has the keyboard with its text and caret as they were.
    fn search_list_back(&mut self) {
        self.give_keys(Holder::Search);
    }
    /// Esc with no one else taking it: a query that is there goes. True when it did.
    pub(super) fn search_clear(&mut self) -> bool {
        if self.search.editor.text().is_empty() { return false; }
        self.search_set("");
        true
    }
    fn search_set(&mut self, text: &str) {
        self.search.editor.set_text(text);
        self.search_changed();
    }
    /// The text changed: no row is chosen, the results start from their top.
    fn search_changed(&mut self) {
        self.search.cursor = None;
        self.state.tree.scroll.remove(&SEARCH_SCROLL);
    }
    /// A click on the field, or on a result. `None` when the key is neither.
    pub(super) fn search_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        // The field's clear icon: the query goes, the field takes the keyboard (a GTK search entry's icon).
        if key == super::icon_picker::clear_key(field_key()) {
            self.end_edit(true, cx);
            self.give_keys(Holder::Search);
            self.search_set("");
            return Some(true);
        }
        if key == field_key() {
            let was = self.keys == Holder::Search;
            self.end_edit(true, cx);
            self.give_keys(Holder::Search);
            return Some(!was);
        }
        if key == delegates_group_key() { return Some(self.search_toggle_delegates()); }
        let (picks, delegates) = found(&self.model, &self.search.query());
        // A delegate's run is chosen as a found conversation is; it is no row of the arrows' walk, the highlight stays.
        if let Some(&(project, row)) = delegates.iter().find(|(_, row)| delegate_hit_key(*row) == key) { return Some(self.search_choose(project, Some(row), cx)); }
        let at = picks.iter().position(|p| p.key() == key)?;
        Some(self.search_pick(at, picks[at], cx))
    }
    /// The choice of a result: the same steps as a click on a row of the lists. The project is chosen; a conversation
    /// is chosen in it, and a conversation with a terminal takes the keyboard.
    fn search_pick(&mut self, at: usize, pick: Pick, cx: &mut Cx) -> bool {
        let (project, row) = match pick { Pick::Project(id) => (id, None), Pick::Session { project, row } => (project, Some(row)) };
        self.search_choose(project, row, cx) | self.search.cursor.replace(at).is_none_or(|old| old != at)
    }
    /// The project, and a conversation in it, chosen from the results. True when the selection moved.
    fn search_choose(&mut self, project: u64, row: Option<u64>, cx: &mut Cx) -> bool {
        self.owner_chose();
        // A project picked alone is opened (`open_project`: its remembered tab, the top running one or its overview); one
        // picked with a conversation moves to its page alone, and the conversation is chosen right after.
        if row.is_none() {
            let opened = self.open_project(project, cx);
            if opened.is_some() { self.persist_project(); self.persist_tab(); }
            self.sync_pane(opened == Some(true));
            return opened.is_some();
        }
        let mut changed = self.select_project(project, cx);
        if changed { self.persist_project(); }
        let moved = row.is_some_and(|row| self.select_session(row, cx));
        if moved { self.persist_tab(); changed = true; }
        self.sync_pane(moved);
        if moved { self.give_keys(Holder::Terminal); }
        changed
    }
    /// Enter, and the script's `search-pick`: the result `at` is chosen and the field gives the keyboard up.
    fn search_enter(&mut self, at: usize, cx: &mut Cx) -> bool {
        let Some(&pick) = self.search_picks().get(at) else { return false };
        self.search_blur();
        self.search_pick(at, pick, cx);
        true
    }
    /// How many results a page of the list holds: the list's height over the height of the highlighted (or first) row.
    fn search_page(&self) -> i32 {
        let picks = self.search_picks();
        let Some(view) = self.laid.get(SEARCH_SCROLL).map(|item| item.rect.h) else { return 1 };
        if picks.is_empty() { return 1; }
        let (top, bottom) = row_span(&picks, self.search.cursor.unwrap_or(0).min(picks.len() - 1));
        let row = logical_px(bottom - top, self.state.scale120).max(1);
        (view / row).max(1) as i32
    }
    /// The highlighted row `delta` rows on (1 or -1, or a page); the walk stops at the ends; the list scrolls to show it.
    fn search_step(&mut self, delta: i32) {
        let picks = self.search_picks();
        if picks.is_empty() { return; }
        let last = picks.len() as i32 - 1;
        // with none highlighted the walk starts just before the first row (down) or just after the last (up)
        let next = match self.search.cursor { None => if delta > 0 { delta - 1 } else { last + delta + 1 }, Some(i) => i as i32 + delta }.clamp(0, last) as usize;
        self.search.cursor = Some(next);
        let Some(view) = self.laid.get(SEARCH_SCROLL).map(|item| item.rect.h) else { return };
        let scale = self.state.scale120;
        let (top, bottom) = row_span(&picks, next);
        let (top, bottom) = (logical_px(top, scale), logical_px(bottom, scale));
        let offset = self.state.tree.scroll.get(&SEARCH_SCROLL).copied().unwrap_or_default().y;
        let wanted = if top < offset { top } else if bottom > offset + view { bottom - view } else { offset };
        if wanted != offset { self.state.tree.scroll.insert(SEARCH_SCROLL, Offset { x: 0, y: wanted }); }
    }
    /// After every layout: the input method stands at the field's caret while it has the keyboard (`caret::ime_area`).
    /// The field keeps the scroll its text is drawn with (`caret::scroll`).
    pub(super) fn search_ime(&mut self, cx: &mut Cx) {
        if self.keys != Holder::Search { return; }
        if let Some(px) = super::caret::scroll(&self.root, &self.laid, field_key().child_text("text"), self.state.scale120, cx) { self.search.editor.set_scroll(px); }
        let Some(area) = super::caret::ime_area(&self.root, &self.laid, field_key().child_text("text"), self.state.scale120, cx) else { return };
        cx.ime(Some(area));
    }
    /// Everything the keyboard, the input method and the pointer bring while the field has the keyboard. True when the
    /// event was taken. A press outside the field gives the keyboard up and goes on to what it hit.
    pub(super) fn search_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        if self.keys == Holder::Results { return self.search_list_event(ev, cx); }
        if self.keys != Holder::Search { return false; }
        let before = self.search.editor.text();
        match ev {
            InputEvent::PointerButton { x, y, button: 0x110, pressed: true } => {
                if !rustam_tree::hit(&self.laid, self.point(*x, *y)).contains(&field_key()) { self.search_blur(); self.rebuild(cx); }
                return false;
            }
            InputEvent::Key { keysym, unshifted, mods, text, pressed: true, .. } => match *keysym {
                // Esc: the text goes; with none, the field gives the keyboard up.
                0xff1b => { if before.is_empty() { self.search_blur(); } else { self.search_set(""); } }
                0xff0d | 0xff8d => { let at = self.search.cursor.unwrap_or(0); self.search_enter(at, cx); }
                0xff52 => self.search_step(-1),
                0xff54 => self.search_step(1),
                // Page Up / Page Down walk the results a page at a time, as GtkListBox does with its rows.
                0xff55 => self.search_step(-self.search_page()),
                0xff56 => self.search_step(self.search_page()),
                // Tab takes the keyboard to the list of the results, as from the old hub's GtkSearchEntry to its list box;
                // with no results, and on Shift+Tab, it leaves the field and the window walks its focus on from there.
                0xff09 if !mods.shift && self.search_to_list() => {}
                // The window's walk takes the keyboard from the field and goes on from it (`Ui::walk_keys`).
                0xff09 | 0xfe20 => return false,
                _ => if !edit_key(&mut self.search.editor, *keysym, *unshifted, *mods, text.as_deref(), false, cx) { return false; },
            },
            InputEvent::Pasted { content: Pasted::Text(t), .. } => self.search.editor.insert(first_line(t)),
            InputEvent::Pasted { .. } => return true,
            InputEvent::Preedit { text, cursor } => { if text.is_empty() { self.search.editor.clear_preedit(); } else { self.search.editor.set_preedit(text, cursor.map(|c| c.0)); } }
            InputEvent::Commit(t) => self.search.editor.commit_preedit(first_line(t)),
            _ => return false,
        }
        if self.search.editor.text() != before { self.search_changed(); }
        self.rebuild(cx);
        true
    }
    /// The keys of the list of the results while it has the keyboard, a GtkListBox's: the arrows walk its rows, Page Up /
    /// Page Down a page, Home / End to the first / last; Enter and Space open the highlighted one. Esc and Shift+Tab go
    /// back to the field, Tab on to the window's walk. A press anywhere takes the keyboard from the list (a press on a
    /// result chooses it as ever). Other keys are not the list's.
    fn search_list_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        match ev {
            InputEvent::PointerButton { pressed: true, .. } => { self.rest_keys(); self.rebuild(cx); return false; }
            InputEvent::Key { keysym, mods, pressed: true, .. } => {
                let all = self.search_picks().len() as i32;
                match *keysym {
                    0xff52 => self.search_step(-1),
                    0xff54 => self.search_step(1),
                    0xff55 => self.search_step(-self.search_page()),
                    0xff56 => self.search_step(self.search_page()),
                    0xff50 => self.search_step(-all),
                    0xff57 => self.search_step(all),
                    0xff0d | 0xff8d | 0x20 => { let at = self.search.cursor.unwrap_or(0); self.search_enter(at, cx); }
                    0xff1b | 0xfe20 => self.search_list_back(),
                    0xff09 if mods.shift => self.search_list_back(),
                    0xff09 => return false,
                    _ => return false,
                }
            }
            _ => return false,
        }
        self.rebuild(cx);
        true
    }
    /// The script's `search TEXT`: the field takes the keyboard and its text becomes `text` (empty clears it).
    pub(super) fn script_search(&mut self, text: &str, cx: &mut Cx) -> (usize, u64) {
        self.search_open(cx);
        self.search_set(text);
        self.rebuild(cx)
    }
    /// The script's `search-pick N`: Enter on the N-th row of the results (from 0).
    pub(super) fn script_search_pick(&mut self, n: usize, cx: &mut Cx) -> (usize, u64) {
        if self.search_enter(n, cx) { self.rebuild(cx) } else { (0, 0) }
    }
    /// Ctrl+Shift+F.
    pub(super) fn search_chord(&mut self, cx: &mut Cx) -> (usize, u64) {
        self.search_open(cx);
        self.rebuild(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use rustam_tree::Leaf;
    use crate::app::{Board, Content, Size};
    use crate::ui::model::Model;
    use crate::ui::view::project_key;
    use crate::ui::{ScriptAction, UiStats, parse_script};

    /// As the old hub's GtkSearchEntry under `.sidebar { color: #d8d8d8 }`: the typed text is the window's text colour, with
    /// the keyboard and without it; grey is only the hint of the empty field.
    #[test]
    fn the_typed_text_is_the_text_colour_and_only_the_empty_fields_hint_is_grey() {
        fn find(n: Node, key: Key) -> Option<Node> { if n.key == key { Some(n) } else { n.children.into_iter().find_map(|c| find(c, key)) } }
        let leaf = |s: &Search, focused: bool, key: Key| find(field_node(s, focused), key).expect("the field's leaf");
        let colours = |s: &Search, focused: bool, key: Key| match leaf(s, focused, key).kind {
            Kind::Leaf(Leaf::Text(t)) => t.spans.iter().filter(|s| !s.text.is_empty()).map(|s| s.color).collect::<Vec<_>>(),
            _ => panic!("the field's text leaf"),
        };
        let keys = |s: &Search| field_node(s, false).children.iter().map(|c| c.key).collect::<Vec<_>>();
        let (icon, text, clear) = (field_key().child_text("icon"), field_key().child_text("text"), super::super::icon_picker::clear_key(field_key()));
        let (stack, hint) = (field_key().child_text("stack"), field_key().child_text("hint"));
        let mut s = Search::default();
        assert_eq!(colours(&s, false, hint), [rustam_style::Role::TextMuted.color()], "the hint");
        assert_eq!(keys(&s), [icon, stack], "a search entry's magnifier before the text, no clear icon while empty");
        assert_eq!(colours(&s, true, hint), [rustam_style::Role::TextMuted.color()], "the hint stays under the caret of the empty field with the keyboard");
        assert!(matches!(&leaf(&s, true, text).kind, Kind::Leaf(Leaf::Text(t)) if t.caret.is_some()), "and the caret is drawn");
        assert_eq!(leaf(&s, true, hint).style.padding.left, crate::ui::caret::HINT_ROOM, "the hint past the caret's line, not under it");
        s.editor.set_text("sample words");
        assert_eq!(colours(&s, false, text), [rustam_style::Role::Text.color()], "the text without the keyboard");
        assert_eq!(keys(&s), [icon, text, clear], "the clear icon at the right end while the field holds text");
        assert_eq!(colours(&s, true, text), [rustam_style::Role::Text.color()], "the text with the keyboard");
    }
    use crate::wl::input::Modifiers;

    /// The picture a row starts with: the first leaf down its first children (a project's picture is inside its badge).
    fn first_picture(row: &Node) -> Option<&Kind> {
        let mut first = row.children.first();
        while let Some(c) = first.filter(|c| !matches!(c.kind, Kind::Leaf(_))) { first = c.children.first(); }
        first.map(|c| &c.kind)
    }
    fn project(id: u64, name: &str, path: &str, title: &str, summary: &str, tags: &[&str]) -> ProjectText {
        ProjectText { id, name: name.into(), path: path.into(), title: title.into(), summary: summary.into(), tags: tags.iter().map(|t| t.to_string()).collect() }
    }
    fn session(id: u64, project_id: u64, title: &str, first_prompt: &str) -> SessionText { SessionText { id, project_id, name: String::new(), title: title.into(), first_prompt: first_prompt.into() } }
    fn index() -> Index {
        Index {
            projects: vec![
                project(1, "alpha", "/work/alpha", "", "Builds the window", &["rust", "Panel"]),
                project(2, "beta", "/srv/Gamma-tools", "Delta Board", "", &[]),
            ],
            sessions: vec![session(10, 1, "Fix the Tray", "please look at the zebra bug"), session(11, 2, "", "Second message here")],
        }
    }
    #[test]
    fn the_rule_of_the_old_hub_name_path_title_summary_tag_and_the_conversation_title_or_first_message() {
        let index = index();
        let projects = |q: &str| index.find(q).projects;
        assert_eq!(projects("alph"), [1], "name");
        assert_eq!(projects("srv/gamma"), [2], "path");
        assert_eq!(projects("delta board"), [2], "title");
        assert_eq!(projects("the window"), [1], "summary");
        assert_eq!(projects("panel"), [1], "tag");
        assert_eq!(projects("PANEL"), [1], "case does not count");
        assert_eq!(projects("  RUST  "), [1], "the query is trimmed");
        assert_eq!(projects("a"), [1, 2], "the order of the lists");
        assert!(projects("nothing like it").is_empty());
        let sessions = |q: &str| index.find(q).sessions;
        assert_eq!(sessions("tray"), [(10, 1)], "title");
        assert_eq!(sessions("ZEBRA"), [(10, 1)], "first message, case does not count");
        assert_eq!(sessions("second message"), [(11, 2)]);
        assert!(sessions("alpha").is_empty(), "a project's name is not a conversation's text");
        assert_eq!(index.find(""), Hits::default());
        assert_eq!(index.find("   "), Hits::default(), "an empty query finds nothing");
    }

    struct Rig { ui: Ui, cx: Cx }
    fn rig(model: Model) -> Rig {
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        Rig { ui, cx }
    }
    fn key(r: &mut Rig, keysym: u32, text: Option<&str>, mods: Modifiers) {
        let unshifted = if (0x41..=0x5a).contains(&keysym) { keysym + 0x20 } else { keysym };
        r.ui.event(InputEvent::Key { raw: 7, keysym, unshifted, base: unshifted, keypad: false, text: text.map(str::to_string), mods, pressed: true, repeat: false }, &mut r.cx);
        r.ui.event(InputEvent::Key { raw: 7, keysym, unshifted, base: unshifted, keypad: false, text: None, mods, pressed: false, repeat: false }, &mut r.cx);
    }
    fn typed(r: &mut Rig, s: &str) { for c in s.chars() { key(r, c as u32, Some(&c.to_string()), Modifiers::default()); } }
    fn plain(r: &mut Rig, keysym: u32) { key(r, keysym, None, Modifiers::default()); }
    fn open(r: &mut Rig) { key(r, 0x46, None, Modifiers { ctrl: true, shift: true, ..Modifiers::default() }); }
    fn has(r: &Rig, k: Key) -> bool { r.ui.laid.get(k).is_some() }
    fn section(i: u64) -> Key { Key::from_text("section").child_number(i) }
    fn click(r: &mut Rig, k: Key) {
        let b = r.ui.laid.get(k).unwrap_or_else(|| panic!("{k:?} is not laid out")).rect;
        let (x, y) = (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2));
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut r.cx);
    }

    #[test]
    fn ctrl_shift_f_takes_the_keyboard_from_the_terminal_and_the_typing_goes_to_the_field() {
        let mut r = rig(Model::sample());
        r.ui.give_keys(crate::ui::Holder::Terminal);
        open(&mut r);
        assert!((r.ui.keys == crate::ui::Holder::Search) && !r.ui.term_keys(), "the field has the keyboard, the terminal has not");
        typed(&mut r, "ab");
        assert_eq!(r.ui.search.editor.text(), "ab");
        assert!(r.ui.swallowed.is_empty(), "the combination's release was taken");
        let field = r.ui.laid.get(field_key()).unwrap().rect;
        assert!(field.w > 0 && (r.ui.keys == crate::ui::Holder::Search));
    }
    /// hour-crit-05 C1: the field hidden by F9 or by the fold of its column kept the keyboard, and the typing went to a
    /// field not on screen. A field that does not stand gives the keyboard to the window's nodes.
    #[test]
    fn a_field_that_does_not_stand_holds_no_keyboard() {
        let mut r = rig(Model::sample());
        open(&mut r);
        typed(&mut r, "ab");
        plain(&mut r, 0xffc6);
        assert!(r.ui.state.projects_hidden && r.ui.laid.get(field_key()).is_none(), "F9 took the panel away");
        assert_eq!(crate::ui::keyboard::tests::one_holder(&r.ui), crate::ui::Keyboard::Has(crate::ui::Holder::Window), "the hidden field gave the keyboard up");
        typed(&mut r, "c");
        assert_eq!(r.ui.search.editor.text(), "ab", "no key went to the hidden field");
        // Back with F9 the field holds what it held; the keyboard comes with the owner's own step (Ctrl+Shift+F).
        plain(&mut r, 0xffc6);
        open(&mut r);
        assert_eq!(r.ui.keys, crate::ui::Holder::Search);
        r.ui.fold(crate::ui::Side::Projects);
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(field_key()).is_none(), "the column is a rail");
        assert_eq!(r.ui.keys, crate::ui::Holder::Window, "the folded field gave the keyboard up");
    }
    #[test]
    fn typing_replaces_the_sections_with_results_and_esc_brings_back_the_sections_and_the_choice() {
        let mut r = rig(Model::sample());
        assert!(has(&r, section(0)) && has(&r, project_key(1)));
        open(&mut r);
        typed(&mut r, "project 7");
        assert!(has(&r, project_hit_key(6)), "Project 7 is a result");
        assert!(!has(&r, section(0)) && !has(&r, project_key(1)) && !has(&r, project_key(0)), "the sections are gone");
        assert!(has(&r, Key::from_text("search-projects-header")) && !has(&r, Key::from_text("search-sessions-header")));
        assert_eq!(r.ui.state.selected_project, 0, "typing chooses nothing");
        plain(&mut r, 0xff1b);
        assert_eq!(r.ui.search.editor.text(), "");
        assert!(has(&r, section(0)) && has(&r, project_key(1)) && !has(&r, project_hit_key(6)));
        assert_eq!(r.ui.state.selected_project, 0, "the choice is where it was");
        assert!((r.ui.keys == crate::ui::Holder::Search), "the first Esc clears the text");
        plain(&mut r, 0xff1b);
        assert!(!(r.ui.keys == crate::ui::Holder::Search) && !r.cx.take_quit(), "the second gives the keyboard up and does not quit");
    }
    #[test]
    fn sessions_are_results_too_and_a_query_with_no_hit_says_so() {
        let mut r = rig(Model::sample());
        open(&mut r);
        typed(&mut r, "task 13");
        assert!(has(&r, Key::from_text("search-sessions-header")) && has(&r, session_hit_key(12)) && !has(&r, Key::from_text("search-projects-header")));
        typed(&mut r, "zzz");
        assert!(has(&r, Key::from_text("search-none")) && !has(&r, session_hit_key(12)));
    }
    #[test]
    fn a_query_typed_while_loading_says_loading_and_the_results_come_with_the_model() {
        let mut r = rig(Model::loading());
        open(&mut r);
        typed(&mut r, "task 13");
        assert!(has(&r, Key::from_text("search-loading")) && !has(&r, Key::from_text("search-none")), "nothing is known to be missing yet");
        assert!(r.ui.apply_model(Model::sample(), &mut r.cx));
        assert!(has(&r, session_hit_key(12)) && !has(&r, Key::from_text("search-loading")), "the query held is searched in the new model");
    }
    #[test]
    fn a_found_project_wears_the_badge_of_its_row_in_the_list() {
        let model = Model::sample();
        let p = &model.projects[0];
        assert!(p.icon.is_some());
        let list = rows(&model, &[Pick::Project(p.id)], None, &[], false);
        let Some(Kind::Leaf(Leaf::Image(spec))) = first_picture(&list[1].1) else { panic!("no icon") };
        assert_eq!(spec.source, super::super::icons::dimmed_source(&p.name, p.icon.as_deref()));
    }
    #[test]
    fn enter_on_a_found_conversation_chooses_its_project_and_row() {
        let mut r = rig(Model::sample());
        r.ui.run_script(ScriptAction::SelectProject(5), &mut r.cx);
        assert_eq!(r.ui.state.selected_project, 5);
        open(&mut r);
        typed(&mut r, "sample task 13");
        plain(&mut r, 0xff54);
        assert_eq!(r.ui.search.cursor, Some(0));
        plain(&mut r, 0xff0d);
        assert_eq!((r.ui.state.selected_project, r.ui.state.selected_session), (0, Some(12)), "the project of the conversation and the row");
        assert!(!(r.ui.keys == crate::ui::Holder::Search), "the keyboard is given up");
        assert!(has(&r, session_hit_key(12)), "the results stay until the text goes");
        // Esc with the keyboard elsewhere clears the query instead of quitting.
        plain(&mut r, 0xff1b);
        assert!(!r.cx.take_quit() && r.ui.search.editor.text().is_empty() && has(&r, section(0)));
        assert_eq!(r.ui.state.selected_session, Some(12));
    }
    #[test]
    fn a_click_on_a_project_result_chooses_it_and_arrows_walk_the_results() {
        let mut r = rig(Model::sample());
        open(&mut r);
        typed(&mut r, "project 3");
        let ids: Vec<u64> = picks(&r.ui.model, "project 3").into_iter().filter_map(|p| if let Pick::Project(id) = p { Some(id) } else { None }).collect();
        assert!(!ids.is_empty());
        plain(&mut r, 0xff52);
        assert_eq!(r.ui.search.cursor, Some(picks(&r.ui.model, "project 3").len() - 1), "Up from nothing is the last row");
        plain(&mut r, 0xff54);
        plain(&mut r, 0xff54);
        assert_eq!(r.ui.search.cursor, Some(picks(&r.ui.model, "project 3").len() - 1), "the end stops the walk");
        click(&mut r, project_hit_key(ids[0]));
        assert_eq!(r.ui.state.selected_project, ids[0]);
        assert!(!(r.ui.keys == crate::ui::Holder::Search), "the press outside the field gave the keyboard up");
    }
    #[test]
    fn a_project_found_wears_the_badge_of_its_row_in_the_project_list() {
        let model = Model::sample();
        let p = model.projects.iter().find(|p| p.icon.is_some()).expect("the sample has a project with a picture");
        let rows = rows(&model, &[Pick::Project(p.id)], None, &[], false);
        let Some(Kind::Leaf(Leaf::Image(spec))) = first_picture(&rows[1].1) else { panic!("the row starts with the badge") };
        assert_eq!(spec.source, crate::ui::icons::dimmed_source(&p.name, p.icon.as_deref()));
    }
    #[test]
    fn the_script_types_into_the_field_picks_a_row_and_an_empty_text_clears() {
        let actions = parse_script("search sample task 13;search-pick 0;search").unwrap();
        assert!(matches!(&actions[0], ScriptAction::Search(t) if t == "sample task 13"));
        assert!(matches!(actions[1], ScriptAction::SearchPick(0)) && matches!(&actions[2], ScriptAction::Search(t) if t.is_empty()));
        let mut r = rig(Model::sample());
        r.ui.run_script(ScriptAction::SelectProject(5), &mut r.cx);
        r.ui.run_script(actions[0].clone(), &mut r.cx);
        assert!((r.ui.keys == crate::ui::Holder::Search) && has(&r, session_hit_key(12)));
        r.ui.run_script(actions[1].clone(), &mut r.cx);
        assert_eq!((r.ui.state.selected_project, r.ui.state.selected_session), (0, Some(12)));
        r.ui.run_script(actions[2].clone(), &mut r.cx);
        assert!(r.ui.search.editor.text().is_empty() && has(&r, section(0)));
        assert_eq!(r.ui.run_script(ScriptAction::SearchPick(9), &mut r.cx), (0, 0), "no such row: nothing happens");
    }
    #[test]
    fn delegates_found_sit_under_their_fold_after_the_sessions_and_a_run_chosen_opens_it() {
        use crate::ui::view::delegate_tests::{label, with_delegates};
        let model = with_delegates();
        let (walk, delegates) = found(&model, "delegate");
        assert!(walk.is_empty(), "a run is not a row of the arrows' walk");
        assert_eq!(delegates, vec![(0, 100), (0, 101), (0, 102)]);
        let folded = rows(&model, &walk, None, &delegates, false);
        assert_eq!(folded.iter().map(|(_, n)| n.key).collect::<Vec<_>>(), vec![Key::from_text("search-sessions-header"), delegates_group_key()], "\"Sessions\", then the folded fold");
        assert_eq!(label(&folded, delegates_group_key()).as_deref(), Some("Delegate runs (3)"));
        let fold = &folded[1].1.children[0];
        let Kind::Leaf(Leaf::Image(spec)) = &fold.kind else { panic!("the fold's arrow is a drawn chevron") };
        assert_eq!(crate::ui::icons::Chevron::of(&spec.source), Some(crate::ui::icons::Chevron::Unfold), "folded: the chevron to the end, as GtkExpander's arrow");
        let open = rows(&model, &walk, None, &delegates, true);
        let Kind::Leaf(Leaf::Image(spec)) = &open[1].1.children[0].kind else { panic!("the open fold's arrow is a drawn chevron") };
        assert_eq!(crate::ui::icons::Chevron::of(&spec.source), Some(crate::ui::icons::Chevron::Down), "open: the chevron down");
        let mut r = rig(model);
        r.ui.run_script(ScriptAction::SelectProject(5), &mut r.cx);
        r.ui.run_script(ScriptAction::Search("delegate".into()), &mut r.cx);
        assert!(has(&r, delegates_group_key()) && !has(&r, delegate_hit_key(100)) && !has(&r, Key::from_text("search-none")));
        click(&mut r, delegates_group_key());
        assert!(has(&r, delegate_hit_key(100)) && has(&r, delegate_hit_key(102)), "the click opens the fold");
        click(&mut r, delegate_hit_key(101));
        assert_eq!((r.ui.state.selected_project, r.ui.state.selected_session), (0, Some(101)), "chosen as a found conversation is");
        assert_eq!(r.ui.search.cursor, None, "no row of the walk is highlighted");
        // Other runs found: the fold is made anew, folded. The same ones again: it stays as it was.
        r.ui.run_script(ScriptAction::Search("delegate two".into()), &mut r.cx);
        assert!(has(&r, delegates_group_key()) && !has(&r, delegate_hit_key(101)));
        r.ui.run_script(ScriptAction::SearchDelegates, &mut r.cx);
        assert!(has(&r, delegate_hit_key(101)));
        r.ui.run_script(ScriptAction::Search("Delegate Two ".into()), &mut r.cx);
        assert!(has(&r, delegate_hit_key(101)), "the same run found: still open");
        // A conversation and a run found together: the conversation is a "Sessions" row, the run under the fold.
        let mut both = with_delegates();
        both.index.sessions.iter_mut().find(|s| s.id == 12).unwrap().first_prompt = "about the delegate".into();
        let (walk, delegates) = found(&both, "delegate");
        assert_eq!(walk, vec![Pick::Session { project: 0, row: 12 }]);
        assert_eq!(delegates.len(), 3);
    }
    #[test]
    fn the_chord_shows_the_field_when_the_column_is_folded_and_a_press_elsewhere_gives_the_keyboard_up() {
        let mut r = rig(Model::sample());
        r.ui.state.project_folded = true;
        r.ui.rebuild(&mut r.cx);
        assert!(!has(&r, field_key()), "the rail has no field");
        open(&mut r);
        assert!(!r.ui.state.project_folded && has(&r, field_key()));
        click(&mut r, section(0));
        assert!(!(r.ui.keys == crate::ui::Holder::Search));
        click(&mut r, field_key());
        assert!((r.ui.keys == crate::ui::Holder::Search));
    }
    /// RU-109 (9), keys of the old hub's GtkSearchEntry and its GtkListBox of results: Tab and Shift+Tab take the keyboard
    /// out of the field (it kept every key after them); Page Up / Page Down walk the results a page at a time; Ctrl+C /
    /// Ctrl+Insert copy the field's selection, Ctrl+X / Shift+Delete cut it (they did nothing; Shift+Delete deleted).
    #[test]
    fn tab_leaves_the_field_pages_walk_the_results_and_the_selection_copies_and_cuts() {
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        let shift = Modifiers { shift: true, ..Modifiers::default() };
        let mut r = rig(Model::sample());
        open(&mut r);
        typed(&mut r, "s");
        let n = picks(&r.ui.model, "s").len();
        let page = r.ui.search_page() as usize;
        assert!(page > 1 && n > page + 1, "a list longer than a page: {n} rows, {page} a page");
        plain(&mut r, 0xff56);
        assert_eq!(r.ui.search.cursor, Some(page - 1), "Page Down from nothing: the last row of the first page");
        plain(&mut r, 0xff55);
        assert_eq!(r.ui.search.cursor, Some(0), "Page Up: back a page");
        plain(&mut r, 0xff55);
        assert_eq!(r.ui.search.cursor, Some(0), "the start stops it");
        for _ in 0..n { plain(&mut r, 0xff56); }
        assert_eq!(r.ui.search.cursor, Some(n - 1), "the end stops it");
        // copy and cut
        r.ui.search_set("project 3");
        key(&mut r, 0x61, None, ctrl);
        key(&mut r, 0x63, None, ctrl);
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, "project 3".to_owned())], "Ctrl+C");
        key(&mut r, 0xff63, None, ctrl);
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, "project 3".to_owned())], "Ctrl+Insert");
        assert_eq!(r.ui.search.editor.text(), "project 3");
        key(&mut r, 0x78, None, ctrl);
        assert_eq!((r.cx.take_copies(), r.ui.search.editor.text()), (vec![(Board::Clipboard, "project 3".to_owned())], String::new()), "Ctrl+X");
        typed(&mut r, "abc");
        key(&mut r, 0xff51, None, shift);
        key(&mut r, 0xffff, None, shift);
        assert_eq!((r.cx.take_copies(), r.ui.search.editor.text()), (vec![(Board::Clipboard, "c".to_owned())], "ab".to_owned()), "Shift+Delete");
        // Tab: the field gives the keyboard up, and the next key is not the field's
        plain(&mut r, 0xff09);
        assert!(!(r.ui.keys == crate::ui::Holder::Search), "Tab took the keyboard out of the field");
        typed(&mut r, "x");
        assert_eq!(r.ui.search.editor.text(), "ab");
        open(&mut r);
        key(&mut r, 0xfe20, None, shift);
        assert!(!(r.ui.keys == crate::ui::Holder::Search), "Shift+Tab too");
    }
    /// The results had no keyboard of their own: Home / End in the field moved its caret and there was no way to the first
    /// or last result. As from the old hub's search entry to its GtkListBox, Tab takes the keyboard to the list: the arrows,
    /// pages, Home and End walk it, Enter or Space opens the row, Esc and Shift+Tab go back to the field, typing is not the list's.
    #[test]
    fn tab_gives_the_results_the_keyboard_and_the_list_keys_walk_and_open_them() {
        let shift = Modifiers { shift: true, ..Modifiers::default() };
        let mut r = rig(Model::sample());
        open(&mut r);
        typed(&mut r, "s");
        let all = picks(&r.ui.model, "s");
        let n = all.len();
        assert!(n > 3, "{n} results");
        plain(&mut r, 0xff09);
        assert!((r.ui.keys == crate::ui::Holder::Results) && !(r.ui.keys == crate::ui::Holder::Search) && r.ui.search_keys(), "Tab: the list has the keyboard, the field not");
        assert_eq!(r.ui.search.cursor, Some(0), "its first row is highlighted");
        plain(&mut r, 0xff57);
        assert_eq!(r.ui.search.cursor, Some(n - 1), "End: the last row");
        plain(&mut r, 0xff50);
        assert_eq!(r.ui.search.cursor, Some(0), "Home: the first row");
        plain(&mut r, 0xff54);
        plain(&mut r, 0xff54);
        assert_eq!(r.ui.search.cursor, Some(2), "Down walks");
        plain(&mut r, 0xff52);
        assert_eq!(r.ui.search.cursor, Some(1), "Up walks back");
        typed(&mut r, "x");
        assert_eq!(r.ui.search.editor.text(), "s", "typing is not the list's");
        assert!((r.ui.keys == crate::ui::Holder::Results));
        plain(&mut r, 0xff1b);
        assert!((r.ui.keys == crate::ui::Holder::Search) && !(r.ui.keys == crate::ui::Holder::Results), "Esc: back to the field");
        assert_eq!((r.ui.search.editor.text(), r.ui.search.cursor), ("s".to_owned(), Some(1)), "with its text and the highlight kept");
        plain(&mut r, 0xff09);
        key(&mut r, 0xfe20, None, shift);
        assert!((r.ui.keys == crate::ui::Holder::Search) && !(r.ui.keys == crate::ui::Holder::Results), "Shift+Tab: back to the field");
        plain(&mut r, 0xff09);
        assert_eq!(r.ui.search.cursor, Some(1), "the highlight stays when the list takes the keyboard again");
        let (project, row) = match all[1] { Pick::Project(id) => (id, None), Pick::Session { project, row } => (project, Some(row)) };
        plain(&mut r, 0x20);
        assert!(!r.ui.search_keys(), "Space opened the row: the list gave the keyboard up");
        assert_eq!(r.ui.state.selected_project, project);
        if let Some(row) = row { assert_eq!(r.ui.state.selected_session, Some(row)); }
        // with no results Tab leaves the field as before
        open(&mut r);
        r.ui.search_set("nothing like it at all");
        plain(&mut r, 0xff09);
        assert!(!r.ui.search_keys(), "no results: Tab leaves the field for the window's walk");
    }
    /// A combination that gave the terminal the keyboard (Ctrl+1..9, Ctrl+Tab) left it with the field and its list too:
    /// their keys come first, so the next key went to the search. The keyboard has one holder: the terminal's takes it
    /// from them.
    #[test]
    fn ctrl_shift_f_on_a_rail_the_windows_room_folded_opens_it_as_its_unfold_does() {
        use crate::ui::Side;
        let mut r = rig(Model::sample());
        let state = &mut r.ui.state;
        (state.project_width, state.session_width, state.column_least) = (400.0, 300.0, [300.0, 300.0]);
        state.viewport = crate::ui::SizePx { w: 640, h: 700 };
        assert!(r.ui.state.room().projects.folded && r.ui.state.rail_opens(Side::Projects), "the room folded the projects");
        r.ui.search_open(&mut r.cx);
        assert_eq!(r.ui.state.kept_open, Some(Side::Projects), "kept open as «›» keeps it");
        assert!(!r.ui.state.room().projects.folded, "the project column is shown for the search");
        assert_eq!(r.ui.keys, crate::ui::Holder::Search);
    }
    #[test]
    fn a_combination_that_gives_the_terminal_the_keyboard_takes_it_from_the_field_and_its_list() {
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        let mut r = rig(Model::sample());
        r.ui.run_script(ScriptAction::SelectSession(14), &mut r.cx);
        assert!(r.ui.pane.is_some(), "the sample's session 14 has a terminal");
        let ring = crate::ui::view::session_ring(&r.ui.model, &r.ui.state);
        assert!(ring.windows(2).any(|w| w == [13, 14]), "13 is before 14 in the ring: {ring:?}");
        open(&mut r);
        typed(&mut r, "ab");
        // Ctrl+Shift+Tab: the row before, 13
        key(&mut r, 0xfe20, None, Modifiers { shift: true, ..ctrl });
        assert_eq!(r.ui.state.selected_session, Some(13));
        assert!(r.ui.term_keys() && !r.ui.search_keys(), "the terminal has the keyboard, the field not");
        typed(&mut r, "x");
        assert_eq!(r.ui.search.editor.text(), "ab", "the next key is not the field's");
        // the list of the results gives it up the same way
        open(&mut r);
        typed(&mut r, "s");
        plain(&mut r, 0xff09);
        assert!((r.ui.keys == crate::ui::Holder::Results));
        // Ctrl+Tab: the next row, 14
        key(&mut r, 0xff09, None, ctrl);
        assert_eq!(r.ui.state.selected_session, Some(14));
        assert!(r.ui.term_keys() && !r.ui.search_keys(), "the list gave the keyboard up to the terminal");
        let cursor = r.ui.search.cursor;
        plain(&mut r, 0xff54);
        assert_eq!(r.ui.search.cursor, cursor, "Down is the terminal's, not the list's");
    }
}
