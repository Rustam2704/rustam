//! How the window folds as it narrows: one rule from the window's width (`ViewState::room`), derived anew for every
//! layout and never written as the owner's choice. The work area — the chosen session's terminal, or the reader — is what
//! stays; the parts around it give way in this order, each step taken only when the one before was not enough to keep the
//! work area as wide as its bar needs (`ViewState::work_least`):
//! 1. the right panel narrows to its least, then the columns narrow to their readable least (`ViewState::room_with`);
//! 2. a panel that opened by itself stops standing (its button in the bar shows it); one the owner asked for makes the
//!    columns fold to their rails for it, then leaves the side of the work area and lies over it, under the tab's bar
//!    whose button closes it as beside (`over`);
//! 3. the columns fold to their rails, the project column first (`room_with`);
//! 4. the bar over the terminal gives way in its own order (`BarLadder`): its name is cut with "…" down to its first
//!    letters kept readable (`bar::NAME_KEPT`), then its secondary buttons (copy, file, folder, rename) go into its «⋯»
//!    list one by one from the last (`BarFit::Out`), the panel buttons keeping their words; only then do the panel
//!    buttons become icons (`BarFit::Icons`) and the name is cut on to its first letters;
//! 5. the columns hide behind one handle at the window's left edge, which opens them over the work area (`hidden`);
//! 6. the bar keeps the name and puts every button into its «⋯» list (`BarFit::More`).
//!    The bar's own steps (4, 6) are one ladder of widths measured from the bar's nodes, `BarLadder`.
//!
//! The notice lane over the window and the draft strip under it cut their words with "…" at any width.
use crate::i18n::tr;
use rustam_tree::{Align, Behave, Color, Edges, Fills, Key, Kind, Node};
use super::columns::{Column, DIVIDER, HANDLE, MIN_WORK};
use super::view::{Room, ViewState};
use super::widgets::{TOP_H, fill, fixed, icon_button};

/// How much of its buttons the bar over the work area shows whole (`Room::bar`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum BarFit {
    /// Every button with its words.
    #[default]
    Labels,
    /// The last `n` (1 to `bar::Tool::ICONS.len()`) of the four secondary buttons (copy, file, folder, rename) are items of
    /// the list «⋯» opens; the right panels' buttons keep their words.
    Out(u8),
    /// The right panels' buttons as icons («Questions» is «?» with its count), every secondary button in the list «⋯»
    /// (a bar that has them); the name is cut on to its first letters before the next step.
    Icons,
    /// The name and «⋯»: every button is an item of the list «⋯» opens.
    More,
}
impl BarFit {
    /// The bar shows «⋯» (some of its buttons are in its list).
    pub fn has_more(self) -> bool { self != BarFit::Labels }
    /// How many of the secondary buttons the bar still shows of `all`.
    pub fn tools_shown(self, all: usize) -> usize {
        match self { BarFit::Labels => all, BarFit::Out(n) => all.saturating_sub(usize::from(n)), BarFit::Icons | BarFit::More => 0 }
    }
}

/// What the bar over the terminal needs, in logical px, for each step of its shrink (`BarFit`), measured once from the
/// bar's own nodes (`Ui::right_least`); `ViewState::bar_fit` is a pure function of it and of the work area's width. The
/// order of the steps is the order the bar gives way in: the name down to its first `bar::NAME_KEPT` letters, then the
/// secondary buttons from the last, the panel buttons keeping their words while there is any of those to give; then the
/// panel buttons' words and the name on to its first letters; then everything but the name and «⋯».
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BarLadder {
    /// Everything with its words, the name cut to its kept letters (`bar::NAME_KEPT`) at most.
    pub labels: f32,
    /// One, two, three, four secondary buttons in the list «⋯», the panel buttons with their words, the name as at `labels`.
    pub out: [f32; 4],
    /// The panel buttons as icons, all four secondary buttons in the list, the name cut to its first letters: the least the
    /// bar keeps its panel buttons and Close in.
    pub cut: f32,
}
impl BarLadder {
    /// A bar that only has two steps, words and icons, and below them «⋯» (the reader's bar, a tab with no bar).
    pub fn flat(labels: f32, icons: f32) -> Self { Self { labels, out: [labels; 4], cut: icons } }
    /// The step the bar takes in a work area `work` wide: the first of the steps in the order it gives way in that fits.
    pub fn fit(&self, work: f32) -> BarFit {
        if work >= self.labels { return BarFit::Labels; }
        for (i, need) in self.out.iter().enumerate() { if work >= *need { return BarFit::Out(i as u8 + 1); } }
        if work >= self.cut { BarFit::Icons } else { BarFit::More }
    }
}

impl ViewState {
    /// The steps 2, 4, 5 and 6 of the rule (see the module) over what `room_with` gave: the panel's place, whether the
    /// columns hide, the bar's fit. `room` is `room_with`'s answer; the columns it gives stand unless they hide.
    pub(super) fn fit_room(&self, mut room: Room, column_least: [f32; 2]) -> Room {
        // A panel the owner asked for that the window gave no room beside the work area lies over it; one that opened by
        // itself does not stand there, its button in the bar shows it (the lead's decision 26.11, w5-cols2).
        room.over = self.ask_open && self.ask_insist && room.ask <= 0.0;
        let icons = self.bar_icons;
        let rails = (self.projects_hidden || room.projects.folded) && room.sessions.folded;
        let mut work = self.beside_work(&room);
        if rails && work < icons.max(MIN_WORK) {
            room.hidden = true;
            // Nothing stands beside a work area this narrow: a panel there lies over it.
            room.over |= room.ask > 0.0;
            (room.projects, room.sessions) = self.over_columns(column_least);
            work = self.logical_width() - HANDLE - DIVIDER;
        }
        room.bar = self.bar_ladder.fit(work);
        if room.over { room.ask = work.max(0.0); }
        room
    }
    /// The work area's logical width with the columns and a panel beside it as `room` places them.
    fn beside_work(&self, room: &Room) -> f32 {
        let projects = if self.projects_hidden { 0.0 } else { room.projects.shown() + DIVIDER };
        let ask = if room.ask > 0.0 && !room.over { room.ask + DIVIDER } else { 0.0 };
        self.logical_width() - projects - room.sessions.shown() - DIVIDER - ask
    }
    /// The columns as the handle shows them over the work area (`Room::hidden`): the owner's widths where they fit the
    /// area right of the handle, else narrowed to their readable least and folded in the order of `room_with`.
    fn over_columns(&self, column_least: [f32; 2]) -> (Column, Column) {
        let area = self.logical_width() - HANDLE - DIVIDER;
        let dividers = if self.projects_hidden { DIVIDER } else { 2.0 * DIVIDER };
        let readable = column_least.map(|least| least.max(super::columns::FULL_MIN));
        let mut folded = (self.projects_column(), self.sessions_column());
        loop {
            let (p, s) = folded;
            let columns = s.shown() + if self.projects_hidden { 0.0 } else { p.shown() };
            let (p, s, short) = self.give(p, s, columns - (area - dividers), readable);
            match self.fold_next(folded, None).filter(|_| short > 0.0) {
                Some(next) => folded = next,
                None => return (p, s),
            }
        }
    }
}

/// The handle's button, which opens the hidden columns over the work area and closes them.
pub fn handle_key() -> Key { Key::from_text("columns-handle") }
/// What lies beside the columns over the work area: a click on it closes them.
pub fn scrim_key() -> Key { Key::from_text("columns-scrim") }
/// The strip at the window's left edge that stands for the hidden columns (`Room::hidden`): the button at the height of
/// the column heads, lit while the columns stand over the work area.
pub fn handle(open: bool) -> Node {
    let mut button = super::theme_icons::with_symbol(icon_button(handle_key(), "»"), "sidebar-show-symbolic");
    button.size.w = fixed(26.0); button.size.h = fixed(26.0); button.style.radius = 4.0;
    button.style.fill = Some(super::widgets::toggle_fill(open));
    button.behave.tooltip = Some(if open { tr("Hide projects and sessions") } else { tr("Show projects and sessions") }.into());
    let mut strip = Node::new(Key::from_text("columns-handle-strip"), Kind::Col);
    strip.size.w = fixed(HANDLE); strip.size.h = fill();
    strip.flex.align = Align::Center;
    strip.style.padding = Edges { left: 0.0, top: (TOP_H - 26.0) / 2.0, right: 0.0, bottom: 0.0 };
    strip.style.fill = Some(Fills { normal: rustam_style::Role::Ground.color(), hover: None, pressed: None, disabled: None, selected: None });
    strip.children.push(button);
    strip
}
/// A divider that does not move: the line between parts whose widths are the fold's, not the owner's.
pub fn still(mut divider: Node) -> Node {
    divider.behave = Behave::default();
    divider
}
/// The open right panel over the work area (`Room::over`): under a tab's bar, whose button closes it as beside, over
/// everything else of the work area (a reader with its own head: the whole of it; the panel's «×» closes it). Its height
/// is `Ui::right_panel_h`.
pub fn over_work(mut content: Node, panel: Option<Node>) -> Node {
    let Some(panel) = panel else { return content };
    let stack = |under: Node| {
        let mut stack = Node::new(Key::from_text("work-over"), Kind::Stack);
        stack.size.w = fill(); stack.size.h = fill();
        stack.children = vec![under, panel];
        stack
    };
    if content.key != work_column_key() || content.children.len() < 2 { return stack(content); }
    let mut under = Node::new(Key::from_text("work-under-bar"), Kind::Col);
    under.size.w = fill(); under.size.h = fill();
    under.children = content.children.split_off(1);
    content.children.push(stack(under));
    content
}
/// The work area of a tab: its bar first (`bar::work_column`, `held_column`, `card_column`).
fn work_column_key() -> Key { Key::from_text("work-column") }
/// The work area with the hidden columns over it (`ViewState::columns_over`): the columns from its left edge as the room
/// gives them, their dividers still, and beside them a dimmed rest of the work area that closes them on a click.
/// The columns over the work area with the dimmed rest beside them (`with_columns_over`).
pub fn columns_over_key() -> Key { Key::from_text("columns-over") }
pub fn with_columns_over(work: Node, side: Vec<Node>) -> Node {
    let mut row = Node::new(columns_over_key(), Kind::Row);
    row.size.w = fill(); row.size.h = fill();
    row.children = side.into_iter().map(|n| if n.behave.drag { still(n) } else { n }).collect();
    let mut scrim = Node::new(scrim_key(), Kind::Col);
    scrim.size.w = fill(); scrim.size.h = fill();
    scrim.style.fill = Some(Fills { normal: Color { r: 0, g: 0, b: 0, a: 120 }, hover: None, pressed: None, disabled: None, selected: None });
    scrim.behave.click = true;
    scrim.behave.tooltip = Some(tr("Hide projects and sessions").into());
    row.children.push(scrim);
    let mut stack = Node::new(Key::from_text("columns-over-stack"), Kind::Stack);
    stack.size.w = fill(); stack.size.h = fill();
    stack.children = vec![work, row];
    stack
}

impl super::Ui {
    /// Before each layout, after the least widths are measured: what is open only while the fold shows it — the columns
    /// over the work area while they are hidden, the list «⋯» while the bar shows it — is closed when the room no longer
    /// shows it, so a wider window never comes back to it open.
    pub(super) fn fold_prepare(&mut self) {
        let room = self.state.room();
        if !room.hidden { self.state.columns_over = false; }
        if !room.bar.has_more() { self.state.bar_more = false; }
    }
    /// Escape: the columns over the work area and the list «⋯» close, the first of everything Escape does there. The state
    /// each key resets is the one the handle and «⋯» set (`fold_click`, `bar_click`). True when something closed.
    pub(super) fn fold_escape(&mut self) -> bool {
        let over = std::mem::take(&mut self.state.columns_over);
        let more = std::mem::take(&mut self.state.bar_more);
        over || more
    }
    /// The handle's button and the dimmed rest beside the open columns. `None`: not their key.
    pub(super) fn fold_click(&mut self, key: Key) -> Option<bool> {
        if key == handle_key() { self.state.columns_over = !self.state.columns_over; return Some(true); }
        if key == scrim_key() { self.state.columns_over = false; return Some(true); }
        None
    }
    /// The right panel's height, device px: the columns' (`ViewState::body_h`), less the tab's bar over it when it lies
    /// over a tab's work area (`over_work`), as `view.rs` chooses the work area: a terminal or its held screen, else a
    /// reader, else a dead tab's card.
    pub(super) fn right_panel_h(&self) -> i32 {
        let body = self.state.body_h();
        if !self.state.room().over { return body; }
        let card = || self.reader.row().is_none() && super::view::selected_row(&self.model, &self.state).is_some_and(|row| row.card.is_some());
        let bar = super::view::selected_screen(&self.model, &self.state).and_then(|_| super::view::selected_row(&self.model, &self.state)).is_some() || card();
        if bar { (body - rustam_tree::logical_px(super::bar::BAR_H, self.state.scale120)).max(0) } else { body }
    }
    /// The list «⋯» opens (`bar::more_branch`), when it is open and the bar shows «⋯» over a session's tab.
    pub(super) fn more_branch(&self, ask: Vec<Node>) -> Option<Node> {
        if !self.state.bar_more { return None; }
        let row = super::view::selected_row(&self.model, &self.state)?;
        let live = super::view::selected_terminal(&self.model, &self.state).is_some();
        let entry = row.terminal.as_deref().and_then(|id| self.state.bars.get(id));
        Some(super::bar::more_branch(row, entry, ask, live, self.state.room().bar))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustam_tree::SizePx;

    /// The steps of the bar of the tests below: its words need 420 with the name at its kept letters, then 420 (the first
    /// one out frees nothing: «⋯» takes its place), 390, 360 and 330 with one to four secondary buttons in «⋯» and the
    /// words kept, and 180 with the panel buttons as icons and the name cut to its first letters.
    const LADDER: BarLadder = BarLadder { labels: 420.0, out: [420.0, 390.0, 360.0, 330.0], cut: 180.0 };
    /// A window `w` points wide with a live bar whose words need 420 and its icons 330 (`LADDER`); `ask_open`: a panel
    /// the owner asked for is open.
    fn at(w: i32, ask_open: bool) -> ViewState {
        ViewState { viewport: SizePx { w, h: 800 }, bar_least: 420.0, bar_icons: 330.0, bar_ladder: LADDER, column_least: [150.0, 120.0], ask_open, ask_insist: ask_open, ..ViewState::default() }
    }

    /// The bar over the terminal gives way in its own order as its room shrinks: the name down to its kept letters, then
    /// the secondary buttons one by one into «⋯» with the panel buttons' words kept, then the words (and the name on to its
    /// first letters), then only the name and «⋯» stay; each step is taken at one width and never goes back as the room
    /// shrinks on.
    #[test]
    fn the_bar_gives_way_name_then_the_secondary_buttons_one_by_one_then_the_words_then_the_rest() {
        let steps = [(500.0, BarFit::Labels), (420.0, BarFit::Labels), (419.0, BarFit::Out(2)), (390.0, BarFit::Out(2)), (389.0, BarFit::Out(3)), (360.0, BarFit::Out(3)),
            (359.0, BarFit::Out(4)), (330.0, BarFit::Out(4)), (329.0, BarFit::Icons), (180.0, BarFit::Icons), (179.0, BarFit::More), (0.0, BarFit::More)];
        for (work, fit) in steps { assert_eq!(LADDER.fit(work), fit, "{work} points of room"); }
        let mut last = BarFit::Labels;
        for work in (0..=600).rev() { let fit = LADDER.fit(work as f32); assert!(fit >= last, "{work}: {fit:?} after {last:?}"); last = fit; }
        // The secondary buttons the bar still shows (of four), by step; none is left in the bar once the words go.
        let shown: Vec<_> = [BarFit::Labels, BarFit::Out(1), BarFit::Out(2), BarFit::Out(3), BarFit::Out(4), BarFit::Icons, BarFit::More].map(|f| f.tools_shown(4)).into();
        assert_eq!(shown, [4, 3, 2, 1, 0, 0, 0]);
        assert!(BarFit::Out(1).has_more() && BarFit::Icons.has_more() && BarFit::More.has_more() && !BarFit::Labels.has_more());
        // A bar with the two steps only (the reader's) goes from icons straight to «⋯».
        let flat = BarLadder::flat(300.0, 200.0);
        assert_eq!((flat.fit(300.0), flat.fit(250.0), flat.fit(199.0)), (BarFit::Labels, BarFit::Icons, BarFit::More));
    }
    fn work(state: &ViewState) -> f32 { state.work_width_px() as f32 }

    #[test]
    fn the_parts_give_way_in_one_order_as_the_window_narrows() {
        // Wide: everything at the owner's widths, the panel beside, the bar whole.
        let room = at(1500, true).room();
        assert!(!room.over && !room.hidden && room.ask == crate::ui::ask::WIDTH && room.bar == BarFit::Labels, "{room:?}");
        assert_eq!((room.projects, room.sessions), (at(1500, true).projects_column(), at(1500, true).sessions_column()));
        // The panel the owner asked for keeps its place beside: the project column folds for it…
        let room = at(900, true).room();
        assert!(!room.over && room.ask == crate::ui::ask::MIN_WIDTH && room.projects.folded && !room.sessions.folded && room.bar == BarFit::Labels, "{room:?}");
        // …then the session column, the bar putting its secondary buttons into «⋯» and keeping its words…
        let room = at(700, true).room();
        assert!(!room.over && room.ask == crate::ui::ask::MIN_WIDTH && room.projects.folded && room.sessions.folded && room.bar == BarFit::Out(4), "{room:?}");
        // …then it lies over the work area, as wide as it.
        let room = at(500, true).room();
        assert!(room.over && !room.hidden && matches!(room.bar, BarFit::Out(_)), "{room:?}");
        assert_eq!(room.ask, work(&at(500, true)), "the panel over the work area is as wide as it");
        // A panel that opened by itself does not stand where it has no room; the columns keep their widths.
        let room = ViewState { ask_insist: false, ..at(900, true) }.room();
        assert!(!room.over && room.ask == 0.0 && !room.projects.folded && room.bar == BarFit::Labels, "{room:?}");
        // Without a panel the columns fold to rails, the bar keeping its words while it can…
        let room = at(560, false).room();
        assert!(room.projects.folded && room.sessions.folded && !room.hidden && room.bar == BarFit::Labels, "{room:?}");
        // …then the bar's secondary buttons go into «⋯», its words kept…
        let room = at(470, false).room();
        assert!(!room.hidden && matches!(room.bar, BarFit::Out(_)), "{room:?}");
        // …then the columns hide behind the handle.
        let room = at(400, false).room();
        assert!(room.hidden && room.bar == BarFit::Out(3), "{room:?}");
        assert_eq!(work(&at(400, false)), 400.0 - HANDLE - DIVIDER);
        // At the narrowest the bar keeps its name and «⋯».
        let room = at(200, true).room();
        assert!(room.hidden && room.over && room.bar == BarFit::More, "{room:?}");
        assert_eq!(room.ask, 200.0 - HANDLE - DIVIDER);
    }

    #[test]
    fn every_width_keeps_the_work_area_inside_the_window_and_the_order_never_goes_back() {
        let mut last = (false, false, BarFit::Labels);
        for w in (200..=1500).rev() {
            let state = at(w, true);
            let room = state.room();
            let work = state.work_width_px();
            assert!(work > 0 && work <= w, "{w}: work {work}");
            // Each step stays taken as the window narrows on. Where the panel leaves the side of the work area, the
            // room it took comes back to the work area, and the bar may show more again.
            assert!(room.over >= last.0 && room.hidden >= last.1, "{w}: {room:?} after {last:?}");
            if (room.over, room.hidden) == (last.0, last.1) { assert!(room.bar >= last.2, "{w}: {room:?} after {last:?}"); }
            last = (room.over, room.hidden, room.bar);
            // What the bar shows fits the work area it is in.
            let need = match room.bar { BarFit::Labels => 420.0, BarFit::Out(n) => LADDER.out[usize::from(n) - 1], BarFit::Icons => LADDER.cut, BarFit::More => 0.0 };
            assert!(work as f32 >= need, "{w}: {room:?} in {work}");
            // The columns over the work area fit right of the handle.
            if room.hidden {
                let columns = room.projects.shown() + room.sessions.shown() + 2.0 * DIVIDER;
                assert!(columns <= w as f32 - HANDLE - DIVIDER, "{w}: {room:?}");
            }
        }
    }

    #[test]
    fn the_owners_widths_come_back_when_the_window_widens() {
        let mut state = at(1500, true);
        state.project_width = 300.0; state.session_width = 210.0; state.ask_width = 380.0;
        let owner = (state.projects_column(), state.sessions_column(), state.ask_width);
        for w in [1056, 900, 700, 500, 350, 200, 1500] { state.viewport.w = w; let _ = state.room(); }
        let room = state.room();
        assert_eq!((room.projects, room.sessions, room.ask), owner, "nothing of the fold was kept");
        assert!(!room.over && !room.hidden && room.bar == BarFit::Labels);
        assert_eq!((state.projects_column(), state.sessions_column(), state.ask_width), owner, "the owner's widths were never changed");
    }

    /// The whole way at 200 points with the sample's data: the handle opens the columns over the work area, a session
    /// chosen there closes them and fills the work area, «⋯» lists the bar's buttons inside the window and a click on one
    /// closes the list; wide again, the columns stand beside and nothing of the fold is left.
    #[test]
    fn at_200_points_the_handle_and_the_more_list_reach_everything_inside_the_window() {
        use crate::app::{Content, Cx, Size};
        use crate::wl::input::InputEvent;
        use super::super::{Ui, UiStats, bar, model::Model, view};
        fn click(ui: &mut Ui, cx: &mut Cx, key: Key) {
            let r = ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect;
            let (x, y) = (f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
            ui.event(InputEvent::PointerMove { x, y }, cx);
            ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
            ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, cx);
        }
        let inside = |ui: &Ui, key: Key| ui.laid.get(key).is_some_and(|i| i.rect.x >= 0 && i.rect.x + i.rect.w <= 200);
        let mut ui = Ui::new(Model::sample(), std::sync::Arc::new(UiStats::default()), std::sync::Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 200, h: 800 }, 120, &mut cx);
        assert!(ui.laid.get(Key::from_text("projects-panel")).is_none() && inside(&ui, handle_key()), "the columns hide behind the handle");
        click(&mut ui, &mut cx, handle_key());
        assert!(ui.state.columns_over, "the handle shows the columns over the work area");
        // A row the list shows whole.
        let seen = |ui: &Ui, key: Key| ui.laid.get(key).is_some_and(|i| i.rect.intersect(i.clip) == i.rect);
        let id = ui.model.sessions.iter().find(|s| s.project_id == ui.state.selected_project && seen(&ui, view::session_key(s.id))).expect("a session's row in view").id;
        let row = view::session_key(id);
        assert!(inside(&ui, row));
        click(&mut ui, &mut cx, row);
        assert_eq!(ui.state.selected_session, Some(id), "chosen");
        assert!(!ui.state.columns_over && ui.laid.get(row).is_none(), "a session chosen: the columns go back behind the handle");
        // The sample's live tab (the rig's `select-session 13`).
        ui.select_session(13, &mut cx);
        ui.rebuild(&mut cx);
        assert!(inside(&ui, view::TERM_VIEW) && inside(&ui, bar::more_key()), "the tab fills the work area, its bar keeps «⋯»");
        click(&mut ui, &mut cx, bar::more_key());
        let rename = bar::Tool::Rename.key();
        assert!(inside(&ui, bar::more_branch_key()) && inside(&ui, rename), "the list of the bar's buttons stands inside the window");
        click(&mut ui, &mut cx, rename);
        assert!(!ui.state.bar_more && ui.laid.get(bar::more_branch_key()).is_none(), "a click on an item is its button's and closes the list: {} {:?}", ui.state.bar_more, ui.dialog.is_some());
        ui.resize(Size { w: 1405, h: 800 }, 120, &mut cx);
        assert!(ui.laid.get(handle_key()).is_none() && ui.laid.get(row).is_some() && ui.laid.get(bar::more_key()).is_none(), "wide again: the columns beside, the bar whole");
    }

    /// Escape closes what the fold opened over the work area, the columns behind the handle and the bar's list «⋯», before
    /// anything else it does there; the state the handle and «⋯» set is the one it resets.
    #[test]
    fn escape_closes_the_columns_over_the_work_area_and_the_more_list() {
        use crate::app::{Content, Cx, Size};
        use crate::wl::input::{InputEvent, Modifiers};
        use super::super::{Ui, UiStats, bar, model::Model};
        fn escape(ui: &mut Ui, cx: &mut Cx) {
            let key = |pressed| InputEvent::Key { raw: 9, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: Modifiers::default(), pressed, repeat: false };
            ui.event(key(true), cx);
            ui.event(key(false), cx);
        }
        let mut ui = Ui::new(Model::sample(), std::sync::Arc::new(UiStats::default()), std::sync::Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 200, h: 800 }, 120, &mut cx);
        assert!(!ui.fold_escape(), "nothing open: nothing to close");
        ui.state.columns_over = true;
        ui.rebuild(&mut cx);
        assert!(ui.laid.get(Key::from_text("columns-over")).is_some(), "the columns stand over the work area");
        escape(&mut ui, &mut cx);
        assert!(!ui.state.columns_over && ui.laid.get(Key::from_text("columns-over")).is_none(), "Escape closed the columns");
        // The tab of the sample's live session: «⋯» opens its list, Escape closes it.
        ui.select_session(13, &mut cx);
        ui.rebuild(&mut cx);
        ui.state.bar_more = true;
        ui.rebuild(&mut cx);
        assert!(ui.laid.get(bar::more_branch_key()).is_some(), "the list stands");
        escape(&mut ui, &mut cx);
        assert!(!ui.state.bar_more && ui.laid.get(bar::more_branch_key()).is_none(), "Escape closed the list");
        // Both open: the first Escape closes the columns and the list in one; the state each is reset by is its own owner's.
        ui.state.columns_over = true; ui.state.bar_more = true;
        assert!(ui.fold_escape() && !ui.state.columns_over && !ui.state.bar_more);
    }

    #[test]
    fn a_work_area_without_a_bar_keeps_its_least_until_the_columns_hide() {
        let state = ViewState { viewport: SizePx { w: 330, h: 800 }, column_least: [150.0, 120.0], ..ViewState::default() };
        let room = state.room();
        assert!(room.projects.folded && room.sessions.folded && !room.hidden, "two rails leave {} ≥ MIN_WORK", state.work_width_px());
        let state = ViewState { viewport: SizePx { w: 300, h: 800 }, ..state };
        assert!(state.room().hidden, "{}", state.work_width_px());
    }
}
