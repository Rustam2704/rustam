//! The context menus of the rows (right button): a project, an open session of rustam, a saved conversation,
//! a background row.
//!
//! Who owns what:
//! - which menu is open: `Ui.menu`, one field. Everything on screen is made from it: `wrap` puts the menu into the
//!   tree as a branch "over" the root (a modal overlay of the tree, no surface of its own), so there is no second copy
//!   of "a menu is open" to forget. The items are made from the model every time the window is rebuilt, so a menu
//!   whose row went away closes itself and a changed row (pinned, archived) changes its items;
//! - the place: the tree puts the branch at the anchor point and turns it up at the bottom edge (`overlay_rect`);
//!   the tree does not turn it left at the right edge (it only pushes it in), so the anchor is moved by the menu's
//!   own width here, where the width is known;
//! - closing: a click outside (the tree's `DismissOverlay`, the modal branch takes every click), Esc and losing the
//!   window's keyboard focus (`event` in `mod.rs`), a chosen item, a model without the row;
//! - the actions: `Act`; those the window can do are run in `Ui::run_act`, the rest are shown dimmed (`act: None`);
//!   the answers ("Path copied!") are toasts (`toast.rs`), the questions ("Rename…") are dialogs (`dialog.rs`).
use rustam_tree::{Action, Align, Anchor, Behave, Color, Cursor, Edges, Fills, ImageSpec, Key, Kind, Laid, Leaf, Measure, Node, Outcome, Overlay, Point, RectPx, ScrollOffsets, Side, SizePx, Stroke, TreeState};
use super::Ui;
use super::icons::{Arrow, Chevron};
use super::dialog::{Dialog, DialogAct};
use super::bar;
use super::model::{BgRow, Model, ProjectRow, SessionRow};
use super::view::{background_key, dimmed, project_key, session_key};
use super::widgets::{fill, fixed, text, vscroll};
use crate::app::{Board, Cx};
use crate::i18n::{tr, tr_key, trf};

pub const WIDTH: f32 = 230.0;
pub const ROW: f32 = 30.0;
/// The height of an item of a menu a finger opened (`Menu::finger`): a row a fingertip hits without its neighbour.
pub const FINGER_ROW: f32 = 40.0;
const PAD: f32 = 4.0;
/// The padding of an item's label: 10 before it and 8 after it (`item_node`).
const LABEL_PAD: f32 = 18.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Pin, OpenFolder, CopyPath, CopyReference, Icon,
    Close, ContinueNew, Rename, MoveTo,
    Resume, Read, Fork, SendReference, ShowLocation,
    Attach, StopJob, Delete,
    /// "Add to folder" of a project's menu opens the list of folders beside the menu (`Item::sub`, `Target::ProjectFolders`); an item of that list puts
    /// the project into the folder (or takes it out); "New folder…" asks a name (`folders.rs`).
    AddToFolder, InFolder(u64), NewFolder,
    /// The items of the menu of a folder's tab (`Target::Folder`).
    RenameFolder, FolderLeft, FolderRight, DeleteFolder,
    /// "Close all sessions" of a project: every tab of the project in this window closes as its own Close does.
    CloseAll,
    /// The items of the menu of the ticked rows (`Target::Marked`, `multisel.rs`): close the open ones among them, delete them.
    CloseMarked, DeleteMarked,
    /// "Select" of a session row's menu: the row joins the ticked set as Ctrl+click ticks it (`selection.rs`; dimmed on a
    /// row already ticked); "Clear selection" of the set's menu lets the set go.
    Select, ClearMarks,
    /// One live session of the page's "Send to session" list (its row): the reference of the menu's project goes there.
    SendTo(u64),
    /// The items of the menu of the window's header (`header_menu.rs`).
    GenerateSummaries, CancelSummaries, Quit,
    /// An item of the terminal's menu: the node runs it (`Pane::menu_act`).
    Term(crate::term::MenuAct),
    /// The items of the menu of the reader's text (`Target::Reader`): its selection to the clipboard, all of it selected.
    ReaderCopy, ReaderSelectAll,
    /// The items of the menu of the Reports panel's text (`Target::Report`, `report.rs`).
    ReportCopy, ReportSelectAll,
    /// The items of the menu of a picture (`Target::Image`, `gallery.rs`): the picture, its path, to the clipboard.
    CopyImage, CopyImagePath,
    /// The items of the menu of a one-line field (`Target::Field`, `field_mouse.rs`): GtkText's Cut, Copy, Paste, Delete,
    /// Select All. Each is the field's own key (`Ui::field_menu_act`).
    FieldCut, FieldCopy, FieldPaste, FieldDelete, FieldSelectAll,
    /// A line of the list of the notice lane (`Target::Notices`, `permission.rs`): the ask of that place
    /// (`PermissionAsk::order`); the window goes to its session.
    Notice(u64),
    /// A grey notice of that list (`notices.rs`, `Notice::order`): the window goes to its session with its panel.
    News(u64),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target { Project(u64), Session(u64), Background(u64), /** The menu of the window's header. */ Window,
    /// The tab of a folder of projects (`folders.rs`): rename, move, delete.
    Folder(u64),
    /// The strip beside the tabs: a new folder.
    Folders,
    /// The tab "All": its place among the tabs, a new folder.
    AllTab,
    /// The list "Add to folder" of the project, the target of the submenu beside the project's menu (`SubMenu`): its folders,
    /// ticked where it is in them, and "New folder…".
    ProjectFolders(u64),
    /// The menu of the terminal node shown in the work area (right button, long touch); its target text is the node's.
    Terminal,
    /// The menu of the text of the conversation the reader shows (right button on it): Copy, Select All.
    Reader,
    /// The menu of the Reports panel's text (right button on the panel): Copy, Select All.
    Report,
    /// The menu of a picture (right button on a thumbnail or on the viewer's picture): Copy image, Copy path.
    Image,
    /// The menu of the one-line field that has the keyboard (right button on it): Cut, Copy, Paste, Delete, Select All.
    Field,
    /// The menu of the rows ticked in the session column (right button on one of two or more): made from the set, not
    /// from one row (`Ui::marked_items`).
    Marked,
    /// The list of all that the notice lane tells (a click on the lane while it tells of more than one): `permission.rs`.
    Notices }
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub label: &'static str, pub act: Option<Act>, pub danger: bool,
    /// Why a dimmed item is dimmed, when the owner can be told: a click on it shows this as a message.
    pub why: Option<&'static str>,
    /// The text shown instead of `label`, for an item made from data (a session of the "Send to session" list).
    pub shown: Option<String>,
    /// The item opens the list of that target in a box beside the menu (`Menu::sub`) instead of choosing: it shows a chevron
    /// at the end of its row.
    pub sub: Option<Target>,
    /// The item is one of a list of things that are on or off (a folder the project is in or not): its row starts with a
    /// place of one width for the tick, filled when on, so the words of every row of the list start in one column.
    pub tick: Option<bool>,
}
/// What the owner may do to the registry and the files, as the items are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rights { pub write: bool, pub delete: bool }
pub(super) const NO_DELETE: &str = tr_key("Deleting is off: this window may not change the project list");
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub anchor: Point, pub target: Target, pub items: Vec<Item>,
    /// The node the menu was opened from (a row, a button; device px): the menu stands centred under it, above it when
    /// there is no room below, as the old hub's popover pointing at its widget (`context.rs:41-50`, `project_page.rs:551`).
    /// `None`: the menu stands at `anchor` (`anchor`). The key is the node's: it stays lit while its menu is open, as
    /// under the pointer (`wrap`), and the menu's arrow points at it (`ARROW_W`).
    pub around: Option<(Key, RectPx)>,
    /// The "Actions" menu of the reader: only the items of the row's menu that act on the conversation (`actions_of`).
    pub actions: bool,
    /// The list of live sessions of the page's "Send to session" (`send_items`); the target is the page's project.
    pub sends: bool,
    /// The menu's width (logical): as wide as its widest item, at least `WIDTH`, as GTK's popover of the old hub takes
    /// its content's width (`fit`, before every layout; the window's width limits it, `width`).
    pub width: f32,
    /// A finger opened it (a hold, the lift of a finger's selection): its items are `FINGER_ROW` high, not `ROW`. Set
    /// when it is shown (`Ui::show_menu` from the finger's events, the terminal's `Ask::Menu`), kept while it is open.
    pub finger: bool,
    /// The list an item of this menu opened beside it (`Item::sub`), kept open while the menu is. The only fact that a list is
    /// open: the tree's node of it is made from this (`sub_branch`).
    pub sub: Option<SubMenu>,
}
/// The list beside a menu: the items of `target` (made from the model as every menu's, `Ui::refresh_menu`), opened by the
/// item `by` of the menu (its position among `Menu::items`).
#[derive(Clone, Debug, PartialEq)]
pub struct SubMenu {
    pub target: Target, pub items: Vec<Item>, pub by: usize, pub width: f32,
}
/// How far past its item's end the list beside a menu starts: the item ends `PAD` inside the menu's box, and the list's
/// edge lies over the menu's (one line between them, not two).
const SUB_JOIN: i32 = PAD as i32 - 1;
/// The least width (logical) of a list beside a menu.
pub const SUB_WIDTH: f32 = 160.0;
/// The chevron of an item that opens a list: its size, and the room it takes at the end of the row (with a gap before it).
const CHEVRON: f32 = 14.0;
const CHEVRON_ROOM: f32 = CHEVRON + 6.0;
/// The place of the tick at the start of the row of an item that is on or off (`Item::tick`).
const TICK_ROOM: f32 = 20.0;
/// Where an item's node stands: in the menu (`lit`: the list that item opened is open, so it stays lit as the row a menu was
/// opened from) or in the list beside it (its own keys).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum List { Menu { lit: bool }, Sub }
impl Menu {
    /// The height of its items (logical).
    pub fn row(&self) -> f32 { if self.finger { FINGER_ROW } else { ROW } }
    /// The width of the widest item as the tree measures its label, with the item's padding and the menu's; the list beside
    /// it too.
    pub fn fit(&mut self, measure: &impl Measure, scale120: u32) {
        self.width = fitted(&self.items, WIDTH, measure, scale120);
        if let Some(sub) = self.sub.as_mut() { sub.width = fitted(&sub.items, SUB_WIDTH, measure, scale120); }
    }
}
/// The width (logical) of a box of `items`: as wide as its widest label, with its padding and the chevron's room, at least `least`.
fn fitted(items: &[Item], least: f32, measure: &impl Measure, scale120: u32) -> f32 {
    let widest = items.iter().enumerate().filter_map(|(k, it)| {
        let node = item_node(k, it, (WIDTH, ROW), List::Menu { lit: false });
        let Kind::Leaf(Leaf::Text(spec)) = &node.children.iter().find(|c| c.key == node.key.child_text("label"))?.kind else { return None };
        let around = if it.sub.is_some() { CHEVRON_ROOM } else { 0.0 } + if it.tick.is_some() { TICK_ROOM } else { 0.0 };
        Some(measure.text(spec, None, scale120).w as f32 * 120.0 / scale120.max(1) as f32 + around)
    }).fold(0.0, f32::max);
    least.max((widest + LABEL_PAD + 2.0 * PAD).ceil())
}

pub fn menu_key() -> Key { Key::from_text("context-menu") }
fn items_key() -> Key { Key::from_text("menu-item") }
pub fn item_key(k: usize) -> Key { items_key().child_number(k as u64) }
/// The position of the item that `key` is among the `count` items `base.child_number(k)` of a menu: one rule for every
/// menu of the windows (the rows' menus, the terminal's, the account menu), as long as the menu is.
pub fn child_index(base: Key, key: Key, count: usize) -> Option<usize> { (0..count).find(|k| base.child_number(*k as u64) == key) }
/// The position of the item that `key` is in a menu of `count` items, when it is one.
pub fn item_index(key: Key, count: usize) -> Option<usize> { child_index(items_key(), key, count) }
/// The key of the line `k` of a menu, `it` being that line: a line that stands for a thing of its own (a waiting ask of
/// the lane's list) is keyed by that thing, so that a click made while the lines shift cannot reach the neighbour; the
/// other lines are keyed by their place.
pub fn item_key_of(k: usize, it: &Item) -> Key {
    match it.act {
        Some(Act::Notice(order)) => items_key().child_text("ask").child_number(order),
        Some(Act::News(order)) => items_key().child_text("news").child_number(order),
        _ => item_key(k),
    }
}
/// The position of the line of `menu` that `key` is the key of: by the thing a line stands for, else by its place (never a
/// line that is keyed by its thing, so a stale place does not reach it).
pub fn item_pos(menu: &Menu, key: Key) -> Option<usize> {
    let own = |it: &Item| matches!(it.act, Some(Act::Notice(_) | Act::News(_)));
    menu.items.iter().position(|it| own(it) && item_key_of(0, it) == key)
        .or_else(|| item_index(key, menu.items.len()).filter(|k| !own(&menu.items[*k])))
}
/// The key of the line `k` of the list beside the menu, `it` being that line: a line that stands for a folder is keyed by
/// the folder, so a click made while the list changes under it (a folder made or deleted elsewhere) cannot reach the
/// folder that took its place; the other lines are keyed by their place (`item_key_of` does the same for the menu's).
pub fn sub_item_key_of(k: usize, it: &Item) -> Key {
    match it.act {
        Some(Act::InFolder(folder)) => sub_key().child_text("folder").child_number(folder),
        _ => sub_key().child_text("item").child_number(k as u64),
    }
}
/// The key of the line `k` of the list beside `menu`, when it has one.
pub fn sub_key_at(menu: &Menu, k: usize) -> Option<Key> { menu.sub.as_ref().and_then(|sub| sub.items.get(k).map(|it| sub_item_key_of(k, it))) }
/// The list beside the menu: its box, and its scroll area.
pub fn sub_key() -> Key { menu_key().child_text("sub") }
pub fn sub_scroll_key() -> Key { sub_key().child_text("scroll") }
/// The position of the item `key` is among the items of the list beside the menu, when it is one.
pub fn sub_pos(menu: &Menu, key: Key) -> Option<usize> {
    menu.sub.as_ref()?.items.iter().enumerate().position(|(k, it)| sub_item_key_of(k, it) == key)
}
/// The scroll area of the menu's items: a menu taller than the window scrolls, as the lists do (`vscroll`).
pub fn scroll_key() -> Key { menu_key().child_text("scroll") }
/// The gap kept between a menu that fills the window's height and its edges.
const EDGE: f32 = 8.0;

pub(super) fn item(label: &'static str, act: Act, works: bool) -> Item { Item { label, act: works.then_some(act), danger: false, why: None, shown: None, sub: None, tick: None } }
/// The red "Delete…": it works when `works` and the right to delete is given; without the right it says why.
fn delete_item(works: bool, rights: Rights) -> Item {
    Item { label: tr_key("Delete…"), act: (works && rights.delete).then_some(Act::Delete), danger: true, why: (!rights.delete).then_some(NO_DELETE), shown: None, sub: None, tick: None }
}
/// The list of the page's "Send to session" when several sessions run (original `project_page.rs:551`): one item per
/// live session, "name — folder". `targets` are `Ui::live_targets`.
fn send_items(targets: Vec<(u64, String, String)>) -> Vec<Item> {
    targets.into_iter().map(|(row, _, label)| Item { label: tr_key("Send to session"), act: Some(Act::SendTo(row)), danger: false, why: None, shown: Some(label), sub: None, tick: None }).collect()
}
/// "Delete…" of a saved conversation: it works only with the right to delete and with a known transcript; without the
/// right it says why.
fn delete_conversation(s: &SessionRow, rights: Rights) -> Item { delete_item(s.claude.is_some() && s.transcript.is_some(), rights) }

/// The original's tooltip of "Move to project…" while the conversation runs (`workspace.rs:587`, `:624`).
pub const CLOSE_FIRST: &str = tr_key("Close the session first");
/// Why "Move to project…" is off without the right to delete (the move leaves a copy in the trash and changes Claude
/// Code's folder: the same right).
pub const NO_MOVE: &str = tr_key("Moving is off: this window may not change the project list");
/// "Move to project…": the conversation must be known and not run (an open session whose program runs, a conversation
/// running in another terminal), and the right to delete must be given; each refusal says why.
fn move_to(s: &SessionRow, rights: Rights) -> Item {
    let runs = s.foreign_pid.is_some() || (s.terminal.is_some() && !super::view::ended(s));
    let why = if runs { Some(CLOSE_FIRST) } else if !rights.delete { Some(NO_MOVE) } else { None };
    Item { label: tr_key("Move to project…"), act: (why.is_none() && s.claude.is_some()).then_some(Act::MoveTo), danger: false, why, shown: None, sub: None, tick: None }
}

/// What the window can do now: a project folder is known; a running session of ours can be asked to close;
/// the conversation of a saved row is known; a background job has its id.
/// `unreadable`: the registry file cannot be read (`Model::registry_unreadable`): the writers of the registry are dimmed
/// and say why (`registry::UNREADABLE_OFF`).
/// `tabs`: the project has tabs in this window (`Model::project_tabs`), which "Close all sessions" closes.
fn project_items(p: &ProjectRow, rights: Rights, unreadable: bool, tabs: bool) -> Vec<Item> {
    let (known, writable) = (!p.dir.as_os_str().is_empty(), rights.write);
    let writer = |label, act, works| registry_item(label, act, works, writable, unreadable);
    vec![
        writer(if p.pinned { tr_key("Unpin") } else { tr_key("Pin") }, Act::Pin, writable),
        item(tr_key("Open folder"), Act::OpenFolder, known),
        item(tr_key("Copy path"), Act::CopyPath, known),
        writer(tr_key("Icon…"), Act::Icon, writable && known),
        Item { sub: Some(Target::ProjectFolders(p.id)), ..writer(tr_key("Add to folder"), Act::AddToFolder, writable && known) },
        item(tr_key("Close all sessions"), Act::CloseAll, tabs),
        delete_item(known, rights),
    ]
}
/// An item that writes the registry: it works when `works`; dimmed because the registry file cannot be read, it says
/// so when clicked.
pub(super) fn registry_item(label: &'static str, act: Act, works: bool, writable: bool, unreadable: bool) -> Item {
    Item { why: (!writable && unreadable).then_some(super::registry::UNREADABLE_OFF), ..item(label, act, works) }
}
/// "Rename…": the name goes to the registry. Always offered (the old hub's), except while the registry file cannot be
/// read: then it is dimmed and says why.
fn rename_item(unreadable: bool) -> Item { registry_item(tr_key("Rename…"), Act::Rename, !unreadable, !unreadable, unreadable) }
/// `reader`: the row is a reader tab (`Model::readers`); `unreadable`: as `project_items`.
fn session_items(s: &SessionRow, reader: bool, rights: Rights, unreadable: bool) -> Option<Vec<Item>> {
    // A dead tab's card is a tab whose program ended: its menu is the tab's, and its "Close" lets the tab go (as "Discard").
    Some(if s.terminal.is_some() || s.card.is_some() {
        vec![
            item(tr_key("Close"), Act::Close, s.own.is_some() || s.card.is_some()),
            item(tr_key("Copy reference"), Act::CopyReference, s.claude.is_some()),
            item(tr_key("Continue in new session…"), Act::ContinueNew, s.claude.is_some()),
            rename_item(unreadable),
            move_to(s, rights),
            // An open session: its conversation must be known (the original's menu has it for a row with an id).
            delete_item(s.claude.is_some(), rights),
            select_item(),
        ]
    } else {
        // A reader tab (the open row that says "Read-only") has "Close", then the saved conversation's menu (the old hub's
        // open row of a reader, `workspace.rs:575-577`). The menu has no Read, Resume or Fork (the owner 6.12): a click on
        // the row reads the conversation, and it is resumed or forked from its reader, after a look at it.
        let close = reader.then(|| item(tr_key("Close"), Act::Close, true));
        close.into_iter().chain([
            item(tr_key("Copy reference"), Act::CopyReference, s.claude.is_some()),
            item(tr_key("Send reference to current session"), Act::SendReference, s.claude.is_some()),
            item(tr_key("Continue in new session…"), Act::ContinueNew, s.claude.is_some()),
            rename_item(unreadable),
            item(tr_key("Show location"), Act::ShowLocation, s.transcript.is_some()),
            move_to(s, rights),
            delete_conversation(s, rights),
            select_item(),
        ]).collect()
    })
}
/// "Select" of a session row, the last item (the rows' items keep their places): it ticks the row as Ctrl+click does, the
/// way a finger starts a set (a finger's tap on a row then ticks it or lets it go while the set is there,
/// `Ui::pick_by_mods`). Dimmed on a ticked row (`multisel::with_marks`).
fn select_item() -> Item { item(tr_key("Select"), Act::Select, true) }
fn background_items(b: &BgRow) -> Vec<Item> {
    vec![item(tr_key("Attach"), Act::Attach, !b.job.is_empty()), item(tr_key("Stop background job"), Act::StopJob, !b.job.is_empty())]
}
/// The items of the row `target` stands for in `model`; `None` when the row is not there (or has no menu).
pub fn items_of(model: &Model, target: Target, rights: Rights) -> Option<Vec<Item>> {
    match target {
        Target::Project(id) => model.projects.iter().find(|p| p.id == id).map(|p| project_items(p, rights, model.registry_unreadable.is_some(), model.project_tabs(id).next().is_some())),
        Target::Session(id) => model.sessions.iter().find(|s| s.id == id).and_then(|s| session_items(s, model.readers.contains(&s.id), rights, model.registry_unreadable.is_some())),
        Target::Background(id) => model.background.iter().find(|b| b.id == id).map(background_items),
        // Made by its owner from the window's state (`header_items`), not from the model.
        Target::Window => None,
        Target::Folder(id) => super::folders::tab_items(model, id, rights.write, model.registry_unreadable.is_some()),
        Target::Folders => Some(super::folders::all_items(rights.write, model.registry_unreadable.is_some())),
        Target::AllTab => Some(super::folders::all_tab_items(model, rights.write, model.registry_unreadable.is_some())),
        Target::ProjectFolders(id) => super::folders::project_items(model, id, rights.write, model.registry_unreadable.is_some()),
        // Made by the node from what is under the pointer and its selection when the menu is asked for (`open_term_menu`).
        Target::Terminal => None,
        // Made by the reader from its selection when the menu is asked for (`open_reader_menu`).
        Target::Reader => None,
        // Made by the Reports panel from its selection (`open_report_menu`).
        Target::Report => None,
        // Made by the gallery for the picture under the pointer (`gallery_menu_press`).
        Target::Image => None,
        // Made by the field from its editor when the menu is asked for (`open_field_menu`).
        Target::Field => None,
        // Made from the set of ticked rows (`Ui::marked_items`).
        Target::Marked => None,
        Target::Notices => None,
    }
}
/// The items of the reader's "Actions" menu, in this order. They are taken from the saved conversation's own menu, so the acts and the
/// rules that dim them are those of that menu and not copies.
const ACTIONS: [&str; 5] = ["Copy reference", "Send reference to current session", "Continue in new session…", "Rename…", "Show location"];
pub fn actions_of(model: &Model, row: u64, rights: Rights) -> Option<Vec<Item>> {
    let items = items_of(model, Target::Session(row), rights)?;
    // "Fork" is this menu's own: a saved conversation is forked from its reader, not from its row (the owner 6.12).
    let fork = model.sessions.iter().find(|s| s.id == row && s.terminal.is_none() && s.card.is_none()).map(|s| item(tr_key("Fork"), Act::Fork, s.claude.is_some()));
    Some(fork.into_iter().chain(ACTIONS.iter().filter_map(|label| items.iter().find(|i| i.label == *label).cloned())).collect())
}
/// The row a key of the tree is, when it has a menu.
fn target_of(model: &Model, key: Key) -> Option<Target> {
    super::view::project_of_key(model, key).map(|(id, _)| Target::Project(id))
        .or_else(|| super::folders::menu_target(model, key))
        .or_else(|| model.sessions.iter().find(|s| session_key(s.id) == key).map(|s| Target::Session(s.id)))
        .or_else(|| model.background.iter().find(|b| background_key(b.id) == key).map(|b| Target::Background(b.id)))
}

fn px(logical: f32, scale120: u32) -> i32 { (logical * scale120 as f32 / 120.0).round() as i32 }
/// The menu's height (logical): all its item rows, or the window's height less `EDGE` above and below when they do not
/// fit (the rest scrolls); never less than one row.
/// A menu opened from a node that fits on neither side of it (a finger's menu of 40-point rows by a row low in a short
/// window) is cut to the room on its side (`pointer`): the rest scrolls, and the menu never covers the node it points at.
fn height(menu: &Menu, viewport: SizePx, scale120: u32) -> f32 {
    let full = full_height(menu, viewport, scale120);
    placed(menu, viewport, scale120).and_then(|(_, room)| room).map_or(full, |room| full.min(room))
}
/// The menu's height with all its rows, as far as the window allows.
fn full_height(menu: &Menu, viewport: SizePx, scale120: u32) -> f32 {
    // The lane's list shows `permission::LIST_ROWS` lines at a time, the rest scrolls (owner 28.11).
    let rows = if menu.target == Target::Notices { menu.items.len().min(super::permission::LIST_ROWS) } else { menu.items.len() };
    rows_height(rows, menu.row(), viewport, scale120)
}
/// The side of its node a menu opened from a node stands on, and the room there (logical) when the whole menu fits on
/// neither side: then it takes the side with more room. Under the node first; a menu over a finger's selection
/// (`selection_key`) above it first, as the touch menus of text do (the finger is under it). The terminal's menu over a
/// selection is decided for all the items it may get (`TERM_ITEMS`), so the path's items that come later do not move it
/// to the other side. `None` for a menu at a point.
fn placed(menu: &Menu, viewport: SizePx, scale120: u32) -> Option<(Side, Option<f32>)> {
    let (owner, node) = menu.around?;
    let arrow_h = px(ARROW_H, scale120);
    let rows = if menu.target == Target::Terminal { menu.items.len().max(TERM_ITEMS) } else { menu.items.len() };
    let h = if menu.target == Target::Terminal { px(rows_height(rows, menu.row(), viewport, scale120), scale120) } else { px(full_height(menu, viewport, scale120), scale120) };
    let (room_below, room_above) = (viewport.h - (node.y + node.h) - arrow_h, node.y - arrow_h);
    let (below, above) = (h <= room_below, h <= room_above);
    if !below && !above {
        let (side, room) = if room_below >= room_above { (Side::Below, room_below) } else { (Side::Above, room_above) };
        let room = (room as f32 * 120.0 / scale120 as f32 - EDGE).max(2.0 * PAD + menu.row());
        return Some((side, Some(room)));
    }
    let side = if owner == selection_key() {
        if above { Side::Above } else { Side::Below }
    } else if below { Side::Below } else { Side::Above };
    Some((side, None))
}
/// The height (logical) of a menu of `rows` items `row` high in the window `viewport`. It is counted in device pixels as
/// the tree lays the box out — each row and each padding rounded by itself — and said in logical points: at a scale that
/// is not whole the rounding of the logical sum is not the sum of the roundings, and a box a pixel or two short of its
/// own rows had something to scroll and showed a scroll bar (the owner 6.12, his screen is 1.4 times).
fn rows_height(rows: usize, row: f32, viewport: SizePx, scale120: u32) -> f32 {
    let logical = |px: i32| px as f32 * 120.0 / scale120 as f32;
    let of = |rows: usize| logical(2 * px(PAD, scale120) + rows as i32 * px(row, scale120));
    let room = viewport.h as f32 * 120.0 / scale120 as f32 - 2.0 * EDGE;
    of(rows).min(room.max(of(1)))
}
/// The menu's width (logical): its own (`Menu::fit`), or the window's width less `EDGE` on each side when that is
/// narrower (the labels then end in "…"); never less than a row's padding.
fn width(menu: &Menu, viewport: SizePx, scale120: u32) -> f32 { within(menu.width, viewport, scale120) }
/// `own` (logical) of a box, or the window's width less `EDGE` on each side when that is narrower.
fn within(own: f32, viewport: SizePx, scale120: u32) -> f32 {
    let room = viewport.w as f32 * 120.0 / scale120 as f32 - 2.0 * EDGE;
    own.min(room).max(LABEL_PAD + 2.0 * PAD)
}
/// The menu's size in device pixels: the item rows are fixed and the width is fitted, so it is known before the layout.
pub fn size(menu: &Menu, viewport: SizePx, scale120: u32) -> SizePx { SizePx { w: px(width(menu, viewport, scale120), scale120), h: px(height(menu, viewport, scale120), scale120) } }
/// The anchor the tree is given, as the old hub's popovers stand (the tree flips it up at the bottom edge and pushes it
/// in at the sides):
/// - opened from a node (`Menu::around`): centred under the node, or above it (GTK's popover pointing at its widget);
/// - the terminal's: centred under the click point (the old hub's own popover, `terminal.rs:453-454`, keeps GTK's
///   centring);
/// - the reader's text: starting at the click point (GTK's text view menu is aligned to its start), moved left by the
///   menu's width when the menu would pass the right edge.
fn anchor(menu: &Menu, viewport: SizePx, scale120: u32) -> Anchor {
    let size = size(menu, viewport, scale120);
    if let Some((_, node)) = menu.around {
        return Anchor::Rect(RectPx { x: (node.x + node.w / 2 - size.w / 2).max(0), y: node.y, w: size.w, h: node.h });
    }
    if menu.target == Target::Terminal { return Anchor::Point(Point { x: (menu.anchor.x - size.w / 2).max(0), y: menu.anchor.y }); }
    let x = if menu.anchor.x + size.w > viewport.w { (menu.anchor.x - size.w).max(0) } else { menu.anchor.x };
    Anchor::Point(Point { x, y: menu.anchor.y })
}

/// The arrow of a menu opened from a node: GTK 4's popover tail (`TAIL_GAP_WIDTH` 24, `TAIL_HEIGHT` 12 in
/// `gtkpopover.c`), which every popover of the old hub opened from a row or a button kept (`context.rs:41-50`,
/// `project_page.rs:551`, `transcript_page.rs:42`; only the account's, the terminal's and `project_page.rs:372` turn it
/// off). The menu stands this far from its node and the arrow fills the gap, pointing at the node's middle.
pub const ARROW_W: f32 = 24.0;
pub const ARROW_H: f32 = 12.0;
/// Where a menu opened from a node stands (device px): `side` of the node — under it, or above it when the menu and its
/// arrow do not fit under it and do above, as the tree flips an overlay (`overlay_rect`, given the same side so the two
/// agree) — and the arrow's left edge from the menu's, under the node's middle but not over the menu's rounded corners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pointer { side: Side, arrow_x: i32 }
fn pointer(menu: &Menu, viewport: SizePx, scale120: u32) -> Option<Pointer> {
    let (_, node) = menu.around?;
    let size = size(menu, viewport, scale120);
    let arrow_w = px(ARROW_W, scale120);
    let (side, _) = placed(menu, viewport, scale120)?;
    let middle = node.x + node.w / 2;
    let x = (middle - size.w / 2).clamp(0, (viewport.w - size.w).max(0));
    let corner = px(8.0, scale120);
    let arrow_x = (middle - x - arrow_w / 2).clamp(corner, (size.w - corner - arrow_w).max(corner));
    Some(Pointer { side, arrow_x })
}
/// The menu's own box (its items, background and edge) inside the branch, which also holds its arrow.
pub fn body_key() -> Key { menu_key().child_text("body") }
/// The node a menu was opened from stays lit while the menu is open, as under the pointer (GTK keeps the row's prelight
/// while its popover holds the pointer): its normal fill becomes its hover fill (the window's hover colour when it has
/// none). The tree's own hover state is not touched: the menu takes the pointer, so it is the row's look, not its state.
fn light(node: &mut Node, owner: Key) -> bool {
    if node.key == owner {
        let fills = node.style.fill.get_or_insert(Fills { normal: Color { r: 0, g: 0, b: 0, a: 0 }, hover: None, pressed: None, disabled: None, selected: None });
        fills.normal = fills.hover.unwrap_or(rustam_style::Role::Hover.color());
        return true;
    }
    node.children.iter_mut().any(|c| light(c, owner))
}

/// `width`, `row`: the menu's and its items' height (logical).
fn item_node(k: usize, it: &Item, (width, row): (f32, f32), list: List) -> Node {
    let key = if list == List::Sub { sub_item_key_of(k, it) } else { item_key_of(k, it) };
    let lit = list == (List::Menu { lit: true });
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fixed(width - 2.0 * PAD); n.size.h = fixed(row);
    n.flex.align = Align::Center;
    n.style.radius = 5.0;
    n.style.padding = Edges { left: 10.0, top: 0.0, right: 8.0, bottom: 0.0 };
    // The item that opened the list beside the menu stays lit, as the row a menu was opened from (`light`).
    let normal = if lit { rustam_style::Role::Hover.color() } else { Color { r: 0, g: 0, b: 0, a: 0 } };
    n.style.fill = Some(Fills { normal, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
    let color = if it.danger { rustam_style::Role::Danger.color() } else { rustam_style::Role::Text.color() };
    // An item that is on or off starts with the tick's place: the tick when on, the same room when off.
    if let Some(on) = it.tick {
        let mut tick = text(key.child_text("tick"), if on { "✓" } else { "" }, color, 13.0, false);
        tick.size.w = fixed(TICK_ROOM);
        n.children.push(tick);
    }
    // Ends in "…" only when the window is narrower than the menu's own width.
    let shown = match it.shown.as_deref() { Some(name) => std::borrow::Cow::Borrowed(name), None => tr(it.label) };
    n.children.push(text(key.child_text("label"), shown, color, 13.0, true));
    // An item that opens a list beside the menu ends in the chevron of the column's fold toggle, in its text's colour.
    if it.sub.is_some() {
        let mut chevron = Node::new(key.child_text("chevron"), Kind::Leaf(Leaf::Image(ImageSpec { source: Chevron::Unfold.source(), tint: Some(color), round: false })));
        chevron.size.w = fixed(CHEVRON); chevron.size.h = fixed(CHEVRON);
        n.children.push(chevron);
    }
    if it.act.is_some() { return n; }
    // Dimmed to the eye as the old hub's insensitive popover button is (libadwaita's `filter: opacity(50%)`; a red Delete
    // goes grey first, `style.css` `destructive-action:disabled`). An item that knows why it is off still takes the click,
    // to say so (`choose_item`); the menu stays open, as the popover did.
    let mut n = dimmed(n);
    for child in &mut n.children {
        if let Kind::Leaf(Leaf::Text(spec)) = &mut child.kind { for span in &mut spec.spans { span.color = rustam_style::Role::TextDisabled.color(); } }
        if let Kind::Leaf(Leaf::Image(spec)) = &mut child.kind && spec.tint.is_some() { spec.tint = Some(rustam_style::Role::TextDisabled.color()); }
    }
    if it.why.is_some() { n.behave.disabled = false; n.behave.click = true; }
    n
}
/// A box of items `w` wide and `h` high (logical) with its edge: the menu's body and the list beside it. The items scroll
/// by `scroll` (`offset_px` px).
fn boxed(key: Key, (w, h): (f32, f32), entries: Vec<(f32, Node)>, scroll: Key, offset_px: i32, scale120: u32) -> Node {
    let mut col = Node::new(key, Kind::Col);
    col.size.w = fixed(w); col.size.h = fixed(h);
    col.style.padding = Edges { left: PAD, top: PAD, right: PAD, bottom: PAD };
    col.style.radius = 8.0;
    col.style.fill = Some(Fills { normal: rustam_style::Role::Popup.color(), hover: None, pressed: None, disabled: None, selected: None });
    col.style.stroke = Some(Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 });
    col.children.push(vscroll(scroll, entries, offset_px, px(h, scale120) - 2 * px(PAD, scale120), scale120));
    col
}
/// The list beside the menu: a box of its own, an overlay child of the menu's branch (so a click on it is inside the menu,
/// not outside it, and it is painted over the menu), anchored to the item that opened it: to the right of that item, to
/// its left when there is no room on the right (the tree's flip), moved inside the window by the tree. `None` when the
/// item is not there.
fn sub_branch(menu: &Menu, offset_px: i32, viewport: SizePx, scale120: u32) -> Option<Node> {
    let sub = menu.sub.as_ref()?;
    let by = menu.items.get(sub.by)?;
    let row = menu.row();
    let w = within(sub.width, viewport, scale120);
    let h = rows_height(sub.items.len(), row, viewport, scale120);
    let entries = sub.items.iter().enumerate().map(|(k, it)| (row, item_node(k, it, (w, row), List::Sub))).collect();
    let mut col = boxed(sub_key(), (w, h), entries, sub_scroll_key(), offset_px, scale120);
    col.overlay = Some(Overlay { anchor: Anchor::NodeGrown(item_key_of(sub.by, by), SUB_JOIN, PAD as i32), min_width_of_anchor: false, prefer: Side::Right, modal: false });
    Some(col)
}
/// `offset_px`: how far the items are scrolled (the tree's own offset of `scroll_key`); `sub_px`: the list beside it.
fn branch(menu: &Menu, (offset_px, sub_px): (i32, i32), viewport: SizePx, scale120: u32) -> Node {
    let (w, h) = (width(menu, viewport, scale120), height(menu, viewport, scale120));
    let row = menu.row();
    let entries = menu.items.iter().enumerate().map(|(k, it)| (row, item_node(k, it, (w, row), List::Menu { lit: menu.sub.as_ref().is_some_and(|s| s.by == k) }))).collect();
    let col = boxed(body_key(), (w, h), entries, scroll_key(), offset_px, scale120);
    let sub = sub_branch(menu, sub_px, viewport, scale120);
    // The branch: the box, and over it the arrow on the side of the node (painted after the box, so it covers the box's
    // edge under its base). The tree places every child of a stack over its whole box; the paddings put each in its place.
    let mut branch = Node::new(menu_key(), Kind::Stack);
    let pointer = pointer(menu, viewport, scale120);
    let side = if menu.target == Target::Terminal { term_side(menu, viewport, scale120) } else { Side::Below };
    branch.overlay = Some(Overlay { anchor: anchor(menu, viewport, scale120), min_width_of_anchor: false, prefer: pointer.map_or(side, |p| p.side), modal: true });
    let Some(pointer) = pointer else { branch.children.push(col); branch.children.extend(sub); return branch };
    let below = pointer.side == Side::Below;
    let mut body = Node::new(menu_key().child_text("place"), Kind::Col);
    body.style.padding = if below { Edges { top: ARROW_H, ..Edges::default() } } else { Edges { bottom: ARROW_H, ..Edges::default() } };
    body.children.push(col);
    let mut picture = Node::new(menu_key().child_text("arrow"), Kind::Leaf(Leaf::Image(ImageSpec {
        source: if below { Arrow::Up } else { Arrow::Down }.source(), tint: None, round: false,
    })));
    // One logical pixel taller than the gap: its base lies over the box's edge.
    picture.size.w = fixed(ARROW_W); picture.size.h = fixed(ARROW_H + 1.0);
    let mut arrow = Node::new(menu_key().child_text("arrow-place"), Kind::Col);
    let left = pointer.arrow_x as f32 * 120.0 / scale120 as f32;
    arrow.style.padding = Edges { left, top: if below { 0.0 } else { h - 1.0 }, ..Edges::default() };
    // Laid over the whole branch: the pointer goes through it to the items under it.
    arrow.behave.no_pointer = true;
    arrow.children.push(picture);
    branch.children.push(body);
    branch.children.push(arrow);
    branch.children.extend(sub);
    branch
}
/// A key while a menu is open: Up and Down move its items by a row, Page Up and Page Down by what is seen, Home and End
/// to the ends. The move is the tree's own wheel at the middle of the items, so the offset and its limits stay the
/// tree's. True when the items moved. `row`: the open menu's (`Menu::row`).
pub fn scroll_by_key(tree: &mut TreeState, laid: &Laid, keysym: u32, row: f32, scale120: u32) -> bool {
    let Some(rect) = laid.get(scroll_key()).map(|i| i.rect) else { return false };
    let row = px(row, scale120);
    let dy = match keysym {
        0xff52 => -row, 0xff54 => row,
        0xff55 => -rect.h, 0xff56 => rect.h,
        0xff50 => i32::MIN / 2, 0xff57 => i32::MAX / 2,
        _ => return false,
    };
    tree.wheel(laid, Point { x: rect.x + rect.w / 2, y: rect.y + rect.h / 2 }, 0, dy).changed
}
/// The terminal node's menu at the point `at` (device pixels of the window) with the items the node gave
/// (`term::Ask::Menu`). Every window that shows the node makes it here: `Ui` and the window of `--attach` (`attached.rs`).
/// `over`: the selection a finger lifted from — the menu stands over it with its arrow pointing at it, as a menu opened
/// from a node (`Menu::around`, under the key `selection_key`, which no node of the tree has, so nothing is lit), and
/// under it only when there is no room above.
pub fn term_menu(at: (i32, i32), over: Option<RectPx>, items: Vec<(&'static str, crate::term::MenuAct, bool)>) -> Menu {
    let items = items.into_iter().map(|(label, act, works)| item(label, Act::Term(act), works)).collect();
    let around = over.map(|rect| (selection_key(), rect));
    Menu { anchor: Point { x: at.0, y: at.1 }, around, target: Target::Terminal, items, actions: false, sends: false, width: WIDTH, finger: false, sub: None }
}
/// The key a menu over a finger's selection is opened from (`term_menu`, the window's text, `touch_text.rs`): not a node
/// of the tree.
pub(super) fn selection_key() -> Key { menu_key().child_text("term-selection") }
/// The most items the terminal's menu gets: Copy, Paste, Select all, and the path's three that may come later.
const TERM_ITEMS: usize = 6;
/// The side of its point the terminal's menu stands on: below, or above when the menu with all the items it may get
/// (`TERM_ITEMS`) does not fit below and does above — the tree's own flip, decided for the whole menu at once, so the
/// path's items that come later do not move it to the other side.
fn term_side(menu: &Menu, viewport: SizePx, scale120: u32) -> Side {
    let h = px(rows_height(menu.items.len().max(TERM_ITEMS), menu.row(), viewport, scale120), scale120);
    let (below, above) = (menu.anchor.y + h <= viewport.h, menu.anchor.y - h >= 0);
    if below || !above { Side::Below } else { Side::Above }
}
/// The path's items (`term::Ask::MenuMore`) join the terminal's menu opened at `at`, when that is the open menu and it
/// has not got them yet: as a group on the side away from the pointer — after Select all under it, before Copy over
/// it — so every row already shown stays where it is and the row under the pointer does not change. True when the
/// menu grew.
pub fn add_term_items(menu: &mut Menu, at: (i32, i32), items: Vec<(&'static str, crate::term::MenuAct, bool)>, viewport: SizePx, scale120: u32) -> bool {
    let grown = menu.items.iter().any(|it| it.act == Some(Act::Term(crate::term::MenuAct::Open)));
    if menu.target != Target::Terminal || menu.anchor != (Point { x: at.0, y: at.1 }) || grown { return false; }
    let group = items.into_iter().map(|(label, act, works)| item(label, Act::Term(act), works));
    // over a selection the side is the arrow's (`pointer`), else the point's
    match pointer(menu, viewport, scale120).map_or_else(|| term_side(menu, viewport, scale120), |p| p.side) {
        Side::Above => { menu.items.splice(0..0, group); }
        _ => menu.items.extend(group),
    }
    true
}
/// The window's tree: the root, and over it the open menu. The root is always inside the same stack, so opening
/// and closing a menu changes nothing in the layout of the rest. `scroll`: the window's tree's offsets (the menu's
/// items are scrolled by its `scroll_key`).
pub fn wrap(root: Node, menu: Option<&Menu>, scroll: &ScrollOffsets, viewport: SizePx, scale120: u32) -> Node {
    let mut stack = wrap_lit(root, menu);
    stack.children.extend(menu.map(|menu| over(menu, scroll, viewport, scale120)));
    stack
}
/// The window's stack with the root alone, the owner of the open menu lit in it; the caller puts the menu's branch
/// (`over`) after its other branches, so the menu stands over them (a field's menu over a dialog or a chooser).
pub fn wrap_lit(mut root: Node, menu: Option<&Menu>) -> Node {
    let mut stack = Node::new(Key::from_text("window"), Kind::Stack);
    stack.size.w = fill(); stack.size.h = fill();
    if let Some((owner, _)) = menu.and_then(|m| m.around) { light(&mut root, owner); }
    stack.children.push(root);
    stack
}
/// The open menu's branch, its items scrolled by the tree's own offset of `scroll_key`.
pub fn over(menu: &Menu, scroll: &ScrollOffsets, viewport: SizePx, scale120: u32) -> Node {
    let offset = |key| scroll.get(&key).copied().unwrap_or_default().y;
    branch(menu, (offset(scroll_key()), offset(sub_scroll_key())), viewport, scale120)
}

impl Ui {
    /// The right button on a row: the menu of that row opens at the point (a menu already open is replaced).
    /// True when something changed on screen.
    pub(super) fn open_menu(&mut self, key: Key, at: Point) -> bool {
        let Some(target) = target_of(&self.model, key) else { return false };
        // On a ticked row, the menu of the set; on any other row of the session column that row's own menu opens and the
        // set stays (`multisel.rs`).
        if let Target::Session(id) = target && self.marks_before_menu(id) { return self.open_marked_menu(key, at); }
        let Some(items) = items_of(&self.model, target, self.rights()) else { return false };
        let items = super::multisel::with_marks(items, target, &self.state.marks);
        let around = self.laid.get(key).map(|i| (key, i.rect));
        self.show_menu(Menu { anchor: at, around, target, items, actions: false, sends: false, width: WIDTH, finger: false, sub: None });
        true
    }
    /// Every menu of this window opens here, the same way as in the window of `--attach` (`node_host::show_menu`). A menu
    /// a finger's event opens (a hold's right button, the lift of a finger's selection: `Ui::by_finger`) is made for the
    /// finger (`Menu::finger`); the pointer's as it was.
    pub(super) fn show_menu(&mut self, menu: Menu) {
        let finger = menu.finger || self.by_finger();
        super::node_host::show_menu(&mut self.menu, &mut self.state.tree, Menu { finger, ..menu });
    }
    /// This window's overlays (its menu, its toasts, its tree's state, its pointer's route) lent for one call to the
    /// rules both windows share (`node_host::Overlays`).
    pub(super) fn overlays(&mut self) -> super::node_host::Overlays<'_> {
        super::node_host::Overlays { menu: &mut self.menu, toasts: &mut self.toasts, tree: &mut self.state.tree, route: &mut self.route, viewport: self.state.viewport, scale120: self.state.scale120 }
    }
    /// The page's "Send to session" with several live sessions: their list opens at the point (original
    /// `project_page.rs:551`, a popover under the button). Nothing opens without two sessions to choose from.
    pub(super) fn open_send_menu(&mut self, project: u64, at: Point) -> bool {
        let items = send_items(self.live_targets());
        if items.len() < 2 { return false; }
        let around = self.laid.get(super::overview::send_key()).map(|i| (super::overview::send_key(), i.rect));
        self.show_menu(Menu { anchor: at, around, target: Target::Project(project), items, actions: false, sends: true, width: WIDTH, finger: false, sub: None });
        true
    }
    /// The reader's "Actions" button: the menu of the conversation's actions opens at the point.
    pub(super) fn open_actions(&mut self, row: u64, at: Point) -> bool {
        let Some(items) = actions_of(&self.model, row, self.rights()) else { return false };
        let around = self.laid.get(super::reader::actions_key()).map(|i| (super::reader::actions_key(), i.rect));
        self.show_menu(Menu { anchor: at, around, target: Target::Session(row), items, actions: true, sends: false, width: WIDTH, finger: false, sub: None });
        true
    }
    /// What the registry gate says the owner may do now.
    pub(super) fn rights(&self) -> Rights { Rights { write: self.registry_writable(), delete: self.registry.why_delete_off().is_none() } }
    /// True when a menu was open.
    pub(super) fn close_menu(&mut self) -> bool { self.menu.take().is_some() }
    /// Before every layout: the menu is what the model says of its row, or it is gone with the row.
    pub(super) fn refresh_menu(&mut self) {
        let rights = self.rights();
        let targets = self.live_targets();
        let header = self.header_items();
        let term = self.pane.is_some();
        let text = self.reader_menu_holds();
        let report = self.report_menu_holds();
        let image = self.image_menu_holds();
        let lane = if self.menu.as_ref().is_some_and(|m| m.target == Target::Notices) { self.lane_items() } else { Vec::new() };
        let marked = if self.menu.as_ref().is_some_and(|m| m.target == Target::Marked) { self.marked_items() } else { Vec::new() };
        let Some(menu) = self.menu.as_mut() else { return };
        // The set's menu is what the set is now; with less than two rows ticked it is gone.
        if menu.target == Target::Marked {
            if marked.is_empty() { self.menu = None; } else { menu.items = marked; }
            return;
        }
        if menu.target == Target::Image { if !image { self.menu = None; } return; }
        // The text's menu keeps its items too; it goes with the text it was opened on.
        if menu.target == Target::Reader { if !text { self.menu = None; } return; }
        if menu.target == Target::Report { if !report { self.menu = None; } return; }
        // A field's menu keeps the items it was opened with (as GtkText's popover); its acts are keys of the field that
        // has the keyboard.
        if menu.target == Target::Field { return; }
        // The header's menu follows the window's state (the right to write, a batch that runs).
        if menu.target == Target::Window { menu.items = header; return; }
        // The lane's list is the asks that wait now; with one left the lane itself says it all.
        if menu.target == Target::Notices {
            if lane.len() < 2 { self.menu = None; } else { menu.items = lane; }
            return;
        }
        // The terminal's menu keeps the items it was opened with (the original's popover too); it goes with its node.
        if menu.target == Target::Terminal { if !term { self.menu = None; } return; }
        // The list of sessions follows the sessions that run; it closes when none is left.
        if menu.sends {
            let items = send_items(targets);
            if items.is_empty() { self.menu = None; } else { menu.items = items; }
            return;
        }
        let items = match (menu.actions, menu.target) {
            (true, Target::Session(row)) => actions_of(&self.model, row, rights),
            _ => items_of(&self.model, menu.target, rights).map(|items| super::multisel::with_marks(items, menu.target, &self.state.marks)),
        };
        let Some(items) = items else { self.menu = None; return };
        menu.items = items;
        // The list beside the menu follows the model as the menu does (a tick that changed shows at the next layout); it
        // goes when the item that opened it stopped opening it or its list is gone.
        if let Some(sub) = menu.sub.take() {
            let opens = menu.items.get(sub.by).is_some_and(|it| it.sub == Some(sub.target) && it.act.is_some());
            if let (true, Some(items)) = (opens, items_of(&self.model, sub.target, rights)) { menu.sub = Some(SubMenu { items, ..sub }); }
        }
    }
    /// A click on a key of the overlays (`None` when it is not one): the toast closes; a chosen item closes the menu and
    /// its act runs; a dimmed item does nothing, or says why in a toast (`node_host::Overlays::click`). True when
    /// something changed.
    pub(super) fn overlay_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        // The node the menu was opened from, read before the choice closes the menu: an act that stands by its row
        // (Icon…) stands by this one, which may be the project's second row under "All projects".
        let from = self.menu.as_ref().and_then(|m| m.around).map(|(key, _)| key);
        match self.overlays().click(key, cx.now())? {
            super::node_host::Picked::Changed(changed) => Some(changed),
            super::node_host::Picked::Chosen(act, target) => { self.run_act_from(act, target, from, cx); Some(true) }
            super::node_host::Picked::Sub(by, target) => Some(self.open_sub(by, target)),
        }
    }
    /// The item `by` of the open menu opens the list of `target` beside it: by a click on it (a finger's tap) or by the
    /// pointer coming onto it, the same act either way, and done twice it changes nothing — the pointer comes onto the item
    /// before it clicks it, so a click that closed the list would close what the pointer had just opened. The list closes
    /// with its menu. True when the list opened (the window lays out again). Nothing opens for an item that is dimmed or
    /// is not the one that opens `target`.
    pub(super) fn open_sub(&mut self, by: usize, target: Target) -> bool {
        let rights = self.rights();
        let Some(menu) = self.menu.as_mut() else { return false };
        if menu.sub.as_ref().is_some_and(|s| s.by == by) { return false; }
        if !menu.items.get(by).is_some_and(|it| it.sub == Some(target) && it.act.is_some()) { return false }
        let Some(items) = items_of(&self.model, target, rights) else { return false };
        menu.sub = Some(SubMenu { target, items, by, width: SUB_WIDTH });
        // its items start from the top
        self.state.tree.scroll.remove(&sub_scroll_key());
        true
    }
    /// The pointer came onto the node `now` from `was` (the tree's hover): an item that opens a list opens it, at once. A
    /// finger does not hover. True when the list opened.
    pub(super) fn hover_opens_sub(&mut self, was: Option<Key>) -> bool {
        let now = self.state.tree.hover;
        // Not while a button is held: a press that began on another item is that item's until it is let go.
        if now == was || self.by_finger() || self.route.tree_grab { return false; }
        let Some(key) = now else { return false };
        let Some(menu) = self.menu.as_ref() else { return false };
        let Some((by, target)) = menu.items.iter().enumerate().find(|(k, it)| item_key_of(*k, it) == key).and_then(|(k, it)| it.sub.map(|t| (k, t))) else { return false };
        self.open_sub(by, target)
    }
    pub(super) fn run_act(&mut self, act: Act, target: Target, cx: &mut Cx) { self.run_act_from(act, target, None, cx) }
    /// `run_act` of a menu opened from the node `from` (`Menu::around`).
    fn run_act_from(&mut self, act: Act, target: Target, from: Option<Key>, cx: &mut Cx) {
        match (act, target) {
            (Act::Pin, Target::Project(id)) => self.toggle_pinned(id, cx),
            (Act::OpenFolder, Target::Project(id)) => {
                let Some(dir) = self.model.projects.iter().find(|p| p.id == id).map(|p| p.dir.clone()) else { return };
                let mut command = std::process::Command::new("xdg-open");
                command.arg(dir);
                let result = (self.link.hooks.spawn)(self.handle.as_ref(), command);
                self.set_command_note(result.err().map(|e| trf("Could not open the folder: {0}", &[&e])));
            }
            (Act::CopyPath, Target::Project(id)) => {
                if let Some(p) = self.model.projects.iter().find(|p| p.id == id) {
                    cx.copy(Board::Clipboard, p.dir.display().to_string());
                    self.toast(tr("Path copied!"), cx);
                }
            }
            (Act::InFolder(folder), Target::ProjectFolders(id)) => { self.toggle_in_folder(folder, id, cx); }
            (Act::NewFolder, Target::ProjectFolders(id)) => self.ask_new_folder(Some(id), cx),
            (Act::NewFolder, Target::Folders | Target::AllTab) => self.ask_new_folder(None, cx),
            (Act::FolderLeft | Act::FolderRight, Target::AllTab) => { self.move_tab(None, act == Act::FolderLeft, cx); }
            (Act::RenameFolder, Target::Folder(id)) => self.ask_rename_folder(id, cx),
            (Act::FolderLeft | Act::FolderRight, Target::Folder(id)) => { self.move_tab(Some(id), act == Act::FolderLeft, cx); }
            (Act::DeleteFolder, Target::Folder(id)) => { self.delete_folder(id, cx); }
            (Act::Icon, Target::Project(id)) => { self.icon_open(id, from, cx); }
            (Act::CopyReference, Target::Session(_)) => self.copy_reference(target, cx),
            (Act::SendReference, Target::Session(_)) => self.send_reference(target, cx),
            (Act::SendTo(row), Target::Project(id)) => self.send_project_to(id, row, cx),
            (Act::Fork, Target::Session(id)) => self.fork_conversation(id, cx),
            (Act::ContinueNew, Target::Session(id)) => self.continue_new(id, cx),
            (Act::MoveTo, Target::Session(id)) => { self.move_open(id, false, cx); }
            (Act::ShowLocation, Target::Session(id)) => self.show_location(id, cx),
            (Act::Delete, Target::Session(_)) => self.ask_delete(target, cx),
            (Act::Delete, Target::Project(id)) => { self.ask_delete_project(id, false, cx); }
            (Act::CloseAll, Target::Project(id)) => self.ask_close_project(id, cx),
            (Act::CloseMarked, Target::Marked) => self.ask_close_marked(cx),
            (Act::DeleteMarked, Target::Marked) => self.ask_delete_marked(cx),
            (Act::ClearMarks, Target::Marked) => { self.marks_clear(); }
            (Act::Select, Target::Session(id)) => { self.marks_select(id); }
            (Act::StopJob, Target::Background(id)) => self.stop_background(id, cx),
            (Act::Rename, Target::Session(id)) => {
                let Some(name) = self.model.sessions.iter().find(|s| s.id == id).map(|s| s.name.clone()) else { return };
                self.open_dialog(Dialog::prompt(tr("Rename session"), tr("Name"), &name, tr("Rename"), DialogAct
::Rename(Target::Session(id))), cx);
            }
            (Act::Close, Target::Session(id)) => {
                let row = self.model.sessions.iter().find(|s| s.id == id);
                let (terminal, card) = (row.and_then(|s| s.terminal.clone()), row.and_then(|s| s.card.as_ref().map(|c| c.session.clone())));
                // A running tab is asked to close; a dead tab's card goes as by its "Discard"; a reader tab closes (`launch.rs`).
                // A tab that is not the one shown closes watched: a choice its close finds is shown in a window
                // (`close_all.rs`), not left under a bar nobody sees.
                if terminal.is_some() && self.state.selected_session != Some(id) { self.close_rows(&[id], cx); }
                else if let Some(terminal) = terminal { self.bar_do_on(&terminal, bar::Act::Close, cx); }
                else if let Some(session) = card { self.drop_dead(&session, cx); }
                else { self.close_reader(id, cx); }
            }
            (Act::Resume, Target::Session(id)) => {
                let Some((project_id, conversation)) = self.model.sessions.iter().find(|s| s.id == id).and_then(|s| s.claude.clone().map(|c| (s.project_id, c))) else { return };
                if let Some(dir) = self.project_dir(project_id) { self.begin(dir, project_id, None, Some(conversation), None, cx); }
            }
            (Act::Read, Target::Session(id)) => {
                // A running tab's conversation opens in its reader tab (`launch.rs`, the old hub's `open_transcript`); over
                // a held last screen the reader takes its place; otherwise the same steps as a click on the row: the reader
                // opens in the work area.
                if self.model.sessions.iter().find(|s| s.id == id).is_some_and(|s| s.terminal.is_none()) && !self.transcript_available(id, cx) { return; }
                self.owner_chose();
                if self.read_live(id, cx) || self.read_held(id) { return; }
                // A saved conversation opens as its reader tab (`read_saved`, the old hub's `open_transcript`).
                let opened = self.read_saved(id);
                if self.select_session(id, cx) || opened { self.persist_tab(); self.sync_pane(true); }
            }
            (Act::Attach, Target::Background(id)) => { self.attach_background(id, cx); }
            (Act::GenerateSummaries, Target::Window) => { self.generate_summaries(cx); }
            (Act::CancelSummaries, Target::Window) => self.cancel_summaries(),
            (Act::Quit, Target::Window) => cx.quit(),
            (Act::Notice(order), Target::Notices) => { self.show_notice(order, cx); }
            (Act::News(order), Target::Notices) => { self.show_news(order, cx); }
            (Act::Term(act), Target::Terminal) => { self.with_pane(cx, |pane, cx| pane.menu_act(act, cx)); }
            (Act::ReaderCopy | Act::ReaderSelectAll, Target::Reader) => self.reader_menu_act(act, cx),
            (Act::ReportCopy | Act::ReportSelectAll, Target::Report) => self.report_menu_act(act, cx),
            (Act::CopyImage | Act::CopyImagePath, Target::Image) => self.image_menu_act(act, cx),
            (Act::FieldCut | Act::FieldCopy | Act::FieldPaste | Act::FieldDelete | Act::FieldSelectAll, Target::Field) => self.field_menu_act(act, cx),
            _ => {}
        }
    }
    /// What the terminal node asked of the window during a call on it (`with_pane`): a message, or its context menu at
    /// the point (a menu already open is replaced, as for the rows).
    /// Both are taken as in `--attach` (`node_host::Overlays::asked`).
    pub(super) fn pane_asked(&mut self, ask: crate::term::Ask, cx: &mut Cx) {
        // A picture pasted into the terminal: the window saves it as the composer's (on the reader's worker) and gives the
        // node its path when it is saved (`reader_wake`).
        if let crate::term::Ask::Picture { mime, bytes } = ask {
            let Some(session) = self.pane.as_ref().map(|open| open.session.clone()) else { return };
            self.reader.save_for_terminal(session, mime, bytes);
            self.reader_wake(cx);
            return;
        }
        if self.overlays().asked(ask, cx.now()) { self.rebuild(cx); }
    }
    /// The menu of the reader's text at the point `at` (device pixels), as the GTK view of the old hub's reader had it: Copy
    /// (dimmed without a selection), Select All. A menu already open is replaced, as for the rows.
    pub(super) fn open_reader_menu(&mut self, at: Point, copy: bool, cx: &mut Cx) {
        let items = vec![item(tr_key("Copy"), Act::ReaderCopy, copy), item(tr_key("Select All"), Act::ReaderSelectAll, true)];
        self.show_menu(Menu { anchor: at, around: None, target: Target::Reader, items, actions: false, sends: false, width: WIDTH, finger: false, sub: None });
        self.rebuild(cx);
    }
    /// The script's `term-menu X Y`: the right button at the point (X, Y) of the terminal (points from its top left
    /// corner), by the pointer's own route.
    pub(super) fn script_term_menu(&mut self, x: f64, y: f64, cx: &mut Cx) -> (usize, u64) {
        let Some(r) = self.laid.get(super::view::TERM_VIEW).map(|i| i.rect) else { return (0, 0) };
        let k = f64::from(self.state.scale120) / 120.0;
        let (x, y) = (f64::from(r.x) / k + x, f64::from(r.y) / k + y);
        use crate::wl::input::InputEvent;
        for ev in [InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x111, pressed: true }, InputEvent::PointerButton { x, y, button: 0x111, pressed: false }] {
            crate::app::Content::event(self, ev, cx);
        }
        (0, 0)
    }
    /// "Attach" of a background row (the menu item and a click on the row): `claude attach <job>` in a new session of the
    /// row's project. Nothing starts while an earlier launch is unresolved. True when something changed on screen.
    pub(super) fn attach_background(&mut self, id: u64, cx: &mut Cx) -> bool {
        let Some((project_id, job)) = self.model.background.iter().find(|b| b.id == id).map(|b| (b.project_id, b.job.clone())).filter(|(_, job)| !job.is_empty()) else { return false };
        let Some(dir) = self.project_dir(project_id) else { return false };
        self.begin_program(vec![self.settings.claude_bin.clone(), "attach".into(), job], dir, project_id, None, None, None, cx)
    }
    /// The folder of the project `id`, when it has one.
    pub(super) fn project_dir(&self, id: u64) -> Option<std::path::PathBuf> {
        self.model.projects.iter().find(|p| p.id == id).filter(|p| !p.dir.as_os_str().is_empty()).map(|p| p.dir.clone())
    }
    /// The script's `menu project N` / `session N` / `background N`: the same step as the right button on that row.
    /// A saved or delegate row is counted by the script but laid out only while its folds are open ("Sessions", folded
    /// at start, and "Delegate runs"; an open row: "Open"): before a step acts on such a row, its folds open, as the owner opens them
    /// before he can press the row (the folds are kept in memory only, as a click on them keeps them). True when a fold
    /// opened (the caller lays the window out again).
    pub(super) fn unfold_for(&mut self, row: u64) -> bool {
        let Some(s) = self.model.sessions.iter().find(|s| s.id == row) else { return false };
        // An open row is laid out only while "Open" is not folded.
        if s.live { return std::mem::replace(&mut self.state.open_folded, false); }
        let delegate = self.model.delegates.contains(&row);
        let opened = !self.state.sessions_open || (delegate && !self.state.delegates_open);
        self.state.sessions_open = true;
        if delegate { self.state.delegates_open = true; }
        opened
    }
    /// The same for the project row `n` (model order): its section of the list ("Archived" is folded at start) opens in
    /// memory, as for a saved row. True when it opened.
    fn unfold_project(&mut self, n: usize) -> bool {
        let Some(section) = super::model::split_sections(&self.model.projects).iter().position(|rows| rows.contains(&n)) else { return false };
        std::mem::replace(&mut self.state.collapsed[section], false)
    }
    pub(super) fn script_menu(&mut self, kind: RowKind, n: usize, cx: &mut Cx) -> (usize, u64) {
        let session = self.model.sessions.iter().filter(|s| s.project_id == self.state.selected_project).nth(n).map(|s| s.id);
        if kind == RowKind::Session && session.is_some_and(|id| self.unfold_for(id)) { self.rebuild(cx); }
        if kind == RowKind::Project && self.unfold_project(n) { self.rebuild(cx); }
        let key = match kind {
            RowKind::Project => self.model.projects.get(n).map(|p| project_key(p.id)),
            RowKind::Session => session.map(session_key),
            RowKind::Background => self.model.background.iter().filter(|b| b.project_id == self.state.selected_project).nth(n).map(|b| background_key(b.id)),
        };
        if let Some(key) = key { self.reveal_row(key, cx); }
        let Some((key, rect)) = key.and_then(|k| self.laid.get(k).map(|i| (k, i.rect))) else { return (0, 0) };
        let at = Point { x: rect.x + rect.w / 2, y: rect.y + rect.h / 2 };
        self.apply(Outcome { actions: vec![Action::SecondaryClick(key, at)], ..Outcome::default() }, cx)
    }
    /// A row a script step acts on comes into view first, as the owner scrolls to a row before he presses it: its list
    /// moves the least that shows the whole row (the rule of the search results' keyboard pick, `view::in_view`), and the
    /// window is laid out again so that the row is there to be pressed.
    pub(super) fn reveal_row(&mut self, key: Key, cx: &mut Cx) {
        if self.scroll_to_row(key) { self.rebuild(cx); }
    }
    /// The list holding `key` moves the least that shows the whole row (only its scroll offset; the caller lays the
    /// window out again). `true`: it moved.
    pub(super) fn scroll_to_row(&mut self, key: Key) -> bool {
        let Some((list, top, bottom)) = super::view::row_span(&self.model, &self.state, key) else { return false };
        let Some(view) = self.laid.get(list).map(|item| item.rect.h) else { return false };
        let offset = self.state.tree.scroll.get(&list).copied().unwrap_or_default().y;
        let wanted = super::view::in_view(offset, view, top, bottom);
        if wanted == offset { return false; }
        self.state.tree.scroll.insert(list, rustam_tree::Offset { x: 0, y: wanted });
        true
    }
    pub(super) fn script_menu_item(&mut self, k: usize, cx: &mut Cx) -> (usize, u64) {
        let key = self.menu.as_ref().and_then(|menu| menu.items.get(k)).map_or_else(|| item_key(k), |it| item_key_of(k, it));
        self.apply(Outcome { actions: vec![Action::Click(key)], ..Outcome::default() }, cx)
    }
    /// The script's `menu-sub-item K`: a click on the item K of the list beside the open menu, by the same route.
    pub(super) fn script_menu_sub_item(&mut self, k: usize, cx: &mut Cx) -> (usize, u64) {
        let Some(key) = self.menu.as_ref().and_then(|menu| sub_key_at(menu, k)) else { return (0, 0) };
        self.apply(Outcome { actions: vec![Action::Click(key)], ..Outcome::default() }, cx)
    }
    pub(super) fn script_menu_close(&mut self, cx: &mut Cx) -> (usize, u64) {
        self.apply(Outcome { actions: vec![Action::DismissOverlay(menu_key())], ..Outcome::default() }, cx)
    }
}
/// The lists of the window a script can name a row of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind { Project, Session, Background }

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use rustam_client::launch::{PendingSession, SessionRequest};
    use rustam_proto::{ProgramState, frame::Message};
    use crate::app::{Content, Rect, Size};
    use crate::ui::model::{OwnState, Status};
    use crate::ui::{ScriptAction, UiStats, parse_script};
    use crate::wl::input::{InputEvent, Modifiers};
    use super::super::foreign::tests::TestDir;

    type Sent = Rc<RefCell<Vec<Message>>>;
    type Started = Rc<RefCell<Vec<SessionRequest>>>;
    type Spawned = Rc<RefCell<Vec<(String, Vec<String>)>>>;
    fn project() -> ProjectRow {
        ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/tmp/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None }
    }
    fn session(id: u64, terminal: Option<&str>, claude: Option<&str>) -> SessionRow {
        SessionRow { id, project_id: 0, name: format!("s{id}"), subtitle: String::new(), live: terminal.is_some(), status: Status::Idle, time: String::new(), terminal: terminal.map(str::to_string), card: None,
            own: terminal.map(|_| OwnState { state: Some(ProgramState::Running), agents: 0, tasks: 0, shell: None }), transcript: None, claude: claude.map(str::to_string), foreign_pid: None }
    }
    /// `_state`: the folder of the window's state file, removed with the rig (the last field, so it goes after the window).
    struct Rig { ui: Ui, cx: Cx, sent: Sent, started: Started, spawned: Spawned, _state: TestDir }
    fn rig(name: &str) -> Rig { rig_with(name, vec![session(1, Some("s1"), None), session(2, None, Some("conv-2"))]) }
    fn rig_with(name: &str, sessions: Vec<SessionRow>) -> Rig {
        let background = vec![BgRow { id: 9, project_id: 0, name: "job".into(), subtitle: String::new(), status: Status::Idle, time: String::new(), job: "bg-9".into() }];
        let model = Model { projects: vec![project()], sessions, background, background_total: 1, ..Model::default() };
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let state = TestDir::new("t23", name).file("window.json");
        ui.open_state(state.to_path_buf());
        let (sent, started, spawned): (Sent, Started, Spawned) = Default::default();
        let log = sent.clone();
        ui.link.hooks.send = Some(Box::new(move |_, message| { log.borrow_mut().push(message); Ok(()) }));
        let requests = started.clone();
        ui.link.hooks.start = Box::new(move |request| { requests.borrow_mut().push(request); Ok(PendingSession { id: "n1".into(), job: 1 }) });
        ui.link.trusts.work = std::sync::Arc::new(|_| Ok(true));
        let programs = spawned.clone();
        ui.link.hooks.spawn = Box::new(move |_, command| {
            programs.borrow_mut().push((command.get_program().to_string_lossy().into_owned(), command.get_args().map(|a| a.to_string_lossy().into_owned()).collect()));
            Ok(1)
        });
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        Rig { ui, cx, sent, started, spawned, _state: state }
    }
    fn right_click(r: &mut Rig, x: f64, y: f64) {
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x111, pressed: true, }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x111, pressed: false }, &mut r.cx);
    }
    fn left_click(r: &mut Rig, x: f64, y: f64) {
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut r.cx);
    }
    fn centre(r: &Rig, key: Key) -> (f64, f64) { let b = r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect; (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2)) }
    fn open_at(r: &mut Rig, key: Key, x: i32, y: i32) {
        let out = Outcome { actions: vec![Action::SecondaryClick(key, Point { x, y })], ..Outcome::default() };
        r.ui.apply(out, &mut r.cx);
    }
    /// The path's items join the terminal's open menu on the side away from the pointer, so the rows shown stay put:
    /// after Select all when the menu stands under the point, before Copy when it stands above it (at the bottom edge,
    /// decided for the grown menu at once); another menu or a menu that has them takes nothing.
    #[test]
    fn the_paths_items_join_the_terminals_menu_away_from_the_pointer() {
        use crate::term::MenuAct as M;
        let viewport = SizePx { w: 800, h: 600 };
        let base = || vec![("Copy", M::Copy, false), ("Paste", M::Paste, true), ("Select all", M::SelectAll, true)];
        let path = || vec![("Open", M::Open, true), ("Show in file manager", M::ShowLocation, true), ("Copy path", M::CopyPath, true)];
        let names = |m: &Menu| m.items.iter().map(|i| i.label).collect::<Vec<_>>();
        let mut under = term_menu((100, 50), None, base());
        assert_eq!(term_side(&under, viewport, 120), Side::Below);
        assert!(!add_term_items(&mut under, (100, 51), path(), viewport, 120), "another menu's answer");
        assert!(add_term_items(&mut under, (100, 50), path(), viewport, 120));
        assert_eq!(names(&under), ["Copy", "Paste", "Select all", "Open", "Show in file manager", "Copy path"]);
        assert!(!add_term_items(&mut under, (100, 50), path(), viewport, 120), "once");
        // 3 rows would fit under y 480, the 6 rows of the grown menu do not: it stands above from the start
        let mut over = term_menu((100, 480), None, base());
        assert_eq!(term_side(&over, viewport, 120), Side::Above);
        assert!(add_term_items(&mut over, (100, 480), path(), viewport, 120));
        assert_eq!(names(&over), ["Open", "Show in file manager", "Copy path", "Copy", "Paste", "Select all"]);
        assert_eq!(term_side(&over, viewport, 120), Side::Above, "the grown menu stays on its side");
    }
    /// The terminal's menu over a finger's selection stands above the selection, its arrow pointing at the selection's
    /// middle, decided for the grown menu at once (the path's items join before Copy, away from the selection); with no
    /// room above for the grown menu it stands under the selection and the path's items join after Select all. Its key
    /// lights nothing and the item rows of the open menu lie above the selection in the window's layout.
    #[test]
    fn the_terminals_menu_over_a_fingers_selection_stands_above_it_and_points_at_it() {
        use crate::term::MenuAct as M;
        let viewport = SizePx { w: 800, h: 600 };
        let base = || vec![("Copy", M::Copy, true), ("Paste", M::Paste, true), ("Select all", M::SelectAll, true)];
        let path = || vec![("Open", M::Open, true), ("Show in file manager", M::ShowLocation, true), ("Copy path", M::CopyPath, true)];
        let names = |m: &Menu| m.items.iter().map(|i| i.label).collect::<Vec<_>>();
        let sel = RectPx { x: 200, y: 400, w: 60, h: 20 };
        let mut menu = term_menu((230, 400), Some(sel), base());
        let p = pointer(&menu, viewport, 120).expect("an arrow at the selection");
        assert_eq!(p.side, Side::Above);
        let w = size(&menu, viewport, 120).w;
        assert_eq!(p.arrow_x, 230 - (230 - w / 2) - px(ARROW_W, 120) / 2, "under the selection's middle");
        assert!(add_term_items(&mut menu, (230, 400), path(), viewport, 120));
        assert_eq!(names(&menu), ["Open", "Show in file manager", "Copy path", "Copy", "Paste", "Select all"]);
        assert_eq!(pointer(&menu, viewport, 120).map(|p| p.side), Some(Side::Above), "the grown menu stays above");
        // a selection at the top of the window: no room above for six rows, so under it
        let top = RectPx { x: 200, y: 60, w: 60, h: 20 };
        let mut menu = term_menu((230, 60), Some(top), base());
        assert_eq!(pointer(&menu, viewport, 120).map(|p| p.side), Some(Side::Below));
        assert!(add_term_items(&mut menu, (230, 60), path(), viewport, 120));
        assert_eq!(names(&menu), ["Copy", "Paste", "Select all", "Open", "Show in file manager", "Copy path"]);
        // laid out in a window: the items stand above the selection, nothing of the tree is lit by its key
        let (mut ui, mut cx, t) = with_term();
        // a finger's menu: six rows of a fingertip need this much room above
        let sel = RectPx { x: t.x + 100, y: t.y + 320, w: 60, h: 20 };
        ui.pane_asked(crate::term::Ask::Menu { at: (sel.x + 30, sel.y), over: Some(sel), items: base(), finger: true }, &mut cx);
        let body = ui.laid.get(body_key()).expect("the menu is laid out").rect;
        assert!(body.bottom() <= sel.y, "above the selection: {body:?} {sel:?}");
        let arrow = ui.laid.get(menu_key().child_text("arrow")).expect("the arrow").rect;
        assert!(arrow.bottom() <= sel.y + 1 && arrow.x <= sel.x + 30 && arrow.right() >= sel.x + 30, "pointing at it: {arrow:?}");
    }
    /// A menu opened from a row that fits on neither side of it (a finger's 40-point rows in a short window, critic 4.12:
    /// the menu of «Session 3» covered its own row and pointed at the one above) takes the side with more room and is cut
    /// to that room: it never covers its row, the rest of its items scroll.
    #[test]
    fn a_menu_that_fits_on_neither_side_of_its_row_is_cut_to_the_larger_side() {
        let viewport = SizePx { w: 800, h: 600 };
        let items = (0..11).map(|_| item("Item", Act::Term(crate::term::MenuAct::Paste), true)).collect::<Vec<_>>();
        let menu = |y: i32| Menu { anchor: Point { x: 100, y }, around: Some((session_key(3), RectPx { x: 50, y, w: 170, h: 58 })), target: Target::Session(3), items: items.clone(), actions: true, sends: false, width: WIDTH, finger: true, sub: None };
        assert!(full_height(&menu(250), viewport, 120) > 400.0, "eleven rows of a fingertip do not fit in 600 either way");
        for y in [150, 250, 380] {
            let m = menu(y);
            let p = pointer(&m, viewport, 120).expect("an arrow at the row");
            let h = size(&m, viewport, 120).h + px(ARROW_H, 120);
            let (room_below, room_above) = (viewport.h - (y + 58), y);
            assert_eq!(p.side, if room_below >= room_above { Side::Below } else { Side::Above }, "row at {y}: the larger side");
            match p.side {
                Side::Below => assert!(y + 58 + h <= viewport.h, "row at {y}: under the row, inside the window"),
                _ => assert!(y - h >= 0, "row at {y}: over the row, inside the window"),
            }
        }
        // a menu that fits keeps its whole height and its usual side
        let short = Menu { items: items[..3].to_vec(), ..menu(250) };
        assert_eq!(size(&short, viewport, 120).h, px(full_height(&short, viewport, 120), 120));
        assert_eq!(pointer(&short, viewport, 120).map(|p| p.side), Some(Side::Below));
    }
    fn rows(r: &Rig) -> usize { (0..16).filter(|k| r.ui.laid.get(item_key(*k)).is_some()).count() }
    #[test]
    fn the_second_row_of_a_project_under_all_projects_has_the_projects_menu() {
        let mut r = rig("menu-all-projects");
        open_at(&mut r, project_key(0), 100, 100);
        let first = rows(&r);
        r.ui.event(esc(true), &mut r.cx);
        r.ui.event(esc(false), &mut r.cx);
        assert_eq!(rows(&r), 0);
        open_at(&mut r, crate::ui::view::project_all_key(0), 100, 100);
        assert!(first > 0 && rows(&r) == first, "{first} vs {}", rows(&r));
    }
    fn menu_rect(r: &Rig) -> rustam_tree::RectPx { r.ui.laid.get(body_key()).expect("the menu is laid out").rect }
    fn esc(pressed: bool) -> InputEvent { InputEvent::Key { raw: 1, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: Modifiers::default(), pressed, repeat: false } }
    fn letter(pressed: bool) -> InputEvent { InputEvent::Key { raw: 2, keysym: 0x78, unshifted: 0x78, base: 0x78, keypad: false, text: Some("x".into()), mods: Modifiers::default(), pressed, repeat: false } }
    fn who(r: &Rig) -> usize { r.sent.borrow().iter().filter(|m| matches!(m, Message::WhoIsAlive)).count() }

    #[test]
    fn an_item_that_opens_a_list_ends_in_the_drawn_chevron_of_its_text_colour_and_has_no_glyph_arrow() {
        let image = |n: &Node| n.children.iter().find_map(|c| match &c.kind { Kind::Leaf(Leaf::Image(spec)) => Some((spec.clone(), c.size)), _ => None });
        let plain = item_node(0, &item("Copy path", Act::CopyPath, true), (WIDTH, ROW), List::Menu { lit: false });
        assert!(image(&plain).is_none(), "an item that opens nothing has no chevron");
        let opens = Item { sub: Some(Target::ProjectFolders(1)), ..item("Add to folder", Act::AddToFolder, true) };
        let node = item_node(4, &opens, (WIDTH, ROW), List::Menu { lit: false });
        let (spec, size) = image(&node).expect("the chevron");
        assert_eq!(Chevron::of(&spec.source), Some(Chevron::Unfold));
        assert_eq!(spec.tint, Some(rustam_style::Role::Text.color()), "the colour of the text");
        assert_eq!((size.w, size.h), (fixed(CHEVRON), fixed(CHEVRON)));
        assert!(matches!(&node.children[0].kind, Kind::Leaf(Leaf::Text(t)) if t.spans.iter().all(|s| !s.text.contains('▸'))), "no arrow after the words");
        assert!(node.children.last().is_some_and(|c| matches!(c.kind, Kind::Leaf(Leaf::Image(_)))), "at the end of the row");
        let dim = item_node(4, &Item { act: None, ..opens.clone() }, (WIDTH, ROW), List::Menu { lit: false });
        assert_eq!(image(&dim).and_then(|(spec, _)| spec.tint), Some(rustam_style::Role::TextDisabled.color()), "dimmed with the text");
        assert!(!dim.behave.click, "and opens nothing");
        let lit = item_node(4, &opens, (WIDTH, ROW), List::Menu { lit: true });
        assert_eq!(lit.style.fill.as_ref().map(|f| f.normal), Some(rustam_style::Role::Hover.color()), "the item of the open list stays lit");
        let mut menu = Menu { anchor: Point { x: 0, y: 0 }, around: None, target: Target::Project(1), items: vec![item("Copy path", Act::CopyPath, true), opens], actions: false, sends: false, width: WIDTH, finger: false, sub: None };
        menu.sub = Some(SubMenu { target: Target::ProjectFolders(1), items: vec![item("A", Act::NewFolder, true)], by: 1, width: SUB_WIDTH });
        let branch = over(&menu, &ScrollOffsets::default(), SizePx { w: 800, h: 600 }, 120);
        let list = branch.children.iter().find(|c| c.key == sub_key()).expect("the list is a child of the menu's branch");
        assert!(list.overlay.is_some_and(|o| o.anchor == Anchor::NodeGrown(item_key(1), SUB_JOIN, PAD as i32) && o.prefer == Side::Right && !o.modal));
    }
    #[test]
    fn right_click_on_a_project_row_opens_a_branch_with_seven_items() {
        let mut r = rig("seven");
        let (x, y) = centre(&r, project_key(0));
        right_click(&mut r, x, y);
        assert!(r.ui.menu.is_some() && rows(&r) == 7);
        assert!(matches!(r.ui.menu.as_ref().map(|m| m.target), Some(Target::Project(0))));
        let menu = r.ui.laid.get(menu_key()).unwrap();
        assert!(menu.overlay.is_some_and(|o| o.modal), "a branch of the tree over the root, not a window of its own");
        assert!(r.ui.laid.get(item_key(1)).is_some_and(|i| !i.behave.disabled), "Open folder works");
        assert!(r.ui.laid.get(item_key(0)).is_some_and(|i| i.behave.disabled), "Pin waits for the registry");
        let labels: Vec<_> = r.ui.menu.as_ref().unwrap().items.iter().map(|i| i.label).collect();
        assert_eq!(labels, ["Pin", "Open folder", "Copy path", "Icon…", "Add to folder", "Close all sessions", "Delete…"]);
        assert!(r.ui.menu.as_ref().unwrap().items[6].danger);
    }
    #[test]
    fn the_menu_has_the_size_the_item_rows_give_it() {
        let mut r = rig("size");
        open_at(&mut r, project_key(0), 100, 100);
        let (rect, want) = (menu_rect(&r), size(r.ui.menu.as_ref().unwrap(), r.ui.state.viewport, 120));
        assert_eq!((rect.w, rect.h), (want.w, want.h));
        // Under its row and centred on it, wherever in the row the click was (the old hub's popover points at the row).
        let row = r.ui.laid.get(project_key(0)).expect("the row").rect;
        assert_eq!((rect.x, rect.y), ((row.x + row.w / 2 - rect.w / 2).max(0), row.bottom() + px(ARROW_H, 120)));
    }
    /// w65e: the menu is as wide as its widest item, as GTK's popover of the old hub ("Send reference to current
    /// session" passed the right edge of a 230 px menu), at least 230; a window narrower than that limits it and the
    /// labels end in "…".
    #[test]
    fn the_menu_is_as_wide_as_its_widest_item_and_the_window_limits_it() {
        let mut r = rig("wide");
        let fonts = std::rc::Rc::new(std::cell::RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap()));
        r.cx = Cx::with_text(fonts, 120, std::time::Instant::now());
        r.ui.script_menu(RowKind::Session, 1, &mut r.cx);
        let menu = r.ui.menu.as_ref().expect("the saved conversation's menu");
        let k = menu.items.iter().position(|i| i.label == "Send reference to current session").expect("the item");
        let cache = super::super::text::MeasureCache::default();
        let measure = super::super::text::TextMeasure::new(&r.cx, &cache);
        let label = match &item_node(k, &menu.items[k], (WIDTH, ROW), List::Menu { lit: false }).children[0].kind { Kind::Leaf(Leaf::Text(spec)) => measure.text(spec, None, 120).w, _ => unreachable!() };
        let (m, item) = (menu_rect(&r), r.ui.laid.get(item_key(k)).unwrap().rect);
        assert!(label as f32 + LABEL_PAD + 2.0 * PAD > WIDTH, "the label is wider than the old fixed menu: {label}");
        assert!(m.w as f32 >= label as f32 + LABEL_PAD + 2.0 * PAD && item.right() <= m.right(), "the item fits the menu: {m:?} {item:?}");
        assert_eq!((m.w, m.h), (size(menu, r.ui.state.viewport, 120).w, size(menu, r.ui.state.viewport, 120).h), "the anchor's turn uses the same width");
        // A project's menu has short items: the old 230.
        r.ui.close_menu();
        r.ui.script_menu(RowKind::Project, 0, &mut r.cx);
        assert_eq!(menu_rect(&r).w, 230);
        // A window narrower than the menu: the menu is the window's width less 8 on each side.
        r.ui.resize(Size { w: 200, h: 942 }, 120, &mut r.cx);
        let m = r.ui.menu.as_ref().map(|m| size(m, r.ui.state.viewport, 120)).unwrap();
        assert_eq!(m.w, 184);
    }
    /// w65e: `menu project N` opens a folded section ("Archived" is folded at start) before it presses the row, as for a
    /// saved session (v-m7); the fold is kept in memory only.
    #[test]
    fn the_scripts_menu_of_an_archived_project_opens_its_folded_section() {
        let mut r = rig("archived");
        let mut next = r.ui.model.clone();
        next.projects.push(ProjectRow { id: 1, name: "old".into(), archived: true, ..project() });
        r.ui.apply_model(next, &mut r.cx);
        r.ui.state.collapsed[3] = true;
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(project_key(1)).is_none(), "the archived row is folded away");
        r.ui.script_menu(RowKind::Project, 1, &mut r.cx);
        assert!(!r.ui.state.collapsed[3], "the section opened");
        assert_eq!(r.ui.menu.as_ref().map(|m| m.target), Some(Target::Project(1)), "and the row's menu opened");
    }
    #[test]
    fn the_scripts_menu_of_a_row_below_its_list_scrolls_the_row_into_view_first() {
        use crate::ui::view::{PROJECT_SCROLL, SESSION_SCROLL};
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = crate::app::Cx::default();
        ui.resize(Size { w: 1405, h: 400 }, 120, &mut cx);
        let seen = |ui: &Ui, list: Key, row: Key| {
            let (Some(l), Some(r)) = (ui.laid.get(list).map(|i| i.rect), ui.laid.get(row).map(|i| i.rect)) else { return false };
            r.y >= l.y && r.y + r.h <= l.y + l.h
        };
        let project = ui.model.projects[14].id;
        assert!(!seen(&ui, PROJECT_SCROLL, project_key(project)), "the row is below what the list shows");
        ui.script_menu(RowKind::Project, 14, &mut cx);
        assert!(seen(&ui, PROJECT_SCROLL, project_key(project)), "the whole row came into view");
        assert_eq!(ui.menu.as_ref().map(|m| m.target), Some(Target::Project(project)), "and its menu opened");
        ui.script_menu_close(&mut cx);
        // the last row of the column that has a menu (a tab's card has none)
        let rows: Vec<&SessionRow> = ui.model.sessions.iter().filter(|s| s.project_id == ui.state.selected_project).collect();
        let n = rows.iter().rposition(|s| s.card.is_none()).expect("a row with a menu");
        let session = rows[n].id;
        ui.state.sessions_open = true;
        ui.rebuild(&mut cx);
        assert!(!seen(&ui, SESSION_SCROLL, session_key(session)), "the row is below what the column shows");
        ui.script_menu(RowKind::Session, n, &mut cx);
        assert!(seen(&ui, SESSION_SCROLL, session_key(session)), "the last row of the sessions came into view");
        assert_eq!(ui.menu.as_ref().map(|m| m.target), Some(Target::Session(session)));
    }
    /// A key of the keyboard pressed and let go.
    fn key(r: &mut Rig, keysym: u32) {
        for pressed in [true, false] { r.ui.event(InputEvent::Key { raw: 3, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Modifiers::default(), pressed, repeat: false }, &mut r.cx); }
    }
    /// The item `k` is laid out and seen whole inside the menu.
    fn seen(r: &Rig, k: usize) -> bool { let m = menu_rect(r); r.ui.laid.get(item_key(k)).is_some_and(|i| i.rect.y >= m.y && i.rect.bottom() <= m.bottom()) }
    #[test]
    fn a_menu_of_thirty_sessions_fits_the_window_scrolls_and_its_twenty_sixth_item_sends() {
        let sessions = (1..=30).map(|id| session(id, Some(&format!("t{id}")), Some(&format!("c{id}")))).collect();
        let mut r = rig_with("thirty", sessions);
        // A window lower than the thirty rows (908 px).
        r.ui.resize(Size { w: 1405, h: 600 }, 120, &mut r.cx);
        r.ui.link.hooks.reference = Box::new(|_| Ok("@ref".into()));
        let to: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = to.clone();
        r.ui.link.hooks.send = Some(Box::new(move |id, m| { if matches!(m, Message::Paste(_)) { log.borrow_mut().push(id.to_string()); } Ok(()) }));
        assert!(r.ui.open_send_menu(0, Point { x: 300, y: 100 }));
        r.ui.rebuild(&mut r.cx);
        assert_eq!(r.ui.menu.as_ref().map(|m| m.items.len()), Some(30));
        let (m, vh) = (menu_rect(&r), r.ui.state.viewport.h);
        assert!(m.y >= 0 && m.bottom() <= vh && m.h < px(2.0 * PAD + 30.0 * ROW, 120), "the menu fits the window: {m:?} in {vh}");
        assert!(seen(&r, 0) && !seen(&r, 25), "the first items are seen, the 26th is below");
        // The wheel over the items moves them; the 26th is pressed where it is seen and sends to its session.
        let (x, y) = centre(&r, menu_key());
        r.ui.event(InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: 10.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut r.cx);
        assert!(!seen(&r, 0) && seen(&r, 25), "scrolled by the wheel");
        let (x, y) = centre(&r, item_key(25));
        left_click(&mut r, x, y);
        assert!(r.ui.menu.is_none(), "the item was chosen");
        assert_eq!(to.borrow().as_slice(), ["t26"]);
        // A new menu starts from the top; the keys move it: End to the last item, Home back, Down by a row.
        assert!(r.ui.open_send_menu(0, Point { x: 300, y: 100 }));
        r.ui.rebuild(&mut r.cx);
        assert!(seen(&r, 0), "the scroll of the menu before went with it");
        key(&mut r, 0xff57);
        assert!(seen(&r, 29) && !seen(&r, 0), "End");
        key(&mut r, 0xff50);
        assert!(seen(&r, 0) && !seen(&r, 29), "Home");
        key(&mut r, 0xff54);
        assert!(!seen(&r, 0) && seen(&r, 1), "Down");
        assert!(r.ui.menu.is_some(), "the keys only move it");
        // One rule for every menu: the key of an item past the menu's length is not an item.
        assert_eq!((item_index(item_key(29), 30), item_index(item_key(30), 30)), (Some(29), None));
        assert!(matches!(parse_script("dialog-key end;dialog-key home;dialog-key down;dialog-key pagedown").unwrap().as_slice(),
            [ScriptAction::DialogKey(0xff57), ScriptAction::DialogKey(0xff50), ScriptAction::DialogKey(0xff54), ScriptAction::DialogKey(0xff56)]));
    }
    #[test]
    fn a_rows_menu_stands_under_its_row_inside_the_window_wherever_the_click_was() {
        let mut r = rig("edges");
        let window = rustam_tree::RectPx { x: 0, y: 0, w: 1405, h: 942 };
        open_at(&mut r, project_key(0), 100, 100);
        let first = menu_rect(&r);
        for (x, y) in [(100, 930), (1400, 100), (1400, 930), (3, 120)] {
            open_at(&mut r, project_key(0), x, y);
            let m = menu_rect(&r);
            assert!(m == first && m.intersect(window) == m, "{m:?} for a click at {x},{y}");
        }
        // At scale 1.4 the same: under the row, inside the window.
        r.ui.resize(Size { w: 1405, h: 942 }, 168, &mut r.cx);
        let (vw, vh) = (r.ui.state.viewport.w, r.ui.state.viewport.h);
        open_at(&mut r, project_key(0), vw - 5, vh - 5);
        let (m, row) = (menu_rect(&r), r.ui.laid.get(project_key(0)).expect("the row").rect);
        assert!(m.y == row.bottom() + px(ARROW_H, 168) && m.right() <= vw && m.bottom() <= vh && m.x >= 0, "{m:?} under {row:?}");
    }
    /// A row's menu has the old hub's popover arrow on the side of its row, pointing at the row's middle: on top when the
    /// menu stands under the row, at the bottom when the window's edge turns it above the row; the row stays lit while
    /// its menu is open, and only then. The terminal's menu has neither (the old hub turned its arrow off).
    #[test]
    fn a_rows_menu_points_at_its_row_with_an_arrow_and_the_row_stays_lit() {
        let mut r = rig_with("arrow", (1..=40).map(|k| session(k, Some("s"), None)).collect());
        for n in [1, 4] {
            let key = session_key(n);
            let row = r.ui.laid.get(key).expect("the row is laid out").rect;
            open_at(&mut r, key, row.x + 5, row.y + 5);
            let (m, arrow) = (menu_rect(&r), r.ui.laid.get(menu_key().child_text("arrow")).expect("the arrow").rect);
            if m.y > row.y {
                assert_eq!((arrow.y, arrow.bottom()), (row.bottom(), m.y + 1), "on top, over the menu's edge: {arrow:?} {m:?} {row:?}");
            } else {
                assert_eq!((arrow.y, arrow.bottom()), (m.bottom() - 1, row.y), "at the bottom: {arrow:?} {m:?} {row:?}");
            }
            assert!((arrow.x + arrow.w / 2 - (row.x + row.w / 2)).abs() <= 1, "under the row's middle: {arrow:?} {row:?}");
            assert!(fill_of(&r, key), "the row stays lit while its menu is open");
            r.ui.event(esc(true), &mut r.cx); r.ui.event(esc(false), &mut r.cx);
            assert!(!fill_of(&r, key), "and only then");
        }
        // The last rows of a list down to the window's bottom: the menu turns above its row, the arrow under it.
        let vh = r.ui.state.viewport.h;
        let bottom = (1..=40u64).map(session_key).filter_map(|k| r.ui.laid.get(k).map(|i| (k, i.rect))).filter(|(_, b)| b.bottom() <= vh).max_by_key(|(_, b)| b.y).expect("a row");
        open_at(&mut r, bottom.0, bottom.1.x + 5, bottom.1.y + 5);
        let (m, arrow) = (menu_rect(&r), r.ui.laid.get(menu_key().child_text("arrow")).expect("the arrow").rect);
        assert!(m.bottom() <= bottom.1.y && arrow.bottom() == bottom.1.y, "above the row, the arrow at its bottom: {m:?} {arrow:?} {:?}", bottom.1);
        let viewport = SizePx { w: 1000, h: 800 };
        assert_eq!(pointer(&term_menu((500, 300), None, vec![("Copy", crate::term::MenuAct::Copy, true)]), viewport, 120), None, "no arrow on the terminal's menu");
    }
    /// The row's own drawn fill in the window's tree is its hover colour (it is lit).
    fn fill_of(r: &Rig, key: Key) -> bool {
        fn find(n: &Node, key: Key) -> Option<&Node> { if n.key == key { Some(n) } else { n.children.iter().find_map(|c| find(c, key)) } }
        let root = r.ui.compose(rustam_tree::RectPx { x: 0, y: 0, w: 100, h: 100 });
        find(&root, key).and_then(|n| n.style.fill.as_ref()).is_some_and(|f| Some(f.normal) == f.hover || f.normal == rustam_style::Role::Hover.color())
    }
    /// The terminal's menu stands centred under the click point (the old hub's popover, `terminal.rs:453-454`); the
    /// reader's text menu starts at it (GTK's text view aligns its menu to the start) and turns left at the right edge.
    #[test]
    fn the_terminals_menu_is_centred_under_the_point_and_the_readers_starts_at_it() {
        let viewport = SizePx { w: 1000, h: 800 };
        let mut menu = term_menu((500, 300), None, vec![("Copy", crate::term::MenuAct::Copy, true)]);
        let w = size(&menu, viewport, 120).w;
        assert!(matches!(anchor(&menu, viewport, 120), Anchor::Point(p) if p == Point { x: 500 - w / 2, y: 300 }));
        menu.target = Target::Reader;
        assert!(matches!(anchor(&menu, viewport, 120), Anchor::Point(p) if p == Point { x: 500, y: 300 }));
        menu.anchor = Point { x: 990, y: 300 };
        assert!(matches!(anchor(&menu, viewport, 120), Anchor::Point(p) if p == Point { x: 990 - w, y: 300 }));
        // Opened from a node: centred under it.
        menu.around = Some((Key::from_text("row"), RectPx { x: 100, y: 40, w: 280, h: 40 }));
        assert!(matches!(anchor(&menu, viewport, 120), Anchor::Rect(a) if a == RectPx { x: 240 - w / 2, y: 40, w, h: 40 }));
    }
    #[test]
    fn esc_a_click_outside_and_losing_the_focus_close_the_menu() {
        let mut r = rig("close");
        open_at(&mut r, project_key(0), 100, 100);
        r.ui.event(esc(true), &mut r.cx); r.ui.event(esc(false), &mut r.cx);
        assert!(r.ui.menu.is_none() && r.ui.laid.get(menu_key()).is_none());
        assert!(!r.cx.take_quit(), "Esc closed the menu and did not quit the window");
        open_at(&mut r, project_key(0), 100, 100);
        left_click(&mut r, 900.0, 600.0);
        assert!(r.ui.menu.is_none() && r.ui.laid.get(menu_key()).is_none());
        open_at(&mut r, project_key(0), 100, 100);
        r.ui.event(InputEvent::KeyboardFocus(false), &mut r.cx);
        assert!(r.ui.menu.is_none() && r.ui.laid.get(menu_key()).is_none());
        // Esc with no menu does nothing: the hub closes by Ctrl+Q.
        r.ui.event(esc(true), &mut r.cx);
        assert!(!r.cx.take_quit());
    }
    #[test]
    fn a_second_menu_replaces_the_first_and_a_right_click_outside_opens_the_next() {
        let mut r = rig("second");
        open_at(&mut r, project_key(0), 100, 100);
        open_at(&mut r, session_key(2), 300, 200);
        assert!(matches!(r.ui.menu.as_ref().map(|m| m.target), Some(Target::Session(2))));
        assert_eq!(rows(&r), 8, "only the second menu is in the tree");
        let (x, y) = centre(&r, project_key(0));
        right_click(&mut r, x, y);
        assert!(matches!(r.ui.menu.as_ref().map(|m| m.target), Some(Target::Project(0))) && rows(&r) == 7);
    }
    #[test]
    fn the_menu_goes_with_its_row() {
        let mut r = rig("gone");
        open_at(&mut r, session_key(2), 300, 200);
        let mut next = r.ui.model.clone();
        next.sessions.retain(|s| s.id != 2);
        r.ui.apply_model(next, &mut r.cx);
        assert!(r.ui.menu.is_none() && r.ui.laid.get(menu_key()).is_none());
    }
    #[test]
    fn copy_path_puts_the_folder_on_the_clipboard_and_closes_the_menu() {
        let mut r = rig("copy");
        open_at(&mut r, project_key(0), 100, 100);
        let (x, y) = centre(&r, item_key(2));
        left_click(&mut r, x, y);
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, "/tmp/p".to_string())]);
        assert!(r.ui.menu.is_none() && r.ui.laid.get(menu_key()).is_none());
    }
    #[test]
    fn open_folder_runs_xdg_open_with_the_folder() {
        let mut r = rig("folder");
        open_at(&mut r, project_key(0), 100, 100);
        let (x, y) = centre(&r, item_key(1));
        left_click(&mut r, x, y);
        assert_eq!(*r.spawned.borrow(), vec![("xdg-open".to_string(), vec!["/tmp/p".to_string()])]);
        assert!(r.ui.menu.is_none());
    }
    #[test]
    fn close_of_an_open_session_asks_who_is_alive_like_the_bar_button() {
        let mut r = rig("close-session");
        assert_eq!(r.ui.state.selected_session, None, "the row is not selected: the menu acts on its own row");
        open_at(&mut r, session_key(1), 300, 200);
        assert_eq!(rows(&r), 7);
        let (x, y) = centre(&r, item_key(0));
        left_click(&mut r, x, y);
        assert_eq!(who(&r), 1);
        assert!(r.ui.menu.is_none());
    }
    #[test]
    fn resume_of_a_saved_conversation_starts_a_session_with_its_id() {
        let mut r = rig("resume");
        open_at(&mut r, session_key(2), 300, 200);
        assert_eq!(rows(&r), 8);
        r.ui.run_act(Act::Resume, Target::Session(2), &mut r.cx);
        let started = r.started.borrow();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].resume.as_deref(), Some("conv-2"));
        assert_eq!(started[0].program, vec!["claude".to_string()]);
        assert_eq!(started[0].project_dir, std::path::PathBuf::from("/tmp/p"));
    }
    #[test]
    fn attach_of_a_background_row_starts_claude_attach_with_its_job() {
        let mut r = rig("attach");
        open_at(&mut r, background_key(9), 300, 200);
        assert_eq!(rows(&r), 2);
        let (x, y) = centre(&r, item_key(0));
        left_click(&mut r, x, y);
        let started = r.started.borrow();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].program, vec!["claude".to_string(), "attach".to_string(), "bg-9".to_string()]);
        assert_eq!(started[0].resume, None);
        assert!(started[0].launch_name.starts_with("p-"), "{}", started[0].launch_name);
    }
    #[test]
    fn a_dimmed_item_does_nothing_and_the_menu_stays() {
        let mut r = rig("dimmed");
        open_at(&mut r, project_key(0), 100, 100);
        let before = r.ui.menu.clone();
        let (x, y) = centre(&r, item_key(0));
        left_click(&mut r, x, y);
        assert_eq!(r.ui.menu, before);
        assert!(r.ui.laid.get(menu_key()).is_some());
        assert!(r.started.borrow().is_empty() && r.spawned.borrow().is_empty() && r.cx.take_copies().is_empty());
        // The same through the script.
        r.ui.run_script(ScriptAction::MenuItem(0), &mut r.cx);
        assert!(r.ui.menu.is_some());
    }
    #[test]
    fn keys_do_not_reach_the_terminal_while_a_menu_is_open() {
        let mut r = rig("keys");
        r.ui.give_keys(crate::ui::Holder::Terminal);
        open_at(&mut r, project_key(0), 100, 100);
        r.ui.event(letter(true), &mut r.cx); r.ui.event(letter(false), &mut r.cx);
        assert!(r.ui.menu.is_some() && r.ui.swallowed.is_empty(), "a key that is not the window's is taken by the menu");
        // A window combination goes through the menu and closes it (the old hub's accelerators went through its popovers).
        let f9 = |pressed| InputEvent::Key { raw: 3, keysym: 0xffc6, unshifted: 0xffc6, base: 0xffc6, keypad: false, text: None, mods: Modifiers::default(), pressed, repeat: false };
        r.ui.event(f9(true), &mut r.cx); r.ui.event(f9(false), &mut r.cx);
        assert!(r.ui.menu.is_none() && r.ui.state.projects_hidden && r.ui.swallowed.is_empty(), "F9 folds the panel and closes the menu");
        r.ui.event(f9(true), &mut r.cx); r.ui.event(f9(false), &mut r.cx);
        open_at(&mut r, project_key(0), 100, 100);
        r.ui.event(InputEvent::Pasted { board: Board::Clipboard, content: crate::app::Pasted::Text("x".into()) }, &mut r.cx);
        assert!(r.ui.menu.is_some());
    }
    #[test]
    fn the_script_opens_chooses_and_closes() {
        let list = parse_script("menu project 0;menu-item 2;menu session 1;menu-close;menu background 0").unwrap();
        assert!(matches!(list[0], ScriptAction::Menu(RowKind::Project, 0)) && matches!(list[1], ScriptAction::MenuItem(2)) && matches!(list[3], ScriptAction::MenuClose));
        assert!(parse_script("menu table 1").is_err() && parse_script("menu-item x").is_err());
        let mut r = rig("script");
        r.ui.run_script(ScriptAction::Menu(RowKind::Project, 0), &mut r.cx);
        assert!(r.ui.menu.is_some() && rows(&r) == 7);
        r.ui.run_script(ScriptAction::MenuItem(2), &mut r.cx);
        assert!(r.ui.menu.is_none());
        assert_eq!(r.cx.take_copies().len(), 1);
        r.ui.run_script(ScriptAction::Menu(RowKind::Session, 0), &mut r.cx);
        assert!(matches!(r.ui.menu.as_ref().map(|m| m.target), Some(Target::Session(_))));
        r.ui.run_script(ScriptAction::MenuClose, &mut r.cx);
        assert!(r.ui.menu.is_none());
    }

    // ---- the items of step 6: references, fork, location, name, deletion ----
    use crate::ui::conversation::Subject;
    use crate::ui::registry::{Gate, Sink};

    type Calls = Rc<RefCell<Vec<String>>>;
    /// The registry as a record of the calls made to it.
    struct Rec(Calls);
    impl Sink for Rec {
        fn set_pinned(&mut self, p: &std::path::Path, v: bool) -> std::io::Result<()> { self.0.borrow_mut().push(format!("pin {} {v}", p.display())); Ok(()) }
        fn set_archived(&mut self, p: &std::path::Path, v: bool) -> std::io::Result<()> { self.0.borrow_mut().push(format!("archive {} {v}", p.display())); Ok(()) }
        fn set_title(&mut self, p: &std::path::Path, v: Option<String>) -> std::io::Result<()> { self.0.borrow_mut().push(format!("title {} {v:?}", p.display())); Ok(()) }
        fn set_summary(&mut self, p: &std::path::Path, v: String) -> std::io::Result<()> { self.0.borrow_mut().push(format!("summary {} {v:?}", p.display())); Ok(()) }
        fn move_pinned(&mut self, p: &std::path::Path, to: usize) -> std::io::Result<()> { self.0.borrow_mut().push(format!("move {} {to}", p.display())); Ok(()) }
        fn set_session_name(&mut self, id: &str, n: String) -> std::io::Result<()> { self.0.borrow_mut().push(format!("name {id} {n:?}")); Ok(()) }
        fn delete_session(&mut self, id: &str, closed: bool, bg: &[rustam_data::store::BgSession]) -> std::io::Result<std::path::PathBuf> { self.0.borrow_mut().push(format!("delete {id} {closed}{}", bg.iter().map(|b| format!(" bg:{}", b.id)).collect::<String>())); Ok("/trash".into()) }
        fn project_delete_blocker(&mut self, p: &std::path::Path, _: &[rustam_data::store::BgSession]) -> Option<String> { (p == std::path::Path::new("/tmp/blocked")).then(|| "Temporary folders are not deleted as projects".to_owned()) }
        fn delete_project(&mut self, p: &std::path::Path, _: &[rustam_data::store::BgSession]) -> std::io::Result<usize> { self.0.borrow_mut().push(format!("delete-project {}", p.display())); Ok(1) }
        fn move_session(&mut self, id: &str, p: &std::path::Path, bg: &[String]) -> std::io::Result<std::path::PathBuf> { self.0.borrow_mut().push(format!("move-to {id} {} {bg:?}", p.display())); Ok(p.join(format!("{id}.jsonl"))) }
        fn apply_generated_summary(&mut self, p: &std::path::Path, _: &str, generated: &str) -> std::io::Result<bool> { self.0.borrow_mut().push(format!("generated {} {generated:?}", p.display())); Ok(false) }
        fn set_claude_summary(&mut self, p: &std::path::Path, v: String) -> std::io::Result<()> { self.0.borrow_mut().push(format!("claude-summary {} {v:?}", p.display())); Ok(()) }
        fn missing_summaries(&mut self) -> std::io::Result<Vec<std::path::PathBuf>> { Ok(Vec::new()) }
        fn registration_blocker(&mut self, _: &std::path::Path) -> Option<String> { None }
        fn register_project(&mut self, p: &std::path::Path) -> std::io::Result<()> { self.0.borrow_mut().push(format!("register {}", p.display())); Ok(()) }
        fn set_icon(&mut self, p: &std::path::Path, icon: Option<String>) -> std::io::Result<()> { self.0.borrow_mut().push(format!("icon {} {icon:?}", p.display())); Ok(()) }
        fn touch_opened(&mut self, p: &std::path::Path) -> std::io::Result<()> { self.0.borrow_mut().push(format!("touch {}", p.display())); Ok(()) }
    }
    /// A window whose open session 1 and saved conversation 2 know their conversations, with the registry recorded.
    /// `write` / `delete`: what the gate lets through.
    fn conversations(name: &str, write: bool, delete: bool) -> (Rig, Calls) {
        let mut r = rig(name);
        r.ui.model.sessions[0].claude = Some("conv-1".into());
        r.ui.model.sessions[1].transcript = Some("/tmp/c/dir/conv-2.jsonl".into());
        let calls: Calls = Rc::default();
        let log = calls.clone();
        r.ui.registry = if write {
            let gate = Gate::granted(Box::new(move || Ok(Box::new(Rec(log.clone())))));
            if delete { gate.with_delete() } else { gate }
        } else { Gate::off("old hub") };
        r.ui.link.hooks.reference = Box::new(|subject| Ok(match subject { Subject::Project(dir) => format!("project {}", dir.display()), Subject::Session(id) => format!("session {id}") }));
        (r, calls)
    }
    fn choose(r: &mut Rig, row: Key, item: usize) {
        open_at(r, row, 300, 200);
        let (x, y) = centre(r, item_key(item));
        left_click(r, x, y);
    }
    fn toast_of(r: &Rig) -> Option<(String, bool)> { r.ui.toasts.current().map(|(t, e)| (t.to_owned(), e)) }

    #[test]
    fn copy_reference_puts_the_text_of_each_kind_of_row_on_the_clipboard() {
        let (mut r, _) = conversations("ref", false, false);
        choose(&mut r, session_key(1), 1);
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, "session conv-1".to_string())]);
        assert_eq!(toast_of(&r), Some(("Reference copied".to_string(), false)));
        choose(&mut r, session_key(2), 0);
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, "session conv-2".to_string())]);
        assert!(r.ui.menu.is_none());
    }
    #[test]
    fn a_reference_that_cannot_be_made_is_a_message_and_not_a_copy() {
        let (mut r, _) = conversations("ref-err", false, false);
        r.ui.link.hooks.reference = Box::new(|_| Err("not in the list".into()));
        choose(&mut r, session_key(2), 0);
        assert!(r.cx.take_copies().is_empty());
        assert_eq!(toast_of(&r), Some(("No reference: not in the list".to_string(), true)));
    }
    #[test]
    fn send_reference_goes_to_the_selected_or_last_live_session_even_from_the_reader() {
        let (mut r, _) = conversations("send", false, false);
        let ask = |id: u64| Message::Paste(rustam_proto::Paste { id, text: "session conv-2".into(), wait: false, terminal: false });
        let dismiss = |r: &mut Rig| r.ui.toasts.dismiss(std::time::Instant::now());
        // The project page is shown: there is no current session (the original's `overview_active`).
        choose(&mut r, session_key(2), 1);
        assert_eq!(toast_of(&r), Some((crate::ui::conversation::NO_SESSION.to_string(), true)));
        assert!(r.sent.borrow().is_empty() && r.cx.take_copies().is_empty());
        dismiss(&mut r);
        // The reader of the saved conversation, no live session selected before: none either.
        r.ui.state.selected_session = Some(2);
        r.ui.sync_pane(false);
        choose(&mut r, session_key(2), 1);
        assert_eq!(toast_of(&r), Some((crate::ui::conversation::NO_SESSION.to_string(), true)));
        dismiss(&mut r);
        // The live session is selected (its terminal opens), then the reader again: the reference goes to the
        // session selected last, whose terminal is not on screen.
        r.ui.state.selected_session = Some(1);
        r.ui.sync_pane(false);
        r.ui.state.selected_session = Some(2);
        r.ui.sync_pane(false);
        assert!(r.ui.pane.is_none());
        r.sent.borrow_mut().clear();
        choose(&mut r, session_key(2), 1);
        assert_eq!(*r.sent.borrow(), [ask(1)]);
        assert!(r.cx.take_copies().is_empty(), "it goes to the session, not to the clipboard");
        // the session took it: like the original, nothing is said; a refusal is said with the session's reason
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: 1, refused: None }), &mut r.cx);
        assert!(!r.ui.toasts.is_shown());
        choose(&mut r, session_key(2), 1);
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: 2, refused: Some("the program has exited".into()) }), &mut r.cx);
        assert_eq!(toast_of(&r), Some(("the program has exited".to_string(), true)));
        dismiss(&mut r);
        // The session ended: it is no longer the current one.
        r.ui.model.sessions[0].live = false;
        r.sent.borrow_mut().clear();
        choose(&mut r, session_key(2), 1);
        assert!(r.sent.borrow().is_empty());
        assert_eq!(toast_of(&r), Some((crate::ui::conversation::NO_SESSION.to_string(), true)));
    }
    #[test]
    fn fork_starts_resume_with_fork_and_a_new_name() {
        let (mut r, _) = conversations("fork", false, false);
        r.ui.run_act(Act::Fork, Target::Session(2), &mut r.cx);
        let started = r.started.borrow();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].resume.as_deref(), Some("conv-2"));
        assert!(started[0].fork);
        assert_eq!(started[0].program, vec!["claude".to_string()]);
        assert!(started[0].launch_name.starts_with("p-"), "{}", started[0].launch_name);
        assert_eq!(started[0].project_dir, std::path::PathBuf::from("/tmp/p"));
    }
    #[test]
    fn resume_is_not_a_fork() {
        let (mut r, _) = conversations("no-fork", false, false);
        r.ui.run_act(Act::Resume, Target::Session(2), &mut r.cx);
        assert!(!r.started.borrow()[0].fork);
    }
    #[test]
    fn show_location_opens_the_folder_of_the_transcript() {
        let file = TestDir::new("k3", "location").file("conv-2.jsonl");
        std::fs::write(&*file, "{}\n").unwrap();
        let (mut r, _) = conversations("location", false, false);
        r.ui.model.sessions[1].transcript = Some(file.to_path_buf());
        choose(&mut r, session_key(2), 4);
        assert_eq!(*r.spawned.borrow(), vec![("xdg-open".to_string(), vec![file.parent().unwrap().display().to_string()])]);
    }
    #[test]
    fn missing_transcript_keeps_the_selection_and_reports_read_and_location() {
        let file = TestDir::new("k3", "missing-transcript").file("conv-2.jsonl");
        let (mut r, _) = conversations("missing-transcript", false, false);
        r.ui.model.sessions[1].transcript = Some(file.to_path_buf());
        r.ui.state.selected_session = Some(1);
        r.ui.run_act(Act::Read, Target::Session(2), &mut r.cx);
        assert_eq!(toast_of(&r), Some(("Transcript is not available yet".into(), true)));
        assert_eq!(r.ui.state.selected_session, Some(1), "Read did not select the absent transcript");
        assert_eq!(r.ui.state.reading, None, "the reader did not open");
        r.ui.run_act(Act::ShowLocation, Target::Session(2), &mut r.cx);
        assert_eq!(toast_of(&r), Some(("Transcript is not available yet".into(), true)));
        assert_eq!(r.ui.state.selected_session, Some(1));
        assert!(r.spawned.borrow().is_empty(), "the file manager was not opened");
    }
    #[test]
    fn read_of_an_existing_transcript_selects_its_conversation() {
        let file = TestDir::new("k3", "read-transcript").file("conv-2.jsonl");
        std::fs::write(&*file, "{}\n").unwrap();
        let (mut r, _) = conversations("read-transcript", false, false);
        r.ui.model.sessions[1].transcript = Some(file.to_path_buf());
        r.ui.run_act(Act::Read, Target::Session(2), &mut r.cx);
        assert_eq!(r.ui.state.selected_session, Some(2));
        assert!(!r.ui.toasts.is_shown());
    }
    #[test]
    fn rename_goes_to_the_registry_only_with_the_right() {
        let (mut r, calls) = conversations("rename", true, false);
        choose(&mut r, session_key(1), 3);
        assert!(r.ui.dialog.as_ref().is_some_and(|d| d.has_field()));
        r.ui.run_script(ScriptAction::DialogType("new name\n".into()), &mut r.cx);
        assert!(r.ui.dialog.is_none());
        assert_eq!(*calls.borrow(), vec!["name conv-1 \"new name\"".to_string()]);
        // A saved conversation too.
        choose(&mut r, session_key(2), 3);
        r.ui.run_script(ScriptAction::DialogType("again\n".into()), &mut r.cx);
        assert_eq!(calls.borrow().last().map(String::as_str), Some("name conv-2 \"again\""));
        // Without the right: a message and no call.
        let (mut r, calls) = conversations("rename-off", false, false);
        choose(&mut r, session_key(2), 3);
        r.ui.run_script(ScriptAction::DialogType("x\n".into()), &mut r.cx);
        assert!(calls.borrow().is_empty());
        assert_eq!(toast_of(&r).map(|t| t.1), Some(true));
    }
    #[test]
    fn delete_with_the_right_asks_first_and_enter_is_cancel() {
        let (mut r, calls) = conversations("delete", true, true);
        choose(&mut r, session_key(2), 6);
        let Some(Dialog::Alert { buttons, focus, .. }) = r.ui.dialog.clone() else { panic!("the question is a dialog") };
        assert_eq!(buttons.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(), ["Cancel", "Delete"]);
        assert!(buttons[1].danger && focus == 0, "Cancel is the default");
        r.ui.run_script(ScriptAction::DialogKey(0xff0d), &mut r.cx);
        assert!(r.ui.dialog.is_none() && calls.borrow().is_empty(), "Enter cancels");
        choose(&mut r, session_key(2), 6);
        r.ui.run_script(ScriptAction::DialogKey(0xff1b), &mut r.cx);
        assert!(r.ui.dialog.is_none() && calls.borrow().is_empty(), "Esc cancels");
        choose(&mut r, session_key(2), 6);
        let (x, y) = centre(&r, crate::ui::dialog::button_key(1));
        left_click(&mut r, x, y);
        assert!(r.ui.dialog.is_none());
        assert_eq!(*calls.borrow(), vec!["delete conv-2 false".to_string()]);
        assert_eq!(toast_of(&r), Some(("Moved to /trash".to_string(), false)));
    }
    #[test]
    fn delete_without_the_right_is_dimmed_says_why_and_calls_nothing() {
        for (name, write) in [("delete-write", true), ("delete-off", false)] {
            let (mut r, calls) = conversations(name, write, false);
            open_at(&mut r, session_key(2), 300, 200);
            let item = r.ui.menu.as_ref().unwrap().items[6].clone();
            assert!(item.act.is_none() && item.danger && item.why.is_some());
            let (x, y) = centre(&r, item_key(6));
            left_click(&mut r, x, y);
            assert!(r.ui.dialog.is_none() && calls.borrow().is_empty());
            assert_eq!(toast_of(&r), Some(("Deleting is off: this window may not change the project list".to_string(), false)));
            assert!(r.ui.menu.is_some(), "the menu stays, as for any dimmed item");
        }
    }
    /// An item that is off reads as off: its label is the text at half opacity over the menu (the old hub's insensitive
    /// button), far from an item that works, and a red Delete that is off is grey like the rest.
    #[test]
    fn an_item_that_is_off_is_drawn_at_half_the_text_colour() {
        let (mut r, _) = conversations("off-colour", false, false);
        open_at(&mut r, session_key(2), 300, 200);
        let items = r.ui.menu.as_ref().unwrap().items.clone();
        let colour = |k: usize| match &item_node(k, &items[k], (300.0, ROW), List::Menu { lit: false }).children[0].kind { Kind::Leaf(Leaf::Text(t)) => t.spans[0].color, _ => unreachable!() };
        let on = items.iter().position(|i| i.act.is_some()).expect("an item that works");
        let off = items.iter().position(|i| i.act.is_none() && !i.danger).expect("an item that is off");
        assert_eq!(colour(on), rustam_style::Role::Text.color());
        assert_eq!(colour(off), Color { r: 120, g: 122, b: 124, a: 255 });
        assert!(items[6].danger && items[6].act.is_none());
        assert_eq!(colour(6), colour(off), "a Delete that is off is not red");
    }
    #[test]
    fn the_other_deletes_work_with_the_right_and_say_why_without_it() {
        let (mut r, calls) = conversations("delete-others", true, true);
        open_at(&mut r, project_key(0), 100, 100);
        assert_eq!(r.ui.menu.as_ref().unwrap().items[6].act, Some(Act::Delete), "a project");
        open_at(&mut r, session_key(1), 300, 200);
        assert_eq!(r.ui.menu.as_ref().unwrap().items[5].act, Some(Act::Delete), "an open session");
        r.ui.run_script(ScriptAction::MenuItem(5), &mut r.cx);
        assert!(r.ui.dialog.is_some() && calls.borrow().is_empty(), "the question first");
        let (mut r, _) = conversations("delete-others-off", true, false);
        for (row, k) in [(project_key(0), 6), (session_key(1), 5)] {
            open_at(&mut r, row, 100, 100);
            let item = r.ui.menu.as_ref().unwrap().items[k].clone();
            assert!(item.act.is_none() && item.why == Some(NO_DELETE));
        }
    }

    // ---- "Continue in new session…" ----
    /// "Continue in new session…" from the menu of the open session, of the saved conversation and from the reader's
    /// "Actions": the same dialog on the conversation's folder, the same start there, and once the session is up the
    /// same text for its input box, asked to wait for it.
    #[test]
    fn continue_from_each_place_opens_the_dialog_on_the_folder_and_pastes_the_text_when_the_session_is_up() {
        use rustam_proto::{Agents, Welcome};
        let welcome = || Welcome { proto: 1, id: None, program_pid: Some(7), program_name: Some("claude".into()), cwd: None, title: None, state: None, claude_session_id: None, agents: Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: None, claude: None };
        for (name, place) in [("cont-open", 0), ("cont-saved", 1), ("cont-reader", 2)] {
            let (mut r, _) = conversations(name, false, false);
            let folder = TestDir::new("m4", name);
            r.ui.model.projects[0].dir = folder.to_path_buf();
            let asked: Rc<RefCell<Vec<String>>> = Rc::default();
            let (log, at) = (asked.clone(), folder.clone());
            // The text says how many times it was asked for: the one pasted must be the one made at Start.
            r.ui.link.hooks.continued = Box::new(move |id| { log.borrow_mut().push(id.to_owned()); Ok((at.clone(), format!("Continue from {id} #{}. Task: ", log.borrow().len()))) });
            let conversation = match place {
                0 => { choose(&mut r, session_key(1), 2); "conv-1" }
                1 => { choose(&mut r, session_key(2), 2); "conv-2" }
                _ => {
                    assert!(r.ui.open_actions(2, Point { x: 300, y: 200 }));
                    assert_eq!(r.ui.menu.as_ref().unwrap().items[3].label, "Continue in new session…");
                    r.ui.run_script(ScriptAction::MenuItem(3), &mut r.cx);
                    "conv-2"
                }
            };
            assert_eq!(*asked.borrow(), [conversation], "{name}");
            let Some(Dialog::Form(form)) = r.ui.dialog.as_ref() else { panic!("{name}: the new-session dialog opens") };
            assert_eq!(form.text(0), folder.display().to_string(), "{name}: on the conversation's folder");
            assert_eq!(form.text(1), format!("{}-1", folder.file_name().unwrap().to_string_lossy()), "{name}: with the folder's next name");
            r.ui.run_script(ScriptAction::DialogKey(0xff0d), &mut r.cx);
            assert!(r.ui.dialog.is_none(), "{name}: Start");
            assert_eq!(*asked.borrow(), [conversation, conversation], "{name}: the text is made again at Start");
            assert_eq!(r.started.borrow().len(), 1);
            assert_eq!((r.started.borrow()[0].project_dir.clone(), r.started.borrow()[0].resume.clone()), (folder.clone(), None), "{name}: a new conversation there");
            r.sent.borrow_mut().clear();
            r.ui.session_event(rustam_client::sessions::SessionEvent::Added("n1".into(), welcome()), &mut r.cx);
            let pasted: Vec<_> = r.sent.borrow().iter().filter_map(|m| match m { Message::Paste(p) => Some((p.text.clone(), p.wait)), _ => None }).collect();
            assert_eq!(pasted, [(format!("Continue from {conversation} #2. Task: "), true)], "{name}: the text of Start waits for the input box");
        }
    }
    #[test]
    fn continue_needs_a_known_conversation_and_its_text_is_the_originals() {
        let (r, _) = conversations("cont-rule", false, false);
        let mut r = r;
        r.ui.model.sessions[0].claude = None;
        open_at(&mut r, session_key(1), 300, 200);
        assert!(r.ui.menu.as_ref().unwrap().items[2].act.is_none(), "an open session with no conversation yet");
        open_at(&mut r, session_key(2), 300, 200);
        assert_eq!(r.ui.menu.as_ref().unwrap().items[2].act, Some(Act::ContinueNew));
        assert_eq!(crate::ui::settings::Prompts::default().continue_text("Mine", "abc-1", std::path::Path::new("/c/p/abc-1.jsonl")),
            "Continue from session \"Mine\" (id abc-1, transcript /c/p/abc-1.jsonl). Read its last messages before acting. Task: ");
        // The lookup failed (the conversation is not in the store's list): a message, no dialog.
        r.ui.link.hooks.continued = Box::new(|_| Err("the conversation is not in the list".into()));
        choose(&mut r, session_key(2), 2);
        assert!(r.ui.dialog.is_none());
        assert_eq!(toast_of(&r), Some(("Could not continue: the conversation is not in the list".to_string(), true)));
    }

    // ---- the terminal's menu (right button, long touch) and its message ----
    /// A session chosen below the edge of its list (`select-session`, as Ctrl+Tab) comes into view: the list scrolls
    /// to show the whole row; a row already in view moves nothing.
    #[test]
    fn a_session_chosen_below_the_edge_comes_into_view() {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 600 }, 120, &mut cx);
        let list = ui.laid.get(crate::ui::view::SESSION_SCROLL).unwrap().rect;
        let last = ui.model.sessions.iter().filter(|s| s.project_id == ui.state.selected_project && s.live).count() - 1;
        let id = ui.model.sessions.iter().filter(|s| s.project_id == ui.state.selected_project).nth(last).unwrap().id;
        let key = crate::ui::view::session_key(id);
        let row = ui.laid.get(key).unwrap().rect;
        assert!(row.y + row.h > list.y + list.h, "the row starts below the edge");
        ui.run_script(ScriptAction::SelectSession(last as u64), &mut cx);
        let row = ui.laid.get(key).unwrap().rect;
        assert!(row.y >= list.y && row.y + row.h <= list.y + list.h, "the whole row is shown: {row:?} in {list:?}");
        let offset = ui.state.tree.scroll.get(&crate::ui::view::SESSION_SCROLL).copied().unwrap_or_default().y;
        ui.run_script(ScriptAction::SelectSession(last as u64 - 1), &mut cx);
        assert_eq!(ui.state.tree.scroll.get(&crate::ui::view::SESSION_SCROLL).copied().unwrap_or_default().y, offset, "a row in view moves nothing");
    }
    /// The sample's tab with a terminal node (`select-session 13`), and the node's rectangle.
    fn with_term() -> (Ui, Cx, rustam_tree::RectPx) {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.run_script(ScriptAction::SelectSession(13), &mut cx);
        assert!(ui.pane.is_some(), "the sample's session 13 has a terminal");
        let rect = ui.laid.get(crate::ui::view::TERM_VIEW).expect("the terminal is laid out").rect;
        (ui, cx, rect)
    }
    fn press(ui: &mut Ui, cx: &mut Cx, (x, y): (f64, f64), button: u32, pressed: bool) {
        ui.event(InputEvent::PointerMove { x, y }, cx);
        ui.event(InputEvent::PointerButton { x, y, button, pressed }, cx);
    }
    fn term_labels(ui: &Ui) -> Vec<(&'static str, bool)> { ui.menu.as_ref().map(|m| m.items.iter().map(|i| (i.label, i.act.is_some())).collect()).unwrap_or_default() }

    #[test]
    fn the_right_button_in_the_terminal_opens_its_menu_at_the_point_and_the_release_runs_nothing() {
        let (mut ui, mut cx, t) = with_term();
        let at = (f64::from(t.x + 40), f64::from(t.y + 40));
        press(&mut ui, &mut cx, at, 0x111, true);
        assert!(matches!(ui.menu.as_ref().map(|m| m.target), Some(Target::Terminal)));
        assert_eq!(term_labels(&ui), [("Copy", false), ("Paste", true), ("Select all", true)]);
        let m = ui.laid.get(menu_key()).expect("a branch of the tree").rect;
        assert_eq!((m.x, m.y), ((t.x + 40 - m.w / 2).max(0), t.y + 40), "centred under the point");
        // the release lands on the menu's top edge, above its first item: it is no click on it
        press(&mut ui, &mut cx, at, 0x111, false);
        assert!(ui.menu.is_some() && cx.take_picture_pastes().is_empty() && cx.take_copies().is_empty());
        // the pointer moves over the terminal under the open menu: it does not reach the node (no held button)
        ui.event(InputEvent::PointerMove { x: at.0 + 300.0, y: at.1 + 300.0 }, &mut cx);
        assert!(!ui.route.grab);
        // "Paste": the same as Ctrl+Shift+V
        let (x, y) = { let b = ui.laid.get(item_key(1)).unwrap().rect; (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2)) };
        press(&mut ui, &mut cx, (x, y), 0x110, true);
        press(&mut ui, &mut cx, (x, y), 0x110, false);
        assert_eq!(cx.take_picture_pastes(), [Board::Clipboard]);
        assert!(ui.menu.is_none());
    }
    #[test]
    fn the_terminals_menu_turns_at_the_edges_and_goes_with_its_node() {
        let (mut ui, mut cx, t) = with_term();
        // the script's right button, near the bottom right corner of the terminal (points from its top left)
        let (x, y) = (f64::from(t.w - 20), f64::from(t.h - 10));
        ui.run_script(ScriptAction::TermMenu(x, y), &mut cx);
        let m = ui.laid.get(menu_key()).expect("open").rect;
        let (cx_, cy) = (t.x + t.w - 20, t.y + t.h - 10);
        // Above the point at the bottom edge; at the right edge pushed in (GTK's popover slides), so it ends at the window's.
        let right = ui.state.viewport.w;
        assert!(m.right() <= right && m.bottom() <= cy && m.x >= 0 && m.y >= 0, "{m:?} at {cx_},{cy}");
        ui.run_script(ScriptAction::MenuItem(2), &mut cx);
        assert!(ui.menu.is_none(), "Select all ran and the menu closed");
        ui.run_script(ScriptAction::TermMenu(x, y), &mut cx);
        assert!(ui.menu.is_some());
        ui.state.selected_session = None;
        ui.sync_pane(false);
        ui.rebuild(&mut cx);
        assert!(ui.menu.is_none() && ui.laid.get(menu_key()).is_none(), "no node, no menu");
        assert!(parse_script("term-menu 10 20").is_ok_and(|s| matches!(s[0], ScriptAction::TermMenu(x, y) if x == 10.0 && y == 20.0)));
        assert!(parse_script("term-menu 10").is_err() && parse_script("term-menu a 2").is_err());
        assert!(parse_script("term-text a /b\\nc").is_ok_and(|s| matches!(&s[0], ScriptAction::TermText(t) if t == "a /b\r\nc")));
    }
    #[test]
    fn a_long_touch_in_the_terminal_opens_the_same_menu_by_the_windows_timer() {
        let (mut ui, mut cx, t) = with_term();
        let at = (f64::from(t.x + 60), f64::from(t.y + 60));
        ui.event(InputEvent::Touch { id: 3, phase: crate::wl::input::TouchPhase::Down, x: at.0, y: at.1, time_ms: 100 }, &mut cx);
        let due = ui.pane_due.expect("the node's one-shot time");
        ui.timer(due - std::time::Duration::from_millis(1), &mut cx);
        assert!(ui.menu.is_none());
        ui.timer(due, &mut cx);
        assert!(matches!(ui.menu.as_ref().map(|m| m.target), Some(Target::Terminal)));
        assert_eq!(term_labels(&ui).len(), 3);
        ui.event(InputEvent::Touch { id: 3, phase: crate::wl::input::TouchPhase::Up, x: at.0, y: at.1, time_ms: 900 }, &mut cx);
        assert!(ui.menu.is_some() && ui.route.touch_term.is_empty());
    }
    /// A finger in the terminal takes the keyboard only by a tap: its touch-down and a scroll leave it in the draft's
    /// editor (dictation and typing there go on), a tap gives it to the terminal as a press inside it does.
    #[test]
    fn only_a_tap_in_the_terminal_takes_the_keyboard_a_scroll_leaves_it_in_the_draft() {
        use crate::ui::Holder;
        use crate::wl::input::TouchPhase;
        let (mut ui, mut cx, _) = with_term();
        let lines: String = (0..200).map(|i| format!("line{i}\r\n")).collect();
        ui.run_script(ScriptAction::TermText(lines), &mut cx);
        for step in parse_script("draft-toggle").unwrap() { ui.run_script(step, &mut cx); }
        assert_eq!(ui.keys, Holder::Draft, "the draft's editor has the keyboard");
        let t = ui.laid.get(crate::ui::view::TERM_VIEW).expect("the terminal beside the draft").rect;
        let touch = |ui: &mut Ui, cx: &mut Cx, phase, y: f64, time_ms| ui.event(InputEvent::Touch { id: 4, phase, x: f64::from(t.x + 80), y, time_ms }, cx);
        let y = f64::from(t.y + 40);
        touch(&mut ui, &mut cx, TouchPhase::Down, y, 100);
        assert_eq!(ui.keys, Holder::Draft, "the touch-down takes nothing");
        touch(&mut ui, &mut cx, TouchPhase::Move, y + 60.0, 116);
        touch(&mut ui, &mut cx, TouchPhase::Move, y + 120.0, 132);
        touch(&mut ui, &mut cx, TouchPhase::Up, y + 120.0, 300);
        assert!(ui.pane.as_ref().is_some_and(|open| open.pane.view_offset() > 0), "it scrolled");
        assert_eq!(ui.keys, Holder::Draft, "a scroll leaves the keyboard in the draft");
        ui.event(InputEvent::Touch { id: 5, phase: TouchPhase::Down, x: f64::from(t.x + 80), y, time_ms: 2000 }, &mut cx);
        ui.event(InputEvent::Touch { id: 5, phase: TouchPhase::Up, x: f64::from(t.x + 80), y, time_ms: 2080 }, &mut cx);
        assert_eq!(ui.keys, Holder::Terminal, "a tap gives it to the terminal");
    }
    #[test]
    /// A term the node drops (here a finger lifted before its long touch; a held trough let go is the same path,
    /// `term::tests_bar`) leaves the window's slot with it: no wake-up of the node at the dropped time.
    fn a_term_the_node_drops_leaves_the_windows_slot() {
        let (mut ui, mut cx, t) = with_term();
        let at = (f64::from(t.x + 60), f64::from(t.y + 60));
        ui.event(InputEvent::Touch { id: 3, phase: crate::wl::input::TouchPhase::Down, x: at.0, y: at.1, time_ms: 100 }, &mut cx);
        let due = ui.pane_due.expect("the node's long touch");
        ui.event(InputEvent::Touch { id: 3, phase: crate::wl::input::TouchPhase::Up, x: at.0, y: at.1, time_ms: 700 }, &mut cx);
        assert_eq!(ui.pane_due, None, "the node waits for nothing after the lift");
        assert_ne!(ui.due(), Some(due), "its dropped term is not asked for again");
        ui.timer(due, &mut cx);
        assert!(ui.menu.is_none());
    }
    #[test]
    fn ctrl_shift_a_on_an_empty_input_box_is_a_toast() {
        let (mut ui, mut cx, _) = with_term();
        // The box's keys are a Claude Code tab's only (RU-130(1)): this tab runs it.
        ui.with_pane(&mut cx, |pane, _| pane.set_claude(true));
        let border = "─".repeat(40);
        let screen = format!("\x1b[2J\x1b[Houtput\r\n{border}\r\n\u{276F} \r\n{border}\r\n");
        ui.run_script(ScriptAction::TermText(screen), &mut cx);
        ui.give_keys(crate::ui::Holder::Terminal);
        let mods = Modifiers { ctrl: true, shift: true, ..Modifiers::default() };
        ui.event(InputEvent::Key { raw: 30, keysym: 0x41, unshifted: 0x61, base: 0x61, keypad: false, text: None, mods, pressed: true, repeat: false }, &mut cx);
        assert_eq!(toast_of_ui(&ui), Some(("The input box is empty".to_string(), false)));
    }
    fn toast_of_ui(ui: &Ui) -> Option<(String, bool)> { ui.toasts.current().map(|(t, e)| (t.to_owned(), e)) }
}
