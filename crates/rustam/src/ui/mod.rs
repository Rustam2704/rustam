pub mod data;
mod account;
mod ask;
mod report;
mod chat;
mod gallery;
mod attached;
pub use self::attached::Attached;
mod node_host;
mod bar;
mod memory;
mod permission;
mod notices;
mod caret;
mod field_mouse;
mod keyboard;
pub(crate) use keyboard::{Holder, Keyboard};
mod lines;
#[cfg(test)]
mod chrome_tests;
#[cfg(test)]
mod stamp_tests;
mod columns;
mod fold;
mod folders;
mod least;
mod icons;
mod theme_icons;
mod trust;
mod conversation;
mod delete;
mod close_all;
mod draft;
mod dialog;
mod foreign;
mod new_session;
mod new_project;
pub mod model;
mod commands;
mod launch;
mod menu;
mod overview;
mod painter;
mod picker;
mod paste;
mod icon_picker;
mod move_picker;
mod multisel;
mod selbar;
mod header_menu;
mod quick_ref;
mod reader;
mod read_select;
mod markdown;
mod registry;
mod reorder;
mod script;
pub use self::script::{PointerStep, Schedule, ScriptAction, parse_script};
#[cfg(test)]
use self::script::key_events;
mod search;
mod selection;
mod settings;
mod settings_dialog;
pub mod settings_style;
pub mod style_owner;
mod style_watch;
pub(crate) mod text;
mod toast;
pub mod update;
mod tooltip;
#[cfg(test)]
pub(crate) mod test_dir;
mod touch;
mod touch_text;
pub mod tray;
mod usage;
mod card_screen;
mod view;
mod widgets;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use crate::anim::{Players, RenderStats};
use calloop::LoopHandle;
use crate::app::{Canvas, Content, Cx, Rect, Size};
use crate::term::{Pane, Stats as TermStats};
use crate::wl::Win;
use crate::wl::input::{InputEvent, Modifiers};
use rustam_tree::{Action, Cursor, Key, KeyInput, Laid, Node, Outcome, Point, RectPx, SizePx, anim_rects, layout_with_state, paint, reconcile};
pub use self::commands::Inbox;
use self::data::{Data, initial_selection, stable_id};
use self::dialog::Dialog;
use self::menu::Menu;
use self::model::Model;
use self::columns::Column;
use self::painter::{CanvasPainter, app_rect, tree_rect};
use self::text::{LaidTexts, MeasureCache, TextMeasure};
use self::reader::READER_TOOLS;
use self::view::{DROP_TAB, FOREIGN_MONITOR, FOREIGN_READ, FOREIGN_SHOW, READER_SCROLL, RESUME_TAB, ViewState, background_key, TERM_VIEW, selected_reader, session_key, view_with};

#[derive(Default)]
pub struct UiStats {
    pub rebuilds: AtomicU64, pub layouts: AtomicU64, pub marked_area: AtomicU64,
    /// Events of each kind taken from the data sources, and full loads started.
    pub records: AtomicU64, pub gone: AtomicU64, pub bg_changed: AtomicU64, pub bg: AtomicU64, pub tasks: AtomicU64, pub loads: AtomicU64,
}
impl UiStats {
    pub fn counts(&self) -> (u64, u64, u64) { (self.rebuilds.load(Ordering::Relaxed), self.layouts.load(Ordering::Relaxed), self.marked_area.load(Ordering::Relaxed)) }
    /// records, gone, bg_changed, bg, tasks, loads
    pub fn events(&self) -> [u64; 6] { [&self.records, &self.gone, &self.bg_changed, &self.bg, &self.tasks, &self.loads].map(|c| c.load(Ordering::Relaxed)) }
}

/// The two side columns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side { Projects, Sessions }
/// A divider held by the pointer: the column as it stood and where the pointer went down (device pixels). `to` is where
/// the pointer went since the width was last applied and the time it went there: the pointer reports far more often than
/// the compositor shows frames, so the moves of one frame are kept here and the width is applied once, at the frame's tick
/// (`Ui::drag_tick`), not once per report.
#[derive(Clone, Copy, Debug)]
struct Drag { side: Side, start: Column, down_x: i32, to: Option<(i32, Instant)> }
/// A key combination the window keeps for itself, even when the terminal has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Chord { TogglePanel, Step(i32), Number(usize), FocusSearch, NewSession, NewProject, CloseSession, Quit, QuickReference, Draft }
fn chord(keysym: u32, unshifted: u32, mods: Modifiers) -> Option<Chord> {
    if mods.alt || mods.logo { return None; }
    match keysym {
        // As in the old hub: Ctrl+W closes the selected open session, Ctrl+Q quits.
        _ if mods.ctrl && !mods.shift && unshifted == 0x77 => Some(Chord::CloseSession),
        _ if mods.ctrl && !mods.shift && unshifted == 0x71 => Some(Chord::Quit),
        // As in the old hub: Ctrl+N a new session, Ctrl+Shift+N a new project.
        _ if mods.ctrl && !mods.shift && unshifted == 0x6e => Some(Chord::NewSession),
        _ if mods.ctrl && mods.shift && unshifted == 0x6e => Some(Chord::NewProject),
        _ if mods.ctrl && mods.shift && unshifted == 0x66 => Some(Chord::FocusSearch),
        // As in the old hub: Ctrl+Shift+R the "Quick reference" popup.
        _ if mods.ctrl && mods.shift && unshifted == 0x72 => Some(Chord::QuickReference),
        // Ctrl+Shift+D: the draft editor at the bottom of the window (`draft.rs`).
        _ if mods.ctrl && mods.shift && unshifted == 0x64 => Some(Chord::Draft),
        // The old hub's accelerators are exact: "F9" is not Shift+F9 and "<Control>1" is not Ctrl+Shift+1 — those go to
        // the program in the terminal.
        0xffc6 if !mods.ctrl && !mods.shift => Some(Chord::TogglePanel),
        0xff09 | 0xfe20 if mods.ctrl => Some(Chord::Step(if mods.shift || keysym == 0xfe20 { -1 } else { 1 })),
        _ if mods.ctrl && !mods.shift && (0x31..=0x39).contains(&unshifted) => Some(Chord::Number((unshifted - 0x31) as usize)),
        _ => None,
    }
}
/// What a click on a key did: the tree changed; the owner moved the selection (the terminal follows it, `sync_pane`);
/// the terminal of the chosen row takes the keyboard.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Clicked { changed: bool, by_owner: bool, refocus: bool }
impl Clicked { fn changed(changed: bool) -> Self { Self { changed, ..Self::default() } } }
/// One owner of clicked keys: `None` when the key is not its own (and nothing is done).
type ClickOwner = fn(&mut Ui, Key, &mut Cx) -> Option<Clicked>;
/// The owners of a clicked key, asked in this order; the first that knows the key takes the click. The order is the
/// window's: the dialog over everything, then the toast's button, the toast and the open menu (their keys are parsed as
/// in `--attach`, `node_host::Overlays::click`), the popups, the account and usage chrome above the overview, the
/// search, the rows of the lists, the reader, the window's fixed buttons, the bar and the toggles.
const CLICK_OWNERS: [ClickOwner; 26] = [
    |ui, key, cx| dialog::button_index(key).or_else(|| settings_dialog::question_button(key)).map(|k| Clicked::changed(ui.dialog_button(k, cx))),
    |ui, key, cx| ui.style_clicked(key, cx).map(Clicked::changed),
    |ui, key, _| dialog::field_index(key).map(|k| Clicked::changed(ui.dialog_field_clicked(k))),
    |ui, key, cx| (key == toast::toast_button_key()).then(|| Clicked::changed(ui.toast_button(cx))),
    |ui, key, cx| ui.overlay_click(key, cx).map(Clicked::changed),
    |ui, key, cx| ui.gallery_click(key, cx).map(Clicked::changed),
    |ui, key, cx| ui.icon_click(key, cx).map(Clicked::changed),
    |ui, key, cx| ui.move_click(key, cx).map(Clicked::changed),
    |ui, key, cx| ui.quick_click(key, cx).map(Clicked::changed),
    |ui, key, cx| ui.chrome_click(key, cx).map(Clicked::changed),
    |ui, key, cx| ui.overview_click(key, cx).map(Clicked::changed),
    |ui, key, cx| ui.ask_click(key, cx).map(Clicked::changed),
    |ui, key, cx| ui.draft_click(key, cx).map(Clicked::changed),
    |ui, key, cx| ui.permission_click(key, cx).map(Clicked::changed),
    |ui, key, cx| ui.notices_click(key, cx).map(Clicked::changed),
    |ui, key, cx| ui.search_click(key, cx).map(Clicked::changed),
    |ui, key, _| ui.folder_click(key).map(Clicked::changed),
    |ui, key, cx| ui.click_project(key, cx),
    |ui, key, cx| ui.selbar_click(key, cx).map(Clicked::changed),
    Ui::click_session,
    |ui, key, cx| ui.click_background(key, cx),
    |ui, key, cx| ui.reader_click(key, cx).map(Clicked::changed),
    |ui, key, cx| Fixed::from_key(key).map(|fixed| Clicked::changed(ui.click_fixed(fixed, cx))),
    |ui, key, _| ui.fold_click(key).map(Clicked::changed),
    |ui, key, cx| ui.bar_tool_click(key, cx).or_else(|| ui.bar_click(key, cx)).or_else(|| ui.memory_click(key, cx)).map(Clicked::changed),
    |ui, key, _| ui.click_toggle(key).map(Clicked::changed),
];
/// The window's own buttons with a fixed key (as `bar::Act::from_key`); what each does is `Ui::click_fixed`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fixed { ReaderTools, Overview, FoldProjects, FoldSessions, NewSession, NewProject, ForeignShow, ForeignMonitor, ForeignRead, ResumeTab, DropTab, ReadTab, RegistryAside }
impl Fixed {
    const ALL: [Fixed; 13] = [Fixed::ReaderTools, Fixed::Overview, Fixed::FoldProjects, Fixed::FoldSessions, Fixed::NewSession, Fixed::NewProject, Fixed::ForeignShow, Fixed::ForeignMonitor, Fixed::ForeignRead, Fixed::ResumeTab, Fixed::DropTab, Fixed::ReadTab, Fixed::RegistryAside];
    fn name(self) -> &'static str {
        match self {
            Fixed::ReaderTools => READER_TOOLS, Fixed::Overview => "overview", Fixed::FoldProjects => "fold-projects", Fixed::FoldSessions => "fold-sessions",
            Fixed::NewSession => "new-session", Fixed::NewProject => "new-project", Fixed::ForeignShow => FOREIGN_SHOW, Fixed::ForeignMonitor => FOREIGN_MONITOR,
            Fixed::ForeignRead => FOREIGN_READ, Fixed::ResumeTab => RESUME_TAB, Fixed::DropTab => DROP_TAB, Fixed::ReadTab => view::READ_TAB,
            Fixed::RegistryAside => view::REGISTRY_ASIDE,
        }
    }
    fn from_key(key: Key) -> Option<Fixed> { Fixed::ALL.into_iter().find(|f| Key::from_text(f.name()) == key) }
}
impl Ui {
    fn click_project(&mut self, key: Key, cx: &mut Cx) -> Option<Clicked> {
        let (id, in_all) = view::project_of_key(&self.model, key)?;
        self.owner_chose();
        // The project lands on its remembered tab, the top running one or its overview (`open_project`); a tab it lands on
        // is the owner's choice as a clicked row is: its terminal takes the keyboard and the view (`sync_pane`).
        let opened = self.open_project(id, cx);
        if opened.is_some() { self.persist_project(); self.persist_tab(); }
        // The owner's pick between the project's two rows is the one marked (a new project starts unpicked: first row).
        let picked = std::mem::replace(&mut self.state.project_in_all, in_all) != in_all;
        Some(Clicked { changed: opened.is_some() || picked, by_owner: opened == Some(true), refocus: false })
    }
    fn click_session(&mut self, key: Key, cx: &mut Cx) -> Option<Clicked> {
        let (id, has_terminal) = self.model.sessions.iter().find(|s| session_key(s.id) == key).map(|s| (s.id, s.terminal.is_some()))?;
        // Ctrl and Shift tick rows and show nothing, as a plain click does while a set is there (the mode of selection);
        // a plain click without a set shows the row (`selection.rs`).
        let pick = self.pick_by_mods();
        let ticked = self.marks_pick(id, pick);
        if pick != selection::Pick::Show { return Some(Clicked::changed(ticked)); }
        self.owner_chose();
        // A saved conversation opens as its reader tab, as the old hub's history row (`read_saved`).
        let opened = self.read_saved(id);
        let moved = self.select_session(id, cx);
        let mut changed = moved || opened || ticked;
        if moved { self.persist_tab(); }
        // The hidden columns stood over the work area for this choice: the chosen tab takes their place (`fold.rs`).
        if std::mem::take(&mut self.state.columns_over) { changed = true; }
        // The row of the open reader chosen again: back from the previous transcript, or the file read again.
        else if self.reader.row() == Some(id) { changed |= self.reader_refresh(true, cx); }
        // The shown row clicked again: its tab takes the keyboard (its terminal, or its reader at the part it remembers).
        Some(Clicked { changed, by_owner: moved, refocus: (has_terminal || self.reader.row() == Some(id)) && self.state.selected_session == Some(id) })
    }
    fn click_background(&mut self, key: Key, cx: &mut Cx) -> Option<Clicked> {
        let id = self.model.background.iter().find(|b| background_key(b.id) == key).map(|b| b.id)?;
        // Choosing a background row is "Attach".
        self.owner_chose();
        Some(Clicked::changed(self.attach_background(id, cx)))
    }
    fn click_fixed(&mut self, fixed: Fixed, cx: &mut Cx) -> bool {
        match fixed {
            Fixed::ReaderTools => self.reader.tools(),
            Fixed::Overview => {
                self.owner_chose();
                let left = self.state.selected_session.is_some();
                self.reselect(cx, |s| { s.session = None; s.reading = None; });
                if left { self.persist_tab(); }
                left
            }
            Fixed::FoldProjects => { self.fold(Side::Projects); true }
            Fixed::FoldSessions => { self.fold(Side::Sessions); true }
            Fixed::NewSession => self.open_new_dialog(cx),
            Fixed::NewProject => self.open_new_project(cx),
            Fixed::ForeignShow => self.foreign_show(),
            Fixed::ForeignMonitor => self.foreign_monitor(),
            Fixed::ForeignRead => self.foreign_read(cx),
            Fixed::ResumeTab => self.resume_tab(cx),
            Fixed::DropTab => self.drop_tab(cx),
            Fixed::ReadTab => self.read_tab(cx),
            Fixed::RegistryAside => self.ask_set_aside(cx),
        }
    }
    /// The headers that fold: the four sections of the project column, the delegates, the sessions, the open ones.
    fn click_toggle(&mut self, key: Key) -> Option<bool> {
        if let Some(i) = (0..4).find(|i| Key::from_text("section").child_number(*i as u64) == key) { self.state.collapsed[i] = !self.state.collapsed[i]; self.persist_collapsed(); }
        else if key == view::delegates_key() { self.state.delegates_open = !self.state.delegates_open; }
        else if key == view::sessions_header_key() { self.state.sessions_open = !self.state.sessions_open; }
        else if key == view::open_header_key() { self.state.open_folded = !self.state.open_folded; }
        else { return None; }
        // A row under a section folded now is not listed any more: it leaves the set of ticked rows.
        self.marks_follow_model();
        Some(true)
    }
}

/// The terminal node of the visible tab. The window holds at most one; the session units own the sessions themselves.
struct Open { session: String, tree_id: u64, pane: Pane, placed: Option<(Rect, u32)> }

pub struct Ui {
    /// The window has the keyboard (from the compositor).
    win_focus: bool,
    /// What the terminal node was last told about its focus.
    pane_focus_told: bool,
    pub model: Model,
    pub state: ViewState,
    root: Node,
    laid: Laid,
    players: Players,
    measures: MeasureCache,
    /// The texts as the last paints laid them out (`text::LaidTexts`).
    painted: LaidTexts,
    stats: Arc<UiStats>,
    schedule: Schedule,
    started: Instant,
    data: Option<Data>,
    pub freeze_anim: bool,
    handle: Option<LoopHandle<'static, Win>>,
    term_stats: TermStats,
    pane: Option<Open>,
    /// What the nodes that went left for the next ones: the font, the last pictures of the sessions shown (`term::Shelf`).
    shelf: crate::term::Shelf,
    /// When the node asked to be woken (the loop has one exact-time slot, shared with the script).
    pane_due: Option<Instant>,
    /// Who inside the window has the keyboard: the one value, changed by `give_keys` (see `keyboard.rs`).
    keys: Holder,
    /// The holder the window was last laid out and its input method placed with (`sync_keys`).
    keys_told: Holder,
    /// The holder the window's nodes took the keyboard from in the press that is still going on (`give_keys`); none once
    /// the gesture ends or any key or press starts a new one.
    keys_left: Option<Holder>,
    /// A layer (popup, dialog) took the keyboard whole at the last end of an event, and the holder it will give back
    /// when it closes (`layer_gives_keys_back`).
    layer_open: bool,
    layer_back: Holder,
    /// A holder was named while the layer was open (a press in the terminal, a chord that opens a field, an item that
    /// starts a session): the layer that closes gives the keyboard to nobody over it.
    layer_touched: bool,
    /// The key whose press a layer took: its release is the layer's too, though the layer closed on the press, so the
    /// session never sees a release without its press.
    layer_key: Option<u32>,
    /// The pointer's way between the terminal and the tree: a held button's side, the node's fingers, whether the
    /// pointer was last the node's (the rules are `node_host::PointerRoute`'s, the same as in `--attach`).
    route: node_host::PointerRoute,
    /// The finger outside the terminal, its glide and the time of the long touch (see `touch.rs`).
    touch: touch::Touch,
    /// The sideways swipe over the project list that steps the folder's tab (`folders.rs`).
    folder_swipe: folders::Swipe,
    /// The wheel's step of every scroll of the window: the terminal's (`node_host::WheelStep`).
    wheel_step: node_host::WheelStep,
    /// The state file, the launch of a session from "+" and the tab to return to (see `launch.rs`).
    link: launch::Link,
    /// Requests from the instance transport (filled by its source in the loop, taken in `wake`), and the commands
    /// taken from them that wait their turn: the queue is this window's own (see `commands.rs`).
    inbox: Option<commands::Inbox>,
    commands: std::collections::VecDeque<rustam_instance::Command>,
    /// The answers of the launches that wait until their commands are served (`commands.rs`).
    waiting: commands::Waiting,
    /// The environment the commands read (the install's folders, `Command::HandOver`): the process's own, a test's own.
    env: commands::Env,
    /// Which of the sessions the window attached to at its start are settled (`rustam_client::sessions::Attaching`): what
    /// `Content::ready` answers from.
    attaching: rustam_client::sessions::Attaching,
    /// The token of the last request that came with one, until the window has asked the compositor to raise itself.
    activation: Option<String>,
    /// The divider the pointer holds (set by the tree's `DragStart`, cleared by `DragEnd`).
    drag: Option<Drag>,
    /// Keys the window took (by scancode): their release is not the terminal's either.
    swallowed: Vec<u32>,
    /// The context menu that is open, if any: the only copy of that fact (see `menu.rs`).
    menu: Option<Menu>,
    /// "Send to a session": the live session selected last and the requests waiting for answers (`conversation.rs`).
    sending: conversation::Sending,
    /// The reader of the selected saved conversation: the only copy of that fact (see `reader.rs`).
    reader: reader::Host,
    /// The dialog that is open, if any: the only copy of that fact (see `dialog.rs`).
    dialog: Option<Dialog>,
    /// The toasts: the queue, the one shown and its time (see `toast.rs`).
    toasts: toast::Toasts,
    /// The grey notices of the lane: news of sessions the owner is not at (see `notices.rs`).
    notices: notices::Notices,
    /// The one owner of the project registry: the right to write and to delete, and the registry open for writing that
    /// every writer of the window goes through (see `registry.rs`).
    registry: registry::Gate,
    /// The field of the overview page that has the keyboard and the summaries Claude is writing (see `overview.rs`).
    overview: overview::Overview,
    /// The project the dialog made, until the model shows it (see `new_project.rs`).
    new_project: new_project::NewProject,
    /// The way to the system's folder chooser and back (see `picker.rs`).
    picker: picker::Picker,
    /// The icon chooser of "Icon…" and the file it waits for (see `icon_picker.rs`).
    icon_picker: icon_picker::IconPicker,
    /// The project chooser of "Move to project…" (see `move_picker.rs`).
    move_picker: move_picker::MovePicker,
    /// The deletion that waits for a session's end, and the stops of background jobs in flight (`delete.rs`).
    deleting: delete::Deleting,
    /// The closes asked where the tab's bar is not seen, and the sessions they found still running more (`close_all.rs`).
    close_all: close_all::CloseAll,
    /// Who asked each paste not answered yet: its answer goes there, not to whoever has the keyboard (`paste.rs`).
    pastes: paste::Askers,
    /// The "Quick reference" popup (see `quick_ref.rs`).
    quick: quick_ref::QuickRef,
    /// The sessions' questions to the owner and the panel that answers them (see `ask.rs`).
    questions: ask::Questions,
    /// The draft editor at the bottom of the window (see `draft.rs`).
    drafts: draft::Drafts,
    reports: report::Reports,
    /// The conversation of the shown session as messages, right of its terminal (see `chat.rs`).
    chat: chat::Chat,
    /// The batch of "Generate missing summaries" while it runs (see `header_menu.rs`).
    batch: Option<header_menu::Batch>,
    /// What the window takes from the hub's config (see `settings.rs`): the last load's, until the next one.
    settings: settings::Settings,
    /// The tray item asked for with `--tray` (until `attach` puts it up) and the one that is up (see `tray.rs`).
    tray_wanted: Option<rustam_tray::TrayConfig>,
    /// The desktop notifications of the asks for permission (`permission.rs`): what is posted, whether the live window posts
    /// them at all (`go_live`), and the sessions whose notification's "Show" was pressed, for `wake`.
    alerts: permission::Alerts,
    alerts_wanted: bool,
    alert_shows: permission::Shows,
    tray: Option<tray::Link>,
    /// The account bar and its menu: the only copy of that fact (see `account.rs`).
    account: account::Strip,
    /// The update row of the account menu and what stands behind it (see `update.rs`).
    update: update::Update,
    /// What was read of the usage limits and the window of them (see `usage.rs`).
    usage: usage::Usage,
    /// The picture of the last screen of the shown dead tab's card (`card_screen.rs`).
    card_screen: card_screen::CardScreen,
    /// The viewer of pictures and the pixels of the thumbnails the panels show (`gallery.rs`).
    gallery: gallery::Gallery,
    /// The hub's trash as the settings page shows it: who may empty it, the one count or emptying at work.
    trash: settings_dialog::Trash,
    /// This window gives the work slice its memory budget: it is the main window on the real folders (the one that
    /// holds the hub's name on the bus), never `--sample`, a test window or a copy. Given once, by `live_data`.
    limits_live: bool,
    /// The settings page while the question of "New style…" stands in its place: it comes back with what was pending
    /// (`Ui::reopen_settings`); a page opened from the menu drops it.
    settings_parked: Option<Box<settings_dialog::Page>>,
    /// What the budget the main window gives waits for: the first load of `config.toml` and the sessions' bus.
    budget_inputs: settings_dialog::BudgetInputs,
    /// What the window asked of the work slice (the budget it gave, or `None`: only watched), for the tests.
    #[cfg(test)]
    limits_asked: Vec<Option<rustam_proto::unit::MemoryLimits>>,
    /// The search field of the project column: the query and who has the keyboard (see `search.rs`).
    search: search::Search,
    /// The left button in the one-line fields of the window (see `field_mouse.rs`).
    fields: field_mouse::FieldMouse,
    /// The pinned row in the hand while it is dragged to a new place, and the place shown (see `reorder.rs`).
    reorder: reorder::Reorder,
    /// The pictures of the project badges, made at their first showing (see `icons.rs`).
    icons: icons::Cache,
    /// The tooltip that waits or is shown: the only copy of that fact (see `tooltip.rs`).
    tip: tooltip::Tip,
    /// The folders of the program: built once in `main`, handed from here to every part that reads or writes them.
    places: Arc<rustam_data::load::Places>,
    /// Which style the window is drawn in, the problems of its last load and the list of styles (see `style_owner.rs`).
    style_owner: style_owner::Owner,
}
impl Ui {
    /// A window that has the folders of the program in `places` (built once, in `main`): the one value every part of the
    /// window takes its folders from.
    pub fn with_places(places: Arc<rustam_data::load::Places>, model: Model, stats: Arc<UiStats>, render_stats: Arc<RenderStats>, script: Vec<ScriptAction>) -> Self {
        Self::with_places_at(places, model, stats, render_stats, script, crate::clock::now())
    }
    /// A test window: its folders are under a root that does not exist, so no test reads or writes the owner's folders.
    #[cfg(test)]
    pub fn new(model: Model, stats: Arc<UiStats>, render_stats: Arc<RenderStats>, script: Vec<ScriptAction>) -> Self {
        Self::new_at(model, stats, render_stats, script, Instant::now())
    }
    #[cfg(test)]
    pub fn new_at(model: Model, stats: Arc<UiStats>, render_stats: Arc<RenderStats>, script: Vec<ScriptAction>, now: Instant) -> Self {
        let places = Arc::new(rustam_data::load::Places::under(std::path::Path::new("/nonexistent/rustam-test")));
        Self::with_places_at(places, model, stats, render_stats, script, now)
    }
    /// The folders this window reads and writes.
    #[cfg(test)]
    pub fn places(&self) -> &Arc<rustam_data::load::Places> { &self.places }
    /// A test that has real folders of a test directory gives them here, before it uses the window.
    #[cfg(test)]
    pub(crate) fn set_places(&mut self, places: Arc<rustam_data::load::Places>) {
        self.link.hooks.plugin = launch::plugin_hook(&places, false);
        self.link.trusts.work = trust::work_for(places.clone());
        self.places = places;
    }
    /// The folders of a test's copy `root`, as the child process of a "copy" test is started with them (`XDG_*` and
    /// `RUSTAM_CLAUDE_DIR` under `root`).
    #[cfg(test)]
    pub(crate) fn copy_places(root: &std::path::Path) -> rustam_data::load::Places {
        let paths = rustam_data::load::Paths { config: root.join("cfg/rustam"), cache: root.join("cache/rustam"), claude: root.join("claude") };
        rustam_data::load::Places { paths, data: root.join("data/rustam"), home: Some(root.to_path_buf()), claude_json: root.join(".claude.json"), user_cache: Some(root.join("cache")), user_data: Some(root.join("data")), ..rustam_data::load::Places::under(root) }
    }
    fn with_places_at(places: Arc<rustam_data::load::Places>, model: Model, stats: Arc<UiStats>, render_stats: Arc<RenderStats>, script: Vec<ScriptAction>, now: Instant) -> Self {
        let mut state = ViewState::default();
        state.tree.focus_ring = Some(widgets::focus_ring());
        state.tree.focus_ring_on_accent = Some(widgets::focus_ring_on_accent());
        let mut link = launch::Link::default();
        link.hooks.plugin = launch::plugin_hook(&places, false);
        link.trusts.work = trust::work_for(places.clone());
        let root = menu::wrap(view_with(&model, &state, None, view::Chrome::default()), None, &state.tree.scroll, state.viewport, state.scale120);
        Self { win_focus: false, pane_focus_told: false, route: node_host::PointerRoute::default(), touch:touch::Touch::default(), folder_swipe: folders::Swipe::default(), wheel_step: node_host::WheelStep::default(), model, state, root, laid: Laid::default(), players: Players::new(now, render_stats), measures: MeasureCache::default(), painted: LaidTexts::default(), stats, schedule: Schedule::new(script), started: now, data: None, freeze_anim: false, handle: None, term_stats: TermStats::default(), pane: None, shelf: crate::term::Shelf::default(), pane_due: None, keys: Holder::Window, keys_told: Holder::Window, keys_left: None, layer_open: false, layer_back: Holder::Window, layer_touched: false, layer_key: None, link, places, inbox: None, commands: std::collections::VecDeque::new(), waiting: commands::Waiting::default(), env: commands::process_env(), attaching: Default::default(), activation: None, drag: None, swallowed: Vec::new(), menu: None, sending: conversation::Sending::default(), reader: reader::Host::default(), dialog: None, toasts: toast::Toasts::default(), notices: notices::Notices::default(), registry: registry::Gate::default(), overview: overview::Overview::default(), new_project: new_project::NewProject::default(), picker: picker::Picker::default(), icon_picker: icon_picker::IconPicker::default(), move_picker: move_picker::MovePicker::default(), quick: quick_ref::QuickRef::default(), questions: ask::Questions::default(), reports: report::Reports::default(), chat: chat::Chat::default(), batch: None,settings: settings::Settings::default(), tray_wanted: None, alerts: permission::Alerts::default(), alerts_wanted: false, alert_shows: permission::Shows::default(), tray: None, account: account::Strip::sample(), update: update::Update::default(), usage: usage::Usage::sample(), card_screen: card_screen::CardScreen::default(), gallery: gallery::Gallery::default(), trash: Default::default(), limits_live: false, settings_parked: None, budget_inputs: Default::default(), #[cfg(test)] limits_asked: Vec::new(), search: search::Search::default(), fields: field_mouse::FieldMouse::default(), reorder: reorder::Reorder::default(), icons: icons::Cache::default(), tip: tooltip::Tip::default(), deleting: delete::Deleting::default(), close_all: close_all::CloseAll::default(), pastes: paste::Askers::default(), drafts: draft::Drafts::default(), style_owner: style_owner::Owner::default() }
    }
    pub fn initial(&mut self, cx: &mut Cx) {
        self.schedule.start(cx.now());
        // The ring's 5-minute re-read starts with the window (`Usage::arm`; nothing on the sample window).
        self.usage.arm(cx.now());
    }
    /// Take the data from the hub's store and watch it for changes (joins the loop in `attach`). `main_window`: this
    /// process was started without `--instance` (it holds the hub's name on the bus), so the real folders are its own.
    /// The right to write is the registry gate's (`Gate::real`); the loads write the index cache and the input-redo
    /// plugin is written with it, a window without it only reads.
    pub fn live_data(&mut self, main_window: bool) {
        let places = self.places.clone();
        self.registry = registry::Gate::real(places.clone(), main_window);
        let may_write = self.registry.may_write();
        self.link.hooks.plugin = launch::plugin_hook(&places, may_write);
        self.data = Some(Data::new(places.clone(), may_write, self.stats.clone()));
        self.model = Model::loading(); self.account = account::Strip::default(); self.usage.go_live(places.clone());
        // The live sessions' limits are the main window's on the real folders (the same rule that gives it the registry,
        // `write::access`): a test window or a copy never touches the units of the owner's sessions.
        self.limits_live = matches!(rustam_data::write::access(&places.paths, main_window), rustam_data::write::Access::Granted(rustam_data::write::Why::Owner));
        // Until the first load of `config.toml` is taken the settings are the defaults: the budget waits for it.
        self.budget_inputs.config_due = true;
        self.trash.go_live(places, main_window);
        self.memory_sync();
        self.alerts_wanted = true;
        self.root = self.compose(self.work_rect(&self.laid));
    }
    /// Show a new model: rebuild only when it differs from the shown one.
    pub fn apply_model(&mut self, mut next: Model, cx: &mut Cx) -> bool {
        // The rows of the tabs' conversations are named by the tabs (`sync_tab_names`): a model made before their names
        // changed is made again.
        if self.sync_tab_names() && !next.loading && let Some(data) = &self.data { next = data.model_now(); }
        self.inject_dead(&mut next);
        if next == self.model { return false; }
        let first = self.model.loading && !next.loading;
        let before = std::mem::replace(&mut self.model, next);
        self.icons.retain(&self.model.projects);
        self.sync_tray();
        self.sync_alerts();
        if first || !self.model.projects.iter().any(|p| p.id == self.state.selected_project) {
            // The project of the last run, when it is still there; otherwise the one of the launch folder.
            let restored = if first { self.restored_project() } else { None };
            let cwd = std::env::current_dir().unwrap_or_default();
            let from = self.selection();
            if let Some(id) = restored.or_else(|| initial_selection(&self.model, &cwd)) { self.reselect(cx, |s| s.project = id); }
            if !first { self.tell_moved(from, &before, "the chosen project went from the model"); }
            // The home project, as the old hub at start: registered when missing, selected without a project of the last run.
            if first && let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) { self.start_home(&home, restored.is_some(), cx); }
        }
        // The home folder that waited for a registry file that could not be read, once a load reads it again.
        self.home_owed(cx);
        // The project the dialog just made, once the model holds it.
        self.resolve_new_project(cx);
        self.keep_chosen_row(&before, cx);
        self.marks_follow_model();
        self.folder_follows_model();
        let restored = self.resolve_want(cx);
        self.sync_pane(restored.unwrap_or(false));
        // The tab of the last run takes the keyboard as the old hub's selected page did (`select_page` → `focus_page`):
        // the owner types into it without a click. Nothing is taken from a field that holds the keyboard, and the
        // node still connects without `take`.
        if restored == Some(false) && self.keys == Holder::Window && self.dialog.is_none() { self.give_keys(Holder::Terminal); }
        // The row in the hand stays while the new lists (and the selection they follow) still have it.
        self.reorder_keep();
        self.rebuild(cx);
        true
    }
    /// The chosen row in the new model. The row is the tab, whatever the model says of it now: a row that is there under
    /// another project (its conversation's folder became a project of its own, it was moved) stays chosen and its project
    /// with it. A row that went from the model is chosen no more, nor read: the tab beside it is chosen, as for a closed
    /// tab (`settle`), and the project's overview only when no tab is left. The page of a project that went is left
    /// (`reselect`). Each such move is told in the journal (`tell_moved`). `before`: the model the choice was made in.
    fn keep_chosen_row(&mut self, before: &Model, cx: &mut Cx) {
        let from = self.selection();
        let Some(id) = from.session else { self.reselect(cx, |_| {}); return };
        if self.model.sessions.iter().any(|s| s.id == id && s.project_id == from.project) { self.reselect(cx, |_| {}); return; }
        let (to, why) = match self.model.sessions.iter().find(|s| s.id == id) {
            Some(row) => (selection::Selection { project: row.project_id, ..from }, "the chosen row is under another project now"),
            None => {
                let open = |row: u64| self.model.sessions.iter().any(|s| s.id == row && s.project_id == from.project && view::is_open(s));
                let next = selection::beside(before, from.project, id).into_iter().find(|row| open(*row));
                (selection::Selection { session: next, reading: None, ..from }, if next.is_some() { "the chosen row went from the model; the tab beside it" } else { "the chosen row went from the model; no tab is left" })
            }
        };
        self.reselect(cx, |s| *s = to);
        self.tell_moved(from, before, why);
        self.persist_project();
        self.persist_tab();
    }
    /// A window without data (the sample) has no session list behind the row `open_session` made for a session started
    /// beside it, so nobody told that row what its program does: it stayed "running" after the program had ended. The
    /// node's connection is the one thing in such a window that hears the session, so that row takes the program's end
    /// from the node. A window with data never comes here: its rows are the session list's.
    fn dataless_row_follows_pane(&mut self, cx: &mut Cx) {
        if self.data.is_some() { return; }
        let Some((session, program)) = self.pane.as_ref().and_then(|open| match open.pane.state() {
            crate::term::PaneState::Ended(program) => Some((open.session.clone(), program.clone())),
            _ => None,
        }) else { return };
        let Some(row) = self.model.sessions.iter_mut().find(|s| s.terminal.as_deref() == Some(session.as_str())) else { return };
        let Some(own) = row.own.as_mut().filter(|own| own.state.as_ref() != Some(&program)) else { return };
        if matches!(program, rustam_proto::ProgramState::Exited { .. }) {
            row.subtitle = data::ENDED.into();
            row.status = model::Status::Gone;
        } else {
            row.subtitle = data::program_words(Some(&program));
        }
        own.state = Some(program);
        self.rebuild(cx);
    }
    /// Run a call on the terminal node. The loop has one exact-time slot: the node's own request is kept apart
    /// and given back together with whatever was asked before it. The slot follows the node's terms after every call
    /// (`Pane::due`): a term the node dropped (a released trough) is not asked for again.
    fn with_pane<R>(&mut self, cx: &mut Cx, f: impl FnOnce(&mut Pane, &mut Cx) -> R) -> Option<R> {
        let open = self.pane.as_mut()?;
        let mark = cx.paste_mark();
        let out = f(&mut open.pane, cx);
        // The node's times are read from it (`Pane::due`), not from what it asked: a term it dropped leaves `pane_due`,
        // and with it the window's slot (`Ui::due`). What the node asked of the window meanwhile (its toast, its context
        // menu: `term::Ask`) is shown.
        let asks = node_host::after_call(&mut open.pane, &mut self.pane_due);
        // A paste the node asked during this call is its session's, whichever tab is shown when the board is read
        // (`paste.rs`); one a field asked before the call stays the field's.
        self.claim_pane_pastes(mark, cx);
        for ask in asks { self.pane_asked(ask, cx); }
        Some(out)
    }
    /// The node follows the selected row: a row with a terminal has exactly one node, any other row has none.
    /// A new node connects with `take` only when the owner chose the row.
    /// The reader follows the same row: a saved conversation has one, a row with a terminal or none has not.
    /// A reader that opens takes the keyboard at the part its tab remembers when the owner chose its row, or when no place
    /// holds it (the window's nodes, the terminal that went); a reader that goes gives it up and its tab remembers the part.
    fn sync_pane(&mut self, by_owner: bool) {
        let row_moves = self.reader.row() != selected_reader(&self.model, &self.state).map(|w| w.0);
        if row_moves && self.reader_focus().is_some() { self.give_keys(Holder::Window); }
        let opened = self.reader.sync(selected_reader(&self.model, &self.state)) && self.reader.is_open();
        // A kept reader tab whose row went from the model goes with it.
        let model = &self.model;
        self.reader.retain(|row| model.sessions.iter().any(|s| s.id == row));
        self.sync_node(by_owner);
        if opened && (by_owner || self.keys == Holder::Window) { self.tab_keys(); }
    }
    /// The node follows the selected row (`sync_pane`).
    fn sync_node(&mut self, by_owner: bool) {
        // A held last screen (the session ended while it was shown) keeps its node; with the node it goes for good.
        let wanted = view::selected_screen(&self.model, &self.state).map(str::to_string);
        if self.pane.as_ref().map(|o| &o.session) == wanted.as_ref() { return; }
        self.state.held = None;
        if let Some(open) = self.pane.take() { self.shelf.put(&open.session, open.pane.leave()); }
        self.pane_due = None; self.route.node_gone(); self.keys_off_terminal(); self.pane_focus_told = false;
        let Some(session) = wanted else { return };
        let redo = self.redo_for(&session);
        crate::timing::mark(format_args!("pane {session}: made"));
        match Pane::with_leftovers(session.clone(), by_owner, self.term_stats.clone(), self.settings.look.clone(), self.shelf.take(&session)) {
            Ok(mut pane) => {
                pane.set_redo(redo);
                pane.set_claude(self.runs_claude(&session));
                pane.set_roots(self.search_roots(&session));
                pane.set_open_at_line(self.settings.open_at_line.clone());
                // The tab of a start on its way: the node waits for its session (`Pane::hold`, released on `Added`).
                if self.link.starting() == Some(session.as_str()) { pane.hold(); }
                // The window's strip "Session ended" says that the program exited (`bar::with_ended_strip`).
                pane.set_end_shown_outside(true);
                if let Some(handle) = &self.handle { pane.give_loop(handle); }
                self.selected_live(&session);
                self.pane = Some(Open { tree_id: stable_id(&session), session, pane, placed: None });
                if by_owner { self.give_keys(Holder::Terminal); }
            }
            Err(error) => eprintln!("rustam: terminal {session}: {error}"),
        }
    }
    /// Where the terminal of `session` looks for a relative name after the session's folder and the home: the folder of
    /// the session's project, then the project roots of the settings.
    fn search_roots(&self, session: &str) -> Vec<std::path::PathBuf> {
        let project = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(session)).and_then(|s| self.project_dir(s.project_id));
        project.into_iter().chain(self.settings.roots.iter().cloned()).collect()
    }
    /// The leaf's rectangle from the layout goes to the node.
    fn place_pane(&mut self, cx: &mut Cx) {
        let Some(rect) = self.laid.get(TERM_VIEW).map(|item| app_rect(item.rect)) else { return };
        let scale = self.state.scale120;
        let Some(open) = self.pane.as_mut() else { return };
        if open.placed == Some((rect, scale)) { return; }
        open.placed = Some((rect, scale));
        if let Some(size) = self.with_pane(cx, |pane, cx| { pane.set_rect(rect, scale, cx); pane.size_message() }) { self.link.remember_size(&size); }
    }
    fn in_term(&self, x: f64, y: f64) -> bool {
        let (Some(_), Some(item)) = (&self.pane, self.laid.get(TERM_VIEW)) else { return false };
        let (r, p) = (item.rect, self.point(x, y));
        let inside = |r: RectPx| p.x >= r.x && p.x < r.right() && p.y >= r.y && p.y < r.bottom();
        // What is painted over the terminal takes the pointer for its buttons: the strip "Session ended" over its bottom,
        // and the toast, which stands over the bottom of the work area — the terminal's own place when a tab is shown.
        // In a narrow window the fold lays more over it (`fold.rs`): the list of the bar's «⋯», the right panel, the
        // columns the handle opened.
        let over = [bar::ended_key(), toast::toast_key(), draft::panel_key(), bar::more_branch_key(), ask::panel_key(), report::panel_key(), chat::panel_key(), fold::columns_over_key()];
        inside(r) && !over.into_iter().any(|key| self.laid.get(key).is_some_and(|item| inside(item.rect)))
    }
    /// The tree of the window: the model's view, and over it the open menu, the toast and the dialog (in that order).
    /// `work` is the area the toast is centred over, ending above a reader composer when shown.
    fn compose(&self, work: RectPx) -> Node {
        let (search_field, search_rows) = self.search_parts();
        let (ask, mut ask_button) = self.right_parts();
        // The list «⋯» of the narrowest bar holds the same buttons (`fold.rs`).
        let more = self.more_branch(ask_button.clone());
        // The reader of a conversation whose session has reports: «Reports» stands in the reader's own bar, as an icon
        // where the terminal's bar would show its icons (`fold.rs`).
        let icons = self.state.room().bar >= fold::BarFit::Icons;
        let head = self.reader_head().map(|mut head| { if self.shown_reader().is_some() { head.buttons = std::mem::take(&mut ask_button); if icons { head.buttons = head.buttons.into_iter().map(bar::iconified).collect(); } } head });
        // The project column as shown: folded by the right panel (`ViewState::room`), its account bar is the rail's too.
        let projects_folded = self.state.shown_columns().0.folded;
        let chrome = view::Chrome { strip: Some(self.account.bar(projects_folded, self.update.dot())), ring: Some(self.usage.ring_node()), search_field: Some(search_field), search_rows, reorder: self.reorder_lanes(), card_screen: self.card_screen.shown(), ask, ask_button, draft: Some(self.draft_strip()), draft_panel: self.draft_branch(), lane: self.lane_strip(), selbar: self.selbar() };
        let mut tree = menu::wrap_lit(view_with(&self.model, &self.state, self.reader.node(&self.state, head.as_ref(), self.reader_focus()).or_else(|| self.overview_node()), chrome), self.menu.as_ref());
        // The picture of a row in the hand, over the lists and under the windows that come after it.
        tree.children.extend(self.reorder_ghost());
        tree.children.extend(more);
        tree.children.extend(self.icon_branch());
        tree.children.extend(self.move_branch());
        tree.children.extend(self.quick_branch());
        // The picture viewer over the work area (`gallery.rs`).
        tree.children.extend(self.gallery_branch());
        tree.children.extend(self.usage.popup(self.state.tree.scroll.get(&usage::USAGE_SCROLL).copied().unwrap_or_default().y, self.state.scale120, self.state.logical_width()));
        tree.children.extend(self.account.menu_branch(&self.account_rows(), &self.header_items(), projects_folded));
        // The settings page has the toast over it (the old hub said the trash's result on the Settings dialog itself); a
        // branch painted after the modal one takes the pointer, so a click closes that toast as anywhere else.
        let toast = self.toasts.branch(work, self.state.scale120);
        let (under, over) = if matches!(self.dialog, Some(dialog::Dialog::Settings(_))) { (None, toast) } else { (toast, None) };
        tree.children.extend(under);
        tree.children.extend(self.dialog.as_ref().map(|d| dialog::branch(d, self.state.viewport, self.state.scale120)));
        // "Empty the hub trash?" over the settings page (the old hub's `AlertDialog` over its Settings dialog).
        tree.children.extend(self.dialog.as_ref().and_then(|d| settings_dialog::question_branch(d, self.state.viewport, self.state.scale120)));
        // The palette of a base colour of the open style over the settings page.
        tree.children.extend(self.dialog.as_ref().and_then(settings_style::palette_branch));
        tree.children.extend(over);
        // The open menu over every other popup and over a dialog (a field's menu opens on a dialog's field).
        tree.children.extend(self.menu.as_ref().map(|m| menu::over(m, &self.state.tree.scroll, self.state.viewport, self.state.scale120)));
        // The tooltip over everything.
        tree.children.extend(self.tip.branch(self.state.scale120));
        tree
    }
    /// The work area of the last layout: the node of the page shown there — an overview's "work-panel", a conversation's
    /// "reader", a tab's "work-column" (its bar over its terminal, or the strip "Session ended" under it), a bare terminal,
    /// a dormant tab's or a foreign conversation's card; the whole window before there is one.
    fn work_rect(&self, laid: &Laid) -> RectPx {
        ["work-panel", "reader", "work-column", "dead-card", "foreign-card"].into_iter().map(Key::from_text).chain([TERM_VIEW]).find_map(|page| laid.get(page))
            .map_or(RectPx { x: 0, y: 0, w: self.state.viewport.w, h: self.state.viewport.h }, |i| i.rect)
    }
    /// The composer is part of the work panel; its laid top edge is the toast's lower boundary on reader pages. On a tab
    /// whose program ended, the strip "Session ended" over the terminal's bottom is that boundary: the toast stands above
    /// it and leaves its Resume and Close free.
    fn toast_work_rect(&self, laid: &Laid) -> RectPx {
        let mut work = self.work_rect(laid);
        for below in [Key::from_text("reader-composer"), bar::ended_key()] {
            if let Some(item) = laid.get(below) { work.h = work.h.min((item.rect.y - work.y).max(0)); }
        }
        work
    }
    fn rebuild(&mut self, cx: &mut Cx) -> (usize, u64) {
        let began = crate::timing::on().then(|| (Instant::now(), crate::timing::cpu_ms(), self.measures.take_counts()));
        let out = self.rebuild_now(cx);
        if let Some((began, cpu, _)) = began {
            // The texts the rebuild measured: asked, not kept (laid out to be measured) and the time of those layouts.
            let m = self.measures.take_counts();
            crate::timing::mark(format_args!("rebuild {:.2} ms, cpu {:.2} ms, marked {} px, measures {} missed {} in {:.2} ms", began.elapsed().as_secs_f64() * 1000.0, crate::timing::cpu_ms() - cpu, out.1, m.asked, m.missed, m.missed_ns as f64 / 1e6));
        }
        out
    }
    fn rebuild_now(&mut self, cx: &mut Cx) -> (usize, u64) {
        self.notices_prune();
        self.refresh_menu();
        // The one path of the checks of the new session's form: the line follows its texts and what the window knows now.
        self.recheck_new_session();
        // The open settings page shows the styles as the owner has them now.
        self.sync_style_page();
        let mut laps = crate::timing::Laps::new();
        // The open draft panel's height first: every part below lays out in the height the columns have left (`body_h`).
        self.state.draft_h = self.draft_open_px();
        self.reader.prepare(&mut self.state, cx, &self.measures, &self.settings.look);
        laps.lap("reader");
        self.card_screen.prepare(view::selected_card(&self.model, &self.state), &self.settings.look, self.state.scale120);
        self.ask_prepare(cx);
        self.draft_prepare(cx);
        self.search_prepare();
        self.gallery_prepare();
        {
            let measure = TextMeasure::new(cx, &self.measures);
            self.toasts.fit(&measure, self.state.scale120, self.toast_work_rect(&self.laid).w);
            self.tip.fit(&measure, self.state.scale120);
            if let Some(menu) = self.menu.as_mut() { menu.fit(&measure, self.state.scale120); }
            if self.usage.open { self.usage.fit(&measure, self.state.scale120); }
            if self.account.open { let (rows, window) = (self.account_rows(), self.header_items()); self.account.fit(&rows, &window, &measure, self.state.scale120); }
        }
        let work = self.toast_work_rect(&self.laid);
        laps.lap("fit");
        self.root = self.compose(work);
        laps.lap("compose");
        self.stats.rebuilds.fetch_add(1, Ordering::Relaxed);
        let mut next = layout_with_state(&self.root, self.state.viewport, self.state.scale120, &TextMeasure::new(cx, &self.measures), &self.state.tree);
        laps.lap("layout");
        self.stats.layouts.fetch_add(1, Ordering::Relaxed);
        // The toast is centred over the work area, and this layout has just moved it: put the toast over the new place.
        if self.toasts.is_shown() && self.toast_work_rect(&next) != work {
            self.root = self.compose(self.toast_work_rect(&next));
            next = layout_with_state(&self.root, self.state.viewport, self.state.scale120, &TextMeasure::new(cx, &self.measures), &self.state.tree);
            self.stats.layouts.fetch_add(1, Ordering::Relaxed);
        }
        // A shown tooltip whose node this layout no longer has goes with it (not at the next move of the pointer).
        if self.tip.lost(&next) {
            self.root = self.compose(self.toast_work_rect(&next));
            next = layout_with_state(&self.root, self.state.viewport, self.state.scale120, &TextMeasure::new(cx, &self.measures), &self.state.tree);
            self.stats.layouts.fetch_add(1, Ordering::Relaxed);
        }
        laps.lap("again");
        let (count, area) = node_host::mark_moved(&self.laid, &next, cx);
        self.stats.marked_area.fetch_add(area, Ordering::Relaxed);
        self.laid = next;
        reconcile(&mut self.state.tree, &self.laid);
        // The chosen tab of the folders' strip is brought into view (by the strip's offset), then the window is laid out again.
        if self.folder_reveal() {
            let (more, more_area) = self.rebuild_now(cx);
            return (count + more, area + more_area);
        }
        laps.lap("diff");
        node_host::bars_frame(&mut self.state.tree, &mut self.laid, self.state.scale120, cx);
        self.place_pane(cx);
        laps.lap("pane");
        self.reader_ime(cx);
        self.dialog_ime(cx);
        self.overview_ime(cx);
        self.ask_ime(cx);
        self.draft_ime(cx);
        self.search_ime(cx);
        self.icon_ime(cx);
        self.move_ime(cx);
        self.quick_ime(cx);
        let placements: Vec<_> = anim_rects(&self.laid).into_iter().filter_map(|(key, asset, rect, fps)| Some((key.0, crate::anim::numbered(asset)?, app_rect(rect), f64::from(fps), !self.freeze_anim))).collect();
        self.players.sync(&placements, cx.now(), cx);
        laps.lap("rest");
        laps.mark("rebuild parts");
        // The tooltip and the pointer's shape under a still pointer follow this layout; a tooltip that came or went is
        // drawn by one more (it is measured and composed there; the second finds it as it is and stops).
        if self.relaid_pointer(cx) {
            let (more, more_area) = self.rebuild_now(cx);
            return (count + more, area + more_area);
        }
        (count, area)
    }
    fn select_project(&mut self, id: u64, cx: &mut Cx) -> bool {
        if self.state.selected_project == id || !self.model.projects.iter().any(|p| p.id == id) { return false; }
        self.reselect(cx, |s| *s = selection::Selection { project: id, session: None, reading: None })
    }
    /// The owner opens the project `id` (a click on its row, the script's `select-project`, a project of the search, a
    /// command that only opens it): it lands where `landing` says, in one move of the selection — its remembered tab, the
    /// top running one or its overview; a page that waits for the rows of the start lands later (`Link::landing`).
    /// `select_project` stays the move to the project's page alone, for the callers that choose a row of it right after.
    /// `None`: nothing moved; `Some(true)`: a row is chosen (the caller connects its node as the owner's choice).
    fn open_project(&mut self, id: u64, cx: &mut Cx) -> Option<bool> {
        if self.state.selected_project == id || !self.model.projects.iter().any(|p| p.id == id) { return None; }
        let landing = self.landing(id);
        let to = match landing { launch::Landing::Row(row) => Some(row), launch::Landing::Wait | launch::Landing::Overview => None };
        if !self.reselect(cx, |s| *s = selection::Selection { project: id, session: to, reading: None }) { return None; }
        if landing == launch::Landing::Wait { self.link.wait_landing(id); }
        if let Some(row) = to { self.scroll_to_row(view::session_key(row)); }
        Some(to.is_some())
    }
    /// The script's `open-session ID`: the row whose terminal is the session ID is selected (its project first). A window
    /// without data behind it (the sample) has no row for a session started beside it: the row comes in the selected
    /// project as the data makes the row of a rustam session that has no transcript yet (`data::own_row`), then it is selected.
    fn open_session(&mut self, session: &str, cx: &mut Cx) -> bool {
        let found = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(session)).map(|s| (s.project_id, s.id));
        let (project, id) = match found {
            Some(found) => found,
            None if self.data.is_none() => {
                let (project, id) = (self.state.selected_project, stable_id(session));
                let running = Some(rustam_proto::ProgramState::Running);
                self.model.sessions.push(model::SessionRow { id, project_id: project, name: "session".into(), subtitle: data::program_words(running.as_ref()), live: true,
                    status: model::Status::Idle, time: String::new(), terminal: Some(session.to_string()), card: None,
                    own: Some(model::OwnState { state: running, agents: 0, tasks: 0, shell: None }), claude: None, transcript: None, foreign_pid: None });
                (project, id)
            }
            None => return false,
        };
        if self.state.selected_project != project && self.select_project(project, cx) { self.persist_project(); }
        self.select_session(id, cx)
    }
    fn select_session(&mut self, id: u64, cx: &mut Cx) -> bool {
        crate::timing::mark(format_args!("select session row {id}"));
        if self.state.selected_session == Some(id) || !self.model.sessions.iter().any(|s| s.id == id && s.project_id == self.state.selected_project) { return false; }
        let chosen = self.reselect(cx, |s| { s.session = Some(id); s.reading = None; });
        // The chosen row comes into view in its list (the keyboard's Ctrl+Tab, Ctrl+1..9 and `select-session` choose
        // rows below the edge too); a row clicked is in view already and nothing moves.
        if chosen { self.scroll_to_row(view::session_key(id)); }
        chosen
    }
    fn apply(&mut self, outcome: Outcome, cx: &mut Cx) -> (usize, u64) {
        let mut changed = outcome.changed;
        let (mut by_owner, mut refocus) = (false, false);
        for action in outcome.actions {
            match action {
                Action::SecondaryClick(key, point) => changed |= self.open_menu(key, point),
                Action::DismissOverlay(id) if id == menu::menu_key() => changed |= self.close_menu(),
                Action::DismissOverlay(id) if id == icon_picker::popup_key() => changed |= self.icon_close(cx),
                Action::DismissOverlay(id) if id == move_picker::popup_key() => changed |= self.move_close(cx),
                Action::DismissOverlay(id) if id == quick_ref::popup_key() => changed |= self.quick_close(cx),
                Action::DismissOverlay(id) if id == gallery::viewer_key() => changed |= self.gallery_dismiss(cx),
                Action::DismissOverlay(id) if id == usage::popup_key() => changed |= self.usage.close(),
                Action::DismissOverlay(id) if id == settings_style::palette_key() => changed |= self.palette_close(),
                Action::DismissOverlay(id) if id == account::menu_key() => changed |= self.account.close(),
                Action::DismissOverlay(id) if id == bar::more_branch_key() => changed |= std::mem::take(&mut self.state.bar_more),
                // The first owner in `CLICK_OWNERS` that knows the key takes the click.
                Action::Click(key) | Action::DoubleClick(key) => {
                    #[cfg(test)]
                    self.touch.clicks.push(self.by_finger());
                    // An item of the list «⋯» opens is its button's click, and the list closes with it (`fold.rs`).
                    if key != bar::more_key() { changed |= std::mem::take(&mut self.state.bar_more); }
                    if let Some(done) = CLICK_OWNERS.iter().find_map(|owner| owner(self, key, cx)) {
                        changed |= done.changed; by_owner |= done.by_owner; refocus |= done.refocus;
                    }
                }
                // A row taken in the hand is dimmed in its list at once (`reorder`, the old hub's `drag-source`).
                Action::DragStart(key, point) => if self.reorder_start(key, point) { changed = true; } else if self.ask_drag_start(key, point.x) || self.draft_drag_start(key, point.y) {} else {
                    let side = if key == Key::from_text("project-divider") { Some(Side::Projects) } else if key == Key::from_text("session-divider") { Some(Side::Sessions) } else { None };
                    // The drag starts from the column as shown (narrowed in a narrow window), where the divider stands.
                    let shown = self.state.shown_columns();
                    self.drag = side.map(|side| Drag { side, start: if side == Side::Projects { shown.0 } else { shown.1 }, down_x: point.x, to: None });
                },
                // The divider's move waits for the frame's tick (`Ui::ticks`); the first time it is asked for is kept, so the
                // tick comes at once when no frame is on its way and at the frame signal when one is.
                Action::DragMove(point) => {
                    changed |= self.reorder_move(point);
                    changed |= self.ask_drag_move(point.x);
                    changed |= self.draft_drag_move(point.y);
                    if let Some(drag) = self.drag.as_mut() { drag.to = Some((point.x, drag.to.map_or(cx.now(), |(_, at)| at))); }
                }
                // The result is written once, here: the working copy in `ViewState` was the owner while the pointer held the divider.
                // The last move not applied yet is applied first: the width ends where the pointer let go.
                // A pinned row in the hand is dropped here too: the registry is asked, the line goes.
                Action::DragEnd(_) => {
                    changed |= self.reorder_end(cx);
                    changed |= self.drag_apply();
                    self.draft_drag_end();
                    if self.drag.take().is_some() | self.ask_drag_end() { self.persist_columns(); }
                }
                Action::Scrolled(key, _) => {
                    if key == READER_SCROLL { self.reader.scrolled(&self.state); }
                    if key == reader::compose_scroll_key() { self.reader.compose_scrolled(&self.state); }
                    if key == chat::scroll_key() { self.chat_scrolled(); }
                    changed = true;
                }
                _ => {}
            }
        }
        self.sync_pane(by_owner);
        if refocus { self.tab_keys(); }
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
    /// The width the held divider's pointer asks for since the last application, applied now. True when the column changed.
    fn drag_apply(&mut self) -> bool {
        let Some(drag) = self.drag.as_mut() else { return false };
        let Some((x, _)) = drag.to.take() else { return false };
        let drag = *drag;
        let dx = (x - drag.down_x) as f32 * 120.0 / self.state.scale120 as f32;
        let column = drag.start.dragged(dx, self.state.widest(drag.side == Side::Projects));
        // A rail the right panel folded (`ViewState::room`): dragged open, the owner takes the column back and the panel
        // gives way as one that opened by itself (`ask_yield`); dragged less, nothing changes (the owner's own stays open).
        if drag.start.folded && !self.column(drag.side).folded {
            if column.folded { return false; }
            self.ask_yield();
        }
        if column == self.column(drag.side) { return false; }
        self.set_column(drag.side, column);
        true
    }
    /// The frame's tick of a held divider: the moves since the last frame become one width and one layout.
    fn drag_tick(&mut self, cx: &mut Cx) { if self.drag_apply() { self.rebuild(cx); } }
    /// When the held divider wants its frame's tick (`Ui::ticks`).
    fn drag_due(&self) -> Option<Instant> { self.drag.and_then(|drag| drag.to).map(|(_, at)| at) }
    fn column(&self, side: Side) -> Column { match side { Side::Projects => self.state.projects_column(), Side::Sessions => self.state.sessions_column() } }
    fn set_column(&mut self, side: Side, column: Column) { match side { Side::Projects => self.state.set_projects_column(column), Side::Sessions => self.state.set_sessions_column(column) } }
    /// The «‹» / «›» button: the other state, the full width is kept.
    /// On a rail the view folded (`ViewState::room`) «›» is the owner's asking for the column: a panel he asked for gives
    /// way first (`ask_yield`); a rail the window's room folded opens at its least, and what gives way next folds instead
    /// (the other column, `ViewState::kept_open`). The view's alone: his widths and folds are not written. When even that
    /// leaves the work area too narrow nothing changes, and the rail's tooltip says why (`ViewState::rail_opens`).
    fn fold(&mut self, side: Side) {
        let shown = |state: &ViewState| { let (p, s) = state.shown_columns(); if side == Side::Projects { p } else { s } };
        if shown(&self.state).folded && !self.column(side).folded { self.rail_asked_open(side); return; }
        // His own fold of the column he kept open forgets that.
        if self.state.kept_open == Some(side) { self.state.kept_open = None; }
        let column = self.column(side).toggled(); self.set_column(side, column); self.persist_columns();
    }
    /// A rail the view folded (`ViewState::room`) asked open by the owner (its «›», Ctrl+Shift+F for the project column):
    /// a panel he asked for gives way first (`ask_yield`); a rail the window's room still folds opens at its least, and the
    /// other column folds instead (`ViewState::kept_open`) while `ViewState::rail_opens` says there is room for it.
    fn rail_asked_open(&mut self, side: Side) {
        self.ask_yield();
        let (p, s) = self.state.shown_columns();
        let folded = if side == Side::Projects { p.folded } else { s.folded };
        if folded && self.state.rail_opens(side) { self.state.kept_open = Some(side); }
    }
    /// F9: the project panel goes away or comes back.
    fn toggle_panel(&mut self) { self.state.projects_hidden = !self.state.projects_hidden; self.persist_columns(); }
    /// A row of the session column chosen by the owner (a click, Ctrl+Tab, Ctrl+1..9): the same steps as the click.
    fn choose_session(&mut self, id: u64, cx: &mut Cx) -> (usize, u64) {
        self.owner_chose();
        if !self.select_session(id, cx) { return (0, 0); }
        self.persist_tab(); self.sync_pane(true);
        self.give_keys(Holder::Terminal);
        self.rebuild(cx)
    }
    /// The tab of the rustam session `session` shown, wherever its row is (the "Show" of a toast about that session, as
    /// the questions it asked): its project is chosen first, then its row, as the owner's own choice (the terminal takes
    /// the keyboard). `choose_session` alone stays in the shown project's column. Nothing when no row has that terminal.
    pub(super) fn show_terminal(&mut self, session: &str, cx: &mut Cx) -> (usize, u64) {
        let Some((project, id)) = self.model.sessions.iter().find(|r| r.terminal.as_deref() == Some(session)).map(|r| (r.project_id, r.id)) else { return (0, 0) };
        self.owner_chose();
        if self.select_project(project, cx) { self.persist_project(); }
        if self.select_session(id, cx) { self.persist_tab(); }
        self.sync_pane(true);
        self.give_keys(Holder::Terminal);
        self.rebuild(cx)
    }
    /// The next (`delta` 1) or previous (-1) row of the session column, round the ring.
    fn step_session(&mut self, delta: i32, cx: &mut Cx) -> (usize, u64) {
        let ring = view::session_ring(&self.model, &self.state);
        if ring.is_empty() { return (0, 0); }
        let len = ring.len() as i32;
        let next = match self.state.selected_session.and_then(|id| ring.iter().position(|r| *r == id)) {
            Some(at) => (at as i32 + delta).rem_euclid(len),
            None => if delta > 0 { 0 } else { len - 1 },
        };
        self.choose_session(ring[next as usize], cx)
    }
    fn run_chord(&mut self, chord: Chord, cx: &mut Cx) -> (usize, u64) {
        match chord {
            Chord::TogglePanel => { self.toggle_panel(); self.rebuild(cx) }
            Chord::Step(delta) => self.step_session(delta, cx),
            Chord::FocusSearch => self.search_chord(cx),
            Chord::QuickReference => self.quick_chord(cx),
            Chord::Draft => { self.draft_chord(); self.rebuild(cx) }
            Chord::NewSession => { self.open_new_dialog(cx); (0, 0) }
            Chord::NewProject => { self.open_new_project(cx); (0, 0) }
            // The old hub's `close-tab`: the selected open session is closed as by the bar's close button (with its
            // question "who is alive" when it asks one); a reader tab closes; a saved conversation or an overview: nothing.
            Chord::CloseSession => if self.bar_do(bar::Act::Close, cx) || self.close_selected_reader(cx) { self.rebuild(cx) } else { (0, 0) },
            Chord::Quit => { cx.quit(); (0, 0) }
            Chord::Number(n) => match view::session_ring(&self.model, &self.state).get(n) { Some(&id) => self.choose_session(id, cx), None => (0, 0) },
        }
    }
    /// The pointer's shape over what lies under it, told to the window (which asks the compositor only on a change).
    /// Only an outcome of a pointer event knows it: the tree names it from the nodes under the point (or the node that
    /// holds the pointer while a drag goes on); any other outcome carries the default and says nothing.
    fn set_cursor(&self, cursor: Cursor, cx: &mut Cx) { cx.cursor(cursor); }
    /// Every open popup closes (not a dialog); true when one was open.
    fn close_popups(&mut self, cx: &mut Cx) -> bool {
        self.close_menu() | self.close_chrome() | self.icon_close(cx) | self.move_close(cx) | self.quick_close(cx)
    }
    fn point(&self, x: f64, y: f64) -> Point { node_host::device_point(x, y, self.state.scale120) }
}
/// The key as the window's combinations read it: a key whose letter on the active layout is not ASCII is read by the
/// ASCII letter of the same key on the first layout (`base`), so Ctrl+Shift+F is the same key on a Cyrillic layout. A keypad
/// navigation key (KP_Home, KP_Next, KP_Enter...) is read as its plain twin (`keys::plain_twin`), as GTK's widgets do: this is
/// the one place where an event goes over to the window's own widgets (the terminal gets the original, `for_pane`).
fn latin_for_window(ev: InputEvent) -> InputEvent {
    match ev {
        InputEvent::Key { raw, keysym, unshifted, base, keypad, text, mods, pressed, repeat } => {
            let ascii = |sym: u32| (0x20..0x7f).contains(&sym);
            let latin = if !ascii(unshifted) && ascii(base) { base } else { unshifted };
            let twin = crate::wl::keys::plain_twin;
            InputEvent::Key { raw, keysym: twin(keysym), unshifted: twin(latin), base, keypad, text, mods, pressed, repeat }
        }
        other => other,
    }
}
impl Ui {
    fn event_inner(&mut self, ev: InputEvent, cx: &mut Cx) {
        // The window's own key combinations and the editing keys of its fields are read by the Latin letter of the key
        // on any layout (the old hub's `latin_key`): the window reads `unshifted` from `ev`, the terminal gets the
        // event as the compositor gave it (`for_pane`) — its encoder needs the real letter of the active layout.
        let for_pane = ev.clone();
        let ev = latin_for_window(ev);
        // The window's clipboard took a copied picture (`gallery.rs`).
        if matches!(ev, InputEvent::ImageCopied) { self.gallery_copied(cx); return; }
        // The tooltip sees every input first and takes none (see `tooltip.rs`).
        self.tip_event(&ev, cx);
        // A press elsewhere takes the Reports panel's selection away, before any part takes the press (`report.rs`).
        self.report_select_elsewhere(&ev, cx);
        self.chat_select_elsewhere(&ev, cx);
        // A press on the chat panel or its button: the terminal keeps its keyboard (`chat.rs`).
        self.chat_press(&ev);
        // Any other input ends the glide of the finger on the lists.
        if matches!(ev, InputEvent::PointerButton { .. } | InputEvent::Wheel { .. } | InputEvent::Key { .. }) { self.touch.stop_glide(); }
        // The left button in a one-line field (its caret, its selection) is seen before anything takes it (`field_mouse.rs`).
        if self.field_mouse_event(&ev, cx) { return; }
        // Shift+F10 and the Menu key in a one-line field: its menu at the caret, as its right button (`field_mouse.rs`).
        if self.field_menu_key(&ev, cx) { return; }
        // An open menu takes the keyboard whole (Esc closes it) and the pointer: nothing goes through it to the terminal
        // or to the window's own key combinations. A right button outside it closes it and goes on to open the next one.
        // An open dialog takes the keyboard and the input method whole, and the pointer too (see `dialog.rs`).
        // A field's menu over a dialog is over it: it takes the input before the dialog (Esc closes the menu, not the dialog).
        if self.dialog.is_some() && self.menu.is_some() {
            let gate = node_host::open_menu_input(&mut self.menu, &mut self.state.tree, &self.laid, &ev, self.state.scale120);
            if gate.changed { self.rebuild(cx); }
            if gate.taken { return; }
        }
        // The pointer on the square and the strip of an open palette (`settings_style.rs`).
        if self.palette_pointer(&ev, cx) { return; }
        if self.dialog_event(&ev, cx) { return; }
        // A window combination goes through an open popup (a menu, the account and usage popups, the icon, move and quick
        // reference choosers), as the old hub's application accelerators went through its GTK popovers: they are children
        // of the window, which runs its accelerators first. The popup closes first, since what it was opened over may
        // change. A dialog keeps every key: the old hub's dialogs were modal windows of their own.
        if let InputEvent::Key { keysym, unshifted, mods, pressed: true, .. } = &ev
            && chord(*keysym, *unshifted, *mods).is_some() && self.close_popups(cx) { self.rebuild(cx); }
        if self.chrome_event(&ev, cx) { return; }
        if self.icon_event(&ev, cx) { return; }
        if self.move_event(&ev, cx) { return; }
        if self.quick_event(&ev, cx) { return; }
        let gate = node_host::open_menu_input(&mut self.menu, &mut self.state.tree, &self.laid, &ev, self.state.scale120);
        if gate.changed { self.rebuild(cx); }
        if gate.taken { return; }
        // Window focus and modifiers always reach the node; the keyboard only when the focus is in the terminal;
        // the pointer and the wheel inside its rectangle (and a held button wherever it moves).
        // The window's own key combinations come before the terminal, whoever has the keyboard; so do their releases.
        if let InputEvent::Key { raw, keysym, unshifted, mods, pressed, repeat, .. } = &ev {
            if *pressed {
                if let Some(chord) = chord(*keysym, *unshifted, *mods) {
                    if !self.swallowed.contains(raw) { self.swallowed.push(*raw); }
                    if !*repeat || matches!(chord, Chord::Step(_)) { self.run_chord(chord, cx); }
                    return;
                }
            } else if let Some(at) = self.swallowed.iter().position(|r| r == raw) { self.swallowed.remove(at); return; }
        }
        // The window's places see nothing under a modal dialog: a press under its dimming takes the keyboard from none of
        // them (the holder under the dialog has it again when it closes, `keyboard.rs`), as it chooses no row.
        if self.dialog.is_none() {
            if self.gallery_event(&ev, cx) { return; }
            if self.overview_event(&ev, cx) { return; }
            if self.draft_event(&ev, cx) { return; }
            if self.ask_event(&ev, cx) { return; }
            if self.search_event(&ev, cx) { return; }
            if self.report_event(&ev, cx) { return; }
            if self.chat_event(&ev, cx) { return; }
            if self.reader_key(&ev, cx) { return; }
            if self.bar_enter(&ev, cx) || self.bar_escape(&ev, cx) || self.marks_escape(&ev, cx) { return; }
        }
        let menu = !matches!(self.keyboard(), Keyboard::Has(_));
        // The pointer, the fingers and a drop go by the route's rules (the same as in `--attach`): inside the terminal's
        // rectangle, a held button on its side, a finger where it went down; a press decides where the keyboard goes.
        let inside = node_host::point_of(&ev).is_some_and(|(x, y)| self.in_term(x, y));
        let routed = self.route.route(&ev, inside, menu);
        // A finger that comes down in the terminal ends the glide of the window's lists too (the window's own finger ends
        // the terminal's, `touch.rs`): one touch stops whatever glides.
        if let InputEvent::Touch { phase: crate::wl::input::TouchPhase::Down, .. } = ev && routed.is_some_and(|r| r.node) { self.touch.stop_glide(); }
        // A press inside the terminal gives it the keyboard. A press outside it takes the keyboard from it only where the
        // pressed thing takes the keyboard itself (a field, the reports' text, a layer: the places above and `keyboard.rs`);
        // a button, a toggle, a divider, a bar, a list row or a blank place leaves it where it was, so the next key goes on
        // to the session without an extra click into it. (The old hub's GTK buttons took the focus; the owner asked for this.)
        if routed.and_then(|r| r.focus) == Some(true) { self.give_keys(Holder::Terminal); }
        // A press outside the terminal that no place took the keyboard for ends the hold of the window's own nodes (the
        // walk of Tab, the reports' text of an earlier press): the shown tab has it again. A press on the reports' text
        // keeps it there, for Ctrl+C of what it selects.
        if let (InputEvent::PointerButton { x, y, pressed: true, .. }, false) = (&ev, menu)
            && self.keys == Holder::Window && !self.in_term(*x, *y) && !self.report_at(*x, *y) { self.rest_keys(); }
        let to_pane = match &ev {
            // Window focus never comes here: `event` turns it into the node's focus through `sync_keys`.
            InputEvent::KeyboardFocus(_) => false,
            InputEvent::Modifiers(_) => true,
            InputEvent::Key { .. } | InputEvent::Pasted { .. } | InputEvent::Preedit { .. } | InputEvent::Commit(_) => self.term_keys(),
            _ => routed.is_some_and(|r| r.node),
        };
        if to_pane && self.pane.is_some() {
            let pointer = matches!(ev, InputEvent::PointerEnter { .. } | InputEvent::PointerMove { .. });
            // over the terminal the text bar, as over VTE's view in the old hub
            if pointer { self.set_cursor(Cursor::Text, cx); }
            let tapped = self.with_pane(cx, |pane, cx| { pane.event(for_pane, cx); pane.take_tapped() }) == Some(true);
            // A finger's tap is its press inside the terminal: the keyboard goes there as for a press above. Its touch-down,
            // a scroll, a hold or a touch that stopped a glide leave the keyboard where it was (an answer, the draft).
            if tapped { self.give_keys(Holder::Terminal); }
            if routed.is_some_and(|r| r.entered) {
                let out = self.state.tree.pointer_leave(&self.laid);
                self.apply(out, cx);
                self.bars_pointer(&InputEvent::PointerLeave, cx);
            }
            // The tree keeps where the pointer stands over the terminal: a toast that comes up under it is lit at once.
            if pointer { self.state.tree.pointer_on_node(node_host::point_of(&ev).filter(|_| inside).map(|(x, y)| self.point(x, y))); }
            // Leaving the window also clears the tree's hover.
            if !matches!(ev, InputEvent::PointerLeave) { return; }
        }
        // The pointer went from the terminal to the window's own nodes (or under a menu or a dialog): the node is told it
        // left, as when the pointer leaves the window, so what it shows under the pointer (the slider's highlight) goes.
        if routed.is_some_and(|r| r.left) { self.with_pane(cx, |pane, cx| pane.event(InputEvent::PointerLeave, cx)); }
        // The events whose outcome the tree computes at the pointer's place, and so names its shape (the leave: the
        // gestures held were let go in `event`, the tree forgets its hover and capture).
        // The sideways part of the wheel over the project list steps the folder's tab (`folders.rs`); the event goes on to
        // the list as the wheel's.
        if let InputEvent::Wheel { x, y, horizontal_steps, horizontal_pixels, vertical_pixels, .. } = ev {
            self.folder_wheel((x, y), (horizontal_steps, horizontal_pixels), vertical_pixels, cx);
        }
        let finger = self.by_finger();
        let (wheel_step, look, pane) = (&mut self.wheel_step, &self.settings.look, self.pane.as_ref().map(|open| &open.pane));
        let was_hover = self.state.tree.hover;
        if let Some(out) = node_host::tree_pointer(&mut self.state.tree, &self.laid, &ev, self.state.scale120, cx.now().saturating_duration_since(self.started), finger, |scroll, steps, pixels| wheel_step.delta(scroll, look, self.state.scale120, pane, steps, pixels)) {
            self.set_cursor(out.cursor, cx);
            let scrolled = out.changed && matches!(ev, InputEvent::Wheel { .. });
            self.apply(out, cx);
            // The pointer coming onto an item that opens a list beside the menu opens it at once (not on a click's release).
            if self.hover_opens_sub(was_hover) { self.rebuild(cx); }
            self.bars_pointer(&ev, cx);
            // A drag of a selection goes on when the wheel moved the text under the still pointer: the pointer's place is sent
            // again (as GTK's window does after a layout, `gdk_surface_request_motion`), and the drag's own step takes it (the
            // wheel's event carries the pointer's place).
            if let InputEvent::Wheel { x, y, .. } = ev && scrolled && (self.reader.dragging() || self.summary_held()) {
                self.event_inner(InputEvent::PointerMove { x, y }, cx);
            }
            return;
        }
        let out = match ev {
            // A finger of the terminal is the node's; any other is the window's own (`touch.rs`).
            InputEvent::Touch { .. } if to_pane => Outcome::default(),
            InputEvent::Touch { id, phase, x, y, time_ms } => { self.finger_event(touch::Sample { id, phase, x, y, time_ms }, cx.now(), cx); return; }
            InputEvent::Key { keysym, mods, pressed: true, repeat, .. } => {
                // Escape folds the open list first, then clears a query that is there. It never quits (the old hub's Esc
                // does not close it either; Ctrl+Q does).
                if keysym == 0xff1b && (self.bar_fold() || self.search_clear()) { self.rebuild(cx); }
                // Enter and Space with no modifier are GTK's `activate` keys: the node with the walk's focus is clicked
                // (once a press: a held key does not click it again and again).
                let plain = !(mods.shift || mods.ctrl || mods.alt || mods.logo);
                let activate = plain && matches!(keysym, 0x20 | 0xff80 | 0xff0d | 0xfe34 | 0xff8d);
                if activate && repeat { return; }
                if matches!(keysym, 0xff09 | 0xfe20) { self.walk_keys(); }
                self.state.tree.key(&self.laid, match keysym { 0xff09 => KeyInput::Tab, 0xfe20 => KeyInput::BackTab, 0xff1b => KeyInput::Escape, _ if activate => KeyInput::Activate, _ => KeyInput::Other(keysym) })
            }
            _ => Outcome::default(),
        };
        self.apply(out, cx);
    }
    /// The pointer's part for the scroll bars: a move over a list shows its bar, near its edge swells it (a new width of
    /// what takes the pointer: the tree is laid out again); what changed of the bars is marked.
    fn bars_pointer(&mut self, ev: &InputEvent, cx: &mut Cx) {
        // The bars are a pointer's thing: a finger's move or press neither shows a bar nor swells it (its leave still lets
        // a swollen one go).
        let by_finger = self.by_finger() &&!matches!(ev, InputEvent::PointerLeave);
        if !by_finger && node_host::bars_pointer(&mut self.state.tree, &self.laid, ev, self.state.scale120, cx.now()) {
            self.rebuild(cx);
        } else {
            node_host::bars_frame(&mut self.state.tree, &mut self.laid, self.state.scale120, cx);
        }
    }
}
impl Content for Ui {
    fn accepts_drop(&self, x: f64, y: f64) -> bool { self.in_term(x, y) || self.over_composer(x, y) }
    fn resize(&mut self, logical: Size, scale120: u32, cx: &mut Cx) {
        self.state.viewport = SizePx { w: crate::app::device_size(logical, scale120).w as i32, h: crate::app::device_size(logical, scale120).h as i32 };
        self.state.scale120 = scale120;
        self.rebuild(cx);
    }
    fn event(&mut self, ev: InputEvent, cx: &mut Cx) {
        // The pointer left the window or the window lost the keyboard: a button held over the window is no longer its own (a
        // compositor that breaks the grab, as the overview, Alt+Tab or the lock screen, sends the leave without the release).
        // Every gesture the window holds is let go here, in one place, before anything takes the event: the drag on the
        // reader's text with its scroll past the edge, the press in its search field, the row in the hand; and, on the leave,
        // which side a held button belongs to (the tree forgets its capture, the terminal node is told the leave below).
        // A key held when the keyboard leaves the window counts as released: a dictation held by Space ends as a release does.
        self.update.input(&ev);
        // A key or a press starts a gesture of its own: what an earlier one took the keyboard from is forgotten (`keyboard.rs`).
        if matches!(ev, InputEvent::Key { pressed: true, .. } | InputEvent::PointerButton { pressed: true, .. }) { self.keys_left = None; }
        // The release of a key a layer took on its press is the layer's too when the press closed it (Esc on a popup): the
        // session never sees a release without its press. A layer that stays open takes the release itself, and a window
        // combination's release is taken where its press was (`swallowed`).
        if let InputEvent::Key { raw, pressed, .. } = &ev {
            let layer = !matches!(self.keyboard(), Keyboard::Has(_));
            if *pressed { self.layer_key = layer.then_some(*raw); }
            else if self.layer_key.take_if(|k| *k == *raw).is_some() && !layer && !self.swallowed.contains(raw) { return; }
        }
        if matches!(ev, InputEvent::KeyboardFocus(false)) { self.voice_keyboard_left(); }
        if matches!(ev, InputEvent::PointerLeave | InputEvent::KeyboardFocus(false)) && (self.reader_let_go(cx) | self.reorder_cancel() | self.field_let_go(cx) | self.summary_let_go(cx)) { self.rebuild(cx); }
        if matches!(ev, InputEvent::PointerLeave) { self.route.let_go(); }
        // The touchpad's lift ends its swipe over the project list (`folders.rs`), as the leave and any move of the pointer
        // do (a swipe is one still pointer's: the parts of a wheel's detent left on the list do not add up after a trip
        // elsewhere); the lift is no one else's.
        if matches!(ev, InputEvent::WheelStop | InputEvent::PointerLeave | InputEvent::PointerMove { .. }) { self.folder_swipe_end(); }
        if matches!(ev, InputEvent::WheelStop) { return; }
        if let InputEvent::KeyboardFocus(focused) = ev {
            self.win_focus = focused;
            if !focused && (self.close_menu() | self.close_chrome() | self.icon_close(cx) | self.move_close(cx) | self.quick_close(cx) | self.end_edit(true, cx) | self.search_blur()) { self.rebuild(cx); }
        } else if let InputEvent::PasteAnswer { ticket, board, content } = ev {
            self.paste_answer(ticket, board, content, cx);
        } else { self.event_inner(ev, cx); }
        // What was asked to be pasted during the event and not by the node is the field's that has the keyboard.
        self.claim_field_pastes(cx);
        self.sync_keys(cx);
        self.ask_save_time(cx);
    }
    fn initial_size(&self) -> Option<Size> { self.saved_window_size().map(|(w, h)| Size { w, h }) }
    fn floating_size(&mut self, logical: Size, cx: &mut Cx) {
        self.window_size(logical.w, logical.h);
        self.ask_save_time(cx);
    }
    /// The window is leaving (`wl::window::leave`, whichever door was taken). In order:
    /// 1. what is not written yet is written now (`flush_state`), not at its 500 ms time;
    /// 2. the sessions are let go, never ended: the terminal view (`pane`) and the observer connections with the unit
    ///    watcher, the file watch and the load channel (`data`) are closed and no message is sent — each session lives
    ///    on in its own process and the next window finds it;
    /// 3. the tray item leaves the bus (`tray`).
    fn close(&mut self) {
        self.ask_flush();
        self.flush_state();
        self.pane = None;
        self.data = None;
        self.tray = None;
    }
    fn attach(&mut self, handle: &LoopHandle<'static, Win>, cx: &mut Cx) {
        self.handle = Some(handle.clone());
        self.reader.attach(handle);
        self.overview.summaries.attach(handle);
        self.account.attach(handle); self.usage.attach(handle); self.trash.attach(handle);
        self.picker.attach(handle);
        self.deleting.stops.attach(handle);
        self.registry.attach(handle);
        self.ask_attach(handle);
        self.start_alerts(handle);
        self.report_attach(handle);
        self.chat_attach(handle);
        self.gallery.attach(handle);
        if self.data.is_some() {
            if let Some(why) = self.account.ask(&self.places) { self.toast_error(crate::i18n::trf("Could not read the account: {0}", &[&why]), cx); }
            self.usage.startup(cx.now());
            // A window of real data asks what it is (a release of the install, a developer build, neither) and checks once.
            self.update = update::Update::live();
            self.update.attach(handle, cx.now());
        }
        if let Some(data) = &mut self.data { data.attach(handle); }
        self.start_tray(handle);
        self.style_attach(handle);
        self.link.trusts.attach(handle);
        // The sessions' bus opens off the loop: what the window is attached to comes as `SessionEvent::UnitsReady`
        // (`launch.rs`). Without them (the sample, a channel that could not join the loop) nothing is judged dead.
        if self.data.as_ref().and_then(Data::sessions).is_none() { self.sessions_up(None); }
    }
    fn front(&mut self, front: bool) {
        self.alerts_front(front);
        self.update.set_front(front, Instant::now());
    }
    fn wake(&mut self, cx: &mut Cx) {
        let model = self.data.as_mut().and_then(Data::pump);
        let events = self.data.as_mut().map(Data::take_events).unwrap_or_default();
        if let Some(config) = self.data.as_mut().and_then(Data::take_config) {
            let (language, style) = (self.settings.language, rustam_style::generation());
            self.config_taken(&config);
            self.said_failed(cx);
            // the language of the file is not the one the window drew in: everything is drawn again
            if self.settings.language != language { self.language_changed(cx); }
            // so is the style: the file names another one than the one in force
            if rustam_style::generation() != style { self.style_changed(cx); }
            self.style_say(cx);
            // the open terminal looks in the roots of the settings it was made with no more
            if let Some(session) = self.pane.as_ref().map(|open| open.session.clone()) {
                let roots = self.search_roots(&session);
                if let Some(open) = self.pane.as_mut() { open.pane.set_roots(roots); open.pane.set_open_at_line(self.settings.open_at_line.clone()); }
            }
        }
        if let Some(problem) = self.data.as_mut().and_then(Data::take_config_problem) { self.config_problem(problem, cx); }
        self.style_heard(cx);
        self.take_inbox();
        self.take_alert_shows(cx);
        self.reader_wake(cx);
        self.gallery_wake(cx);
        if self.account.take() | self.usage.take(cx.now()) | self.take_update(cx) { self.rebuild(cx); }
        self.take_trash(cx);
        self.take_picks(cx);
        self.take_summaries(cx);
        self.take_stops(cx);
        self.take_trusts(cx);
        self.take_plugin(cx);
        self.session_news(model, events, cx);
        self.take_registry(cx);
        self.take_questions(cx);
        self.take_reports(cx);
        self.take_chat(cx);
        self.take_voice(cx);
        self.take_reader_opened(cx);
        self.take_ask_pictures(cx);
        self.run_commands(cx);
        self.sync_keys(cx);
        self.with_pane(cx, |pane, cx| pane.wake(cx));
        self.dataless_row_follows_pane(cx);
        self.ask_save_time(cx);
    }
    fn take_activation(&mut self) -> Option<String> { self.activation.take() }
    fn ready(&self) -> bool { self.attaching.ready() }
    fn settled(&self) -> bool { self.attaching.settled() }
    fn took_over(&mut self, cx: &mut Cx) { self.arrived(cx); }
    fn exported(&mut self, handle: &str) { self.picker.exported(handle); }
    fn tick(&mut self, now: Instant, cx: &mut Cx) {
        self.players.tick(now, cx);
        self.touch_tick(now, cx);
        self.drag_tick(cx);
        self.with_pane(cx, |pane, cx| pane.tick(now, cx));
        node_host::bars_frame(&mut self.state.tree, &mut self.laid, self.state.scale120, cx);
    }
    /// The loop's one exact-time slot may be the script's, the node's or the toasts': whoever's time has come is served,
    /// and the later time of the other is asked for again.
    fn timer(&mut self, now: Instant, cx: &mut Cx) {
        if let Some(action) = self.schedule.take_due(now) {
            let marked = self.run_step(action.clone(), cx);
            node_host::script_done(&action, marked);
            self.sync_keys(cx);
        }
        if node_host::node_due(&mut self.pane_due, now) { self.with_pane(cx, |pane, cx| pane.timer(now, cx)); }
        if self.toasts.expire(now) { self.rebuild(cx); }
        self.touch_timer(now, cx);
        if self.tip.expire(now, &self.laid) { self.rebuild(cx); }
        if self.usage.ring_timer(now) { self.rebuild(cx); }
        if self.usage.label_timer(now) { self.rebuild(cx); }
        self.reader_edge(now, cx);
        self.overview_edge(now, cx);
        if self.save_timer(now) { self.rebuild(cx); }
        // a bar's fade out whose time came
        node_host::bars_frame(&mut self.state.tree, &mut self.laid, self.state.scale120, cx);
        self.sync_keys(cx);
        self.ask_save_time(cx);
    }
    fn dues(&self) -> crate::app::Dues { crate::app::Dues::Full(self.due()) }
    /// The window's frame ticks are the films', the list's glide, a held divider's move, the scroll bars' transitions and
    /// the node's (a taken frame, its glide).
    fn ticks(&self) -> crate::app::Dues {
        let own = [self.glide_due(), self.drag_due(), self.state.tree.bars.tick_due()].into_iter().flatten().min();
        node_host::ticks(&self.players, self.pane.as_ref().map(|open| &open.pane), own)
    }
    fn draw(&mut self, canvas: &mut Canvas<'_>, damage: &[Rect]) {
        let rects: Vec<RectPx> = damage.iter().copied().map(tree_rect).collect();
        let pane = self.pane.as_mut().map(|open| (open.tree_id, &mut open.pane));
        // The texts the layout laid out to measure them are drawn as laid, not laid out again.
        self.painted.adopt(&self.measures);
        let mut painter = CanvasPainter::new(canvas, &mut self.players, pane, Some(&mut self.usage.picture)).with_icons(&mut self.icons).with_thumbs(self.reader.thumbs()).with_card_screen(self.card_screen.pixmap()).with_gallery(&self.gallery).with_laid(&mut self.painted);
        paint(&self.laid, &self.root, &rects, &mut painter);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use super::menu::RowKind;
    use super::view::{PROJECT_SCROLL, project_key, view};
    use rustam_tree::{Color, ImageSpec, Measure, Painter, Stroke, TermSpec, TextSpec, diff};
    struct MockMeasure;
    impl Measure for MockMeasure {
        fn text(&self, spec: &TextSpec, width: Option<i32>, scale: u32) -> SizePx {
            let w = spec.spans.iter().map(|s| s.text.chars().count() as i32 * 7 * scale as i32 / 120).sum();
            SizePx { w: width.map_or(w, |limit| w.min(limit)), h: (16 * scale / 120) as i32 }
        }
        fn image(&self, _: &ImageSpec, scale: u32) -> SizePx { SizePx { w: (32 * scale / 120) as i32, h: (32 * scale / 120) as i32 } }
    }
    #[derive(Default)]
    struct CountPainter { fills: usize, texts: usize, anims: usize }
    impl Painter for CountPainter {
        fn push_clip(&mut self, _: RectPx, _: Option<f32>) {}
        fn pop_clip(&mut self) {}
        fn fill(&mut self, _: RectPx, _: Color, _: f32, _: f32) { self.fills += 1; }
        fn stroke(&mut self, _: RectPx, _: &Stroke, _: f32, _: f32) {}
        fn text(&mut self, _: RectPx, _: &TextSpec, _: f32) { self.texts += 1; }
        fn image(&mut self, _: RectPx, _: &ImageSpec, _: f32) {}
        fn anim(&mut self, _: RectPx, _: &rustam_tree::AnimSpec, _: Key, _: f32) { self.anims += 1; }
        fn term(&mut self, _: RectPx, _: &TermSpec, _: RectPx) {}
    }
    fn lay(model: &Model, state: &ViewState) -> (Node, Laid) {
        let root = view(model, state);
        let laid = layout_with_state(&root, state.viewport, state.scale120, &MockMeasure, &state.tree);
        (root, laid)
    }
    fn intersects(a: RectPx, b: RectPx) -> bool { a.intersect(b).w > 0 && a.intersect(b).h > 0 }
    #[test]
    fn three_panels_visible_rows_and_painter() {
        let model = Model::sample();
        for scale in [120, 168] {
            // 28 points over the old 942: the draft strip takes them, the columns are as high as before and show the same rows.
            let state = ViewState { viewport: SizePx { w: (1405 * scale / 120) as i32, h: (970 * scale / 120) as i32 }, scale120: scale, ..ViewState::default() };
            let (root, laid) = lay(&model, &state);
            let p = laid.get(Key::from_text("projects-panel")).unwrap().rect;
            let s = laid.get(Key::from_text("sessions-panel")).unwrap().rect;
            let w = laid.get(Key::from_text("work-panel")).unwrap().rect;
            // The columns stand under the notice lane and have the rest of the window.
            let lane = laid.get(permission::lane_key()).unwrap().rect;
            assert_eq!((lane.y, lane.h), (0, rustam_tree::logical_px(permission::STRIP_H, scale)));
            // and end on the draft strip, the window's last row
            let strip = laid.get(draft::strip_key()).unwrap().rect;
            assert_eq!((strip.bottom(), strip.h), (state.viewport.h, lane.h));
            assert_eq!(p.x, 0); assert_eq!(p.y, lane.h); assert_eq!(p.bottom(), strip.y);
            assert_eq!(w.right(), state.viewport.w); assert_eq!((s.y, s.bottom()), (lane.h, strip.y));
            assert_eq!(p.right() + laid.get(Key::from_text("project-divider")).unwrap().rect.w, s.x);
            assert_eq!(s.right() + laid.get(Key::from_text("session-divider")).unwrap().rect.w, w.x);
            assert!(laid.get(project_key(0)).is_some());
            assert!(laid.get(session_key(0)).is_some());
            assert_eq!(anim_rects(&laid).len(), 6, "three working sessions and their three projects");
            assert!(anim_rects(&laid).iter().all(|(_, asset, _, fps)| *asset == 1 && *fps == widgets::FILM_FPS));
            let mut painter = CountPainter::default();
            paint(&laid, &root, &[RectPx { x: 0, y: 0, w: state.viewport.w, h: state.viewport.h }], &mut painter);
            assert!(painter.fills > 0 && painter.texts > 0 && painter.anims == 6);
        }
    }
    #[test]
    fn selection_hover_scroll_and_noop_damage() {
        let model = Model::sample(); let mut state = ViewState::default();
        let (_, old) = lay(&model, &state);
        state.selected_project = 1;
        let (_, selected) = lay(&model, &state);
        let dirty = diff(&old, &selected);
        let old_row = old.get(project_key(0)).unwrap().rect;
        let new_row = old.get(project_key(1)).unwrap().rect;
        assert!(dirty.iter().any(|d| intersects(*d, old_row)));
        assert!(dirty.iter().any(|d| intersects(*d, new_row)));
        assert!(dirty.iter().all(|d| d.w < state.viewport.w));
        let p = Point { x: new_row.x + 3, y: new_row.y + 3 };
        state.selected_project = 0;
        let outcome = state.tree.pointer_move(&old, p);
        assert!(outcome.changed);
        let (_, hovered) = lay(&model, &state);
        let hover_dirty = diff(&old, &hovered);
        assert!(hover_dirty.iter().all(|d| d.h <= new_row.h * 2));
        let scroll = old.get(PROJECT_SCROLL).unwrap().rect;
        let outcome = state.tree.wheel(&old, Point { x: scroll.x + 8, y: scroll.y + 8 }, 0, 180);
        assert!(outcome.changed);
        let (_, scrolled) = lay(&model, &state);
        assert!(diff(&old, &scrolled).iter().all(|d| d.x < scroll.right() && d.right() <= scroll.right()));
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(model, stats.clone(), Arc::default(), Vec::new());
        let mut cx = Cx::default(); ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let before = stats.counts(); cx.take_marks(Rect::new(0, 0, 1405, 942));
        ui.event(InputEvent::KeyboardFocus(true), &mut cx);
        assert_eq!(stats.counts(), before);
        assert!(cx.take_marks(Rect::new(0, 0, 1405, 942)).is_empty());
    }
    fn inside(inner: RectPx, outer: RectPx) -> bool { inner.x >= outer.x && inner.y >= outer.y && inner.right() <= outer.right() && inner.bottom() <= outer.bottom() }
    #[test]
    fn visible_part_of_project_list_has_no_gaps() {
        let model = Model::sample();
        for scale in [120, 168] {
            let state = ViewState { viewport: SizePx { w: (1405 * scale / 120) as i32, h: (942 * scale / 120) as i32 }, scale120: scale, ..ViewState::default() };
            let (_, laid) = lay(&model, &state);
            let list = laid.get(PROJECT_SCROLL).unwrap().rect;
            let mut keys: Vec<Key> = model.projects.iter().flat_map(|p| [project_key(p.id), view::project_all_key(p.id)]).collect();
            keys.extend((0..3).map(|i| Key::from_text("section").child_number(i)));
            let mut rects: Vec<RectPx> = keys.iter().filter_map(|k| laid.get(*k)).map(|i| i.rect).collect();
            rects.sort_by_key(|r| r.y);
            assert_eq!(rects[0].y, list.y, "scale {scale}");
            for pair in rects.windows(2) { assert!((0..=1).contains(&(pair[1].y - pair[0].bottom())), "gap at scale {scale}: {pair:?}"); }
            assert!(rects.last().unwrap().bottom() >= list.bottom(), "list not filled at scale {scale}");
            assert!(rects.len() < model.projects.len() + 3, "only the visible part is built");
        }
    }
    #[test]
    fn selecting_a_project_marks_sessions_work_and_two_rows_only() {
        let model = Model::sample(); let mut state = ViewState::default();
        let (_, old) = lay(&model, &state);
        state.selected_project = 1;
        let (_, new) = lay(&model, &state);
        let dirty = diff(&old, &new);
        let sessions = old.get(Key::from_text("sessions-panel")).unwrap().rect;
        let (a, b) = (old.get(project_key(0)).unwrap().rect, old.get(project_key(1)).unwrap().rect);
        let rows = RectPx { x: a.x, y: a.y.min(b.y), w: a.w, h: a.bottom().max(b.bottom()) - a.y.min(b.y) };
        assert!(!dirty.is_empty());
        for d in &dirty { assert!(d.x >= sessions.x || inside(*d, rows), "stray mark {d:?}"); }
        let area: i64 = dirty.iter().map(|d| i64::from(d.w) * i64::from(d.h)).sum();
        assert!(area < i64::from(state.viewport.w) * i64::from(state.viewport.h) * 3 / 4, "marked {area}");
    }
    fn fresh() -> (Ui, Arc<UiStats>, Cx) {
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(Model::sample(), stats.clone(), Arc::default(), Vec::new());
        let mut cx = Cx::default(); ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        (ui, stats, cx)
    }
    /// The shape the window is told on each pointer event: the text bar over a field, GTK's col-resize over a divider,
    /// the arrow over the empty page; a key says nothing (the shape under a resting pointer stays).
    #[test]
    fn a_pointer_event_names_the_shape_under_the_pointer_and_a_key_names_none() {
        let (mut ui, _, mut cx) = fresh();
        let over = |ui: &mut Ui, key: Key, cx: &mut Cx| {
            let r = ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} laid")).rect;
            ui.event(InputEvent::PointerMove { x: f64::from(r.x + r.w / 2), y: f64::from(r.y + r.h / 2) }, cx);
            cx.take_cursor()
        };
        assert_eq!(over(&mut ui, search::field_key(), &mut cx), Some(Cursor::Text));
        assert_eq!(over(&mut ui, overview::summary_key(), &mut cx), Some(Cursor::Text));
        assert_eq!(over(&mut ui, Key::from_text("project-divider"), &mut cx), Some(Cursor::ResizeHorizontal));
        ui.event(InputEvent::Key { raw: 38, keysym: 0x61, unshifted: 0x61, base: 0x61, keypad: false, text: Some("a".into()), mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert_eq!(cx.take_cursor(), None, "a key says nothing about the pointer");
        let page = ui.laid.get(overview::summary_key()).unwrap().rect;
        ui.event(InputEvent::PointerMove { x: f64::from(page.x + page.w / 2), y: f64::from(page.bottom() + 300) }, &mut cx);
        assert_eq!(cx.take_cursor(), Some(Cursor::Arrow), "the empty page: the arrow");
        ui.event(InputEvent::PointerLeave, &mut cx);
        assert_eq!(cx.take_cursor(), Some(Cursor::Arrow));
    }
    #[test]
    fn event_flow_hover_click_wheel() {
        let full = Rect::new(0, 0, 1405, 942);
        let (mut ui, stats, mut cx) = fresh();
        let row = ui.laid.get(project_key(1)).unwrap().rect;
        let (x, y) = (f64::from(row.x + 20), f64::from(row.y + 10));
        let before = stats.counts().0;
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        let marks = cx.take_marks(full);
        assert_eq!(stats.counts().0, before + 1);
        assert!(!marks.is_empty() && marks.len() <= 2 && marks.iter().all(|m| m.height() <= row.h * 2), "{marks:?}");
        ui.event(InputEvent::PointerMove { x, y: y + 1.0 }, &mut cx);
        assert_eq!(stats.counts().0, before + 1, "same row: no rebuild");
        assert!(cx.take_marks(full).is_empty());
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut cx);
        assert_eq!(ui.state.selected_project, 1);
        let marks = cx.take_marks(full);
        let sessions = ui.laid.get(Key::from_text("sessions-panel")).unwrap().rect;
        assert!(marks.iter().any(|m| m.x0 >= sessions.x), "sessions column rebuilt");
        assert!(marks.iter().map(|m| m.area()).sum::<u64>() < full.area() * 3 / 4);
        let list = ui.laid.get(PROJECT_SCROLL).unwrap().rect;
        ui.event(InputEvent::Wheel { x: f64::from(list.x + 8), y: f64::from(list.y + 8), horizontal_steps: 0.0, vertical_steps: 1.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
        let marks = cx.take_marks(full);
        assert!(!marks.is_empty() && marks.iter().all(|m| m.x1 <= list.right()), "{marks:?}");
        assert!(ui.state.tree.scroll.get(&PROJECT_SCROLL).is_some_and(|o| o.y > 0));
    }
    /// The window reads the time only from the pass (`Cx::now`): two rebuilds at one "now" mark the same, however much
    /// wall time goes between them (the status dots of the three working sessions turn a frame every 66 ms); moved by
    /// one frame, the same rebuild marks the three dots.
    #[test]
    fn two_rebuilds_at_one_now_mark_the_same_and_only_the_pass_time_turns_the_dots() {
        // The films' time starts at the window's start: the window and the pass are made at one "now", so the first
        // rebuild is at tick 0 however long the window takes to make (a debug build under load took more than a frame,
        // and the first rebuild came at tick 1, whose next tick is a key).
        let mut cx = Cx::default();
        let mut ui = Ui::new_at(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new(), cx.now());
        let full = Rect::new(0, 0, 1405, 942);
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(full);
        ui.rebuild(&mut cx);
        let first = cx.take_marks(full);
        std::thread::sleep(Duration::from_millis(80));
        ui.rebuild(&mut cx);
        let second = cx.take_marks(full);
        assert_eq!(first, second, "the wall clock moved, the pass's time did not: nothing new is marked");
        // The dot's next key is tick 2 (133 ms): tick 1 differs from tick 0 by less than a step of the film.
        cx.set_now(cx.now() + Duration::from_millis(70));
        ui.rebuild(&mut cx);
        assert_eq!(cx.take_marks(full), first, "tick 1 is not a key of the dot: nothing new is marked");
        cx.set_now(cx.now() + Duration::from_millis(70));
        ui.rebuild(&mut cx);
        let dots = cx.take_marks(full);
        // The sample's working projects in sight at 942 px are Rustam and Project 8: Project 15's row (y 903) is past the
        // list's end (894) in the merged layout of 26.11 (each branch alone still had it in sight).
        assert_eq!(dots.len(), 5, "at the next key the five status dots in sight turn (three sessions, two projects): {dots:?}");
        assert!(dots.iter().all(|d| d.area() <= 20 * 20), "only the dots: {dots:?}");
    }
    #[test]
    fn three_working_sessions_make_three_players_with_one_asset() {
        let (ui, _, _) = fresh();
        let rects = anim_rects(&ui.laid);
        // Three sessions' dots and the two working projects in sight (Project 15's row is past the list's end at 942 px).
        assert_eq!(rects.len(), 5, "the three sessions' dots and the projects' in sight");
        assert!(rects.iter().all(|(_, asset, _, fps)| *asset == 1 && *fps == widgets::FILM_FPS && widgets::FILM_FPS == 15));
    }
    #[test]
    fn script_timer_is_separate_from_the_frame_gated_tick() {
        let mut cx = Cx::default();
        let t0 = Instant::now();
        cx.request_timer_at(t0 + Duration::from_millis(500));
        assert!(cx.take_deadline().is_none(), "a script time does not borrow the animation tick");
        cx.request_tick_at(t0 + Duration::from_millis(100));
        assert_eq!(cx.take_timer(), Some(t0 + Duration::from_millis(500)));
        assert_eq!(cx.take_deadline(), Some(t0 + Duration::from_millis(100)));
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(Model::sample(), stats, Arc::default(), parse_script("wait 300;select-project 1").unwrap());
        let mut cx = Cx::default(); ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_deadline();
        ui.initial(&mut cx);
        assert!(ui.due().is_some() && cx.take_deadline().is_none());
        ui.timer(Instant::now(), &mut cx);
        assert!(ui.due().is_some_and(|due| due > t0 + Duration::from_millis(250)), "next action told to the timer, after the wait");
        assert!(cx.take_deadline().is_none());
    }
    #[test]
    fn script_hover_marks_an_unselected_row_and_not_the_selected_one() {
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(Model::sample(), stats, Arc::default(), parse_script("hover 120,130;hover 120,180").unwrap());
        let mut cx = Cx::default(); ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let full = Rect::new(0, 0, 1405, 942);
        cx.take_marks(full);
        let (first, second) = (ui.laid.get(project_key(0)).unwrap().rect, ui.laid.get(project_key(1)).unwrap().rect);
        assert!(first.y <= 130 && 130 < first.bottom() && second.y <= 180 && 180 < second.bottom(), "rows under the script points: {first:?} {second:?}");
        ui.initial(&mut cx);
        ui.timer(Instant::now(), &mut cx);
        assert!(cx.take_marks(full).is_empty(), "row 0 is selected: its fill is the same hovered or not, nothing to repaint");
        ui.timer(Instant::now(), &mut cx);
        let marks = cx.take_marks(full);
        assert!(!marks.is_empty() && marks.iter().all(|m| m.y0 >= first.y && m.y1 <= second.bottom()), "{marks:?}");
    }
    #[test]
    fn the_pointer_shows_the_project_lists_bar_swells_it_at_the_edge_and_lightens_the_thumb_under_it() {
        let now = Instant::now();
        let mut ui = Ui::new_at(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new(), now);
        let mut cx = Cx::new(now);
        ui.resize(Size { w: 1405, h: 400 }, 120, &mut cx);
        let full = Rect::new(0, 0, 1405, 400);
        cx.take_marks(full);
        let scroll = ui.laid.index.get(&PROJECT_SCROLL).copied();
        let key = ui.laid.items.iter().find(|i| i.parent == scroll && i.kind_tag == rustam_tree::KindTag::ScrollThumb).expect("the project list scrolls").key;
        let thumb = ui.laid.get(key).expect("the project list scrolls").rect;
        assert!(ui.laid.bars.is_empty() && ui.state.tree.bars.tick_due().is_none(), "an idle list shows no bar and ticks nothing");
        // a move over the list, away from its edge: the bar fades in, thin (3 px, 4 px from the edge), 20 % white
        ui.event(InputEvent::PointerMove { x: f64::from(thumb.x - 80), y: f64::from(thumb.y + 5) }, &mut cx);
        let t = now + Duration::from_millis(300);
        cx.set_now(t);
        ui.tick(t, &mut cx);
        let paint = ui.laid.bars[&PROJECT_SCROLL];
        let edge = ui.laid.get(PROJECT_SCROLL).unwrap().inner.right();
        assert_eq!((paint.slider.x, paint.slider.w, paint.slider_color.a), (edge - 7, 3, 51));
        assert!(cx.take_marks(full).iter().any(|m| m.x1 == edge), "the bar's place is repainted");
        // on the thumb: over (wide, what takes the pointer is 24 px) and under the pointer (40 %)
        ui.event(InputEvent::PointerMove { x: f64::from(thumb.x + thumb.w / 2), y: f64::from(thumb.y + thumb.h / 2) }, &mut cx);
        assert_eq!(ui.state.tree.hover, Some(key));
        assert_eq!(ui.laid.get(key).unwrap().rect.w, 24);
        let t = t + Duration::from_millis(200);
        cx.set_now(t);
        ui.tick(t, &mut cx);
        let paint = ui.laid.bars[&PROJECT_SCROLL];
        assert_eq!((paint.slider.x, paint.slider.w, paint.slider_color.a, paint.trough_color.a), (edge - 16, 8, 102, 26));
        // over it never fades: no time is held for it
        assert_eq!(ui.state.tree.bars.due(None), None);
    }
    #[test]
    fn pressing_moving_and_releasing_on_the_scroll_thumb_scrolls_the_project_list_and_a_track_press_pages_it() {
        let now = Instant::now();
        let mut ui = Ui::new_at(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new(), now);
        let mut cx = Cx::new(now);
        ui.resize(Size { w: 1405, h: 400 }, 120, &mut cx);
        let scroll = ui.laid.index.get(&PROJECT_SCROLL).copied();
        let thumb = ui.laid.items.iter().find(|i| i.parent == scroll && i.kind_tag == rustam_tree::KindTag::ScrollThumb).expect("the project list scrolls").rect;
        let (x, y) = (f64::from(thumb.x + thumb.w / 2), f64::from(thumb.y + thumb.h / 2));
        let selected = ui.state.selected_project;
        assert_eq!(ui.state.tree.scroll.get(&PROJECT_SCROLL).map_or(0, |o| o.y), 0);
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerMove { x, y: y + 60.0 }, &mut cx);
        let dragged = ui.state.tree.scroll[&PROJECT_SCROLL].y;
        assert!(dragged > 0, "the list followed the thumb: {dragged}");
        ui.event(InputEvent::PointerButton { x, y: y + 60.0, button: 0x110, pressed: false }, &mut cx);
        assert_eq!(ui.state.selected_project, selected, "the rows under the bar took no press");
        ui.event(InputEvent::PointerMove { x, y: y + 120.0 }, &mut cx);
        assert_eq!(ui.state.tree.scroll[&PROJECT_SCROLL].y, dragged, "released: the thumb is let go");
        let thumb = ui.laid.items.iter().find(|i| i.parent == scroll && i.kind_tag == rustam_tree::KindTag::ScrollThumb).unwrap().rect;
        let below = f64::from(thumb.bottom() + 2);
        ui.event(InputEvent::PointerButton { x, y: below, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y: below, button: 0x110, pressed: false }, &mut cx);
        assert!(ui.state.tree.scroll[&PROJECT_SCROLL].y > dragged, "a press on the track below pages down");
    }
    /// `open-session ID` on the sample (no data behind the window): the tab of the live session ID comes in the selected
    /// project and is selected, so the work area holds its terminal node; a second `open-session` of it selects the same row.
    /// A session id the session would refuse is refused by the parser.
    #[test]
    fn script_open_session_shows_the_terminal_of_a_live_session_on_the_sample() {
        assert!(parse_script("open-session sample-tab").is_err() && parse_script("open-session").is_err());
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(Model::sample(), stats, Arc::default(), Vec::new());
        let mut cx = Cx::default(); ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.initial(&mut cx);
        let rows = ui.model.sessions.len();
        let Some(ScriptAction::OpenSession(id)) = parse_script("open-session abc123def456").unwrap().pop() else { panic!("not open-session") };
        ui.run_script(ScriptAction::OpenSession(id), &mut cx);
        assert_eq!(view::selected_screen(&ui.model, &ui.state), Some("abc123def456"));
        assert_eq!(ui.pane.as_ref().map(|o| o.session.as_str()), Some("abc123def456"));
        assert!(ui.term_keys(), "opened as by the owner: the terminal has the keyboard");
        ui.run_script(ScriptAction::SelectSession(0), &mut cx);
        ui.run_script(ScriptAction::OpenSession("abc123def456".into()), &mut cx);
        assert_eq!(ui.model.sessions.len(), rows + 1, "one row for the session");
        assert_eq!(view::selected_screen(&ui.model, &ui.state), Some("abc123def456"));
    }

    /// A window without data: the row made for a session started beside it follows the node, so the end of the program
    /// brings the strip "Session ended" and takes "running" off the row.
    #[test]
    fn the_row_of_a_session_opened_on_the_sample_ends_with_its_program() {
        use rustam_proto::{ProgramState, frame::Message};
        let (mut ui, _, mut cx) = fresh();
        ui.initial(&mut cx);
        ui.run_script(ScriptAction::OpenSession("abc123def456".into()), &mut cx);
        let row = |ui: &Ui| ui.model.sessions.iter().find(|s| s.terminal.as_deref() == Some("abc123def456")).unwrap().clone();
        assert_eq!(row(&ui).subtitle, "running");
        let welcome: rustam_proto::Welcome = serde_json::from_str(&format!("{{\"proto\":{}}}", rustam_proto::PROTO)).unwrap();
        let exited = ProgramState::Exited { code: Some(0), signal: None };
        for message in [Message::Welcome(welcome), Message::SnapshotEnd, Message::ProgramState(exited.clone()), Message::Closing] {
            ui.pane.as_mut().unwrap().pane.test_receive(message, &mut cx);
        }
        assert!(ui.laid.get(bar::ended_key()).is_none());
        crate::app::Content::wake(&mut ui, &mut cx);
        assert_eq!(row(&ui).own.unwrap().state, Some(exited));
        assert_eq!(row(&ui).subtitle, data::ENDED);
        assert!(ui.laid.get(bar::ended_key()).is_some(), "the strip stands over the last screen");
    }
    /// The tab of the sample's session after its program ended: the strip "Session ended" over its last screen.
    fn ended_tab() -> (Ui, Cx) {
        use rustam_proto::{ProgramState, frame::Message};
        let (mut ui, _, mut cx) = fresh();
        ui.initial(&mut cx);
        ui.run_script(ScriptAction::OpenSession("abc123def456".into()), &mut cx);
        let welcome: rustam_proto::Welcome = serde_json::from_str(&format!("{{\"proto\":{}}}", rustam_proto::PROTO)).unwrap();
        let exited = ProgramState::Exited { code: Some(0), signal: None };
        for message in [Message::Welcome(welcome), Message::SnapshotEnd, Message::ProgramState(exited), Message::Closing] {
            ui.pane.as_mut().unwrap().pane.test_receive(message, &mut cx);
        }
        crate::app::Content::wake(&mut ui, &mut cx);
        assert!(ui.laid.get(bar::ended_key()).is_some());
        (ui, cx)
    }
    fn toast_with_button(ui: &mut Ui, cx: &mut Cx) {
        ui.toast_button_with("Moved to Archive", false, Some(toast::ToastButton { label: "Undo".into(), action: Box::new(|_, _| {}) }), cx);
    }
    /// A toast on a tab whose program ended stands above the strip "Session ended": its Resume and Close stay free.
    #[test]
    fn a_toast_stands_above_the_strip_session_ended() {
        let (mut ui, mut cx) = ended_tab();
        toast_with_button(&mut ui, &mut cx);
        let strip = ui.laid.get(bar::ended_key()).unwrap().rect;
        let shown = ui.laid.get(toast::toast_key()).unwrap().rect;
        assert!(shown.bottom() <= strip.y, "{shown:?} covers the strip {strip:?}");
        let term = ui.laid.get(TERM_VIEW).unwrap().rect;
        assert!(shown.y >= term.y, "and stays over the terminal {term:?}: {shown:?}");
    }
    /// The pointer stands still over the terminal and a toast comes up under it: its button is lit at once, before any
    /// move (the layout that brought it lights what lies under the pointer's last place).
    #[test]
    fn a_toast_that_comes_up_under_a_still_pointer_lights_its_button() {
        let (mut ui, mut cx) = ended_tab();
        toast_with_button(&mut ui, &mut cx);
        let button = ui.laid.get(toast::toast_button_key()).unwrap().rect;
        ui.toasts.dismiss(cx.now());
        ui.rebuild(&mut cx);
        assert!(ui.laid.get(toast::toast_key()).is_none());
        let (x, y) = (f64::from(button.x + button.w / 2), f64::from(button.y + button.h / 2));
        crate::app::Content::event(&mut ui, InputEvent::PointerMove { x, y }, &mut cx);
        assert!(ui.in_term(x, y), "the pointer is over the terminal");
        assert_eq!(ui.state.tree.hover, None);
        toast_with_button(&mut ui, &mut cx);
        assert_eq!(ui.state.tree.hover, Some(toast::toast_button_key()), "lit without a move");
        assert_eq!(ui.laid.get(toast::toast_button_key()).and_then(|i| i.fill), Some(rustam_style::Role::Hover.color()));
        // The pointer leaves the window: the next layout lights nothing.
        crate::app::Content::event(&mut ui, InputEvent::PointerLeave, &mut cx);
        ui.rebuild(&mut cx);
        assert_eq!(ui.state.tree.hover, None);
    }

    // ---- the columns: fold, rail, divider, F9, window keys ----
    /// The state file `window.json` in a folder of the test, removed with the returned guard.
    fn state_path(name: &str) -> super::test_dir::TestDir { super::test_dir::TestDir::new("t21", name).file("window.json") }
    /// The file as the next start reads it, once the window's save time has come (the window writes it then).
    fn saved(ui: &mut Ui, path: &std::path::Path) -> rustam_state::WindowState { ui.flush_state(); rustam_state::Store::open(path.to_path_buf()).0.state().clone() }
    fn with_state(name: &str) -> (Ui, Cx, super::test_dir::TestDir) {
        let (mut ui, _, mut cx) = fresh();
        let path = state_path(name);
        ui.open_state(path.clone());
        ui.rebuild(&mut cx);
        (ui, cx, path)
    }
    fn width_of(ui: &Ui, name: &str) -> i32 { ui.laid.get(Key::from_text(name)).unwrap().rect.w }
    fn click_at(ui: &mut Ui, cx: &mut Cx, x: f64, y: f64) {
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, cx);
    }
    fn click_key(ui: &mut Ui, cx: &mut Cx, key: Key) {
        let r = ui.laid.get(key).unwrap().rect;
        click_at(ui, cx, f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
    }
    /// Press on the divider strip, move (twice: the first move starts the drag), and release unless `hold`.
    fn drag(ui: &mut Ui, cx: &mut Cx, divider: &str, dx: f64, hold: bool) {
        let r = ui.laid.get(Key::from_text(divider)).unwrap().rect;
        let (x, y) = (f64::from(r.x + 2), 400.0);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
        ui.event(InputEvent::PointerMove { x: x + dx, y }, cx);
        ui.event(InputEvent::PointerMove { x: x + dx, y }, cx);
        // Held: the frame's tick comes and applies the moves.
        if hold { crate::app::Content::tick(ui, cx.now(), cx); } else { ui.event(InputEvent::PointerButton { x: x + dx, y, button: 0x110, pressed: false }, cx); }
    }
    /// The owner's "the resize lays the window down": every report of the pointer laid the whole window out again, and a
    /// mouse reports many times per frame. The moves between two frames are one width and one layout, at the frame's tick.
    #[test]
    fn the_moves_of_a_divider_between_two_frames_are_applied_once_at_the_frame_tick() {
        let (mut ui, mut cx, _path) = with_state("coalesce");
        let r = ui.laid.get(Key::from_text("project-divider")).unwrap().rect;
        let (x, y) = (f64::from(r.x + 2), 400.0);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut cx);
        // The first move starts the drag (the tree's capture) and is its first move: its width is asked for at once.
        ui.event(InputEvent::PointerMove { x: x + 10.0, y }, &mut cx);
        assert!(ui.drag_due().is_some(), "the move that started the drag is a move of it");
        crate::app::Content::tick(&mut ui, cx.now(), &mut cx);
        let before = ui.stats.counts().0;
        for step in 11..=40 { ui.event(InputEvent::PointerMove { x: x + f64::from(step), y }, &mut cx); }
        assert_eq!(ui.stats.counts().0, before, "no layout per report of the pointer");
        assert_eq!(ui.state.project_width, 244.0, "the first move's width is applied; the later ones wait for the frame");
        let due = ui.drag_due().expect("the held divider asks for the frame's tick");
        assert!(due <= cx.now(), "no frame waits: the tick comes at once");
        assert!(matches!(crate::app::Content::ticks(&ui), crate::app::Dues::Full(Some(at)) if at <= due), "the window's frame ticks hold it");
        crate::app::Content::tick(&mut ui, cx.now(), &mut cx);
        assert_eq!(ui.stats.counts().0, before + 1, "one layout for the thirty moves");
        assert_eq!(ui.state.project_width, 274.0, "the width of the last move");
        assert_eq!(ui.drag_due(), None, "applied: the divider asks for no tick");
        // A tick with no move since asks for nothing and lays nothing out.
        crate::app::Content::tick(&mut ui, cx.now(), &mut cx);
        assert_eq!(ui.stats.counts().0, before + 1);
        // The release applies the move not applied yet: the width ends where the pointer let go.
        ui.event(InputEvent::PointerMove { x: x + 50.0, y }, &mut cx);
        ui.event(InputEvent::PointerButton { x: x + 50.0, y, button: 0x110, pressed: false }, &mut cx);
        assert_eq!(ui.state.project_width, 284.0);
        assert!(ui.drag.is_none());
    }
    fn key(raw: u32, keysym: u32, ctrl: bool, shift: bool, pressed: bool) -> InputEvent {
        InputEvent::Key { raw, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Modifiers { ctrl, shift, ..Modifiers::default() }, pressed, repeat: false }
    }
    fn tap(ui: &mut Ui, cx: &mut Cx, raw: u32, keysym: u32, ctrl: bool, shift: bool) {
        ui.event(key(raw, keysym, ctrl, shift, true), cx);
        ui.event(key(raw, keysym, ctrl, shift, false), cx);
    }
    #[test]
    fn divider_drag_changes_the_width_and_writes_the_file_only_on_release() {
        let (mut ui, mut cx, path) = with_state("drag");
        assert_eq!(ui.laid.get(Key::from_text("project-divider")).unwrap().rect.x, 234);
        drag(&mut ui, &mut cx, "project-divider", 60.0, true);
        assert_eq!(ui.state.project_width, 294.0);
        assert_eq!(width_of(&ui, "projects-panel"), 294);
        assert!(!path.exists(), "nothing is written while the pointer holds the divider");
        ui.event(InputEvent::PointerButton { x: 296.0, y: 400.0, button: 0x110, pressed: false }, &mut cx);
        assert_eq!(saved(&mut ui, &path).project_width, 294.0);
        assert!(ui.drag.is_none());
        // Below 57: the rail, the full width is kept; from the rail past 62: full again.
        drag(&mut ui, &mut cx, "project-divider", -250.0, false);
        assert!(ui.state.project_folded && ui.state.project_width == 294.0);
        assert_eq!(width_of(&ui, "projects-panel"), 52);
        let file = saved(&mut ui, &path);
        assert!(file.project_folded && file.project_width == 294.0);
        drag(&mut ui, &mut cx, "project-divider", 30.0, false);
        assert!(!ui.state.project_folded && ui.state.project_width == 82.0, "{:?}", ui.state.projects_column());
        drag(&mut ui, &mut cx, "project-divider", -22.0, false);
        assert_eq!(ui.state.project_width, 62.0, "the narrowest full column");
        drag(&mut ui, &mut cx, "project-divider", -3.0, false);
        assert_eq!(ui.state.project_width, 62.0);
    }
    #[test]
    fn a_column_never_eats_the_work_area_and_a_drag_marks_only_what_moves() {
        let (mut ui, mut cx, path) = with_state("max");
        drag(&mut ui, &mut cx, "session-divider", 5000.0, true);
        assert_eq!(ui.state.session_width, 961.0);
        assert!(width_of(&ui, "work-panel") >= 200);
        ui.event(InputEvent::PointerButton { x: 1000.0, y: 400.0, button: 0x110, pressed: false }, &mut cx);
        assert_eq!(saved(&mut ui, &path).session_width, 961.0);
        let (mut ui, mut cx, _state) = with_state("marks");
        let full = Rect::new(0, 0, 1405, 942);
        cx.take_marks(full);
        drag(&mut ui, &mut cx, "session-divider", 40.0, false);
        let marks = cx.take_marks(full);
        assert_eq!(ui.state.session_width, 213.0);
        assert!(!marks.is_empty() && marks.iter().all(|m| m.x0 >= 234), "the project column is not repainted: {marks:?}");
        // The script's drag is the same thing.
        let before = ui.state.session_width;
        ui.run_script(ScriptAction::DragDivider(Side::Sessions, 30.0), &mut cx);
        assert_eq!(ui.state.session_width, before + 30.0);
        assert!(parse_script("fold-projects;fold-sessions;toggle-projects;next-session;prev-session;drag-divider sessions 40;drag-divider projects -12.5").is_ok());
        assert!(parse_script("drag-divider middle 3").is_err() && parse_script("drag-divider sessions x").is_err());
    }
    #[test]
    fn the_button_folds_and_brings_back_the_old_width() {
        let (mut ui, mut cx, path) = with_state("button");
        drag(&mut ui, &mut cx, "project-divider", 20.0, false);
        click_key(&mut ui, &mut cx, Key::from_text("fold-projects"));
        assert!(ui.state.project_folded && ui.state.project_width == 254.0);
        assert_eq!(width_of(&ui, "projects-panel"), 52);
        assert!(saved(&mut ui, &path).project_folded);
        click_key(&mut ui, &mut cx, Key::from_text("fold-projects"));
        assert!(!ui.state.project_folded);
        assert_eq!(width_of(&ui, "projects-panel"), 254);
        click_key(&mut ui, &mut cx, Key::from_text("fold-sessions"));
        assert_eq!(width_of(&ui, "sessions-panel"), 52);
        assert!(saved(&mut ui, &path).session_folded && !saved(&mut ui, &path).project_folded);
    }
    #[test]
    fn the_rail_has_a_row_per_project_and_a_click_selects() {
        let (mut ui, mut cx, _state) = with_state("rail");
        click_key(&mut ui, &mut cx, Key::from_text("fold-projects"));
        let entries = view::project_rail_entries(&ui.model, &ui.state);
        assert_eq!(ui.model.projects.iter().filter(|p| entries.iter().any(|(_, n)| n.key == project_key(p.id))).count(), ui.model.projects.len());
        // and a second one under "All projects" for each pinned or recent project, as in the list
        let [pinned, recent, ..] = model::split_sections(&ui.model.projects);
        assert_eq!(entries.iter().filter(|(h, _)| *h == 40.0).count(), ui.model.projects.len() + pinned.len() + recent.len());
        assert_eq!(ui.model.projects.iter().filter(|p| entries.iter().any(|(_, n)| n.key == view::project_all_key(p.id))).count(), pinned.len() + recent.len());
        let row = ui.laid.get(project_key(1)).unwrap().rect;
        assert!(row.h == 40 && row.w == 52, "{row:?}");
        click_key(&mut ui, &mut cx, project_key(1));
        assert_eq!(ui.state.selected_project, 1);
    }
    /// "All projects" lists the pinned and recent projects too (the old hub's `sections`): such a project has two rows,
    /// both the project for a click and a menu; the row the owner clicked is the one marked, in the list and in the rail,
    /// and a project chosen another way is marked in its first row (`select_current`).
    #[test]
    fn a_pinned_project_stands_under_all_projects_too_and_the_clicked_row_is_marked() {
        let (mut ui, mut cx, _state) = with_state("all-projects");
        ui.model.projects.truncate(3);
        for (i, p) in ui.model.projects.iter_mut().enumerate() { p.pinned = i == 0; }
        ui.rebuild(&mut cx);
        let marked = |ui: &Ui| -> Vec<Key> {
            let entries = if ui.state.project_folded { view::project_rail_entries(&ui.model, &ui.state) } else { view::section_entries(&ui.model, &ui.state, &reorder::Lane::default()) };
            entries.into_iter().filter(|(_, n)| n.behave.selected).map(|(_, n)| n.key).collect()
        };
        let (first, second) = (project_key(0), view::project_all_key(0));
        assert!(ui.laid.get(first).is_some() && ui.laid.get(second).is_some(), "Pinned and All projects");
        assert!(ui.laid.get(view::project_all_key(1)).is_some() && ui.laid.get(view::project_all_key(2)).is_some(), "the recent ones too");
        assert_eq!(view::project_of_key(&ui.model, second), Some((0, true)));
        click_key(&mut ui, &mut cx, project_key(1));
        click_key(&mut ui, &mut cx, second);
        assert_eq!((ui.state.selected_project, marked(&ui)), (0, vec![second]), "the row under All projects is the chosen one");
        click_key(&mut ui, &mut cx, Key::from_text("fold-projects"));
        assert_eq!(marked(&ui), vec![second], "the rail marks the same row");
        click_key(&mut ui, &mut cx, Key::from_text("fold-projects"));
        click_key(&mut ui, &mut cx, first);
        assert_eq!((ui.state.selected_project, marked(&ui)), (0, vec![first]), "the mark goes to the pinned row");
        click_key(&mut ui, &mut cx, second);
        assert!(ui.select_project(1, &mut cx) && ui.select_project(0, &mut cx));
        assert_eq!(marked(&ui), vec![first], "chosen another way: its first row");
    }
    /// Folding the project column moves nothing up or down (the old hub's `pair_rail`): every band and row of the list
    /// stands in the rail at the same height and as tall, with sections folded too, and back again.
    #[test]
    fn folding_the_project_column_keeps_every_band_and_row_where_it_was() {
        let (mut ui, mut cx, _state) = with_state("rail-heights");
        ui.model.projects[0].pinned = true;
        let laid = |ui: &Ui| -> Vec<(Key, i32, i32)> {
            let list = ui.laid.get(view::PROJECT_SCROLL).unwrap();
            let entries = if ui.state.project_folded { view::project_rail_entries(&ui.model, &ui.state) } else { view::section_entries(&ui.model, &ui.state, &reorder::Lane::default()) };
            entries.iter().filter_map(|(_, n)| ui.laid.get(n.key).map(|item| (n.key, item.rect.y - list.rect.y, item.rect.h))).collect()
        };
        for collapsed in [[false; 4], [true, false, true, false]] {
            ui.state.collapsed = collapsed;
            ui.rebuild(&mut cx);
            let full = laid(&ui);
            assert!(full.len() > 5, "{collapsed:?}: the list is laid out");
            click_key(&mut ui, &mut cx, Key::from_text("fold-projects"));
            let rail = laid(&ui);
            // The archived projects are not in the rail (the old hub's), and they close the list: what stays is the start.
            assert_eq!(rail, full[..rail.len()].to_vec(), "{collapsed:?}: the rail is the list's bands and rows where they stood");
            assert!(full[rail.len()..].iter().all(|(k, _, _)| *k == Key::from_text("section").child_number(3) || ui.model.projects.iter().any(|p| p.archived && view::project_key(p.id) == *k)));
            click_key(&mut ui, &mut cx, Key::from_text("fold-projects"));
            assert_eq!(laid(&ui), full, "{collapsed:?}: unfolded, all is back");
        }
    }
    #[test]
    fn f9_hides_and_shows_the_project_panel() {
        let (mut ui, mut cx, path) = with_state("f9");
        tap(&mut ui, &mut cx, 67, 0xffc6, false, false);
        assert!(ui.state.projects_hidden && ui.laid.get(Key::from_text("projects-panel")).is_none());
        assert_eq!(ui.laid.get(Key::from_text("sessions-panel")).unwrap().rect.x, 0);
        assert!(saved(&mut ui, &path).projects_hidden);
        tap(&mut ui, &mut cx, 67, 0xffc6, false, false);
        assert!(!ui.state.projects_hidden && width_of(&ui, "projects-panel") == 234);
        assert!(ui.swallowed.is_empty());
    }
    #[test]
    fn ctrl_tab_goes_round_and_ctrl_number_picks_even_with_the_terminal_focused() {
        let (mut ui, mut cx, _state) = with_state("keys");
        // "Sessions" open: the saved rows are in the ring (u-s2).
        ui.state.sessions_open = true;
        let ring = view::session_ring(&ui.model, &ui.state);
        assert_eq!(ring.len(), 16, "the sample's 13 rows and its three tabs (u-t3)");
        tap(&mut ui, &mut cx, 23, 0xff09, true, false);
        assert_eq!(ui.state.selected_session, Some(ring[0]));
        tap(&mut ui, &mut cx, 23, 0xff09, true, false);
        assert_eq!(ui.state.selected_session, Some(ring[1]));
        tap(&mut ui, &mut cx, 23, 0xfe20, true, true);
        tap(&mut ui, &mut cx, 23, 0xff09, true, true);
        assert_eq!(ui.state.selected_session, ring.last().copied(), "backwards from the first goes to the last");
        tap(&mut ui, &mut cx, 23, 0xff09, true, false);
        assert_eq!(ui.state.selected_session, Some(ring[0]), "forwards from the last goes to the first");
        ui.give_keys(crate::ui::Holder::Terminal);
        ui.event(key(4, 0x33, true, false, true), &mut cx);
        assert_eq!(ui.state.selected_session, Some(ring[2]));
        assert_eq!(ui.swallowed, vec![4], "the key is the window's, so is its release");
        ui.event(key(4, 0x33, true, false, false), &mut cx);
        assert!(ui.swallowed.is_empty());
        assert_eq!(chord(0x78, 0x78, Modifiers { ctrl: true, ..Modifiers::default() }), None, "other keys go to the terminal");
        assert_eq!(chord(0x39, 0x39, Modifiers { ctrl: true, ..Modifiers::default() }), Some(Chord::Number(8)));
        assert_eq!(chord(0x33, 0x33, Modifiers::default()), None, "a digit without Ctrl is typing");
        assert_eq!(chord(0x23, 0x33, Modifiers { ctrl: true, shift: true, ..Modifiers::default() }), None, "Ctrl+Shift+3 is the terminal's, as in the old hub");
        assert_eq!(chord(0xffc6, 0xffc6, Modifiers::default()), Some(Chord::TogglePanel));
        assert_eq!(chord(0xffc6, 0xffc6, Modifiers { shift: true, ..Modifiers::default() }), None, "Shift+F9 is the terminal's, as in the old hub");
    }
    #[test]
    fn a_file_with_a_folded_column_starts_as_a_rail() {
        let path = state_path("start");
        let (mut store, _) = rustam_state::Store::open(path.clone());
        store.update(|w| { w.project_width = 300.0; w.project_folded = true; w.session_width = 150.0; w.projects_hidden = false; }).unwrap();
        let (mut ui, _, mut cx) = fresh();
        ui.open_state(path.clone());
        ui.rebuild(&mut cx);
        assert_eq!(width_of(&ui, "projects-panel"), 52);
        assert_eq!(width_of(&ui, "sessions-panel"), 150);
        assert_eq!(ui.state.project_width, 300.0);
        store.update(|w| w.projects_hidden = true).unwrap();
        let (mut ui, _, mut cx) = fresh();
        ui.open_state(path.to_path_buf());
        ui.rebuild(&mut cx);
        assert!(ui.laid.get(Key::from_text("projects-panel")).is_none());
    }
    /// Widths saved on a wide window, opened in a narrow one: the columns are shown narrowed (the sessions column gives
    /// first) so the work area keeps its 200, the saved widths stay, and the window made wide shows them whole again.
    #[test]
    fn wide_saved_columns_in_a_narrow_window_leave_the_work_area_its_share() {
        let path = state_path("narrow");
        let (mut store, _) = rustam_state::Store::open(path.clone());
        store.update(|w| { w.project_width = 400.0; w.project_folded = false; w.session_width = 300.0; w.session_folded = false; w.projects_hidden = false; }).unwrap();
        let (mut ui, _, mut cx) = fresh();
        ui.open_state(path.to_path_buf());
        ui.resize(Size { w: 640, h: 400 }, 120, &mut cx);
        ui.rebuild(&mut cx);
        // The sessions column gives first, down to the least at which its rows still read (`ViewState::room`), then the
        // projects column.
        let least = ui.state.column_least[1].max(columns::FULL_MIN);
        assert!(least > columns::FULL_MIN && least < 300.0, "measured from the rows: {least}");
        assert_eq!((width_of(&ui, "projects-panel"), width_of(&ui, "sessions-panel")), (430 - least as i32, least as i32), "sessions down to their least first, then projects");
        assert!(width_of(&ui, "work-panel") >= 200, "the work area keeps its share: {}", width_of(&ui, "work-panel"));
        assert_eq!(ui.state.work_width_px(), width_of(&ui, "work-panel"), "the readers' width is the laid one");
        assert_eq!((ui.state.project_width, ui.state.session_width), (400.0, 300.0), "the saved widths are not touched");
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.rebuild(&mut cx);
        assert_eq!((width_of(&ui, "projects-panel"), width_of(&ui, "sessions-panel")), (400, 300), "a wide window shows them whole");
    }
    #[test]
    fn the_session_rail_has_letters_and_a_click_chooses() {
        let (mut ui, mut cx, _state) = with_state("sessions-rail");
        click_key(&mut ui, &mut cx, Key::from_text("fold-sessions"));
        assert_eq!(width_of(&ui, "sessions-panel"), 52);
        click_key(&mut ui, &mut cx, session_key(1));
        assert_eq!(ui.state.selected_session, Some(1));
        // The old hub's letters (`workspace.rs:738-743`).
        for (name, expected) in [("setup-7", "s7"), ("claude-hub-2", "ch2"), ("setup-12", "s12"), ("setup", "se"), ("claude-hub", "ch"),
            ("my big project 3", "mb3"), ("x", "x"), ("teaching-1", "t1"), ("Session 2", "s2"), ("rustam", "ru")] {
            assert_eq!(widgets::abbreviation(name), expected, "{name}");
        }
    }
    /// Cyrillic layout, the key that is F on the first layout: the window reads F, the event itself is not changed for others.
    #[test]
    fn window_combinations_read_the_latin_letter_of_the_key_on_any_layout() {
        let cyrillic_a = 0x6c1; // the letter on the F key of the Russian layout
        let key = |unshifted: u32, base: u32| InputEvent::Key { raw: 33, keysym: unshifted, unshifted, base, keypad: false, text: None,
            mods: crate::wl::input::Modifiers { ctrl: true, shift: true, ..Default::default() }, pressed: true, repeat: false };
        let read = |ev: InputEvent| match latin_for_window(ev) { InputEvent::Key { unshifted, .. } => unshifted, _ => 0 };
        assert_eq!(read(key(cyrillic_a, 0x66)), 0x66, "a Cyrillic letter is read as the Latin letter of the same key");
        assert_eq!(read(key(0x66, 0x66)), 0x66);
        assert_eq!(read(key(0x31, 0x31)), 0x31, "digits stay");
        assert_eq!(read(key(0xff0d, 0xff0d)), 0xff0d, "a key with no letter stays as it is");
        assert_eq!(read(key(cyrillic_a, cyrillic_a)), cyrillic_a, "no Latin layout at all: nothing to read");
        assert!(matches!(chord(cyrillic_a, read(key(cyrillic_a, 0x66)), crate::wl::input::Modifiers { ctrl: true, shift: true, ..Default::default() }), Some(Chord::FocusSearch)));
    }

    /// The window's widgets read a keypad key as its plain twin, the terminal still gets the keysym as the compositor gave it.
    #[test]
    fn the_terminal_still_gets_the_keypad_keysym_while_the_window_reads_the_twin() {
        let pad = InputEvent::Key { raw: 80, keysym: 0xff95, unshifted: 0xff95, base: 0xff95, keypad: true, text: None, mods: Modifiers::default(), pressed: true, repeat: false };
        assert!(matches!(latin_for_window(pad.clone()), InputEvent::Key { keysym: 0xff50, unshifted: 0xff50, keypad: true, .. }), "the window's view");
        // The terminal's copy is taken before this view (`for_pane` in `event_inner`), so the original keysym stays in `pad`.
        assert!(matches!(pad, InputEvent::Key { keysym: 0xff95, keypad: true, .. }));
    }

    // ---- Ctrl+W, Ctrl+Q, Esc and leaving the window ----
    type Sent = std::rc::Rc<std::cell::RefCell<Vec<rustam_proto::frame::Message>>>;
    /// A window with one open session of rustam (`s1`, row 5) and a recorder in place of the messages to sessions.
    fn with_session() -> (Ui, Cx, Sent) {
        use model::{OwnState, ProjectRow, SessionRow, Status};
        let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
        let mut rows = vec![SessionRow { id: 5, project_id: 0, name: "work".into(), subtitle: String::new(), live: true, status: Status::Idle, time: String::new(), terminal: Some("s1".into()), card: None,
            own: Some(OwnState { state: Some(rustam_proto::ProgramState::Running), agents: 0, tasks: 0, shell: None }), transcript: None, claude: None, foreign_pid: None }];
        rows.push(SessionRow { id: 6, terminal: None, own: None, live: false, name: "old conversation".into(), ..rows[0].clone() });
        let mut ui = Ui::new(Model { projects: vec![project], sessions: rows, ..Model::default() }, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        ui.state.selected_session = Some(5);
        let sent: Sent = Default::default();
        let log = sent.clone();
        ui.link.hooks.send = Some(Box::new(move |_, message| { log.borrow_mut().push(message); Ok(()) }));
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        (ui, cx, sent)
    }
    #[test]
    fn ctrl_w_closes_the_selected_open_session_as_the_bar_does_and_nothing_else() {
        let (mut ui, mut cx, sent) = with_session();
        ui.give_keys(crate::ui::Holder::Terminal);
        ui.event(key(25, 0x77, true, false, true), &mut cx);
        assert!(matches!(sent.borrow().as_slice(), [rustam_proto::frame::Message::WhoIsAlive]), "the bar's close asks who is alive first");
        assert_eq!(ui.swallowed, vec![25], "the key is the window's, not the terminal's");
        ui.event(key(25, 0x77, true, false, false), &mut cx);
        assert!(ui.swallowed.is_empty());
        // A saved conversation (the reader) and the overview of the project are not sessions: nothing is asked.
        let (mut ui, mut cx, sent) = with_session();
        ui.state.selected_session = Some(6);
        tap(&mut ui, &mut cx, 25, 0x77, true, false);
        ui.state.selected_session = None;
        tap(&mut ui, &mut cx, 25, 0x77, true, false);
        assert!(sent.borrow().is_empty() && !cx.take_quit());
        assert_eq!(chord(0x77, 0x77, Modifiers { ctrl: true, shift: true, ..Modifiers::default() }), None, "Ctrl+Shift+W is not the window's");
    }
    #[test]
    fn ctrl_q_quits_and_esc_never_does() {
        let (mut ui, mut cx, _state) = with_state("quit");
        tap(&mut ui, &mut cx, 26, 0x71, true, false);
        assert!(cx.take_quit());
        // Esc with nothing open: no quit. It still closes a menu and empties the search.
        tap(&mut ui, &mut cx, 9, 0xff1b, false, false);
        assert!(!cx.take_quit());
        ui.run_script(ScriptAction::Search("alpha".into()), &mut cx);
        tap(&mut ui, &mut cx, 9, 0xff1b, false, false);
        tap(&mut ui, &mut cx, 9, 0xff1b, false, false);
        assert!(ui.search.editor.text().is_empty() && !(ui.keys == crate::ui::Holder::Search) && !cx.take_quit());
        ui.run_script(ScriptAction::Menu(RowKind::Project, 0), &mut cx);
        assert!(ui.menu.is_some());
        tap(&mut ui, &mut cx, 9, 0xff1b, false, false);
        assert!(ui.menu.is_none() && !cx.take_quit());
        assert!(matches!(parse_script("quit").as_deref(), Ok([ScriptAction::Quit])));
        ui.run_script(ScriptAction::Quit, &mut cx);
        assert!(cx.take_quit());
    }
    /// The old hub's accelerators ran through its GTK popovers, not through its modal dialogs (windows of their own).
    #[test]
    fn a_window_combination_goes_through_an_open_popup_and_closes_it_but_not_through_a_dialog() {
        let (mut ui, mut cx, _state) = with_state("keys-over");
        ui.run_script(ScriptAction::Menu(RowKind::Project, 0), &mut cx);
        assert!(ui.menu.is_some());
        tap(&mut ui, &mut cx, 26, 0x71, true, false);
        assert!(ui.menu.is_none() && cx.take_quit(), "Ctrl+Q over a menu quits");
        assert!(ui.swallowed.is_empty(), "the release is the window's too");
        ui.run_script(ScriptAction::UsageOpen, &mut cx);
        let shown = ui.state.projects_hidden;
        tap(&mut ui, &mut cx, 75, 0xffc6, false, false);
        assert!(!ui.chrome_open() && ui.state.projects_hidden != shown, "F9 over the usage popup folds the panel");
        tap(&mut ui, &mut cx, 75, 0xffc6, false, false);
        ui.run_script(ScriptAction::Quick(quick_ref::Step::Open), &mut cx);
        assert!(ui.quick.is_open());
        tap(&mut ui, &mut cx, 26, 0x71, true, false);
        assert!(!ui.quick.is_open() && cx.take_quit(), "Ctrl+Q over the quick reference quits");
        // A key that is not the window's stays the popup's.
        ui.run_script(ScriptAction::Menu(RowKind::Project, 0), &mut cx);
        assert!(ui.menu.is_some(), "the menu opens again");
        tap(&mut ui, &mut cx, 116, 0xff54, false, false);
        assert!(ui.menu.is_some(), "Down stays the menu's");
        ui.run_script(ScriptAction::MenuClose, &mut cx);
        ui.run_script(ScriptAction::NewDialog, &mut cx);
        assert!(ui.dialog.is_some());
        tap(&mut ui, &mut cx, 26, 0x71, true, false);
        assert!(ui.dialog.is_some() && !cx.take_quit(), "a dialog keeps Ctrl+Q");
    }
    #[test]
    fn a_test_window_has_places_under_a_root_that_does_not_exist() {
        let ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let root = std::path::Path::new("/nonexistent/rustam-test");
        let places = ui.places();
        assert!(places.paths.config.starts_with(root) && places.paths.cache.starts_with(root) && places.paths.claude.starts_with(root));
        assert!(places.data.starts_with(root) && places.claude_json.starts_with(root));
        assert!(places.home.as_deref().is_some_and(|home| home.starts_with(root)));
    }
    #[test]
    fn leaving_writes_the_state_and_lets_the_sessions_go_without_a_word() {
        let (mut ui, mut cx, sent) = with_session();
        let path = state_path("leave");
        ui.open_state(path.clone());
        ui.floating_size(Size { w: 1405, h: 942 }, &mut cx);
        ui.floating_size(Size { w: 1000, h: 700 }, &mut cx);
        assert!(!path.exists(), "the change waits for its time");
        let dir = super::test_dir::TestDir::new("u-k1", "leave");
        ui.data = Some(Data::for_paths(rustam_data::load::Paths { config: dir.join("config"), cache: dir.join("cache"), claude: dir.join("claude") }, false, Arc::new(UiStats::default())));
        ui.close();
        let file = rustam_state::Store::open(path.to_path_buf()).0.state().clone();
        assert_eq!(file.window_size, Some([1000, 700]), "written at once, not at its time");
        assert!(sent.borrow().is_empty(), "no End, no Remove: the sessions live on");
        assert!(ui.data.is_none() && ui.pane.is_none() && ui.tray.is_none(), "the connections, the watch and the load channel are closed");
    }
    #[test]
    fn a_step_that_opens_a_dialog_reports_what_its_rebuild_marked() {
        let (mut ui, _, mut cx) = fresh();
        let (marks, area) = ui.run_step(ScriptAction::NewProject, &mut cx);
        assert!(ui.dialog.is_some() && marks > 0 && area > 0, "the dialog is open and the step says so: {marks} {area}");
        assert_eq!(ui.run_step(ScriptAction::Wait(1), &mut cx), (0, 0), "a step that changes nothing: nothing");
    }
    #[test]
    fn the_terminal_is_told_the_pointer_went_to_the_columns_and_its_slider_goes_dark() {
        let (mut ui, mut cx, _) = with_session();
        ui.sync_pane(false);
        ui.rebuild(&mut cx);
        let term = ui.laid.get(TERM_VIEW).expect("the terminal is laid out").rect;
        let strip = |m: &Rect| m.x1 > term.right() - 15 && m.x0 < term.right();
        let full = Rect::new(0, 0, 1405, 942);
        let _ = cx.take_marks(full);
        ui.event(InputEvent::PointerMove { x: f64::from(term.right() - 6), y: f64::from(term.y + term.h / 2) }, &mut cx);
        assert!(cx.take_marks(full).iter().any(strip), "over the slider: it lights up");
        ui.event(InputEvent::PointerMove { x: 100.0, y: 300.0 }, &mut cx);
        assert!(cx.take_marks(full).iter().any(strip), "on the column: the node was told and its slider goes dark");
        ui.event(InputEvent::PointerMove { x: 110.0, y: 300.0 }, &mut cx);
        assert!(!cx.take_marks(full).iter().any(strip), "told once");
    }
    /// A script step over the terminal reports what the node marked (its slider lights up), not only what a rebuild of
    /// the tree marked: the rig read `marks=0 area=0` for steps whose change is plainly on the screen.
    #[test]
    fn a_step_over_the_terminal_reports_the_nodes_marks() {
        let (mut ui, mut cx, _) = with_session();
        ui.sync_pane(false);
        ui.rebuild(&mut cx);
        let term = ui.laid.get(TERM_VIEW).expect("the terminal is laid out").rect;
        let _ = cx.take_marks(Rect::new(0, 0, 1405, 942));
        let rebuilt = ui.stats.marked_area.load(Ordering::Relaxed);
        let step = ScriptAction::Pointer(PointerStep::Move, f64::from(term.right() - 6), f64::from(term.y + term.h / 2));
        let (marks, area) = ui.run_step(step, &mut cx);
        assert_eq!(ui.stats.marked_area.load(Ordering::Relaxed), rebuilt, "no rebuild of the tree marked anything: the marks are the node's");
        assert!(marks > 0 && area > 0, "the slider lit up and the step says so: {marks} {area}");
    }
    #[test]
    fn every_fixed_button_is_found_by_its_own_key() {
        for fixed in Fixed::ALL { assert_eq!(Fixed::from_key(Key::from_text(fixed.name())), Some(fixed)); }
        assert_eq!(Fixed::from_key(project_key(0)), None);
    }
    #[test]
    fn a_click_goes_to_the_owner_of_its_key_and_an_unknown_key_does_nothing() {
        let (mut ui, _, mut cx) = fresh();
        let click = |ui: &mut Ui, cx: &mut Cx, key| ui.apply(Outcome { actions: vec![Action::Click(key)], ..Outcome::default() }, cx);
        ui.run_script(ScriptAction::SelectSession(0), &mut cx);
        assert!(ui.state.selected_session.is_some());
        click(&mut ui, &mut cx, Key::from_text("overview"));
        assert_eq!(ui.state.selected_session, None, "the overview button: back to the project's overview");
        let second = ui.model.projects[1].id;
        assert!(click(&mut ui, &mut cx, project_key(second)).0 > 0);
        assert_eq!(ui.state.selected_project, second, "a project row: the project is chosen");
        let (collapsed, delegates, sessions) = (ui.state.collapsed[2], ui.state.delegates_open, ui.state.sessions_open);
        click(&mut ui, &mut cx, Key::from_text("section").child_number(2));
        click(&mut ui, &mut cx, view::delegates_key());
        click(&mut ui, &mut cx, view::sessions_header_key());
        assert_eq!((ui.state.collapsed[2], ui.state.delegates_open, ui.state.sessions_open), (!collapsed, !delegates, !sessions), "the headers fold");
        assert_eq!(click(&mut ui, &mut cx, Key::from_text("no-such-button")), (0, 0), "nobody's key: nothing changes");
    }
}
