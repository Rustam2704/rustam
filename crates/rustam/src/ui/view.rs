use rustam_tree::{Align, Behave, Edges, Fills, Flex, ImageSpec, Justify, Key, Kind, Leaf, Node, Offset, ScrollAxis, ScrollSpec, SizePx, TermSpec, TreeState};
use super::bar::{self, Bars};
use super::model::{Card, Model, SessionRow, Status};
use super::data::stable_id;
use crate::i18n::{tr, trf};
use super::columns::{Column, DIVIDER, FULL_MIN, MIN_WORK};
use super::widgets::{ROW_H, HEAD_H, TOP_H, Mark, divider, fill, fixed, icon_button, panel, project_row, rail_badge, rail_letters, row_item, section_band, fold_chevron, text, text_button, vscroll, with_badge, with_mark};

pub const PROJECT_SCROLL: Key = Key(101);
pub const SESSION_SCROLL: Key = Key(102);
pub fn project_key(id: u64) -> Key { Key::from_text("project-row").child_number(id) }
/// The second row of a pinned or recent project: its row under "All projects" (`split_sections`). `project_key` is the
/// project's first row, in the first section that lists it.
pub fn project_all_key(id: u64) -> Key { project_key(id).child_text("in-all") }
/// The project a row of the project list stands for, and whether the row is its second one (under "All projects"):
/// every click, menu and lookup of a project row goes through this, so both rows are the same project.
pub fn project_of_key(model: &Model, key: Key) -> Option<(u64, bool)> {
    model.projects.iter().find_map(|p| if project_key(p.id) == key { Some((p.id, false)) } else if project_all_key(p.id) == key { Some((p.id, true)) } else { None })
}
/// The key of the row of project `id` the window marks as chosen: the owner's pick between its two rows
/// (`ViewState::project_in_all`) when it has two, else its one row.
pub fn chosen_project_key(model: &Model, state: &ViewState, id: u64) -> Key {
    let two = model.projects.iter().find(|p| p.id == id).is_some_and(|p| !p.archived && super::folders::shown_sections(model, state)[..2].iter().flatten().any(|&i| model.projects[i].id == id));
    if two && state.project_in_all { project_all_key(id) } else { project_key(id) }
}
pub fn session_key(id: u64) -> Key { Key::from_text("session-row").child_number(id) }
pub const TERM_VIEW: Key = Key(103);
/// The scrolling text of the reader (see `reader.rs`).
pub const READER_SCROLL: Key = Key(104);
/// The scrolling results of the search (the sections keep their own offset under `PROJECT_SCROLL`).
pub const SEARCH_SCROLL: Key = Key(106);
pub fn background_key(id: u64) -> Key { Key::from_text("background-row").child_number(id) }

pub struct ViewState {
    pub selected_project: u64,
    pub selected_session: Option<u64>,
    /// The rows of the session column ticked for an act on all of them (Ctrl+click, Shift+click): see `selection.rs`.
    pub marks: super::selection::Marks,
    pub collapsed: [bool; 4],
    /// The full widths (what a folded column goes back to), the folds and the hidden panel: the working copy while a
    /// divider is dragged; the state file is written from it when the drag ends (see `launch.rs`).
    pub project_width: f32,
    pub session_width: f32,
    pub project_folded: bool,
    pub session_folded: bool,
    pub projects_hidden: bool,
    pub viewport: SizePx,
    pub scale120: u32,
    pub tree: TreeState,
    /// The window's own line under the search field (state file, launches), shown after the data's note.
    pub note: Option<String>,
    /// A session started from this window has not shown up yet: the "+" button is dimmed.
    pub launching: bool,
    /// The lists "Who's alive" of the rustam sessions and their requests (see `bar.rs`).
    pub bars: Bars,
    /// The memory budget of rustam: its last reading, the list of what uses it, the raise on its way (see `memory.rs`).
    pub memory: super::memory::Memories,
    /// The row of a conversation running in another terminal whose reader the owner opened with "Read" (its card shows
    /// otherwise). Cleared by every change of the selection, so the card is what a chosen row shows first.
    pub reading: Option<u64>,
    /// The fold "Delegate runs (N)" of the session column is open. Folded at start and whenever another project is chosen
    /// (the old hub's `delegates_expanded`, a field in memory: not kept in the state file).
    pub delegates_open: bool,
    /// The header "Sessions" of the session column is open: the saved conversations and the fold of the delegates' runs
    /// are listed. Folded at start, kept when another project is chosen (the old hub's `sessions_expanded`, a field in
    /// memory: not kept in the state file).
    pub sessions_open: bool,
    /// The header "Open" of the session column is folded: the open rows and the background jobs under it are not listed,
    /// as a folded "Sessions" hides the saved ones. Open at start, kept when another project is chosen, in memory only.
    pub open_folded: bool,
    /// The chosen project has two rows (pinned or recent, and under "All projects") and the owner clicked the second one:
    /// that row is the one marked. Cleared whenever another project is chosen (`Ui::reselect`), so a project reached
    /// another way — a tab, a new project, a command line — is marked in its first row, as the old hub's
    /// `select_current` (`sidebar.rs:595-613`). In memory only.
    pub project_in_all: bool,
    /// The last screen of a session that ended while its terminal was shown: the node keeps it (see `launch.rs`).
    pub held: Option<Held>,
    /// The questions panel (`ask.rs`): the number of questions each session waits answers to (by its id), the panel's full
    /// width (the owner's, kept in the state file) and whether it stands right of the shown terminal. Made from the
    /// panel's owner before every layout (`Ui::ask_prepare`).
    pub asks: std::collections::BTreeMap<String, usize>,
    pub ask_width: f32,
    pub ask_open: bool,
    /// The sessions whose right panel the owner asked for himself (a click of «Questions» or «Reports», «Show» of a toast):
    /// for them the panel stands in any window, the columns folding for it (`room`). Each is forgotten when its panel
    /// closes, whatever closed it (`Ui::ask_prepare`), or when the owner takes a folded column back (`Ui::ask_yield`).
    pub ask_insisted: std::collections::BTreeSet<String>,
    /// The shown session's open panel is one the owner asked for (`ask_insisted`): made before every layout.
    pub ask_insist: bool,
    /// The least the work area keeps, the right panel open or not: what the bar over the shown terminal needs for its
    /// buttons (`bar::least_row`), measured when the bar's content or the scale changes (`Ui::right_least`); 0 when the
    /// work area shows no live session's bar.
    pub bar_least: f32,
    /// What the same bar needs with its right panels' buttons as icons (`fold::BarFit::Icons`), measured with `bar_least`.
    pub bar_icons: f32,
    /// What the bar needs at each step of its own shrink (`fold::BarLadder`), measured with `bar_least`; it alone decides
    /// `Room::bar`, `bar_least` and `bar_icons` decide the columns' folding.
    pub bar_ladder: super::fold::BarLadder,
    /// The hidden columns (`Room::hidden`) stand over the work area: the owner opened them by the handle. In memory; closed
    /// by the handle, a click beside them, a session chosen, and whenever the columns are not hidden (`Ui::fold_prepare`).
    pub columns_over: bool,
    /// The list of the bar's buttons that «⋯» opens (`fold::BarFit::More`) is open. In memory, as `columns_over`.
    pub bar_more: bool,
    /// The least width of each column (projects, sessions) at which every row still shows its name's first characters and
    /// "…" (`rustam_tree::least_width` of its rows), measured when a narrow window makes the columns give way
    /// (`Ui::column_least`); 0 until then, read as `FULL_MIN`.
    pub column_least: [f32; 2],
    /// The column the owner opened by its «›» from a rail the view folded for room (`Ui::fold`): it stays open at its
    /// least and the other column folds before it (`room`). The view's, in memory only; his own fold of it forgets it.
    pub kept_open: Option<super::Side>,
    /// What `bar_least` and `column_least` were measured from: the one cache of both, so a layout that changes none of it
    /// (a wheel step, a blink) measures nothing.
    pub measured: Measured,
    /// The open draft panel's height in device pixels, 0 while it is closed: the columns end above it (`body_h`). Its owner
    /// is `draft.rs`, which sets it before every layout (`Ui::draft_prepare`).
    pub draft_h: i32,
    /// The folder of projects whose tab the project column shows (`folders.rs`); none: "All". A folder the model does not
    /// have (deleted, in another window) shows as "All" and is let go by `Ui::folder_follows_model`.
    pub folder: Option<u64>,
    /// The strip of folder tabs brings the chosen tab into view at the next layout (`Ui::folder_reveal`): set by whatever
    /// moves the choice or the tabs, not kept, so the owner's own scrolling of the strip stays.
    pub folder_reveal: bool,
    /// The width of the strip as the last layout had it: a strip that is narrower or wider brings the chosen tab into view.
    pub folder_strip_w: i32,
}
/// The nodes and the scale the window's least widths were last measured from (`ViewState::measured`).
#[derive(Default)]
pub struct Measured { pub bar: Option<(Node, u32)>, pub columns: Option<(Vec<Node>, Vec<Node>, u32)> }
/// What the window gives the two columns and the right panel (`ViewState::room`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Room {
    pub projects: Column,
    pub sessions: Column,
    /// The right panel's width; 0 when it does not stand.
    pub ask: f32,
    /// The open right panel lies over the work area, as wide as it, not beside it (`fold.rs`).
    pub over: bool,
    /// The columns are hidden behind the handle (`columns::HANDLE`); `projects` and `sessions` are then what the handle
    /// shows over the work area.
    pub hidden: bool,
    /// What the bar over the work area shows of its buttons.
    pub bar: super::fold::BarFit,
}
impl Room {
    fn new(projects: Column, sessions: Column, ask: f32) -> Self { Self { projects, sessions, ask, over: false, hidden: false, bar: Default::default() } }
}
/// A session whose unit is gone while the window's terminal node still shows its last screen. Set when the session of
/// the node is `Removed`, cleared when the node goes (another row is chosen): from then on the tab is its card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held { pub session: String, pub conversation: Option<String>, pub can_resume: bool }
impl Default for ViewState {
    fn default() -> Self { Self { selected_project: 0, selected_session: None, marks: Default::default(), collapsed: [false, false, false, true], project_width: 234.0, session_width: 173.0, project_folded: false, session_folded: false, projects_hidden: false, viewport: SizePx { w: 1405, h: 942 }, scale120: 120, tree: TreeState::default(), note: None, launching: false, bars: Bars::default(), memory: Default::default(), reading: None, delegates_open: false, sessions_open: false, open_folded: false, project_in_all: false, held: None, asks: Default::default(), ask_width: super::ask::WIDTH, ask_open: false, ask_insisted: Default::default(), ask_insist: false, bar_least: 0.0, bar_icons: 0.0, bar_ladder: Default::default(), columns_over: false, bar_more: false, column_least: [0.0; 2], kept_open: None, measured: Measured::default(), draft_h: 0, folder: None, folder_reveal: false, folder_strip_w: 0 } }
}
impl ViewState {
    /// The height the columns have: the window's less the notice lane over them.
    /// The height the columns have: the window's less the notice lane over them, the draft strip under them and the open
    /// draft panel on the strip.
    pub fn body_h(&self) -> i32 { (self.viewport.h - rustam_tree::logical_px(super::permission::STRIP_H, self.scale120) - rustam_tree::logical_px(super::draft::STRIP_H, self.scale120) - self.draft_h).max(0) }
    pub fn projects_column(&self) -> Column { Column { width: self.project_width, folded: self.project_folded } }
    pub fn sessions_column(&self) -> Column { Column { width: self.session_width, folded: self.session_folded } }
    pub fn set_projects_column(&mut self, c: Column) { self.project_width = c.width; self.project_folded = c.folded; }
    pub fn set_sessions_column(&mut self, c: Column) { self.session_width = c.width; self.session_folded = c.folded; }
    /// The window's logical width.
    pub fn logical_width(&self) -> f32 { self.viewport.w as f32 * 120.0 / self.scale120.max(1) as f32 }
    /// The work area's width in device pixels: what the two columns and their dividers leave of the window, each rounded as the layout rounds it.
    pub fn work_width_px(&self) -> i32 {
        let px = |logical: f32| rustam_tree::logical_px(logical, self.scale120);
        let room = self.room();
        // Hidden columns leave the handle and its divider (`fold.rs`).
        if room.hidden { return (self.viewport.w - px(super::columns::HANDLE) - px(DIVIDER)).max(0); }
        let projects = if self.projects_hidden { 0 } else { px(room.projects.shown()) + px(DIVIDER) };
        let ask = if room.ask > 0.0 && !room.over { px(room.ask) + px(DIVIDER) } else { 0 };
        (self.viewport.w - projects - px(room.sessions.shown()) - px(DIVIDER) - ask).max(0)
    }
    /// The widest `own` may be: what the other visible column (as shown) and the dividers leave, less the work area's share.
    pub fn widest(&self, projects: bool) -> f32 {
        let (shown_projects, shown_sessions) = self.shown_columns();
        let (other, dividers) = if projects { (shown_sessions.shown(), 2.0 * DIVIDER) }
            else if self.projects_hidden { (0.0, DIVIDER) } else { (shown_projects.shown(), 2.0 * DIVIDER) };
        self.logical_width() - other - dividers - self.work_least() - self.ask_part()
    }
    /// The questions panel with its divider, as shown (0 without it).
    fn ask_part(&self) -> f32 { let room = self.room(); if room.ask > 0.0 && !room.over { room.ask + DIVIDER } else { 0.0 } }
    /// The least the work area keeps: `MIN_WORK`, and what the bar over the terminal needs (`bar_least`), with the right
    /// panel open or not, so neither the panel nor the columns push the bar's buttons («Questions», «Reports» with its
    /// "new" dot, «Close») past the window's edge.
    pub(super) fn work_least(&self) -> f32 { self.bar_least.max(MIN_WORK) }
    /// The right panel's width on the screen (0 when it does not stand): `room`.
    pub fn shown_ask(&self) -> f32 { self.room().ask }
    /// The right panel is open and the window has room for it (`room`). Open without room, it does not stand, its
    /// buttons stay in the bar, and it stands again when the window has room: the owner's open or closed is not changed.
    pub fn ask_stands(&self) -> bool { self.room().ask > 0.0 }
    /// The widest the panel may be dragged: what the columns as shown and the dividers leave, less the work area's least.
    pub fn widest_ask(&self) -> f32 {
        let (projects, sessions) = self.shown_columns();
        let (p, dividers) = if self.projects_hidden { (0.0, 2.0 * DIVIDER) } else { (projects.shown(), 3.0 * DIVIDER) };
        self.logical_width() - dividers - self.work_least() - p - sessions.shown()
    }
    /// The two columns (projects, sessions) as the window shows them (`room`).
    pub fn shown_columns(&self) -> (Column, Column) { let room = self.room(); (room.projects, room.sessions) }
    /// The columns and the right panel as the window shows them — the one place this is derived, by one order of giving
    /// way when the window is narrow. The saved widths (`project_width`, `session_width`, `ask_width`: the owner's, from his
    /// drags, in the state file) are not changed and come back whole when the window is wide again. The work area takes
    /// what is left, never less than its least (`work_least`). When that is not enough:
    /// 1. the right panel gives first, down to `ask::MIN_WIDTH`;
    /// 2. then the columns, the sessions column (next to the work area) first, each down to the least at which its rows
    ///    still show a name's first characters and "…" (`column_least`), or to the owner's own narrower width;
    /// 3. a panel the owner asked for himself (`ask_insist`) still stands: the project column folds to its rail, then the
    ///    session column, then the work area goes down to `MIN_WORK`, each step taken only when the last was not enough.
    ///    The folds are the view's, not the owner's: closed, or with room again, the columns are back at his widths;
    /// 4. else the panel lies over the work area (`Room::over`) and the columns give as without it: to their readable least, then
    ///    the project column folds, then the session column, until the work area keeps what its bar needs, so the bar's
    ///    buttons and the "new" dot stay seen with the panel open or closed. A column the owner opened by its «›»
    ///    (`kept_open`) stays at its least while the other column folds first; it folds last when even that is not enough.
    ///
    /// A rail does not give.
    ///
    /// Narrower still, the panel lies over the work area, the bar's buttons become icons, the columns hide behind one
    /// handle and the bar puts its buttons into «⋯» (`fold.rs`, `ViewState::fit_room`).
    pub fn room(&self) -> Room { self.fit_room(self.room_with(self.column_least, self.kept_open), self.column_least) }
    /// The «›» of a rail opens it: a rail of the owner's own, or one a panel he asked for folded (the panel gives way,
    /// `Ui::ask_yield`), or one the window's room folded when, kept open at its least, the other column's fold makes room
    /// for the work area's least (`kept_open`). False: the window is too narrow for it, and its tooltip says so.
    pub fn rail_opens(&self, side: super::Side) -> bool {
        let pick = |room: Room| if side == super::Side::Projects { room.projects } else { room.sessions };
        let owner = if side == super::Side::Projects { self.projects_column() } else { self.sessions_column() };
        owner.folded || self.ask_insist || !pick(self.room_with(self.column_least, Some(side))).folded
    }
    /// The window is narrow enough that the columns give way or the open panel does not stand, whatever the columns'
    /// least widths are (`room` with the narrowest): only then are those measured (`Ui::column_least`).
    pub fn squeezed(&self) -> bool {
        let room = self.room_with([0.0; 2], self.kept_open);
        room.projects != self.projects_column() || room.sessions != self.sessions_column() || self.ask_open && room.ask <= 0.0
    }
    fn room_with(&self, column_least: [f32; 2], kept_open: Option<super::Side>) -> Room {
        let (projects, sessions) = (self.projects_column(), self.sessions_column());
        let dividers = if self.projects_hidden { DIVIDER } else { 2.0 * DIVIDER };
        let readable = column_least.map(|least| least.max(FULL_MIN));
        if self.ask_open {
            let mut folded = (projects, sessions);
            loop {
                let (p, s) = folded;
                let left = self.logical_width() - dividers - DIVIDER - self.work_least() - s.shown() - if self.projects_hidden { 0.0 } else { p.shown() };
                if left >= super::ask::MIN_WIDTH { return Room::new(p, s, self.ask_width.min(left)); }
                let (p, s, short) = self.give(p, s, super::ask::MIN_WIDTH - left, readable);
                if short <= 0.0 { return Room::new(p, s, super::ask::MIN_WIDTH); }
                if !self.ask_insist { break; }
                // The next step for a panel the owner asked for; each starts again from the owner's widths.
                match self.fold_next(folded, None) {
                    Some(next) => folded = next,
                    None => {
                        // Both rails and still short: the panel at its least, the work area below its bar's, down to what
                        // the bar needs with its icons (`bar_icons`); narrower than that, the panel lies over the work area
                        // (`fold.rs`).
                        let most = left + self.work_least() - self.bar_icons.max(MIN_WORK);
                        if most >= super::ask::MIN_WIDTH { return Room::new(folded.0, folded.1, super::ask::MIN_WIDTH); }
                        break;
                    }
                }
            }
        }
        // No panel stands: the columns give to their readable least, then fold in the same order (projects, then sessions)
        // while the work area would be narrower than its bar's buttons need; with both rails it takes what is left.
        let mut folded = (projects, sessions);
        loop {
            let (p, s) = folded;
            let columns = s.shown() + if self.projects_hidden { 0.0 } else { p.shown() };
            let (p, s, short) = self.give(p, s, columns - (self.logical_width() - dividers - self.work_least()), readable);
            // A column the owner opened by its «›» folds last: the other first, then it too only when that was not enough.
            match self.fold_next(folded, kept_open).or_else(|| self.fold_next(folded, None)).filter(|_| short > 0.0) {
                Some(next) => folded = next,
                None => return Room::new(p, s, 0.0),
            }
        }
    }
    /// The view's next fold when the columns at their least are not enough: the project column (when shown) to its rail,
    /// then the session column; `None` when both are rails. The owner's widths are kept: each fold is tried from them.
    /// `keep`: a column not folded here.
    pub(super) fn fold_next(&self, (projects, sessions): (Column, Column), keep: Option<super::Side>) -> Option<(Column, Column)> {
        if !self.projects_hidden && !projects.folded && keep != Some(super::Side::Projects) { Some((Column { folded: true, ..projects }, sessions)) }
        else if !sessions.folded && keep != Some(super::Side::Sessions) { Some((projects, Column { folded: true, ..sessions })) }
        else { None }
    }
    /// The columns narrowed by `excess` in their order of giving way (sessions, then projects), each down to its `least`
    /// (projects, sessions) or its own narrower width, and what is still short.
    pub(super) fn give(&self, mut projects: Column, mut sessions: Column, mut excess: f32, least: [f32; 2]) -> (Column, Column, f32) {
        for (column, visible, least) in [(&mut sessions, true, least[1]), (&mut projects, !self.projects_hidden, least[0])] {
            if excess <= 0.0 || column.folded || !visible { continue; }
            let give = (column.width - least).clamp(0.0, excess);
            column.width -= give;
            excess -= give;
        }
        (projects, sessions, excess)
    }
}
/// The rows of the two full columns (projects, sessions), measured for the least widths the columns give way to
/// (`Ui::column_least`).
pub(super) fn column_rows(model: &Model, state: &ViewState) -> (Vec<Node>, Vec<Node>) {
    let lane = super::reorder::Lane::default();
    let rows = |entries: Vec<(f32, Node)>| entries.into_iter().map(|(_, n)| n).collect();
    (rows(project_entries(model, state, &lane, false)), rows(session_entries(model, state, &lane)))
}
/// A button that does nothing for now: not clickable, its label muted.
pub(super) fn dimmed(mut button: Node) -> Node {
    button.behave.disabled = true; button.behave.click = false; button.behave.hover = false;
    for child in &mut button.children {
        if let Kind::Leaf(Leaf::Text(spec)) = &mut child.kind { for span in &mut spec.spans { span.color = rustam_style::Role::TextMuted.color(); } }
        // A theme icon of the button (`theme_icons::symbol`) is dimmed as its text is.
        if let Kind::Leaf(Leaf::Image(spec)) = &mut child.kind && spec.tint.is_some() { spec.tint = Some(rustam_style::Role::TextMuted.color()); }
    }
    button
}

pub(super) fn section_entries(model: &Model, state: &ViewState, lane: &super::reorder::Lane) -> Vec<(f32, Node)> {
    if model.loading { return vec![(ROW_H, note_row(Key::from_text("loading"), &tr("Loading…")))]; }
    lined(project_entries(model, state, lane, false), rustam_style::Role::ProjectLine.color())
}
/// The rail of the project list: the same rows in the same order and height, as badges (the section bands keep their place).
pub(super) fn project_rail_entries(model: &Model, state: &ViewState) -> Vec<(f32, Node)> {
    if model.loading { return Vec::new(); }
    lined(project_entries(model, state, &super::reorder::Lane::default(), true), rustam_style::Role::RailLine.color())
}
/// Each entry of a column with the old hub's 1 px line along its bottom (`Style::underline`, inside the row's height:
/// nothing moves).
fn lined(mut entries: Vec<(f32, Node)>, color: rustam_tree::Color) -> Vec<(f32, Node)> {
    for (_, n) in &mut entries { n.style.underline = Some(rustam_tree::Stroke { color, width: 1.0 }); }
    entries
}
/// The height of the archived projects' head (the old hub's 28 px row, `sidebar.rs:633`).
pub const ARCHIVED_H: f32 = 28.0;
/// The project list, full or as the rail (`rail`): one walk over the sections, so every band and every row stands at the
/// same height in both (the old hub pairs the rail's rows with the list's, `pair_rail`). A section band is the same node
/// in both (`section_band`); a project row is `row_item` in the list and `rail_badge` in the rail, both `ROW_H` tall.
/// The archived projects close the list and are not in the rail (`sidebar.rs:350`), so nothing above them moves.
fn project_entries(model: &Model, state: &ViewState, lane: &super::reorder::Lane, rail: bool) -> Vec<(f32, Node)> {
    use super::icons::Section;
    let mut out = Vec::new();
    // Of the folder the owner chose, when one is (`folders.rs`); the sections and their order are the same.
    let sections = super::folders::shown_sections(model, state);
    // A chosen folder with no project yet says so and how one comes in, instead of a column that stands empty.
    if !rail && sections.iter().all(Vec::is_empty) && super::folders::active(model, state).is_some() {
        return vec![(ROW_H, note_row(Key::from_text("folder-empty"), &tr("Empty: “Add to folder” on a project")))];
    }
    let chosen = chosen_project_key(model, state, state.selected_project);
    for (section, rows) in sections.iter().enumerate() {
        if rows.is_empty() || (rail && section == 3) { continue; }
        let key = Key::from_text("section").child_number(section as u64);
        let head = match section {
            0 => section_band(key, Section::Pinned, &tr("Pinned")),
            1 => section_band(key, Section::Recent, &tr("Recent")),
            2 => section_band(key, Section::All, &tr("All projects")),
            _ => archived_header(key, rows.len(), !state.collapsed[section]),
        };
        out.push((if section == 3 { ARCHIVED_H } else { HEAD_H }, head));
        if state.collapsed[section] { continue; }
        for &i in rows {
            let p = &model.projects[i];
            // A pinned or recent project stands under "All projects" a second time, under its own key; the chosen
            // project is marked in the one row the owner picked (`chosen_project_key`), in the list and in the rail alike.
            let copy = section == 2 && sections[..2].iter().any(|rows| rows.contains(&i));
            let key = if copy { project_all_key(p.id) } else { project_key(p.id) };
            let selected = state.selected_project == p.id && key == chosen;
            if rail {
                let mut badge = with_badge(rail_badge(key, &p.name, p.status, selected), &p.name, p.icon.as_deref());
                // The old hub's rail row: `#282828` under the pointer, `#14384a` chosen.
                if let Some(fills) = &mut badge.style.fill { fills.hover = Some(rustam_style::Role::ProjectHover.color()); fills.selected = Some(rustam_style::Role::RailSelected.color()); }
                // Its tooltip: the name and the summary, or the folder when there is none (`sidebar.rs:407-411`).
                let second = if p.summary.trim().is_empty() { p.dir.display().to_string() } else { p.summary.clone() };
                badge.behave.tooltip = Some(format!("{}\n{second}", p.name));
                out.push((ROW_H, badge));
                continue;
            }
            let mut row = project_row(key, p, selected);
            // The old hub's tooltip of a project row is its name (`sidebar.rs:669`): the row cuts a long name.
            row.behave.tooltip = Some(p.name.clone());
            row.behave.tooltip_when_cut = Some(key.child_text("title"));
            // Only the pinned rows are dragged (to reorder them); the line shows where a drop would put the row.
            if section == 0 && lane.drags(p.id) { row.behave.drag = true; row = lane.look(p.id, row); }
            let line = lane.line.filter(|slot| section == 0 && slot.row == p.id);
            out.push((ROW_H,match line { Some(slot) => super::reorder::mark(row, slot.after), None => row }));
        }
    }
    out
}
/// The archived projects' head (`sidebar.rs:626-655`): a flat row `ARCHIVED_H` tall with the old hub's icon (16 px, 12 px
/// in, 6 px to the words) and their count with the fold's arrow, in the bold grey of a section title; "Archived" is its tooltip.
fn archived_header(key: Key, count: usize, open: bool) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(ARCHIVED_H);
    n.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
    n.style.padding.left = 12.0;
    n.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::ProjectHover.color()), pressed: Some(rustam_style::Role::RowPressed.color()), disabled: None, selected: None });
    n.behave = Behave { hover: true, click: true, cursor: rustam_tree::Cursor::Arrow, tooltip: Some(tr("Archived").into_owned()), ..Behave::default() };
    n.children.push(super::theme_icons::symbol(key.child_text("icon"), "package-x-generic-symbolic", "", rustam_style::Role::TextMuted.color()));
    let mut label = text(key.child_text("label"), count.to_string(), rustam_style::Role::TextMuted.color(), 13.0, false);
    if let Kind::Leaf(Leaf::Text(spec)) = &mut label.kind { for span in &mut spec.spans { span.weight = 700; } }
    n.children.push(label);
    n.children.push(fold_chevron(key.child_text("chevron"), open, 13.0, rustam_style::Role::TextMuted.color()));
    n
}
/// The rail of the session column: the list's own entries in the same order and heights (the old hub's rail is the
/// folded form of the list, `workspace.rs:479-514`, `collapsible.rs:25`): a session is its letters, a band keeps its
/// picture, the fold of the delegates' runs keeps its place empty. Nothing moves up or down when the column folds.
fn session_rail_entries(model: &Model, state: &ViewState) -> Vec<(f32, Node)> {
    // The overview has an empty place in the rail, as the fold of the runs (the old rail has no button for either).
    let place = |key: Key, h: f32| { let mut n = Node::new(key, Kind::Row); n.size.w = fill(); n.size.h = fixed(h); (h, n) };
    let tall = |mut n: Node| { n.size.h = fixed(SESSION_ROW_H); (SESSION_ROW_H, n) };
    let mut out = vec![place(Key::from_text("overview"), OVERVIEW_ROW_H)];
    let letters = |s: &SessionRow| tall(super::permission::with_row_mark(super::ask::with_row_badge(rail_letters(session_key(s.id), &s.name, s.status, state.selected_session == Some(s.id)), asks_of(state, s)), super::permission::asks(model, s.terminal.as_deref())));
    let (open, saved, delegates) = column_groups(model, state);
    out.push((HEAD_H, open_band()));
    if !state.open_folded {
        out.extend(open.into_iter().map(letters));
        // The background jobs stand under the open rows, as in the list (`session_entries`).
        for b in model.background.iter().filter(|b| b.project_id == state.selected_project) { out.push(tall(rail_letters(background_key(b.id), &b.name, b.status, false))); }
    }
    out.push((HEAD_H, sessions_band()));
    if state.sessions_open { out.extend(saved.into_iter().map(letters)); }
    if state.sessions_open && !delegates.is_empty() {
        out.push(place(delegates_key(), SESSION_ROW_H));
        if state.delegates_open { out.extend(delegates.into_iter().map(letters)); }
    }
    // The rail row chosen is `#14384a` (`.rail-row.rail-selected`, `style.css:89`), as the list's.
    for (_, n) in &mut out { if let Some(fills) = &mut n.style.fill { fills.selected = Some(rustam_style::Role::SessionSelected.color()); } }
    let mut out = lined(out, rustam_style::Role::RailLine.color());
    // The words "No sessions" of the list keep their place empty in the rail (no line under either).
    if no_sessions(model, state) { out.push(place(no_sessions_key(), ROW_H)); }
    out
}
/// The side of the picture of a band of the session column (`sidebar.rs:162`, `SECTION_PX`).
const BAND_PICTURE: f32 = 44.0;
/// A band of the session column as the old hub's (`workspace.rs:486-495`, `:528-535`, `style.css:94-95`): `HEAD_H` tall,
/// the lighter ground of `.section-band` (`#242424` under the pointer when it folds), its picture alone in the middle and
/// its tooltip. The same node in the list and in the rail.
fn session_band(key: Key, picture: &str, tip: &str, folds: bool) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(HEAD_H);
    n.flex.align = Align::Center; n.flex.justify = Justify::Center;
    n.style.fill = Some(Fills { normal: rustam_style::Role::SectionHeader.color(), hover: folds.then(|| rustam_style::Role::SectionHeaderHover.color()), pressed: None, disabled: None, selected: None });
    if folds { n.behave = rustam_tree::Behave { hover: true, click: true, cursor: rustam_tree::Cursor::Arrow, ..rustam_tree::Behave::default() }; }
    n.behave.tooltip = Some(tip.into());
    let mut icon = super::theme_icons::symbol(key.child_text("picture"), picture, "", rustam_style::Role::Text.color());
    icon.size.w = fixed(BAND_PICTURE); icon.size.h = fixed(BAND_PICTURE);
    n.children.push(icon);
    n
}
/// The band of the open sessions: it folds them and the background jobs under them, as "Sessions" folds the saved ones.
fn open_band() -> Node { session_band(open_header_key(), super::theme_icons::SECTION_OPEN, &tr("Open sessions"), true) }
/// The key of the header "Open" of the session column (its fold).
pub fn open_header_key() -> Key { Key::from_text("open-header") }
/// The key of the words "No sessions" under the bands of a project that has no session of any kind.
pub fn no_sessions_key() -> Key { Key::from_text("no-sessions") }
/// The chosen project has no row for the session column at all: no open or saved session, no delegate's run, no
/// background job. The column then says so under its bands, instead of standing empty as if still loading.
fn no_sessions(model: &Model, state: &ViewState) -> bool {
    !model.sessions.iter().any(|s| s.project_id == state.selected_project) && !model.background.iter().any(|b| b.project_id == state.selected_project)
}
/// The band of the saved conversations: it folds them (the old hub's `header:sessions`, `Action::ToggleSessions`).
fn sessions_band() -> Node { session_band(sessions_header_key(), super::theme_icons::SECTION_CLOSED, &tr("Closed sessions"), true) }
/// The sessions of the selected project in the order of the column (open, then saved while "Sessions" is open, then the
/// delegates' runs while their fold is open too): what Ctrl+Tab and Ctrl+1..9 walk and the rail shows. A folded row is
/// in neither.
pub fn session_ring(model: &Model, state: &ViewState) -> Vec<u64> {
    let (open, saved, delegates) = column_groups(model, state);
    let open = if state.open_folded { Vec::new() } else { open };
    let saved = if state.sessions_open { saved } else { Vec::new() };
    let delegates = if state.sessions_open && state.delegates_open { delegates } else { Vec::new() };
    open.into_iter().chain(saved).chain(delegates).map(|s| s.id).collect()
}
/// The key of the header "Sessions" of the session column (its fold).
pub fn sessions_header_key() -> Key { Key::from_text("sessions-header") }
/// The rows of the selected project as the column groups them (the old hub's rule): the open ones (a delegate's run that
/// is open stands with them), the saved conversations, and the saved delegates' runs.
pub(super) fn column_groups<'a>(model: &'a Model, state: &ViewState) -> (Vec<&'a SessionRow>, Vec<&'a SessionRow>, Vec<&'a SessionRow>) {
    let mine = model.sessions.iter().filter(|s| s.project_id == state.selected_project);
    let (open, closed): (Vec<_>, Vec<_>) = mine.partition(|s| is_open(s));
    let (delegates, saved) = closed.into_iter().partition(|s| model.delegates.contains(&s.id));
    (open, saved, delegates)
}
/// A row of the column's "Open" group: a tab (a running session, a dead tab's card, a reader tab).
pub(super) fn is_open(row: &SessionRow) -> bool { row.live }
/// The fold row of the delegates' runs in the session column.
pub fn delegates_key() -> Key { Key::from_text("delegates") }
/// A row of text alone that is clicked: the fold "Delegate runs (N)" and a delegate's run in the search (a flat button
/// with its title in the old hub).
pub(super) fn plain_row(key: Key, label: &str, tooltip: Option<String>) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(ROW_H);
    n.flex.align = Align::Center;
    n.style.padding = Edges { left: 12.0, top: 0.0, right: 8.0, bottom: 0.0 };
    n.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::RowHover.color()), pressed: Some(rustam_style::Role::RowPressed.color()), disabled: None, selected: None });
    n.behave.click = true; n.behave.hover = true; n.behave.cursor = rustam_tree::Cursor::Arrow; n.behave.tooltip = tooltip;
    n.children.push(text(key.child_text("label"), label, rustam_style::Role::Text.color(), 13.0, true));
    n
}
fn note_row(key: Key, label: &str) -> Node {
    let mut n = text(key, label, rustam_style::Role::TextMuted.color(), 11.0, true);
    n.size.h = fixed(ROW_H); n.style.padding = Edges { left: 12.0, top: 12.0, right: 8.0, bottom: 0.0 };
    n
}
/// The number of questions the row's session waits answers to (its mark, `ask::with_row_badge`).
fn asks_of(state: &ViewState, row: &SessionRow) -> usize { row.terminal.as_deref().and_then(|t| state.asks.get(t)).copied().unwrap_or(0) }
/// The height of a row of the session column (the old hub's `row_height`, `workspace.rs:33`: 58, the overview 44); the
/// rail's rows are as high (`session_rail_entries`).
pub(super) const SESSION_ROW_H: f32 = 58.0;
pub(super) const OVERVIEW_ROW_H: f32 = 44.0;
/// A row of `row_item` laid out as the old hub's session row (`workspace.rs:526-545`, `style.css:16`, `:51`): `h` high,
/// no picture, the status mark first (in a place two dots wide, empty without one), the title bold (the overview's
/// 16 px), the time last; 10 px in from the left.
pub(super) fn session_shape(mut n: Node, h: f32) -> (f32, Node) {
    let key = n.key;
    n.size.h = fixed(h);
    n.style.padding.left = 10.0;
    // The old hub's session row on the black column: `#242424` under the pointer, `#14384a` chosen (`style.css:37-38`).
    if let Some(fills) = &mut n.style.fill { fills.hover = Some(rustam_style::Role::SessionHover.color()); fills.selected = Some(rustam_style::Role::SessionSelected.color()); }
    n.children.retain(|c| c.key != key.child_text("icon"));
    let overview = key == Key::from_text("overview");
    if let Some(title) = n.children.iter_mut().find(|c| c.key == key.child_text("labels")).and_then(|l| l.children.iter_mut().find(|c| c.key == key.child_text("title")))
        && let Kind::Leaf(Leaf::Text(spec)) = &mut title.kind {
        for s in &mut spec.spans { s.weight = 700; if overview { s.size = 16.0; } }
    }
    // The column of the mark: the one of `row_item` when it holds a mark (not the time), else an empty one.
    let right = key.child_text("right");
    let marked = n.children.iter().find(|c| c.key == right).is_some_and(|r| r.children.iter().any(|c| c.key != key.child_text("time")));
    let mut place = if marked { let at = n.children.iter().position(|c| c.key == right).unwrap_or(0); n.children.remove(at) } else { Node::new(key.child_text("mark"), Kind::Col) };
    place.size.w = fixed(MARK_W); place.flex.align = Align::Center; place.flex.justify = Justify::Center;
    n.children.insert(0, place);
    (h, n)
}
/// The width of the place of a row's status mark: the old dot label's `min_chars(2)` in the 13 px font.
const MARK_W: f32 = 18.0;
/// The time of the last change last in a row of `session_shape` whose mark took its right column (an open row: the dot
/// stands first), as the old hub's every session row (`workspace.rs:435`, `:526-545`); a row that has its time keeps it.
fn with_time((h, mut n): (f32, Node), time: &str) -> (f32, Node) {
    let key = n.key.child_text("time");
    fn has(n: &Node, key: Key) -> bool { n.key == key || n.children.iter().any(|c| has(c, key)) }
    if !time.is_empty() && !has(&n, key) { n.children.push(text(key, time, rustam_style::Role::TextMuted.color(), 11.0, false)); }
    (h, n)
}
fn session_entries(model: &Model, state: &ViewState, lane: &super::reorder::Lane) -> Vec<(f32, Node)> {
    let mut out = Vec::new();
    // In the mode of selection (rows ticked) the overview takes no click, so a stray tap does not lead away from the set,
    // and it is not drawn chosen: its fill would run on into the bar of the mode above it and read as a live row.
    let mode = !state.marks.is_empty();
    let (h, mut overview) = session_shape(row_item(Key::from_text("overview"), &tr("Overview"), "", "", Status::Gone, state.selected_session.is_none() && !mode, false), OVERVIEW_ROW_H);
    if mode { overview.behave.click = false; overview.behave.hover = false; overview.behave.tab_stop = false; }
    out.push((h, overview));
    let (open, saved, delegates) = column_groups(model, state);
    let row = |s: &SessionRow| {
        // The row keeps the English words of the rows the window makes itself (`launch.rs`); they are said in the window's language here.
        let subtitle = crate::i18n::tr_known(&s.subtitle);
        let mut item = row_item(session_key(s.id), &s.name, &subtitle, &s.time, s.status, state.selected_session == Some(s.id), true);
        // The old hub's tooltip of a session row is its first line (`workspace.rs:498`); a mark's tip takes its place below.
        // A row shown by a name keeps Claude Code's title on the tooltip's second line (`Model::titles`).
        item.behave.tooltip = Some(match model.titles.get(&s.id) { Some(title) => format!("{}\n{title}", s.name), None => s.name.clone() });
        // The name alone is shown only when the row cuts it (lead's decision B2): a whole name needs no tooltip.
        if !model.titles.contains_key(&s.id) { item.behave.tooltip_when_cut = Some(session_key(s.id).child_text("title")); }
        let (h, shaped) = with_time(session_shape(match row_mark(model, state, s) { Some((mark, tip)) => with_mark(item, mark, &tip), None => item }, SESSION_ROW_H), &s.time);
        let shaped = (h, super::memory::with_row_mark(shaped, s.terminal.as_deref().and_then(|id| state.memory.row_mark(id))));
        (shaped.0, super::permission::with_row_mark(super::ask::with_row_badge(shaped.1, asks_of(state, s)), super::permission::asks(model, s.terminal.as_deref())))
    };
    // A row ticked for an act on several (`selection::Marks`) has its own fill, the accent strip and a tick (`multisel::tick`).
    let ticked = |(h, n): (f32, Node), id: u64| (h, if state.marks.contains(id) { super::multisel::tick(n, h, state.selected_session == Some(id)) } else { n });
    // "Open" is there always, with nothing under it too, as "Sessions" below (the old hub's `workspace.rs:402` puts its
    // band before it looks at the tabs).
    out.push((HEAD_H,open_band()));
    // A folded "Open" lists neither the open rows nor the background jobs that follow them.
    let open = if state.open_folded { Vec::new() } else { open };
    let background = model.background.iter().filter(|b| !state.open_folded && b.project_id == state.selected_project);
    // The open rows are dragged to a new place (the order of the tabs); the line shows where a drop would put the row.
    out.extend(open.into_iter().map(|s| {
        let (h, mut item) = row(s);
        if lane.drags(s.id) { item.behave.drag = true; item = lane.look(s.id, item); }
        let (h, item) = ticked((h, item), s.id);
        (h, match lane.line.filter(|slot| slot.row == s.id) { Some(slot) => super::reorder::mark(item, slot.after), None => item })
    }));
    // The project's background jobs follow the open rows under "Open", with no header of their own (the old hub's
    // `workspace.rs:440-445`: a running job is one more open row).
    for b in background {
        let mut item = row_item(background_key(b.id), &b.name, &b.subtitle, &b.time, b.status, false, false);
        item.behave.tooltip = Some(b.name.clone());
        // A background job cannot be ticked: in the mode of selection its row takes no click (a click is "Attach", which
        // would lead away from the set), as the overview's.
        if mode { item.behave.click = false; item.behave.hover = false; item.behave.tab_stop = false; }
        out.push(with_time(session_shape(item, SESSION_ROW_H), &b.time));
    }
    // "Sessions" folds the saved conversations and the delegates' runs with their own fold (the old hub's rule: the fold
    // of the runs is there only while "Sessions" is open); both are folded until clicked. The header is there always, with
    // nothing under it too (the old hub's `workspace.rs:448`).
    out.push((HEAD_H,sessions_band()));
    if state.sessions_open { out.extend(saved.into_iter().map(|s| ticked(row(s), s.id))); }
    if state.sessions_open && !delegates.is_empty() {
        let label = trf("Delegate runs ({0})", &[&delegates.len()]);
        let mut fold = plain_row(delegates_key(), &label, None);
        fold.flex.gap = 6.0;
        fold.children.insert(0, fold_chevron(delegates_key().child_text("chevron"), state.delegates_open, 13.0, rustam_style::Role::Text.color()));
        fold.size.h = fixed(SESSION_ROW_H);
        out.push((SESSION_ROW_H, fold));
        if state.delegates_open { out.extend(delegates.into_iter().map(|s| ticked(row(s), s.id))); }
    }
    let mut out = lined(out, rustam_style::Role::RailLine.color());
    // A project with no session of any kind says so under the bands (no line under the words: they are no row).
    if no_sessions(model, state) { out.push((ROW_H, note_row(no_sessions_key(), &tr("No sessions")))); }
    out
}
/// Where the row `key` lies in the list that holds it, as `view` makes the lists: the list's scroller and the row's top
/// and bottom in its content, device px (the sums `vscroll` lays the rows out by). `None`: no list holds it (its section
/// folded). The lists are counted whether they are laid out or not: the caller asks the layout for the scroller.
pub(super) fn row_span(model: &Model, state: &ViewState, key: Key) -> Option<(Key, i32, i32)> {
    fn holds(node: &Node, key: Key) -> bool { node.key == key || node.children.iter().any(|c| holds(c, key)) }
    let lane = super::reorder::Lane::default();
    let (projects, sessions) = state.shown_columns();
    let lists = [
        (PROJECT_SCROLL, if projects.folded { project_rail_entries(model, state) } else { section_entries(model, state, &lane) }),
        (SESSION_SCROLL, if sessions.folded { session_rail_entries(model, state) } else { session_entries(model, state, &lane) }),
    ];
    for (list, entries) in lists {
        let mut top = 0;
        for (height, node) in &entries {
            let bottom = top + rustam_tree::logical_px(*height, state.scale120);
            if holds(node, key) { return Some((list, top, bottom)); }
            top = bottom;
        }
    }
    None
}
/// The offset of a list of `view` px that shows the rows from `top` to `bottom` of its content with the least move
/// from `offset`: the rule of the search results' keyboard pick (`search.rs` `search_step`).
pub(super) fn in_view(offset: i32, view: i32, top: i32, bottom: i32) -> i32 {
    if top < offset { top } else if bottom > offset + view { bottom - view } else { offset }
}
/// The rustam session whose terminal fills the work area: the selected row's, when it has one.
pub fn selected_terminal<'a>(model: &'a Model, state: &ViewState) -> Option<&'a str> {
    let id = state.selected_session?;
    model.sessions.iter().find(|s| s.id == id && s.project_id == state.selected_project)?.terminal.as_deref()
}
/// The program of this rustam session's row has ended while its session keeps the screen.
/// The program of the row's rustam session ended: it exited, or it exited and left processes behind (`Leftover`: the
/// screen is its last one and takes no input all the same).
pub fn ended(row: &SessionRow) -> bool { matches!(row.own.as_ref().and_then(|o| o.state.as_ref()), Some(rustam_proto::ProgramState::Exited { .. } | rustam_proto::ProgramState::Leftover)) }
/// The row stands for the session whose last screen the terminal node holds: its card, or the stored row of its conversation.
pub fn holds(state: &ViewState, row: &SessionRow) -> bool {
    let Some(held) = &state.held else { return false };
    row.card.as_ref().is_some_and(|c| c.session == held.session)
        || (row.terminal.is_none() && row.card.is_none() && row.transcript.is_some() && held.conversation.is_some() && row.claude == held.conversation)
}
/// The session whose terminal fills the work area: the selected row's live one, or the held last screen the row stands for.
pub fn selected_screen<'a>(model: &'a Model, state: &'a ViewState) -> Option<&'a str> {
    if let Some(id) = selected_terminal(model, state) { return Some(id); }
    let row = selected_row(model, state)?;
    holds(state, row).then(|| state.held.as_ref().map(|h| h.session.as_str())).flatten()
}
/// The mark of a session row and its tooltip: the stop of an ended tab (its program ended, its unit gone in this run, or its
/// last screen held), the ring of a dormant one (back from the last run without a session).
fn row_mark(model: &Model, state: &ViewState, row: &SessionRow) -> Option<(Mark, String)> {
    let mark = match &row.card {
        Some(card) => if card.ended || holds(state, row) { Mark::Stop } else { Mark::Ring },
        None if ended(row) || holds(state, row) => Mark::Stop,
        None => return None,
    };
    let tip = match &row.card {
        Some(card) => card.tip.clone(),
        None => {
            let dir = model.projects.iter().find(|p| p.id == row.project_id).map(|p| p.dir.display().to_string()).unwrap_or_default();
            format!("{dir}{}", row.claude.as_ref().map(|c| format!("\n{c}")).unwrap_or_default())
        }
    };
    Some((mark, tip))
}
/// The saved conversation the work area reads: the selected row when it has no terminal and no dead-tab card, but a transcript
/// file; a card's row once its "Read transcript" was pressed. Not the row whose held last screen is shown.
pub fn selected_reader<'a>(model: &'a Model, state: &ViewState) -> Option<(u64, &'a std::path::Path)> {
    let id = state.selected_session?;
    let row = model.sessions.iter().find(|s| s.id == id && s.project_id == state.selected_project)?;
    if row.terminal.is_some() || holds(state, row) || (row.card.is_some() && state.reading != Some(row.id)) { return None; }
    // A conversation that runs in another terminal shows its card until "Read" is pressed.
    if row.foreign_pid.is_some() && state.reading != Some(row.id) { return None; }
    row.transcript.as_deref().map(|path| (row.id, path))
}
/// The selected row when it stands for a conversation running in another terminal (a live record of the store, not a rustam
/// session) and its reader is not open: the work area shows its card.
pub fn selected_foreign<'a>(model: &'a Model, state: &ViewState) -> Option<&'a SessionRow> {
    let row = selected_row(model, state)?;
    (row.foreign_pid.is_some() && row.terminal.is_none() && row.card.is_none() && state.reading != Some(row.id)).then_some(row)
}
pub const FOREIGN_SHOW: &str = "foreign-show";
pub const FOREIGN_MONITOR: &str = "foreign-monitor";
/// "Set aside…" under the note of an unreadable registry.
pub const REGISTRY_ASIDE: &str = "registry-aside";
pub const FOREIGN_READ: &str = "foreign-read";
fn foreign_card(row: &SessionRow, pid: u32) -> Node {
    let mut work = panel(Key::from_text("foreign-card"), None, Vec::new());
    work.style.fill.as_mut().unwrap().normal = rustam_style::Role::WorkGround.color();
    work.style.padding = Edges { left: 26.0, top: 26.0, right: 26.0, bottom: 0.0 };
    work.children.push(text(Key::from_text("foreign-title"), row.name.as_str(), rustam_style::Role::Text.color(), 20.0, true));
    work.children.push(text(Key::from_text("foreign-line"), trf("Running in another terminal · pid {0}", &[&pid]), rustam_style::Role::TextMuted.color(), 13.0, true));
    work.children.push(text_button(Key::from_text(FOREIGN_SHOW), &tr("Show its window")));
    work.children.push(text_button(Key::from_text(FOREIGN_MONITOR), &tr("Process monitor")));
    let read = text_button(Key::from_text(FOREIGN_READ), &tr("Read"));
    work.children.push(if row.transcript.is_some() { read } else { dimmed(read) });
    work
}
/// The row of the work area's terminal.
pub(super) fn selected_row<'a>(model: &'a Model, state: &ViewState) -> Option<&'a SessionRow> {
    let id = state.selected_session?;
    model.sessions.iter().find(|s| s.id == id && s.project_id == state.selected_project)
}
/// The card of the selected row, when its tab is dead.
pub fn selected_card<'a>(model: &'a Model, state: &ViewState) -> Option<&'a Card> {
    let id = state.selected_session?;
    model.sessions.iter().find(|s| s.id == id && s.project_id == state.selected_project)?.card.as_ref()
}
pub const RESUME_TAB: &str = "resume-tab";
pub const READ_TAB: &str = "read-tab";
pub const DROP_TAB: &str = "drop-tab";
/// The card of a tab without a session (the old hub's dormant card): its title, what is known of it, and "Resume session",
/// "Read transcript" (the reader of the row's transcript, when there is one) and "Discard".
/// Under the buttons, the last screen of the program (`screen`: the picture's size in device pixels, when the card has one and
/// it was made): its caption and the picture at its size, scaled down to the card's width when wider; the card then scrolls.
pub(super) fn dead_card(card: &Card, row: &SessionRow, screen: Option<&super::card_screen::Shown>, state: &ViewState) -> Node {
    let mut work_panel = panel(Key::from_text("dead-card"), None, Vec::new());
    work_panel.style.fill.as_mut().unwrap().normal = rustam_style::Role::WorkGround.color();
    work_panel.style.padding = Edges { left: 26.0, top: 26.0, right: 26.0, bottom: 0.0 };
    // The buttons keep their width (the column would stretch them across the work area).
    work_panel.flex.gap = 6.0; work_panel.flex.align = Align::Start;
    let screen = screen.filter(|_| card.screen.is_some());
    let mut body = Node::new(Key::from_text("dead-body"), Kind::Col);
    body.size.w = fill(); body.flex.gap = 6.0; body.flex.align = Align::Start;
    let work = &mut body;
    work.children.push(text(Key::from_text("dead-title"), card.title.as_str(), rustam_style::Role::Text.color(), 20.0, true));
    for (i, line) in card.lines.iter().enumerate() {
        work.children.push(text(Key::from_text("dead-line").child_number(i as u64), line.as_str(), rustam_style::Role::TextMuted.color(), 13.0, true));
    }
    let mut resume = text_button(Key::from_text(RESUME_TAB), &tr("Resume session"));
    if card.no_id { resume.behave.tooltip = Some(tr("No conversation id was recorded for this tab").into_owned()); }
    work.children.push(if card.can_resume { resume } else { dimmed(resume) });
    let mut read = text_button(Key::from_text(READ_TAB), &tr("Read transcript"));
    if row.transcript.is_none() { read.behave.tooltip = Some(tr("No transcript was found for this tab").into_owned()); }
    work.children.push(if row.transcript.is_some() { read } else { dimmed(read) });
    work.children.push(text_button(Key::from_text(DROP_TAB), &tr("Discard")));
    let Some(super::card_screen::Shown { w, h, source }) = screen.cloned() else { work_panel.children = body.children; return work_panel };
    body.children.push(text(Key::from_text("dead-screen-caption"), tr("Last screen"), rustam_style::Role::TextMuted.color(), 13.0, true));
    // The room the picture has: the work area less the card's padding and the frame's (device pixels).
    let px = |logical: f32| rustam_tree::logical_px(logical, state.scale120);
    let room = (state.work_width_px() - px(2.0 * 26.0) - px(2.0 * 9.0)).max(1) as u32;
    let (w, h) = super::card_screen::fit(w, h, room);
    let logical = |device: u32| device as f32 * 120.0 / state.scale120.max(1) as f32;
    let mut picture = Node::new(Key::from_text("dead-screen"), Kind::Leaf(Leaf::Image(ImageSpec { source, tint: None, round: false })));
    picture.size.w = fixed(logical(w)); picture.size.h = fixed(logical(h));
    // The terminal's own ground, a 1 px border and 8 px of padding.
    let mut frame = Node::new(Key::from_text("dead-screen-frame"), Kind::Col);
    frame.style.fill = Some(Fills { normal: rustam_style::Role::Ground.color(), hover: None, pressed: None, disabled: None, selected: None });
    frame.style.stroke = Some(rustam_tree::Stroke { color: rustam_style::Role::Frame.color(), width: 1.0 });
    frame.style.padding = Edges { left: 9.0, top: 9.0, right: 9.0, bottom: 9.0 };
    frame.children.push(picture);
    body.children.push(frame);
    // The card scrolls when it is higher than the work area.
    body.style.padding = Edges { left: 0.0, top: 0.0, right: 0.0, bottom: 26.0 };
    let mut scroll = Node::new(Key::from_text("dead-scroll"), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
    scroll.size.w = fill(); scroll.size.h = fill();
    scroll.children.push(body);
    work_panel.children.push(scroll);
    work_panel
}
#[cfg(test)]
pub fn view(model: &Model, state: &ViewState) -> Node { view_with(model, state, None, Chrome { lane: super::permission::strip(model, 0), ..Chrome::default() }) }
/// The account bar and the usage ring: made by `Ui` from their owners (`account.rs`, `usage.rs`) and put in their places.
#[derive(Default)]
pub struct Chrome {
    pub strip: Option<Node>, pub ring: Option<Node>,
    /// The search field and, while it holds a query, the rows of the results (made by `search.rs`).
    pub search_field: Option<Node>, pub search_rows: Option<Vec<(f32, Node)>>,
    /// Which pinned and open rows may be dragged and where the line of a drag shows (made by `reorder.rs`).
    pub reorder: super::reorder::Lanes,
    /// The size in device pixels and the image source of the picture of the shown card's last screen (`card_screen.rs`),
    /// when there is one.
    pub card_screen: Option<super::card_screen::Shown>,
    /// The questions panel right of the shown terminal and its button over it (made by `ask.rs`), when there are questions.
    /// The buttons are items of the bar's icon flow each (Questions, Reports), so each gives way whole.
    pub ask: Option<Node>, pub ask_button: Vec<Node>,
    /// The draft strip at the bottom of the window (made by `draft.rs`); a bare strip when none is given.
    pub draft: Option<Node>,
    /// The strip of the notice lane at the top of the window (`Ui::lane_strip`): the red one of an ask, the grey one of a
    /// notice; none while nothing is told.
    pub lane: Option<Node>,
    /// The open draft panel (made by `draft.rs`), standing on the strip: the columns end above it.
    pub draft_panel: Option<Node>,
    /// The bar of the mode of selection (made by `selbar.rs`) in place of the session column's head, while rows are ticked.
    pub selbar: Option<Node>,
}
/// The tooltip of the session column's "+": the old hub's header button "New session" (`window.rs:117`), which this
/// "+" stands in for (its own column "+" said only "New session", `workspace.rs:89`).
pub(super) const NEW_SESSION_TIP: &str = "New session (Ctrl+N)";
/// An icon button of a column head with the old hub's tooltip (`sidebar.rs:193-216`, `workspace.rs:86-122`), not its glyph.
fn header_button(key: &str, glyph: &str, tip: &str) -> Node {
    let mut n = icon_button(Key::from_text(key), glyph);
    n.behave.tooltip = Some(tip.into());
    n
}
/// The spacing of the old hub's column top rows, `gtk::Box::new(Horizontal, 6)` (`sidebar.rs:197`, `workspace.rs:94`).
const HEAD_SPACING: f32 = 6.0;
/// The side of both buttons of a column head, the fold toggle and the "+": one square, so the two hover and take the
/// pointer over the same area (the owner 3.12: the old 40×40 toggle beside a 34×40 "+" looked uneven).
const HEAD_BUTTON: f32 = 34.0;
/// A button of a column head: `HEAD_BUTTON` square with its picture in the middle.
fn head_button(key: &str, glyph: &str, tip: &str) -> Node {
    let mut n = header_button(key, glyph, tip);
    n.size.w = fixed(HEAD_BUTTON); n.size.h = fixed(HEAD_BUTTON);
    n.flex.align = Align::Center; n.flex.justify = Justify::Center;
    n
}
/// The fold toggle of a column head with the old toggle's chevron in the middle (`collapsible.rs:10`).
fn fold_button(key: &str, glyph: &str, tip: &str) -> Node {
    let mut n = head_button(key, glyph, tip);
    // The old hub's toggle shows its drawn chevron (`panel_icon`, 20 px) in the button's colour, not a letter: "›" opens.
    let chevron = if glyph == "›" { super::icons::Chevron::Unfold } else { super::icons::Chevron::Fold };
    let mut picture = Node::new(Key::from_text(key).child_text("label"), Kind::Leaf(Leaf::Image(ImageSpec { source: chevron.source(), tint: Some(rustam_style::Role::Text.color()), round: false })));
    picture.size.w = fixed(20.0); picture.size.h = fixed(20.0);
    n.children = vec![picture];
    n
}
/// `HEAD_SPACING` in the session head between the toggle, the "+" and the label "Sessions". The ring after the label
/// needs none (its button has its own margin round the ring), so the label keeps the width it had before the gap.
fn head_gap(key: &str) -> Node {
    let mut n = Node::new(Key::from_text(key), Kind::Row);
    n.size.w = fixed(HEAD_SPACING); n.size.h = fixed(1.0);
    n
}
/// The "+" of a column head, the same square as the toggle beside it.
fn plus_button(key: &str, tip: &str) -> Node {
    super::theme_icons::with_symbol(head_button(key, "+", tip), "list-add-symbolic")
}
/// The window; `reader` is the work area of the open reader (made by `reader.rs` for the selected saved conversation).
/// The window's view: the notice lane (`permission.rs`: the window's own first row, so what it tells covers nothing) and
/// under it the columns, which have the rest of the height (`ViewState::body_h`).
pub fn view_with(model: &Model, state: &ViewState, reader: Option<Node>, mut chrome: Chrome) -> Node {
    // The draft strip is the window's last row, always there; its open panel stands on it and the columns end above the
    // panel (`ViewState::draft_h`, `draft.rs`), so the terminal over it is shorter, not covered.
    let strip = chrome.draft.take().unwrap_or_else(|| super::draft::strip(&super::draft::StripLook::default()));
    let panel = chrome.draft_panel.take();
    let lane = chrome.lane.take();
    let mut body = Node::new(Key::from_text("over-draft"), Kind::Col);
    body.size.w = fill(); body.size.h = fill();
    body.children.push(columns(model, state, reader, chrome));
    body.children.extend(panel);
    body.children.push(strip);
    super::permission::under_lane(body, lane)
}
fn columns(model: &Model, state: &ViewState, reader: Option<Node>, mut chrome: Chrome) -> Node {
    let mut root = Node::new(Key::from_text("root"), Kind::Row);
    root.size.w = fill(); root.size.h = fill();
    root.style.fill = Some(Fills { normal: rustam_style::Role::Ground.color(), hover: None, pressed: None, disabled: None, selected: None });
    let scale = state.scale120;
    // The columns as the window shows them: a column the right panel folded (`ViewState::room`) is a rail as the owner's.
    let room = state.room();
    let (shown_projects, shown_sessions) = (room.projects, room.sessions);
    // The columns, laid beside the work area or, hidden behind the handle, over it (`fold.rs`).
    let mut side: Vec<Node> = Vec::new();
    let (projects_folded, sessions_folded) = (shown_projects.folded, shown_sessions.folded);
    let mut project_top = Node::new(Key::from_text("project-top"), Kind::Row);
    project_top.size.w = fill(); project_top.size.h = fixed(TOP_H); project_top.flex.align = Align::Center; project_top.flex.gap = HEAD_SPACING;
    project_top.style.padding = Edges { left: 6.0, top: 6.0, right: 6.0, bottom: 6.0 };
    // A rail whose «›» cannot open it now (`ViewState::rail_opens`) says why in its tooltip.
    let unfold_tip = |side: super::Side, show: &'static str, narrow: &'static str| if state.rail_opens(side) { show } else { narrow };
    let project_tip = if projects_folded { unfold_tip(super::Side::Projects, "Show project list", "The window is too narrow to show the project list") } else { "Hide project list" };
    project_top.children.push(fold_button("fold-projects", if projects_folded { "›" } else { "‹" }, project_tip));
    if !projects_folded {
        project_top.children.push(plus_button("new-project", "New project (Ctrl+Shift+N)"));
        // The field is made by its owner (`search.rs`); the label alone stands in where there is none.
        project_top.children.push(chrome.search_field.take().unwrap_or_else(|| {
            let mut search = text(Key::from_text("search-projects"), "Search projects and sessions", rustam_style::Role::TextMuted.color(), 11.0, true);
            search.style.fill = Some(Fills { normal: rustam_style::Role::Field.color(), hover: None, pressed: None, disabled: None, selected: None });
            search.style.radius = 5.0; search.style.padding.left = 5.0;
            search
        }));
    }
    let list_key = if chrome.search_rows.is_some() && !projects_folded { SEARCH_SCROLL } else { PROJECT_SCROLL };
    let project_offset = state.tree.scroll.get(&list_key).copied().unwrap_or(Offset::default()).y;
    // The old hub's `Clip` around the project column's top row (`sidebar.rs:206`), as for the sessions' head below.
    let mut project_head = Node::new(Key::from_text("project-top-clip"), Kind::Clip);
    project_head.size.w = fill(); project_head.size.h = fixed(TOP_H);
    project_head.children.push(project_top);
    let mut project_children = vec![project_head];
    // The owner's folders of projects: a strip of tabs under the head (`folders.rs`). The rail keeps the strip's place
    // empty, so no row moves when the column folds.
    let folders = super::folders::head(model, state, projects_folded, chrome.search_rows.is_some());
    let head = TOP_H + if folders.is_some() { super::folders::STRIP_H } else { 0.0 };
    project_children.extend(folders);
    let note = [model.note.as_deref(), state.note.as_deref()].into_iter().flatten().collect::<Vec<_>>().join("; ");
    // The note lies under the list, above the account bar: the list starts under the head in both views, so a note that
    // only the full column has moves no row when the column folds.
    let mut under_list = Vec::new();
    if !note.is_empty() && !projects_folded {
        // Wrapped to the panel's width and as high as its lines: the layout measures the text in the width of the column
        // (a wrapped text of a column is as high as its content). The whole text is the tooltip too.
        let mut line = text(Key::from_text("registry-note"), note.clone(), rustam_style::Role::Warn.color(), 11.0, false);
        if let Kind::Leaf(Leaf::Text(spec)) = &mut line.kind { spec.wrap = true; }
        line.size.w = fill(); line.style.padding = Edges { left: 12.0, top: 0.0, right: 8.0, bottom: 2.0 }; line.behave.tooltip = Some(note);
        line.style.padding.top = 4.0;
        under_list.push(line);
        // The way out of an unreadable registry file (the file is kept beside, the registry starts empty): asked first.
        if model.registry_unreadable.is_some() {
            let mut aside = text_button(Key::from_text(REGISTRY_ASIDE), "Set aside…");
            aside.size.w = fixed(112.0); aside.size.h = fixed(28.0);
            aside.behave.tooltip = Some("Keep the unreadable projects.json beside it and start with an empty registry".into());
            under_list.push(aside);
        }
    }
    let strip_height = if chrome.strip.is_some() { super::account::BAR } else { 0.0 };
    // The list below fills what the note leaves (its node's height is `fill`); this height only bounds the rows made for
    // it, so without the note's height it is never too small.
    let project_height = (state.body_h() - rustam_tree::logical_px(head + strip_height, scale)).max(0);
    // With a query the results take the place of the sections; the rail ignores the query.
    let project_entries = if projects_folded { project_rail_entries(model, state) } else { chrome.search_rows.take().unwrap_or_else(|| section_entries(model, state, &chrome.reorder.pinned)) };
    let mut project_list = vscroll(list_key, project_entries, project_offset, project_height, scale);
    // The old hub's rail scrolls without a bar (`sidebar.rs:227`, `PolicyType::External`): a bar would lie over its badges.
    if projects_folded && let Kind::Scroll(spec) = &mut project_list.kind { spec.bar = false; }
    project_children.push(project_list);
    project_children.extend(under_list);
    project_children.extend(chrome.strip);
    if !state.projects_hidden {
        side.push(panel(Key::from_text("projects-panel"), Some(shown_projects.shown()), project_children));
        side.push(divider(Key::from_text("project-divider")));
    }

    let mut session_top = Node::new(Key::from_text("session-top"), Kind::Row);
    session_top.size.w = fill(); session_top.size.h = fixed(TOP_H); session_top.flex.align = Align::Center;
    session_top.style.padding = Edges { left: 6.0, top: 6.0, right: 6.0, bottom: 6.0 };
    let session_tip = if sessions_folded { unfold_tip(super::Side::Sessions, "Show session list", "The window is too narrow to show the session list") } else { "Hide session list" };
    session_top.children.push(fold_button("fold-sessions", if sessions_folded { "›" } else { "‹" }, session_tip));
    if !sessions_folded {
        session_top.children.push(head_gap("session-top-gap"));
        let plus = plus_button("new-session", NEW_SESSION_TIP);
        session_top.children.push(if state.launching { dimmed(plus) } else { plus });
        session_top.children.push(head_gap("session-label-gap"));
        session_top.children.push(text(Key::from_text("sessions-label"), tr("Sessions"), rustam_style::Role::TextMuted.color(), 11.0, true));
        session_top.children.extend(chrome.ring);
    }
    let session_entries = if sessions_folded { session_rail_entries(model, state) } else { session_entries(model, state, &chrome.reorder.open) };
    let session_offset = state.tree.scroll.get(&SESSION_SCROLL).copied().unwrap_or_default().y;
    let session_height = (state.body_h() - rustam_tree::logical_px(TOP_H, scale)).max(0);
    // The old hub's `Clip` around its top row (`workspace.rs:104`, `clip.rs`): the head asks the column for no width, keeps
    // its buttons' own size and is cut at the column's edge, so the column goes down to `FULL_MIN` and nothing of the head
    // is drawn past it.
    let mut session_head = Node::new(Key::from_text("session-top-clip"), Kind::Clip);
    session_head.size.w = fill(); session_head.size.h = fixed(TOP_H);
    // While rows are ticked the bar of the mode of selection takes the head's place (`selbar.rs`).
    session_head.children.push(chrome.selbar.take().unwrap_or(session_top));
    let mut session_list = vscroll(SESSION_SCROLL, session_entries, session_offset, session_height, scale);
    // The old hub's session rail scrolls without a bar too (`workspace.rs:130`, `PolicyType::External`): a bar would lie
    // over its section pictures and its status dots.
    if sessions_folded && let Kind::Scroll(spec) = &mut session_list.kind { spec.bar = false; }
    let mut sessions_panel = panel(Key::from_text("sessions-panel"), Some(shown_sessions.shown()), vec![session_head, session_list]);
    if let Some(fills) = &mut sessions_panel.style.fill { fills.normal = rustam_style::Role::SessionGround.color(); }
    side.push(sessions_panel);
    side.push(divider(Key::from_text("session-divider")));
    if room.hidden {
        root.children.push(super::fold::handle(state.columns_over));
        root.children.push(super::fold::still(divider(Key::from_text("handle-divider"))));
    } else {
        root.children.append(&mut side);
    }
    // The open right panel beside the work area, or over its content under the bar (`Room::over`).
    let fit = room.bar;
    let over = |content: Node, ask: &mut Option<Node>| if room.over { super::fold::over_work(content, ask.take()) } else { content };
    let beside = |root: &mut Node, ask: &mut Option<Node>| if let Some(ask) = ask.take() {
        root.children.push(divider(super::ask::divider_key()));
        root.children.push(ask);
    };
    let columns_over = |work: Node| if room.hidden && state.columns_over { super::fold::with_columns_over(work, side) } else { work };

    if let Some(id) = selected_screen(model, state) {
        // The terminal takes the whole work area, with no panel padding.
        let mut term = Node::new(TERM_VIEW, Kind::Leaf(Leaf::Term(TermSpec { id: stable_id(id) })));
        term.size.w = fill(); term.size.h = fill();
        // A live rustam session has its bar over the terminal; a held last screen has the strip "Session ended" over it.
        let work = match (selected_row(model, state), &state.held) {
            (Some(row), Some(held)) if row.terminal.is_none() => bar::held_column(row, term, held.can_resume, std::mem::take(&mut chrome.ask_button), fit),
            (Some(row), _) => super::memory::with_strip(bar::work_column(row, state.bars.get(id), term, std::mem::take(&mut chrome.ask_button), fit),
                row.terminal.as_ref().and_then(|_| state.memory.panel(|id| model.sessions.iter().find(|s| s.terminal.as_deref() == Some(id)).map(|s| s.name.clone())))),
            (None, _) => term,
        };
        root.children.push(columns_over(over(work, &mut chrome.ask)));
        // The questions of the session, in a third column right of the work area.
        beside(&mut root, &mut chrome.ask);
        return root;
    }
    if let Some(node) = reader {
        let node = over(node, &mut chrome.ask);
        root.children.push(columns_over(node));
        // The reports of the session that ran the conversation, in the same third column as beside a terminal.
        beside(&mut root, &mut chrome.ask);
        return root;
    }
    if let Some((card, row)) = selected_row(model, state).and_then(|row| row.card.as_ref().map(|c| (c, row))) {
        // The card's bar is an ended tab's: «Reports» while its session has reports, with their panel right of it.
        let card = bar::card_column(row, dead_card(card, row, chrome.card_screen.as_ref(), state), std::mem::take(&mut chrome.ask_button), fit);
        root.children.push(columns_over(over(card, &mut chrome.ask)));
        beside(&mut root, &mut chrome.ask);
        return root;
    }
    if let Some((row, pid)) = selected_foreign(model, state).and_then(|row| row.foreign_pid.map(|pid| (row, pid))) { root.children.push(columns_over(foreign_card(row, pid))); return root; }
    let selected = model.projects.iter().find(|p| p.id == state.selected_project);
    let mut work = panel(Key::from_text("work-panel"), None, Vec::new());
    work.style.fill.as_mut().unwrap().normal = rustam_style::Role::WorkGround.color();
    work.style.padding = Edges { left: 26.0, top: 26.0, right: 26.0, bottom: 0.0 };
    // No project selected (the data is still loading, or there are none): the work area is the bare background, as the old
    // hub's was (it had no empty-state text).
    if let Some(p) = selected {
        work.children.push(text(Key::from_text("work-title"), &p.name, rustam_style::Role::Text.color(), 20.0, true));
        work.children.push(text(Key::from_text("work-path"), &p.path, rustam_style::Role::Accent.color(), 13.0, true));
        work.children.push(text(Key::from_text("work-summary"), &p.subtitle, rustam_style::Role::TextMuted.color(), 13.0, true));
        // The groups of the column (the old hub's `workspace.rs:447`): a saved session is no delegate's run.
        let (open, saved, _) = column_groups(model, state);
        work.children.push(text(Key::from_text("work-counts"), trf("{0} open, {1} saved sessions", &[&open.len(), &saved.len()]), rustam_style::Role::TextMuted.color(), 13.0, true));
    }
    root.children.push(columns_over(work)); root
}

#[cfg(test)]
pub(super) mod delegate_tests {
    use super::*;
    use crate::ui::text::rgba;
    use rustam_tree::ImageSource;
    use std::sync::Arc;
    use crate::app::{Content, Cx, Rect, Size};
    use crate::ui::{ScriptAction, Ui, UiStats, parse_script};
    use crate::wl::input::InputEvent;

    /// The sample with three delegates' runs in project 0: two saved (100, 101), one open (102); the search finds them by
    /// "delegate". The sample itself is left as it is.
    pub fn with_delegates() -> Model {
        let mut model = Model::sample();
        let base = model.sessions.iter().find(|s| s.id == 12).unwrap().clone();
        let run = |id: u64, name: &str, live: bool| SessionRow { id, name: name.into(), subtitle: "Delegate".into(), live, status: if live { Status::Working } else { Status::Gone }, ..base.clone() };
        model.sessions.extend([run(100, "Delegate one", false), run(101, "Delegate two", false), run(102, "Delegate live", true)]);
        model.delegates = [100, 101, 102].into_iter().collect();
        for (id, title) in [(100, "Delegate one"), (101, "Delegate two"), (102, "Delegate live")] {
            model.index.sessions.push(crate::ui::search::SessionText { id, project_id: 0, name: String::new(), title: title.into(), first_prompt: "run the delegate task".into() });
        }
        model
    }
    pub fn label(entries: &[(f32, Node)], key: Key) -> Option<String> {
        let node = entries.iter().map(|(_, n)| n).find(|n| n.key == key)?;
        node.children.iter().find_map(|c| match &c.kind { Kind::Leaf(Leaf::Text(spec)) => Some(spec.spans.iter().map(|s| s.text.as_str()).collect()), _ => None })
    }
    fn keys(entries: &[(f32, Node)]) -> Vec<Key> { entries.iter().map(|(_, n)| n.key).collect() }
    struct Rig { ui: Ui, cx: Cx }
    const RIG_H: i32 = 1500;
    fn rig(model: Model) -> Rig {
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        // "Sessions" open: the saved rows and the fold of the runs are listed.
        ui.state.sessions_open = true;
        let mut cx = Cx::default();
        // High enough for the sample's 15 open rows of 58 px and the saved ones under them to be laid out.
        ui.resize(Size { w: 1405, h: RIG_H as u32 }, 120, &mut cx);
        Rig { ui, cx }
    }
    fn press(r: &mut Rig, k: Key, button: u32) {
        let b = r.ui.laid.get(k).unwrap_or_else(|| panic!("{k:?} is not laid out")).rect;
        let (x, y) = (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2));
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button, pressed: false }, &mut r.cx);
    }

    #[test]
    fn the_time_column_is_sized_by_its_content_and_the_name_column_takes_the_rest() {
        // The column of the time asks for the time's own width (at least the dot's), not a fixed 27 px; the name takes what
        // is left. This checks the sizing RULES of the row only (the layout of this test has no fonts, so no text is
        // measured: that the time is seen whole is seen in the live window, "Nov 17").
        let row = row_item(project_key(1), "name", "sub", "Nov 17", Status::Gone, false, false);
        let right = row.children.iter().find(|c| c.key == project_key(1).child_text("right")).unwrap();
        assert_eq!(right.size.w.rule, rustam_tree::SizeRule::Content);
        assert_eq!(right.size.w.min, Some(27.0));
        let labels = row.children.iter().find(|c| c.key == project_key(1).child_text("labels")).unwrap();
        assert_eq!(labels.size.w.rule, rustam_tree::SizeRule::Fill(1), "the name takes what is left and gives way");
    }
    #[test]
    fn nothing_is_drawn_in_the_work_area_without_a_project_and_no_placeholder_line_ever() {
        let r = rig(Model::loading());
        for k in ["work-title", "work-placeholder", "work-counts"] { assert!(r.ui.laid.get(Key::from_text(k)).is_none(), "{k}"); }
        let r = rig(Model::sample());
        assert!(r.ui.laid.get(Key::from_text("work-placeholder")).is_none());
    }
    #[test]
    fn the_registry_note_wraps_and_holds_its_whole_text_as_the_tooltip() {
        let mut model = Model::sample();
        let text = "rustam sessions are unavailable: no bus to talk to the session service on this machine";
        model.note = Some(text.into());
        let r = rig(model);
        let line = r.ui.laid.get(Key::from_text("registry-note")).unwrap();
        assert_eq!(line.behave.tooltip.as_deref(), Some(text));
        // The height is the layout's: the node is a wrapped text as high as its content (a test has no font, so its
        // text measures one line; the lines themselves are seen on the rig), never a number counted from its letters.
        fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
        let tree = view(&r.ui.model, &r.ui.state);
        let node = find(&tree, Key::from_text("registry-note")).unwrap();
        assert!(matches!(&node.kind, Kind::Leaf(Leaf::Text(spec)) if spec.wrap && !spec.ellipsis));
        assert_eq!((node.size.h.rule, node.size.w.rule), (rustam_tree::SizeRule::Content, rustam_tree::SizeRule::Fill(1)));
    }
    #[test]
    fn a_row_has_the_name_as_its_tooltip_and_a_row_without_a_second_line_has_no_node_for_it() {
        let model = Model::sample();
        let state = ViewState::default();
        let sessions = session_entries(&model, &state, &crate::ui::reorder::Lane::default());
        let overview = sessions.iter().map(|(_, n)| n).find(|n| n.key == Key::from_text("overview")).unwrap();
        let labels = overview.children.iter().find(|c| c.key == Key::from_text("overview").child_text("labels")).unwrap();
        assert_eq!(labels.children.len(), 1, "the title alone");
        assert_eq!(labels.flex.justify, Justify::Center, "in the middle of the row");
        if let Some(s) = model.sessions.iter().find(|s| s.project_id == state.selected_project) {
            let row = sessions.iter().map(|(_, n)| n).find(|n| n.key == session_key(s.id)).unwrap();
            assert!(row.behave.tooltip.is_some(), "a session row names itself: {}", s.name);
        }
        let projects = section_entries(&model, &state, &crate::ui::reorder::Lane::default());
        let p = &model.projects[0];
        let row = projects.iter().map(|(_, n)| n).find(|n| n.key == project_key(p.id)).unwrap();
        assert_eq!(row.behave.tooltip.as_deref(), Some(p.name.as_str()));
    }
    #[test]
    fn the_project_rail_bands_have_no_lone_arrow_and_name_their_section_as_the_tooltip() {
        let model = Model::sample();
        let entries = project_rail_entries(&model, &ViewState::default());
        let band = entries.iter().map(|(_, n)| n).find(|n| n.key == Key::from_text("section").child_number(0)).unwrap();
        assert!(band.children.iter().all(|c| !matches!(c.kind, Kind::Leaf(Leaf::Text(_)))), "no text in the rail");
        assert_eq!(band.behave.tooltip.as_deref(), Some("Pinned"));
        assert!(band.behave.click, "the band still folds its section");
    }
    /// The old hub's section bands (`sidebar.rs:159-180`): its picture of the section, 44 px, centred in a band of 48, no
    /// words, in the full list and in the rail alike — the same node, so folding the column moves and changes nothing.
    #[test]
    fn a_project_section_band_is_its_picture_and_the_same_in_the_list_and_the_rail() {
        use crate::ui::icons::Section;
        let mut model = Model::sample();
        model.projects[0].pinned = true;
        let state = ViewState::default();
        let full = section_entries(&model, &state, &crate::ui::reorder::Lane::default());
        let rail = project_rail_entries(&model, &state);
        for (n, section, name) in [(0, Section::Pinned, "Pinned"), (1, Section::Recent, "Recent"), (2, Section::All, "All projects")] {
            let key = Key::from_text("section").child_number(n);
            let of = |entries: &[(f32, Node)]| entries.iter().find(|(_, node)| node.key == key).cloned().unwrap_or_else(|| panic!("{name}: no band"));
            let (height, band) = of(&full);
            // One band in both views; only its line is the rail's (`.rail-row` `#1c1c1c`, the list's `#1f1f1f`).
            let mut in_rail = of(&rail);
            in_rail.1.style.underline = band.style.underline;
            assert_eq!(in_rail, (height, band.clone()), "{name}: one band in both views");
            assert_eq!((height, band.behave.tooltip.as_deref()), (HEAD_H, Some(name)));
            let [picture] = band.children.as_slice() else { panic!("{name}: the picture alone, no words") };
            assert!(matches!(&picture.kind, Kind::Leaf(Leaf::Image(spec)) if Section::of(&spec.source) == Some(section)), "{name}");
            assert_eq!((picture.size.w.rule, picture.size.h.rule), (rustam_tree::SizeRule::Fixed(44.0), rustam_tree::SizeRule::Fixed(44.0)));
            assert_eq!((band.flex.align, band.flex.justify), (Align::Center, Justify::Center), "{name}: centred");
        }
    }
    /// A column's fold toggle shows the old hub's drawn chevron (20 px), pointing where the column goes, not a letter.
    #[test]
    fn the_fold_toggles_show_the_old_hubs_chevron() {
        use crate::ui::icons::Chevron;
        fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
        let model = Model::sample();
        for (folded, chevron) in [(false, Chevron::Fold), (true, Chevron::Unfold)] {
            let tree = view(&model, &ViewState { project_folded: folded, session_folded: folded, ..ViewState::default() });
            for key in ["fold-projects", "fold-sessions"] {
                let [picture] = find(&tree, Key::from_text(key)).unwrap().children.as_slice() else { panic!("{key}: the chevron alone") };
                assert!(matches!(&picture.kind, Kind::Leaf(Leaf::Image(spec)) if Chevron::of(&spec.source) == Some(chevron)), "{key} folded {folded}");
                assert_eq!(picture.size.w.rule, rustam_tree::SizeRule::Fixed(20.0));
            }
        }
        let mut cache = crate::ui::icons::Cache::default();
        let left = cache.chevron(Chevron::Fold, 20, [216, 216, 216]).cloned().expect("drawn");
        let right = cache.chevron(Chevron::Unfold, 20, [216, 216, 216]).cloned().expect("drawn");
        let ink = |p: &tiny_skia::Pixmap, x: u32, y: u32| p.pixel(x, y).map_or(0, |c| c.alpha());
        // The tip of "<" is on the left at mid height, of ">" on the right; the tails the other way round.
        assert!(ink(&left, 7, 10) > 128 && ink(&left, 13, 10) == 0, "<");
        assert!(ink(&right, 13, 10) > 128 && ink(&right, 7, 10) == 0, ">");
    }
    /// No text of the window's tree on the sample model is a triangle or arrow-head of the font: the folds are drawn
    /// chevrons. The draft panel's strip is left out: draft.rs is another task's.
    #[test]
    fn no_text_of_the_window_is_a_font_triangle() {
        fn glyphs(node: &Node, out: &mut Vec<String>) {
            // draft.rs: its own task
            if node.key == crate::ui::draft::strip_key() { return; }
            if let Kind::Leaf(Leaf::Text(spec)) = &node.kind { for s in &spec.spans { if s.text.contains(['▸', '▾', '▴', '◂', '▼', '▶', '▲', '◀']) { out.push(s.text.clone()); } } }
            for child in &node.children { glyphs(child, out); }
        }
        let model = Model::sample();
        for state in [ViewState::default(), ViewState { collapsed: [false; 4], sessions_open: true, delegates_open: true, ..ViewState::default() }] {
            let mut found = Vec::new();
            glyphs(&view(&model, &state), &mut found);
            assert!(found.is_empty(), "font triangles left: {found:?}");
        }
    }
    /// The rail of the projects scrolls without a bar (the old hub's `External` policy); the full list keeps its bar.
    #[test]
    fn the_project_rail_has_no_scroll_bar() {
        fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
        let model = Model::sample();
        for (folded, bar) in [(false, true), (true, false)] {
            let tree = view(&model, &ViewState { project_folded: folded, ..ViewState::default() });
            assert!(matches!(&find(&tree, PROJECT_SCROLL).unwrap().kind, Kind::Scroll(spec) if spec.bar == bar), "folded {folded}");
        }
    }
    /// The rail of the sessions scrolls without a bar as well (`workspace.rs:130`, `External`), and its section pictures
    /// (44 px, `sidebar.rs:162`) lie whole inside the 52 px rail at every scale, as in the old hub; the full list keeps
    /// its bar.
    #[test]
    fn the_session_rail_has_no_scroll_bar_and_its_pictures_fit_it() {
        use std::sync::Arc;
        fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
        let model = Model::sample();
        for (folded, bar) in [(false, true), (true, false)] {
            let tree = view(&model, &ViewState { session_folded: folded, ..ViewState::default() });
            assert!(matches!(&find(&tree, SESSION_SCROLL).unwrap().kind, Kind::Scroll(spec) if spec.bar == bar), "folded {folded}");
        }
        let mut ui = super::super::Ui::new(Model::sample(), Arc::new(super::super::UiStats::default()), Arc::default(), Vec::new());
        let mut cx = crate::app::Cx::default();
        for scale in [120, 150, 180, 240] {
            ui.resize(crate::app::Size { w: 1405, h: 942 }, scale, &mut cx);
            ui.state.project_folded = true; ui.state.session_folded = true;
            ui.rebuild(&mut cx);
            let panel = ui.laid.get(Key::from_text("sessions-panel")).expect("the session rail").rect;
            for band in [Key::from_text("open-header"), sessions_header_key()] {
                let (b, p) = (ui.laid.get(band).expect("the band").rect, ui.laid.get(band.child_text("picture")).expect("its picture").rect);
                assert!(p.x >= b.x && p.right() <= b.right() && p.x >= panel.x && p.right() <= panel.right(), "scale {scale}: {p:?} in {b:?} in {panel:?}");
            }
        }
    }
    /// The old hub's project rows (`style.css`): the name 15 px bold; `#282828` under the pointer; the chosen row in the
    /// list is the accent with black words, in the rail `#14384a`.
    #[test]
    fn a_project_row_is_chosen_and_hovered_as_the_old_hubs() {
        let model = Model::sample();
        let p = &model.projects[0];
        let state = ViewState { selected_project: p.id, ..ViewState::default() };
        let find = |entries: Vec<(f32, Node)>| entries.into_iter().map(|(_, n)| n).find(|n| n.key == project_key(p.id)).unwrap();
        let row = find(section_entries(&model, &state, &crate::ui::reorder::Lane::default()));
        let fills = row.style.fill.clone().unwrap();
        assert_eq!((fills.hover, fills.selected, row.behave.selected), (Some(rustam_style::Role::ProjectHover.color()), Some(rustam_style::Role::Accent.color()), true));
        fn spans(node: &Node, out: &mut Vec<(Key, rustam_tree::Span)>) {
            if let Kind::Leaf(Leaf::Text(spec)) = &node.kind { out.extend(spec.spans.iter().map(|s| (node.key, s.clone()))); }
            for c in &node.children { spans(c, out); }
        }
        let mut words = Vec::new(); spans(&row, &mut words);
        assert!(words.len() >= 2 && words.iter().all(|(_, s)| s.color == rustam_style::Role::Ground.color()), "black words on the accent: {words:?}");
        let title = words.iter().find(|(k, _)| *k == project_key(p.id).child_text("title")).unwrap();
        assert_eq!((title.1.size, title.1.weight), (15.0, 700));
        let other = find(section_entries(&model, &ViewState { selected_project: u64::MAX, ..ViewState::default() }, &crate::ui::reorder::Lane::default()));
        let mut words = Vec::new(); spans(&other, &mut words);
        assert!(words.iter().all(|(_, s)| s.color != rustam_style::Role::Ground.color()), "a row not chosen keeps its colours");
        let badge = find(project_rail_entries(&model, &state));
        let rail = badge.style.fill.clone().unwrap();
        assert_eq!((rail.hover, rail.selected), (Some(rustam_style::Role::ProjectHover.color()), Some(rustam_style::Role::RailSelected.color())));
        // The rail's tooltip is the name with the summary, or with the folder (`sidebar.rs:407`).
        assert_eq!(badge.behave.tooltip, Some(format!("{}\n{}", p.name, if p.summary.trim().is_empty() { p.dir.display().to_string() } else { p.summary.clone() })));
        let mut bare = model.clone();
        bare.projects[0].summary.clear(); bare.projects[0].dir = "/work/p".into();
        assert_eq!(find(project_rail_entries(&bare, &state)).behave.tooltip, Some(format!("{}\n/work/p", p.name)));
    }
    /// The archived projects' head is the old hub's 28 px flat row with its icon and "N ▸", and the rail leaves the
    /// archived projects out (`sidebar.rs:350`).
    #[test]
    fn the_archived_head_is_a_flat_row_with_its_count_and_the_rail_leaves_it_out() {
        let mut model = Model::sample();
        model.projects[3].archived = true; model.projects[4].archived = true;
        let state = ViewState { collapsed: [false, false, false, false], ..ViewState::default() };
        let full = section_entries(&model, &state, &crate::ui::reorder::Lane::default());
        let key = Key::from_text("section").child_number(3);
        let (height, head) = full.iter().find(|(_, n)| n.key == key).unwrap();
        assert_eq!((*height, head.behave.tooltip.as_deref()), (ARCHIVED_H, Some("Archived")));
        let words = head.children.iter().find_map(|c| match &c.kind { Kind::Leaf(Leaf::Text(spec)) => Some(spec.spans[0].text.clone()), _ => None });
        assert_eq!(words.as_deref(), Some("2"), "the count alone: the fold's sign is drawn, not a letter");
        assert_eq!(chevron_in(head), Some(crate::ui::icons::Chevron::Down), "open: the chevron down, after the count");
        assert!(matches!(head.children.last().map(|c| &c.kind), Some(Kind::Leaf(Leaf::Image(_)))), "at the end of the row");
        let folded = section_entries(&model, &ViewState { collapsed: [false, false, false, true], ..ViewState::default() }, &crate::ui::reorder::Lane::default());
        assert_eq!(chevron_in(&folded.iter().find(|(_, n)| n.key == key).unwrap().1), Some(crate::ui::icons::Chevron::Unfold), "folded: the chevron to the end");
        let rail = project_rail_entries(&model, &state);
        assert!(!rail.iter().any(|(_, n)| n.key == key || n.key == project_key(model.projects[3].id)), "no archived band or row in the rail");
    }
    /// The kind of the drawn chevron among the children of `node`.
    fn chevron_in(node: &Node) -> Option<crate::ui::icons::Chevron> {
        node.children.iter().find_map(|c| match &c.kind { Kind::Leaf(Leaf::Image(spec)) => crate::ui::icons::Chevron::of(&spec.source), _ => None })
    }
    /// The picture of the band `key` in `entries`, by its theme name.
    fn band_picture(entries: &[(f32, Node)], key: Key) -> Option<String> {
        let band = entries.iter().map(|(_, n)| n).find(|n| n.key == key)?;
        let Kind::Leaf(Leaf::Image(spec)) = &band.children.first()?.kind else { return None };
        let ImageSource::Theme(text) = &spec.source else { return None };
        crate::ui::theme_icons::decode(text).map(|(name, _)| name.to_owned())
    }
    /// The old hub's row separators and session colours (`style.css:12`, `:34-38`, `:54`, `:89`): every row and band of
    /// both columns, list and rail, has its 1 px line along the bottom; a session row is `#242424` under the pointer and
    /// `#14384a` chosen; the session column is black.
    #[test]
    fn the_columns_rows_have_the_old_hubs_lines_and_the_session_column_its_colours() {
        let model = Model::sample();
        let state = ViewState { sessions_open: true, ..ViewState::default() };
        let lane = crate::ui::reorder::Lane::default();
        let line = |c: (u8, u8, u8)| Some(rustam_tree::Stroke { color: rgba(c.0, c.1, c.2), width: 1.0 });
        for (h, n) in section_entries(&model, &state, &lane) { assert!(h > 0.0); assert_eq!(n.style.underline, line((31, 31, 31)), "{:?}", n.key); }
        for (_, n) in project_rail_entries(&model, &state) { assert_eq!(n.style.underline, line((28, 28, 28)), "{:?}", n.key); }
        for (_, n) in session_entries(&model, &state, &lane) { assert_eq!(n.style.underline, line((28, 28, 28)), "{:?}", n.key); }
        for (_, n) in session_rail_entries(&model, &state) { assert_eq!(n.style.underline, line((28, 28, 28)), "{:?}", n.key); }
        let rows = session_entries(&model, &state, &lane);
        let row = &rows.iter().find(|(_, n)| n.key == Key::from_text("overview")).unwrap().1;
        let fills = row.style.fill.as_ref().unwrap();
        assert_eq!((fills.hover, fills.selected), (Some(rgba(36, 36, 36)), Some(rgba(20, 56, 74))));
        let rail = session_rail_entries(&model, &state);
        let letters = rail.iter().find(|(_, n)| model.sessions.iter().any(|s| session_key(s.id) == n.key)).unwrap();
        assert_eq!(letters.1.style.fill.as_ref().unwrap().selected, Some(rgba(20, 56, 74)));
        fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
        let tree = view(&model, &state);
        let panel = find(&tree, Key::from_text("sessions-panel")).unwrap();
        assert_eq!(panel.style.fill.as_ref().unwrap().normal, rgba(0, 0, 0));
    }
    /// The old hub's background jobs are open rows (`workspace.rs:440-445`): under "Open" after the tabs, before the
    /// "Sessions" band, with no header of their own, in the list and in the rail alike.
    /// The old hub shows the time of the last change at the end of an open row too (`workspace.rs:435`): the dot first,
    /// the time last; a saved row keeps its one time.
    #[test]
    fn an_open_row_shows_its_time_last_and_a_saved_row_its_one_time() {
        let mut model = Model::sample();
        let state = ViewState { sessions_open: true, ..ViewState::default() };
        let open = model.sessions.iter().position(|s| s.project_id == state.selected_project && s.live && s.status != Status::Gone && s.terminal.is_some()).unwrap();
        model.sessions[open].time = "5m".into();
        let entries = session_entries(&model, &state, &crate::ui::reorder::Lane::default());
        let row = &entries.iter().find(|(_, n)| n.key == session_key(model.sessions[open].id)).unwrap().1;
        let last = row.children.last().unwrap();
        let Kind::Leaf(Leaf::Text(spec)) = &last.kind else { panic!("the time last: {:?}", last.key) };
        assert_eq!((last.key, spec.spans[0].text.as_str()), (session_key(model.sessions[open].id).child_text("time"), "5m"));
        assert_eq!(row.children[0].children.iter().filter(|c| c.key == session_key(model.sessions[open].id).child_text("dot")).count(), 1, "the dot first");
        let saved = model.sessions.iter().find(|s| s.project_id == state.selected_project && !s.live && !s.time.is_empty()).unwrap();
        let row = &entries.iter().find(|(_, n)| n.key == session_key(saved.id)).unwrap().1;
        fn count(n: &Node, key: Key) -> usize { usize::from(n.key == key) + n.children.iter().map(|c| count(c, key)).sum::<usize>() }
        assert_eq!(count(row, session_key(saved.id).child_text("time")), 1, "one time");
    }
    #[test]
    fn the_background_jobs_stand_under_open_without_a_header() {
        let model = Model::sample();
        let state = ViewState { sessions_open: true, ..ViewState::default() };
        let jobs: Vec<Key> = model.background.iter().filter(|b| b.project_id == state.selected_project).map(|b| background_key(b.id)).collect();
        assert!(!jobs.is_empty(), "the sample has a job in the selected project");
        let open = model.sessions.iter().filter(|s| s.project_id == state.selected_project && s.live).count();
        for keys in [keys(&session_entries(&model, &state, &crate::ui::reorder::Lane::default())), keys(&session_rail_entries(&model, &state))] {
            assert!(!keys.contains(&Key::from_text("background-header")), "no header");
            let band = keys.iter().position(|k| *k == sessions_header_key()).unwrap();
            assert_eq!(keys[band - jobs.len()..band], jobs[..], "the jobs right before the Sessions band");
            assert_eq!(band - jobs.len(), 2 + open, "after the overview, the Open band and the open rows");
        }
    }
    /// The old hub's bands of the session column (`workspace.rs:486-495`, `:528-535`): its pictures alone, no words, the
    /// tooltips "Open sessions" and "Closed sessions"; both bands fold, with a highlight under the pointer.
    #[test]
    fn the_session_bands_are_the_old_pictures_with_their_tooltips() {
        let model = Model::sample();
        let entries = session_entries(&model, &ViewState::default(), &crate::ui::reorder::Lane::default());
        let key = Key::from_text("open-header");
        assert_eq!(band_picture(&entries, key).as_deref(), Some(crate::ui::theme_icons::SECTION_OPEN));
        assert_eq!(band_picture(&entries, sessions_header_key()).as_deref(), Some(crate::ui::theme_icons::SECTION_CLOSED));
        assert_eq!(label(&entries, key), None, "no words");
        let head = entries.iter().map(|(_, n)| n).find(|n| n.key == key).unwrap();
        assert!(head.behave.hover && head.behave.click && head.style.fill.as_ref().is_some_and(|f| f.hover.is_some()), "it folds, with a highlight");
        assert_eq!(head.behave.tooltip.as_deref(), Some("Open sessions"));
        // The folding band keeps its click and its highlight.
        let sessions = entries.iter().map(|(_, n)| n).find(|n| n.key == sessions_header_key()).unwrap();
        assert!(sessions.behave.click && sessions.behave.hover);
        assert_eq!(sessions.behave.tooltip.as_deref(), Some("Closed sessions"));
    }
    /// The tooltip of a session row is its first line (`workspace.rs:498`); a row shown by a name has Claude Code's title
    /// under it (`Model::titles`), so the title of a named conversation stays in sight.
    #[test]
    fn a_named_rows_tooltip_has_its_title_under_the_name() {
        let mut model = Model::sample();
        let (named, plain) = (model.sessions[0].clone(), model.sessions[1].clone());
        model.titles.insert(named.id, "Fix clipboard paste".into());
        let entries = session_entries(&model, &ViewState::default(), &crate::ui::reorder::Lane::default());
        let tip = |id: u64| entries.iter().map(|(_, n)| n).find(|n| n.key == session_key(id)).and_then(|n| n.behave.tooltip.clone());
        assert_eq!(tip(named.id), Some(format!("{}\nFix clipboard paste", named.name)));
        assert_eq!(tip(plain.id), Some(plain.name.clone()));
    }
    /// A session row is the old hub's (`workspace.rs:33`, `:526-545`): 58 px (the overview 44), no picture, the status
    /// mark first, the title bold (the overview's 16 px); a saved row keeps its time last.
    #[test]
    fn a_session_row_is_the_old_rows_shape_and_height() {
        let model = Model::sample();
        let state = ViewState { sessions_open: true, ..ViewState::default() };
        let entries = session_entries(&model, &state, &crate::ui::reorder::Lane::default());
        let get = |k: Key| entries.iter().find(|(_, n)| n.key == k).unwrap();
        let (h, overview) = get(Key::from_text("overview"));
        assert_eq!(*h, OVERVIEW_ROW_H);
        let title = |n: &Node| { let labels = n.children.iter().find(|c| c.key == n.key.child_text("labels")).unwrap(); let Kind::Leaf(Leaf::Text(s)) = &labels.children[0].kind else { panic!() }; (s.spans[0].weight, s.spans[0].size) };
        assert_eq!(title(overview), (700, 16.0));
        let live = model.sessions.iter().find(|s| s.project_id == 0 && s.live && s.status == Status::Done).unwrap();
        let (h, row) = get(session_key(live.id));
        assert_eq!(*h, SESSION_ROW_H);
        assert!(row.children.iter().all(|c| c.key != row.key.child_text("icon")), "no picture");
        assert_eq!(row.children[0].key, row.key.child_text("right"), "the mark first");
        assert!(row.children[0].children.iter().any(|c| c.key == row.key.child_text("dot")));
        assert_eq!(title(row), (700, 13.0));
        let saved = model.sessions.iter().find(|s| s.project_id == 0 && !s.live).unwrap();
        let (_, row) = get(session_key(saved.id));
        assert_eq!(row.children[0].key, row.key.child_text("mark"), "an empty place without a mark");
        assert_eq!(row.children.last().map(|c| c.key), Some(row.key.child_text("right")), "the time last");
    }
    /// The owner's "the sections jump when the column folds": the rail has the list's entries, keys and heights in the
    /// same order (the bands with their pictures, the fold of the runs as an empty place), for every fold of the column.
    #[test]
    fn the_session_rail_keeps_every_band_and_row_at_the_height_of_the_list() {
        let mut model = with_delegates();
        model.background.push(crate::ui::model::BgRow { id: 1, project_id: 0, name: "bg".into(), subtitle: String::new(), time: String::new(), status: Status::Working, job: "job".into() });
        let lane = crate::ui::reorder::Lane::default();
        for (sessions_open, delegates_open, open_folded, selected_project) in [(false, false, false, 0), (true, false, false, 0), (true, true, false, 0), (true, true, true, 0), (true, true, false, 39)] {
            let state = ViewState { sessions_open, delegates_open, open_folded, selected_project, ..ViewState::default() };
            let full: Vec<_> = session_entries(&model, &state, &lane).iter().map(|(h, n)| (*h, n.key)).collect();
            let rail: Vec<_> = session_rail_entries(&model, &state).iter().map(|(h, n)| (*h, n.key)).collect();
            assert_eq!(rail, full, "sessions open {sessions_open}, runs open {delegates_open}, open folded {open_folded}, project {selected_project}");
        }
        let state = ViewState { sessions_open: true, ..ViewState::default() };
        let rail = session_rail_entries(&model, &state);
        assert_eq!(band_picture(&rail, sessions_header_key()).as_deref(), Some(crate::ui::theme_icons::SECTION_CLOSED), "the band keeps its picture");
        let place = rail.iter().map(|(_, n)| n).find(|n| n.key == delegates_key()).unwrap();
        assert!(place.children.is_empty() && !place.behave.click, "the fold of the runs is an empty place in the rail");
        let overview = rail.iter().map(|(_, n)| n).find(|n| n.key == Key::from_text("overview")).unwrap();
        assert!(overview.children.is_empty() && !overview.behave.click, "so is the overview");
        // A session: its old letters in the dimmed colour and its status dot beside them.
        let s = model.sessions.iter().find(|s| s.project_id == 0 && s.live && s.status != Status::Gone).unwrap();
        let row = rail.iter().map(|(_, n)| n).find(|n| n.key == session_key(s.id)).unwrap();
        let Kind::Leaf(Leaf::Text(spec)) = &row.children[0].kind else { panic!("letters first") };
        assert_eq!((spec.spans[0].text.as_str(), spec.spans[0].color, spec.spans[0].weight), (crate::ui::widgets::abbreviation(&s.name).as_str(), rustam_style::Role::TextMuted.color(), 700));
        assert_eq!(row.children[1].key, session_key(s.id).child_text("dot"), "the dot beside the letters");
    }
    #[test]
    fn a_project_without_sessions_still_has_the_open_and_sessions_headings() {
        let mut model = Model::sample();
        model.sessions.clear();
        // Nor background jobs: they would stand under "Open" (`the_background_jobs_stand_under_open_without_a_header`).
        model.background.clear();
        let entries = session_entries(&model, &ViewState::default(), &crate::ui::reorder::Lane::default());
        let keys: Vec<_> = entries.iter().map(|(_, n)| n.key).collect();
        assert_eq!(keys[..3], [Key::from_text("overview"), Key::from_text("open-header"), sessions_header_key()]);
    }
    #[test]
    fn the_list_of_projects_ends_where_the_note_starts_and_the_note_ends_above_the_account_bar() {
        let mut model = Model::sample();
        model.note = Some("Could not read the registry: the file /home/someone/.config/rustam/projects.json holds a line that is no JSON at all, at line 1 column 1; nothing is written until it is repaired".into());
        let plain = rig(Model::sample()).ui.laid.get(PROJECT_SCROLL).unwrap().rect;
        let r = rig(model);
        let note = r.ui.laid.get(Key::from_text("registry-note")).unwrap().rect;
        let list = r.ui.laid.get(PROJECT_SCROLL).unwrap().rect;
        let strip = r.ui.laid.get(crate::ui::account::bar_key()).map(|s| s.rect.y).unwrap_or(r.ui.state.viewport.h);
        assert!(note.h > 0, "the note has the height the layout measured");
        assert_eq!(list.y, plain.y, "the list starts under the head with the note as without it, so folding moves no row");
        assert_eq!(list.y + list.h, note.y, "the list ends where the note starts");
        assert!(note.y + note.h <= strip, "and the note ends above the account bar: {} + {} > {strip}", note.y, note.h);
    }
    #[test]
    fn delegates_stand_under_their_fold_folded_and_an_open_one_stands_with_the_open_rows() {
        let model = with_delegates();
        let lane = crate::ui::reorder::Lane::default();
        let state = ViewState { sessions_open: true, ..ViewState::default() };
        let entries = session_entries(&model, &state, &lane);
        let ks = keys(&entries);
        let at = |k: Key| ks.iter().position(|x| *x == k);
        assert!(at(session_key(100)).is_none() && at(session_key(101)).is_none(), "folded: the saved runs are not listed");
        assert!(at(session_key(102)).unwrap() < at(Key::from_text("sessions-header")).unwrap(), "the open run stands with the open rows");
        assert!(at(session_key(12)).unwrap() < at(delegates_key()).unwrap(), "the fold comes after the saved conversations");
        assert_eq!(label(&entries, delegates_key()).as_deref(), Some("Delegate runs (2)"), "N counts the saved runs");
        let sign = |entries: &[(f32, Node)]| entries.iter().map(|(_, n)| n).find(|n| n.key == delegates_key()).and_then(chevron_in);
        assert_eq!(sign(&entries), Some(crate::ui::icons::Chevron::Unfold), "folded: the chevron to the end, before the words");
        let open = ViewState { delegates_open: true, sessions_open: true, ..ViewState::default() };
        let entries = session_entries(&model, &open, &lane);
        let ks = keys(&entries);
        assert_eq!(label(&entries, delegates_key()).as_deref(), Some("Delegate runs (2)"));
        assert_eq!(sign(&entries), Some(crate::ui::icons::Chevron::Down), "open: the chevron down");
        let fold = ks.iter().position(|k| *k == delegates_key()).unwrap();
        assert_eq!(&ks[fold + 1..fold + 3], &[session_key(100), session_key(101)], "open: the runs follow the fold");
        // No saved run: no fold. The sample (no delegates) and another project.
        assert!(!keys(&session_entries(&Model::sample(), &open, &lane)).contains(&delegates_key()));
        let other = ViewState { selected_project: 1, delegates_open: true, sessions_open: true, ..ViewState::default() };
        assert!(!keys(&session_entries(&model, &other, &lane)).contains(&delegates_key()));
    }
    /// The old hub's `header:sessions` (`workspace.rs:448-459`): folded, it hides the saved conversations and the fold of
    /// the delegates' runs (even an open fold), and they leave the ring and the rail; the open rows stay.
    #[test]
    fn the_sessions_header_folds_the_saved_rows_and_the_delegates_runs() {
        let model = with_delegates();
        let lane = crate::ui::reorder::Lane::default();
        let folded = ViewState { delegates_open: true, ..ViewState::default() };
        let ks = keys(&session_entries(&model, &folded, &lane));
        assert!(ks.contains(&sessions_header_key()) && ks.contains(&session_key(0)) && ks.contains(&session_key(102)));
        for id in [6, 12, 100, 101] { assert!(!ks.contains(&session_key(id)), "{id} is folded"); }
        assert!(!ks.contains(&delegates_key()), "no fold of the runs while \"Sessions\" is folded");
        let ring = session_ring(&model, &folded);
        assert!(ring.contains(&102) && ring.iter().all(|id| ![6, 12, 100, 101].contains(id)), "{ring:?}");
        assert!(!keys(&session_rail_entries(&model, &folded)).contains(&session_key(12)));
        let open = ViewState { sessions_open: true, ..ViewState::default() };
        assert_eq!(&session_ring(&model, &open)[ring.len()..], &[6, 12], "open: the saved rows follow the open ones");
        // A project with no saved conversation and no run has the header too (the old hub pushed it always).
        let bare = Model { sessions: Vec::new(), ..model };
        assert!(keys(&session_entries(&bare, &open, &lane)).contains(&sessions_header_key()));
    }
    #[test]
    fn a_click_on_sessions_and_the_script_step_fold_it_and_another_project_keeps_it() {
        assert!(matches!(parse_script("sessions-toggle").unwrap()[..], [ScriptAction::SessionsToggle]));
        let mut r = rig(with_delegates());
        r.ui.state.sessions_open = false;
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(session_key(12)).is_none());
        press(&mut r, sessions_header_key(), 0x110);
        assert!(r.ui.state.sessions_open && r.ui.laid.get(session_key(12)).is_some() && r.ui.laid.get(delegates_key()).is_some());
        press(&mut r, sessions_header_key(), 0x110);
        assert!(!r.ui.state.sessions_open && r.ui.laid.get(session_key(12)).is_none() && r.ui.laid.get(delegates_key()).is_none());
        r.ui.run_script(ScriptAction::SessionsToggle, &mut r.cx);
        assert!(r.ui.state.sessions_open && r.ui.laid.get(session_key(12)).is_some());
        r.ui.run_script(ScriptAction::SelectProject(1), &mut r.cx);
        assert!(r.ui.state.sessions_open, "the fold is the column's, not the project's (the old hub keeps it)");
    }
    /// RU-91 (s4lists): "Open" folds like the other headers — its open rows and the background jobs under them go, Ctrl+Tab
    /// walks none of them, a click or `open-toggle` brings them back, a script's step on an open row opens it first;
    /// a project with no session at all says "No sessions" under the bands (one with saved ones only does not).
    #[test]
    fn open_folds_like_the_other_headers_and_an_empty_project_says_no_sessions() {
        assert!(matches!(parse_script("open-toggle").unwrap()[..], [ScriptAction::OpenToggle]));
        let mut model = with_delegates();
        model.background.push(crate::ui::model::BgRow { id: 1, project_id: 0, name: "bg".into(), subtitle: String::new(), time: String::new(), status: Status::Working, job: "job".into() });
        let open_row = model.sessions.iter().find(|s| s.project_id == 0 && s.live).unwrap().id;
        let mut r = rig(model);
        assert!(r.ui.laid.get(session_key(open_row)).is_some() && r.ui.laid.get(background_key(1)).is_some());
        assert!(r.ui.laid.get(no_sessions_key()).is_none(), "a project with sessions has no such words");
        press(&mut r, open_header_key(), 0x110);
        assert!(r.ui.state.open_folded && r.ui.laid.get(session_key(open_row)).is_none() && r.ui.laid.get(background_key(1)).is_none(), "folded: no open row, no job");
        assert!(r.ui.laid.get(session_key(12)).is_some(), "the saved rows stay");
        assert!(!session_ring(&r.ui.model, &r.ui.state).contains(&open_row), "a folded row is not walked");
        press(&mut r, open_header_key(), 0x110);
        assert!(!r.ui.state.open_folded && r.ui.laid.get(session_key(open_row)).is_some());
        r.ui.run_script(ScriptAction::OpenToggle, &mut r.cx);
        assert!(r.ui.state.open_folded && r.ui.laid.get(session_key(open_row)).is_none());
        assert!(r.ui.unfold_for(open_row) && !r.ui.state.open_folded, "a step on an open row opens the fold first");
        r.ui.run_script(ScriptAction::SelectProject(39), &mut r.cx);
        let words = |entries: Vec<(f32, Node)>| entries.into_iter().find(|(_, n)| n.key == no_sessions_key()).and_then(|(_, n)| match n.kind { Kind::Leaf(Leaf::Text(spec)) => Some(spec.spans.iter().map(|s| s.text.as_str()).collect::<String>()), _ => None });
        assert_eq!(words(session_entries(&r.ui.model, &r.ui.state, &crate::ui::reorder::Lane::default())).as_deref(), Some("No sessions"));
        assert!(r.ui.laid.get(no_sessions_key()).is_some(), "the empty project's column says so");
        // Saved conversations only: no words, the rows are under "Sessions".
        let saved_only = Model { sessions: r.ui.model.sessions.iter().filter(|s| !s.live).cloned().collect(), background: Vec::new(), ..r.ui.model.clone() };
        let state = ViewState { sessions_open: false, ..ViewState::default() };
        assert_eq!(words(session_entries(&saved_only, &state, &crate::ui::reorder::Lane::default())), None);
    }
    /// "N open, M saved sessions" counts as the column groups: the delegates' saved runs are no saved sessions (the old
    /// hub's `workspace.rs:447`), an open run is open. Project 0 of the sample: 15 open rows (one a run), 2 saved.
    #[test]
    fn the_counts_leave_the_delegates_runs_out_of_the_saved_sessions() {
        fn counts(node: &Node) -> Option<String> {
            if node.key == Key::from_text("work-counts") && let Kind::Leaf(Leaf::Text(spec)) = &node.kind { return Some(spec.spans.iter().map(|s| s.text.as_str()).collect()); }
            node.children.iter().find_map(counts)
        }
        let model = with_delegates();
        let (open, saved, runs) = column_groups(&model, &ViewState::default());
        assert_eq!((open.len(), saved.len(), runs.len()), (15, 2, 2));
        assert_eq!(counts(&view(&model, &ViewState::default())).as_deref(), Some("15 open, 2 saved sessions"));
    }
    #[test]
    fn the_ring_and_the_rail_leave_folded_runs_out() {
        let model = with_delegates();
        let sessions = ViewState { sessions_open: true, ..ViewState::default() };
        let folded = session_ring(&model, &sessions);
        assert!(folded.contains(&102) && !folded.contains(&100) && !folded.contains(&101));
        let open = ViewState { delegates_open: true, sessions_open: true, ..ViewState::default() };
        assert_eq!(&session_ring(&model, &open)[folded.len()..], &[100, 101], "open: the runs end the ring");
        let rail = keys(&session_rail_entries(&model, &sessions));
        assert!(rail.contains(&session_key(102)) && !rail.contains(&session_key(100)));
    }
    #[test]
    fn a_click_on_the_fold_opens_and_folds_it_and_marks_only_the_session_column() {
        let mut r = rig(with_delegates());
        r.ui.rebuild(&mut r.cx);
        let panel = r.ui.laid.get(Key::from_text("sessions-panel")).unwrap().rect;
        r.cx.take_marks(Rect::new(0, 0, 1405, RIG_H));
        press(&mut r, delegates_key(), 0x110);
        assert!(r.ui.state.delegates_open && r.ui.laid.get(session_key(100)).is_some());
        let marks = r.cx.take_marks(Rect::new(0, 0, 1405, RIG_H));
        assert!(!marks.is_empty());
        for m in &marks { assert!(m.x0 >= panel.x && m.x1 <= panel.x + panel.w, "{m:?} is outside the session column {panel:?}"); }
        press(&mut r, delegates_key(), 0x110);
        assert!(!r.ui.state.delegates_open && r.ui.laid.get(session_key(100)).is_none());
    }
    #[test]
    fn a_run_opens_the_reader_has_the_saved_conversation_menu_and_stays_chosen_when_folded() {
        let mut r = rig(with_delegates());
        r.ui.run_script(ScriptAction::DelegatesToggle, &mut r.cx);
        press(&mut r, session_key(100), 0x110);
        assert_eq!(r.ui.state.selected_session, Some(100));
        assert_eq!(selected_reader(&r.ui.model, &r.ui.state).map(|(id, _)| id), Some(100), "the reader reads it");
        let labels = |r: &Rig| r.ui.menu.as_ref().map(|m| m.items.iter().map(|i| i.label).collect::<Vec<_>>());
        press(&mut r, session_key(100), 0x111);
        let run = labels(&r).expect("the run has a menu");
        r.ui.close_menu();
        r.ui.rebuild(&mut r.cx);
        press(&mut r, session_key(12), 0x111);
        assert_eq!(labels(&r), Some(run), "the menu of a saved conversation");
        r.ui.close_menu();
        r.ui.state.selected_session = Some(100);
        r.ui.run_script(ScriptAction::DelegatesToggle, &mut r.cx);
        assert_eq!(r.ui.state.selected_session, Some(100), "folding keeps the choice");
        assert_eq!(selected_reader(&r.ui.model, &r.ui.state).map(|(id, _)| id), Some(100), "and the work area");
    }
    #[test]
    fn another_project_folds_the_runs_and_the_script_has_the_step() {
        assert!(matches!(parse_script("delegates-toggle;search-delegates").unwrap()[..], [ScriptAction::DelegatesToggle, ScriptAction::SearchDelegates]));
        let mut r = rig(with_delegates());
        r.ui.run_script(ScriptAction::DelegatesToggle, &mut r.cx);
        assert!(r.ui.state.delegates_open);
        r.ui.run_script(ScriptAction::SelectProject(1), &mut r.cx);
        r.ui.run_script(ScriptAction::SelectProject(0), &mut r.cx);
        assert!(!r.ui.state.delegates_open, "coming back finds the fold folded");
    }
    /// At the narrowest full width the head of the session column is cut at the column's edge, as the old hub's `Clip`
    /// around its top row: the column stays `FULL_MIN` wide, the buttons keep their 40 px, and the "+" that does not fit
    /// is drawn only inside the column (before, it was drawn on over the divider).
    #[test]
    fn the_head_of_the_narrowest_session_column_is_cut_at_its_edge() {
        let mut r = rig(Model::sample());
        let dx = FULL_MIN - r.ui.state.shown_columns().1.shown();
        r.ui.run_script(ScriptAction::DragDivider(crate::ui::Side::Sessions, dx), &mut r.cx);
        let panel = r.ui.laid.get(Key::from_text("sessions-panel")).unwrap().rect;
        assert_eq!(panel.w, 62, "the column is not widened by its head");
        let plus = r.ui.laid.get(Key::from_text("new-session")).unwrap();
        assert_eq!((plus.rect.w, plus.rect.h), (34, 34), "the button keeps its size");
        assert!(plus.rect.x + plus.rect.w > panel.x + panel.w, "the test needs the button past the edge: {:?}", plus.rect);
        assert!(plus.clip.x + plus.clip.w <= panel.x + panel.w, "drawn past the column's edge: {:?} {panel:?}", plus.clip);
        // At a usual width nothing of the head is cut.
        r.ui.run_script(ScriptAction::DragDivider(crate::ui::Side::Sessions, 200.0), &mut r.cx);
        let plus = r.ui.laid.get(Key::from_text("new-session")).unwrap();
        assert_eq!(plus.clip.intersect(plus.rect), plus.rect);
    }
    /// The project column's head is cut at its edge the same way (the old hub's `Clip` at `sidebar.rs:206`): at 62 px the
    /// "+" and at 90 px the search field were drawn on over the divider.
    #[test]
    fn the_head_of_a_narrow_project_column_is_cut_at_its_edge() {
        let mut r = rig(Model::sample());
        for (width, key) in [(FULL_MIN, Key::from_text("new-project")), (90.0, crate::ui::search::field_key())] {
            let dx = width - r.ui.state.shown_columns().0.shown();
            r.ui.run_script(ScriptAction::DragDivider(crate::ui::Side::Projects, dx), &mut r.cx);
            let panel = r.ui.laid.get(Key::from_text("projects-panel")).unwrap().rect;
            assert_eq!(panel.w, width as i32, "the column is not widened by its head");
            let node = r.ui.laid.get(key).unwrap();
            assert!(node.rect.x + node.rect.w > panel.x + panel.w, "the test needs {key:?} past the edge: {:?}", node.rect);
            assert!(node.clip.x + node.clip.w <= panel.x + panel.w, "{key:?} drawn past the column's edge: {:?} {panel:?}", node.clip);
        }
        r.ui.run_script(ScriptAction::DragDivider(crate::ui::Side::Projects, 200.0), &mut r.cx);
        let plus = r.ui.laid.get(Key::from_text("new-project")).unwrap();
        assert_eq!(plus.clip.intersect(plus.rect), plus.rect, "at a usual width nothing of the head is cut");
    }
    /// B3 of the critic 26.11: a narrow window gives way in one order — the right panel to its least, then the columns
    /// (sessions first) to the least at which their names still read, then the panel does not stand — and the owner's
    /// widths come back whole when the window is wide again.
    #[test]
    fn a_narrow_window_gives_way_panel_first_then_the_columns_to_their_readable_least_then_the_panel_goes() {
        use super::super::ask::{MIN_WIDTH, WIDTH};
        let mut state = ViewState { ask_open: true, ask_width: WIDTH, bar_least: 250.0, column_least: [120.0, 100.0], ..ViewState::default() };
        let owner = (state.projects_column(), state.sessions_column());
        let at = |state: &mut ViewState, w: i32| { state.viewport.w = w; let room = state.room(); (room.projects.width, room.sessions.width, room.ask) };
        assert_eq!(at(&mut state, 1400), (234.0, 173.0, WIDTH), "room for all: the owner's widths");
        assert_eq!(at(&mut state, 1100), (234.0, 173.0, WIDTH), "the work area above its least takes what is left");
        let (p, s, ask) = at(&mut state, 1000);
        assert!((p, s) == (234.0, 173.0) && (MIN_WIDTH..WIDTH).contains(&ask), "the panel gives first: {ask}");
        assert_eq!(at(&mut state, 900), (234.0, 161.0, MIN_WIDTH), "then the sessions column, the panel at its least");
        assert_eq!(at(&mut state, 760), (155.0, 100.0, MIN_WIDTH), "the sessions column stops at its readable least, then the projects");
        assert!(state.work_width_px() >= 250, "the work area keeps what its bar needs: {}", state.work_width_px());
        assert_eq!(at(&mut state, 700), (234.0, 173.0, 0.0), "the columns at their least leave no room: the panel goes, the columns are whole");
        assert!(!state.ask_stands() && state.ask_open, "not standing is not the owner's close");
        assert!(state.work_width_px() >= MIN_WORK as i32);
        assert_eq!(at(&mut state, 1400), (234.0, 173.0, WIDTH), "wide again: everything as the owner left it");
        assert_eq!((state.projects_column(), state.sessions_column()), owner, "the saved widths never changed");
        // A column the owner narrowed below its readable least keeps his width: it neither grows nor gives.
        state.session_width = 80.0;
        assert_eq!(at(&mut state, 760).1, 80.0);
        // A rail does not give.
        state.session_width = 173.0; state.session_folded = true;
        assert_eq!(at(&mut state, 760).1, 173.0);
        assert_eq!(state.shown_columns().1.shown(), super::super::columns::RAIL);
    }
    /// The lead's decision (26.11, w6-cols3): the bar over the terminal keeps room for all its buttons with the right panel
    /// closed too. With the live window's measures (bar 280, columns 146/128) at 640 the work area is at least the bar's,
    /// the columns giving to their readable least; before, it was 220 px and «Reports» fell off the bar.
    #[test]
    fn without_the_panel_the_work_area_keeps_what_its_bar_needs() {
        let mut state = ViewState { bar_least: 280.0, column_least: [146.0, 128.0], viewport: SizePx { w: 640, h: 700 }, ..ViewState::default() };
        let room = state.room();
        assert!(state.work_width_px() >= 280, "{} {room:?}", state.work_width_px());
        assert!(!room.projects.folded && !room.sessions.folded && room.sessions.width >= 128.0 && room.projects.width >= 146.0, "the columns at their readable least: {room:?}");
        state.viewport.w = 1400;
        assert_eq!(state.shown_columns(), (state.projects_column(), state.sessions_column()), "wide: the owner's widths");
    }
    /// A panel the owner asked for (`ask_insist`) stands in any window: after the columns at their readable least the
    /// project column folds, then the session column, then the work area goes to `MIN_WORK`; the owner's columns are
    /// never changed, and without his asking the panel gives way as before.
    #[test]
    fn a_panel_the_owner_asked_for_stands_the_project_column_folding_then_the_sessions_then_the_work_area() {
        use super::super::ask::MIN_WIDTH;
        use super::super::columns::RAIL;
        let mut state = ViewState { ask_open: true, ask_insist: true, bar_least: 280.0, column_least: [146.0, 128.0], ..ViewState::default() };
        let owner = (state.projects_column(), state.sessions_column());
        let at = |state: &mut ViewState, w: i32| { state.viewport.w = w; let r = state.room(); (r.projects.folded, r.sessions.folded, r.sessions.width, r.ask) };
        assert_eq!(at(&mut state, 900), (false, false, 131.0, MIN_WIDTH), "the columns give first: {:?}", state.room());
        assert_eq!(at(&mut state, 760), (true, false, 173.0, MIN_WIDTH), "then the project column folds; the sessions are whole again");
        assert_eq!(at(&mut state, 640), (true, true, 173.0, 241.0), "then the session column folds too");
        assert!(state.work_width_px() >= 280, "the work area keeps its bar: {}", state.work_width_px());
        state.bar_least = 400.0;
        assert_eq!(at(&mut state, 640).3, MIN_WIDTH, "a longer bar: the work area goes to its least last");
        assert!(state.work_width_px() >= MIN_WORK as i32, "{}", state.work_width_px());
        assert_eq!(state.shown_columns().0.shown(), RAIL);
        state.bar_least = 280.0;
        state.ask_insist = false;
        assert_eq!(at(&mut state, 760), (false, false, 173.0, 0.0), "opened by itself: the panel gives way, nothing folds");
        state.ask_insist = true;
        assert_eq!(at(&mut state, 1400), (false, false, 173.0, super::super::ask::WIDTH), "wide: the owner's widths");
        assert_eq!((state.projects_column(), state.sessions_column()), owner, "the owner's columns never changed");
    }
    /// Without the right panel the columns give to their readable least first, then the project column folds, then the
    /// session column (the lead's decision 26.11, w6-cols3: the same order as for a panel the owner asked for).
    #[test]
    fn without_the_panel_the_columns_give_to_their_readable_least_then_fold_projects_then_sessions() {
        use super::super::columns::RAIL;
        let mut state = ViewState { project_width: 400.0, session_width: 300.0, column_least: [120.0, 100.0], viewport: SizePx { w: 640, h: 700 }, ..ViewState::default() };
        let room = state.room();
        assert_eq!((room.projects.width, room.sessions.width, room.ask), (330.0, 100.0, 0.0));
        state.column_least = [300.0, 300.0];
        let room = state.room();
        assert_eq!((room.projects, room.sessions.width), (Column { width: 400.0, folded: true }, 300.0), "the readable least is not enough: the project column folds");
        state.bar_least = 400.0;
        let room = state.room();
        assert!(room.projects.folded && room.sessions.folded, "a longer bar: the session column folds too: {room:?}");
        assert_eq!(state.work_width_px(), 640 - 2 * (RAIL + DIVIDER) as i32, "both rails: the work area takes what is left");
        assert_eq!((state.projects_column(), state.sessions_column()), (Column { width: 400.0, folded: false }, Column { width: 300.0, folded: false }), "the owner's columns never changed");
        state.bar_least = 0.0;
        assert!(state.squeezed());
        state.viewport.w = 1400;
        assert!(!state.squeezed(), "a wide window measures nothing");
    }
    /// The lead's decision (26.11, w7-misc3): «›» on a rail the window's room folded did nothing. It is the owner's
    /// asking: the column opens at its least and the other column folds instead; when even that leaves the work area
    /// too narrow, nothing changes and the rail's tooltip says why.
    #[test]
    fn the_unfold_of_a_rail_the_room_folded_keeps_it_open_and_folds_the_other_column() {
        use super::super::Side;
        let mut state = ViewState { project_width: 400.0, session_width: 300.0, column_least: [300.0, 300.0], viewport: SizePx { w: 640, h: 700 }, ..ViewState::default() };
        let room = state.room();
        assert!(room.projects.folded && !room.sessions.folded, "the room folded the projects: {room:?}");
        assert!(state.rail_opens(Side::Projects));
        state.kept_open = Some(Side::Projects);
        let room = state.room();
        assert!(!room.projects.folded && room.projects.width >= 300.0 && room.sessions.folded, "kept open at its least, the sessions fold: {room:?}");
        assert!(state.work_width_px() >= MIN_WORK as i32, "{}", state.work_width_px());
        assert_eq!((state.projects_column(), state.sessions_column()), (Column { width: 400.0, folded: false }, Column { width: 300.0, folded: false }), "the owner's columns never changed");
        // a column too wide at its least for any room: the «›» cannot open it and says why
        state.kept_open = None;
        state.column_least = [500.0, 300.0];
        assert!(state.room().projects.folded && !state.rail_opens(Side::Projects));
        let tip = |state: &ViewState| {
            let tree = view_with(&Model::sample(), state, None, Chrome::default());
            fn find(n: &Node, k: Key) -> Option<String> { if n.key == k { return n.behave.tooltip.clone(); } n.children.iter().find_map(|c| find(c, k)) }
            find(&tree, Key::from_text("fold-projects")).expect("the rail's «›»")
        };
        assert_eq!(tip(&state), "The window is too narrow to show the project list");
        // kept open, a window that narrows further folds it too, last
        state.kept_open = Some(Side::Projects);
        let room = state.room();
        assert!(room.projects.folded && room.sessions.folded, "{room:?}");
        state.column_least = [300.0, 300.0];
        state.kept_open = None;
        assert_eq!(tip(&state), "Show project list");
    }
    /// The heads' two buttons are one 34 px square each with its picture in the middle (the owner 3.12: a 40×40 toggle
    /// beside a 34×40 "+" hovered unevenly), centred in the head's height, and every item of a head is 6 px from the
    /// next (`gtk::Box` spacing 6): the toggle to the "+", the "+" to the search field and to the label "Sessions".
    #[test]
    fn the_heads_buttons_are_equal_squares_six_px_apart() {
        let r = rig(Model::sample());
        let rect = |k: Key| r.ui.laid.get(k).unwrap_or_else(|| panic!("{k:?} is not laid out")).rect;
        let gap = |a: Key, b: Key| rect(b).x - (rect(a).x + rect(a).w);
        for (fold, plus) in [("fold-projects", "new-project"), ("fold-sessions", "new-session")] {
            let (fold, plus) = (Key::from_text(fold), Key::from_text(plus));
            for button in [fold, plus] {
                let (b, glyph) = (rect(button), rect(button.child_text("label")));
                assert_eq!((b.w, b.h), (34, 34), "{button:?}");
                assert!(((glyph.x + glyph.w / 2) - (b.x + b.w / 2)).abs() <= 1, "{button:?}: the glyph in the middle, {glyph:?} in {b:?}");
                assert!(((glyph.y + glyph.h / 2) - (b.y + b.h / 2)).abs() <= 1, "{button:?}: the glyph in the middle, {glyph:?} in {b:?}");
            }
            assert_eq!(rect(fold).y, rect(plus).y, "{fold:?} and {plus:?} on one line");
            assert_eq!(gap(fold, plus), 6, "{fold:?} to {plus:?}");
        }
        assert_eq!(gap(Key::from_text("new-project"), crate::ui::search::field_key()), 6, "the + to the search field");
        assert_eq!(gap(Key::from_text("new-session"), Key::from_text("sessions-label")), 6, "the + to the label");
        assert_eq!(rect(Key::from_text("sessions-label")).w, 53, "the label keeps its width: nothing between it and the ring");
    }
}

#[cfg(test)]
mod header_tip_tests {
    use super::*;

    fn tip(node: &Node, key: Key) -> Option<String> {
        if node.key == key { return node.behave.tooltip.clone(); }
        node.children.iter().find_map(|c| tip(c, key))
    }

    #[test]
    fn the_column_head_buttons_carry_the_old_hubs_tooltips_not_their_glyphs() {
        let model = Model::sample();
        let root = view(&model, &ViewState::default());
        let at = |k: &str| tip(&root, Key::from_text(k));
        assert_eq!(at("new-session").as_deref(), Some("New session (Ctrl+N)"));
        assert_eq!(at("new-project").as_deref(), Some("New project (Ctrl+Shift+N)"));
        assert_eq!(at("fold-projects").as_deref(), Some("Hide project list"));
        assert_eq!(at("fold-sessions").as_deref(), Some("Hide session list"));
        let folded = ViewState { project_folded: true, session_folded: true, ..ViewState::default() };
        let root = view(&model, &folded);
        assert_eq!(tip(&root, Key::from_text("fold-projects")).as_deref(), Some("Show project list"));
        assert_eq!(tip(&root, Key::from_text("fold-sessions")).as_deref(), Some("Show session list"));
    }
}
