//! The owner's folders of projects, as the folders of chats in a messenger: a strip of tabs under the head of the project
//! column ("All" first, then the folders in the owner's order), the project list of the chosen tab, the sessions of a
//! tab's projects now (per status its dot and how many), the menus that put a project into a folder and manage a tab, the
//! sideways swipe over the project list that steps to the next tab (two fingers on a touchpad, a tilted wheel, one finger
//! on the screen: `Swipe`, `touch.rs`), and the steps of `--script` for each of them.
//!
//! Who owns what: the folders and their projects are the registry's (`projects.json`, `Registry::folders`); the window
//! writes them only through the registry gate (`registry_write`) and shows what the model says after the watch brought
//! the file. The chosen tab is the window's own (`ViewState::folder`) and is kept in the state file
//! (`WindowState::selected_folder`); a folder the model does not have shows as "All" and is let go
//! (`Ui::folder_follows_model`). The sections of the list are the same with a folder chosen, of its projects only
//! (`shown_sections`); the search looks through all projects, as it did.
use rustam_data::store::{Folder, tab_order};
use rustam_tree::{Align, Behave, Color, Cursor, Edges, Fills, Flex, Key, Kind, Node, Offset, Point, ScrollAxis, ScrollSpec, Stroke};
use super::Ui;
use super::dialog::{Dialog, DialogAct};
use super::menu::{Act, Item, Target};
use super::model::{Model, Status, split_sections, split_sections_in};
use super::touch::SWIPE;
use super::view::{PROJECT_SCROLL, ViewState, in_view};
use super::widgets::{fill, fixed, text};
use crate::app::Cx;
use crate::i18n::{tr, tr_key};

/// The height of the strip of tabs.
pub const STRIP_H: f32 = 36.0;
/// The most letters of a folder's name a tab shows (the whole name is its tooltip when it is cut).
const NAME_SHOWN: usize = 20;
const CLEAR: Color = Color { r: 0, g: 0, b: 0, a: 0 };

/// A touchpad's scroll that went this far (points) has decided its way, once per touch: sideways or up and down.
const SWIPE_SLOP: f64 = 8.0;

/// The way a touchpad's scroll over the project list went, decided once per touch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Way {
    #[default]
    Undecided,
    /// Sideways and not yet as far as a step.
    Sideways,
    /// Up and down: it scrolls the list and steps nothing, whatever it does after.
    UpDown,
    /// It stepped the tab: one step a touch, until the fingers lift.
    Stepped,
}
/// The sideways swipe over the project list, the window's own (`Ui::folder_swipe`): two fingers on a touchpad step the
/// tab once per touch, from their first move to their lift (`InputEvent::WheelStop`, `wl_pointer.axis_stop`); the
/// detents of a tilted wheel, which has no lift, step it one by one. The list's up and down go on as the wheel's.
#[derive(Debug, Default)]
pub(super) struct Swipe {
    /// The touch's path so far (points), sideways and up and down.
    moved: (f64, f64),
    way: Way,
    /// The part of a wheel's detents that has not made a whole one (a high-resolution wheel gives parts of one).
    detents: f64,
}
impl Swipe {
    /// The tabs a wheel's event steps (to the right when positive, the way the strip scrolls for it): the event's sideways
    /// steps and pixels, and its up and down pixels (they decide a touchpad's way).
    fn step(&mut self, (steps, pixels): (f64, f64), updown_pixels: f64) -> isize {
        if pixels == 0.0 && updown_pixels == 0.0 {
            // a wheel's detents: every whole one is a step
            self.detents += steps;
            let whole = self.detents.trunc();
            self.detents -= whole;
            return whole as isize;
        }
        self.moved.0 += pixels;
        self.moved.1 += updown_pixels;
        if self.way == Way::Undecided && self.moved.0.hypot(self.moved.1) > SWIPE_SLOP {
            self.way = if self.moved.0.abs() > self.moved.1.abs() { Way::Sideways } else { Way::UpDown };
        }
        if self.way != Way::Sideways || self.moved.0.abs() < SWIPE { return 0; }
        self.way = Way::Stepped;
        if self.moved.0 > 0.0 { 1 } else { -1 }
    }
}

/// The strip's scroll node: the tabs sideways, and the place the menu of "New folder…" opens from.
pub fn strip_key() -> Key { Key::from_text("folder-strip") }
fn all_key() -> Key { strip_key().child_text("all") }
fn tab_key(id: u64) -> Key { strip_key().child_text("tab").child_number(id) }
/// The tab `key` is: `Some(None)` is "All", `Some(Some(id))` the folder's; `None` when the key is no tab.
pub fn tab_of_key(model: &Model, key: Key) -> Option<Option<u64>> {
    if key == all_key() { return Some(None); }
    model.folders.iter().find(|f| tab_key(f.id) == key).map(|f| Some(f.id))
}
/// The key of the tab of `folder` (`None`: "All").
fn key_of(folder: Option<u64>) -> Key { folder.map_or_else(all_key, tab_key) }

/// The folder the project column shows now: the chosen one, when the model still has it.
pub fn active<'a>(model: &'a Model, state: &ViewState) -> Option<&'a Folder> {
    let id = state.folder?;
    model.folders.iter().find(|f| f.id == id)
}
/// The sections of the project list as the chosen tab has them: every project for "All", the folder's projects otherwise
/// (the same sections in the same order; "Recent" is the first rows of the folder).
pub fn shown_sections(model: &Model, state: &ViewState) -> [Vec<usize>; 4] {
    match active(model, state) {
        Some(folder) => split_sections_in(&model.projects, |p| folder.projects.contains(&p.dir)),
        None => split_sections(&model.projects),
    }
}
/// The statuses a tab counts, most urgent first, with the words of its tooltip: the projects' dots of the list, all but
/// "no session" (`Status::Gone`, a row without a dot).
const COUNTED: [(Status, &str, &str); 4] = [
    (Status::Blocked, "blocked", tr_key("Waiting for you: {0}")),
    (Status::Working, "working", tr_key("At work: {0}")),
    (Status::Done, "done", tr_key("Finished: {0}")),
    (Status::Idle, "idle", tr_key("Idle: {0}")),
];
/// How many projects of `folder` (`None`: all of them) have each counted status now, in the order of `COUNTED`: the
/// status each project's dot shows in the list.
fn statuses(model: &Model, folder: Option<&Folder>) -> [usize; 4] {
    let mut counts = [0; 4];
    for p in model.projects.iter().filter(|p| folder.is_none_or(|f| f.projects.contains(&p.dir))) {
        if let Some(at) = COUNTED.iter().position(|(s, ..)| *s == p.status) { counts[at] += 1; }
    }
    counts
}

fn tab(key: Key, name: &str, counts: [usize; 4], chosen: bool) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.h = fill();
    n.flex = Flex { gap: 5.0, align: Align::Center, ..Flex::default() };
    n.style.padding = Edges { left: 8.0, top: 0.0, right: 8.0, bottom: 0.0 };
    n.style.fill = Some(Fills { normal: CLEAR, hover: Some(rustam_style::Role::ProjectHover.color()), pressed: Some(rustam_style::Role::RowPressed.color()), disabled: None, selected: None });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
    // The chosen tab is underlined, as the tab of a messenger's folder.
    if chosen { n.style.underline = Some(Stroke { color: rustam_style::Role::Accent.color(), width: 2.0 }); }
    let shown = if name.chars().count() > NAME_SHOWN { format!("{}…", name.chars().take(NAME_SHOWN - 1).collect::<String>()) } else { name.to_owned() };
    let color = if chosen { rustam_style::Role::Text.color() } else { rustam_style::Role::TextMuted.color() };
    n.children.push(text(key.child_text("label"), shown.clone(), color, 13.0, false));
    // The sessions of the tab's projects now: per status the dot its rows show (a working one blinks) and, when more than
    // one project has it, how many (a lone dot is one, as in a messenger); a status no project has is not drawn. The tooltip says them in words, after the name when the tab cuts it.
    let mut said: Vec<String> = Vec::new();
    if shown != name { said.push(name.to_owned()); }
    for ((status, slug, words), count) in COUNTED.iter().zip(counts) {
        if count == 0 { continue; }
        let at = key.child_text("status").child_text(slug);
        let mut group = Node::new(at, Kind::Row);
        group.size.h = fill();
        group.flex = Flex { gap: 2.0, align: Align::Center, ..Flex::default() };
        group.children.push(super::widgets::status_dot(at.child_text("dot"), *status));
        if count > 1 { group.children.push(text(at.child_text("count"), if count > 99 { "99+".to_owned() } else { count.to_string() }, color, 11.0, false)); }
        n.children.push(group);
        said.push(crate::i18n::trf(words, &[&count]));
    }
    if !said.is_empty() { n.behave.tooltip = Some(said.join(" · ")); }
    n
}
/// The strip of tabs: one row, scrolled sideways when the tabs are more than the column holds.
fn strip(model: &Model, state: &ViewState) -> Node {
    let chosen = active(model, state).map(|f| f.id);
    let mut tabs = Node::new(strip_key().child_text("tabs"), Kind::Row);
    tabs.size.h = fill();
    tabs.flex = Flex { gap: 2.0, align: Align::Center, ..Flex::default() };
    tabs.style.padding = Edges { left: 4.0, top: 0.0, right: 4.0, bottom: 0.0 };
    // "All" stands where the owner put it among the folders (`Model::all_at`): it is not the main tab.
    for t in tab_order(&model.folders, model.all_at) {
        match t.and_then(|id| model.folders.iter().find(|f| f.id == id)) {
            Some(f) => tabs.children.push(tab(tab_key(f.id), &f.name, statuses(model, Some(f)), chosen == Some(f.id))),
            None => tabs.children.push(tab(all_key(), &tr("All"), statuses(model, None), chosen.is_none())),
        }
    }
    let mut scroll = Node::new(strip_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Horizontal, external: false, bar: false }));
    scroll.size.w = fill(); scroll.size.h = fixed(STRIP_H);
    // A click on the strip beside the tabs is nothing; its right button opens "New folder…".
    scroll.behave = Behave { click: true, cursor: Cursor::Arrow, ..Behave::default() };
    scroll.style.underline = Some(Stroke { color: rustam_style::Role::ProjectLine.color(), width: 1.0 });
    scroll.children.push(tabs);
    scroll
}
/// What stands under the head of the project column: the strip, or in the rail its place left empty (no row moves when the
/// column folds); nothing without folders, and nothing over the search's results, which are of all projects.
pub(super) fn head(model: &Model, state: &ViewState, folded: bool, searching: bool) -> Option<Node> {
    if model.folders.is_empty() || (searching && !folded) { return None; }
    Some(if folded {
        let mut space = Node::new(strip_key().child_text("space"), Kind::Row);
        space.size.w = fill(); space.size.h = fixed(STRIP_H);
        // The rail shows the chosen folder's letters, underlined as its tab, so a shorter rail reads as a folder's list
        // and not as projects gone; with "All" the place stays empty.
        if let Some(folder) = active(model, state) {
            space.flex = Flex { align: Align::Center, justify: rustam_tree::Justify::Center, ..Flex::default() };
            space.style.underline = Some(Stroke { color: rustam_style::Role::Accent.color(), width: 2.0 });
            space.behave.tooltip = Some(crate::i18n::trf("Folder “{0}”: the list shows its projects", &[&folder.name]));
            space.children.push(text(strip_key().child_text("space-letters"), super::widgets::abbreviation(&folder.name), rustam_style::Role::Text.color(), 13.0, false));
        }
        space
    } else { strip(model, state) })
}

/// The place of the tab `tab` (`None`: "All") among all the tabs, and how many tabs there are.
fn tab_place(model: &Model, tab: Option<u64>) -> Option<(usize, usize)> {
    let order = tab_order(&model.folders, model.all_at);
    order.iter().position(|t| *t == tab).map(|at| (at, order.len()))
}
/// The items of the menu of a tab (right button, long touch): its name, its place, its end.
pub(super) fn tab_items(model: &Model, id: u64, writable: bool, unreadable: bool) -> Option<Vec<Item>> {
    if !model.folders.iter().any(|f| f.id == id) { return None; }
    let (at, tabs) = tab_place(model, Some(id))?;
    let writer = |label, act, works| super::menu::registry_item(label, act, works, writable, unreadable);
    let mut delete = writer(tr_key("Delete folder"), Act::DeleteFolder, writable);
    delete.danger = true;
    Some(vec![
        writer(tr_key("Rename…"), Act::RenameFolder, writable),
        writer(tr_key("Move left"), Act::FolderLeft, writable && at > 0),
        writer(tr_key("Move right"), Act::FolderRight, writable && at + 1 < tabs),
        delete,
    ])
}
/// The menu of the tab "All": its place among the tabs, as a folder's, and a new folder.
pub(super) fn all_tab_items(model: &Model, writable: bool, unreadable: bool) -> Vec<Item> {
    let (at, tabs) = tab_place(model, None).unwrap_or((0, 1));
    let writer = |label, act, works| super::menu::registry_item(label, act, works, writable, unreadable);
    vec![
        writer(tr_key("Move left"), Act::FolderLeft, writable && at > 0),
        writer(tr_key("Move right"), Act::FolderRight, writable && at + 1 < tabs),
        writer(tr_key("New folder…"), Act::NewFolder, writable),
    ]
}
/// The menu of "All" and of the strip beside the tabs: a new folder.
pub(super) fn all_items(writable: bool, unreadable: bool) -> Vec<Item> {
    vec![super::menu::registry_item(tr_key("New folder…"), Act::NewFolder, writable, writable, unreadable)]
}
/// The list "Add to folder" opens beside the project's menu for the project `id`: each folder with a tick where the project is in it, then "New
/// folder…" (the new folder holds the project).
pub(super) fn project_items(model: &Model, id: u64, writable: bool, unreadable: bool) -> Option<Vec<Item>> {
    let project = model.projects.iter().find(|p| p.id == id)?;
    let mut items: Vec<Item> = model.folders.iter().map(|f| {
        Item { tick: Some(f.projects.contains(&project.dir)), shown: Some(f.name.clone()), ..super::menu::registry_item(tr_key("Add to folder"), Act::InFolder(f.id), writable && !project.dir.as_os_str().is_empty(), writable, unreadable) }
    }).collect();
    // its words stand under the folders' names, not under their ticks
    items.push(Item { tick: Some(false), ..super::menu::registry_item(tr_key("New folder…"), Act::NewFolder, writable, writable, unreadable) });
    Some(items)
}
/// The target of the menu a click of the right button on `key` opens, when the key is a tab or the strip.
pub(super) fn menu_target(model: &Model, key: Key) -> Option<Target> {
    match tab_of_key(model, key) {
        Some(Some(id)) => Some(Target::Folder(id)),
        Some(None) => Some(Target::AllTab),
        None => (key == strip_key()).then_some(Target::Folders),
    }
}

/// What a script step does with the folders (positions are from 0, in the order of the tabs; a project's number is its
/// place in the model, as for `select-project`).
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// `folder all` | `folder N`: the tab is chosen.
    Select(Option<usize>),
    /// `folder-menu all` | `folder-menu N`: the right button on the tab.
    Menu(Option<usize>),
    /// `folder-new NAME`: a folder is made, as the answer of "New folder…" makes it; `folder-new-with P NAME`: holding project P.
    New(Option<usize>, String),
    /// `folder-rename N NAME`.
    Rename(usize, String),
    /// `folder-delete N`.
    Delete(usize),
    /// `folder-move N|all left|right`.
    Move(Option<usize>, bool),
    /// `folder-put N P` / `folder-take N P`: the project is put into the folder, taken out of it.
    Put(usize, usize, bool),
}
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let part = part.trim();
    let (word, rest) = part.split_once(char::is_whitespace).map_or((part, ""), |(w, r)| (w, r.trim()));
    let number = |s: &str| s.parse::<usize>().map_err(|_| format!("invalid number: {s}"));
    let tab = |s: &str| if s == "all" { Ok(None) } else { number(s).map(Some) };
    Some(match word {
        "folder" => tab(rest).map(Step::Select),
        "folder-menu" => tab(rest).map(Step::Menu),
        "folder-new" if !rest.is_empty() => Ok(Step::New(None, rest.to_owned())),
        "folder-new" => Err(format!("folder-new requires a name: {part}")),
        "folder-new-with" => match rest.split_once(char::is_whitespace) {
            Some((p, name)) if !name.trim().is_empty() => number(p).map(|p| Step::New(Some(p), name.trim().to_owned())),
            _ => Err(format!("folder-new-with requires a project number and a name: {part}")),
        },
        "folder-rename" => match rest.split_once(char::is_whitespace) {
            Some((n, name)) if !name.trim().is_empty() => number(n).map(|n| Step::Rename(n, name.trim().to_owned())),
            _ => Err(format!("folder-rename requires a number and a name: {part}")),
        },
        "folder-delete" => number(rest).map(Step::Delete),
        "folder-move" => match rest.split_whitespace().collect::<Vec<_>>().as_slice() {
            [n, "left"] => tab(n).map(|n| Step::Move(n, true)),
            [n, "right"] => tab(n).map(|n| Step::Move(n, false)),
            _ => Err(format!("folder-move requires N|all left|right: {part}")),
        },
        "folder-put" | "folder-take" => match rest.split_whitespace().collect::<Vec<_>>().as_slice() {
            [f, p] => number(f).and_then(|f| number(p).map(|p| Step::Put(f, p, word == "folder-put"))),
            _ => Err(format!("{word} requires a folder number and a project number: {part}")),
        },
        _ => return None,
    })
}

impl Ui {
    /// The tab of `folder` (`None`: "All") is chosen: the project list shows its projects, from the top; the choice is kept
    /// in the state file. True when something changed.
    pub(super) fn select_folder(&mut self, folder: Option<u64>) -> bool {
        let folder = folder.filter(|id| self.model.folders.iter().any(|f| f.id == *id));
        if self.state.folder == folder { return false; }
        self.state.folder = folder;
        self.state.folder_reveal = true;
        self.state.tree.scroll.insert(PROJECT_SCROLL, Offset::default());
        self.persist_columns();
        true
    }
    /// The tab `by` places right of the chosen one (left when negative), stopping at the ends: the swipe over the project
    /// list. True when the choice changed.
    pub(super) fn folder_step(&mut self, by: isize) -> bool {
        let order = tab_order(&self.model.folders, self.model.all_at);
        let chosen = active(&self.model, &self.state).map(|f| f.id);
        let Some(at) = order.iter().position(|t| *t == chosen) else { return false };
        let to = at.saturating_add_signed(by).min(order.len() - 1);
        to != at && self.select_folder(order[to])
    }
    /// The point (points of the window) is on the project list while it shows a folder's choice: the strip of tabs or the
    /// rail's place of it stands above it (not over the search's results, which are of all projects).
    pub(super) fn on_folder_list(&self, (x, y): (f64, f64)) -> bool {
        let head = self.laid.get(strip_key()).or_else(|| self.laid.get(strip_key().child_text("space"))).is_some();
        let p = self.point(x, y);
        head && self.laid.get(PROJECT_SCROLL).is_some_and(|i| p.x >= i.rect.x && p.x < i.rect.x + i.rect.w && p.y >= i.rect.y && p.y < i.rect.y + i.rect.h)
    }
    /// A wheel's or a touchpad's event at the point: over the project list its sideways part steps the tab (`Swipe`);
    /// elsewhere the swipe is let go. The event goes on to the list after it, as before.
    pub(super) fn folder_wheel(&mut self, at: (f64, f64), sideways: (f64, f64), updown_pixels: f64, cx: &mut Cx) {
        if !self.on_folder_list(at) { self.folder_swipe = Swipe::default(); return; }
        let by = self.folder_swipe.step(sideways, updown_pixels);
        if by != 0 && self.folder_step(by) { self.rebuild(cx); }
    }
    /// The touchpad's fingers lifted (or the pointer left the window): the next touch is a swipe of its own.
    pub(super) fn folder_swipe_end(&mut self) { self.folder_swipe = Swipe::default(); }
    /// A click on a tab (`None` when the key is not one).
    pub(super) fn folder_click(&mut self, key: Key) -> Option<bool> {
        let tab = tab_of_key(&self.model, key)?;
        Some(self.select_folder(tab))
    }
    /// After a new model: a chosen folder that is not there any more (deleted here or by another window) is let go, so
    /// the state file does not keep a choice that shows nothing. Not before the registry has been read, and not while it
    /// cannot be read (no folders are known then, none is gone).
    pub(super) fn folder_follows_model(&mut self) {
        let Some(id) = self.state.folder else { return };
        if self.model.loading || self.model.registry_unreadable.is_some() || self.model.folders.iter().any(|f| f.id == id) { return; }
        self.state.folder = None;
        self.persist_columns();
    }
    /// After a layout: the chosen tab comes into view when the choice moved or the strip changed its width, by moving the
    /// strip's own offset. True when it moved (the window is laid out again). The owner's scrolling of the strip is left
    /// as it is: nothing is brought back without a reason.
    pub(super) fn folder_reveal(&mut self) -> bool {
        let Some(strip) = self.laid.get(strip_key()) else { self.state.folder_strip_w = 0; return false };
        let (width, view) = (strip.rect.w, strip.scroll_viewport.map_or(strip.rect.w, |v| v.w));
        let content = strip.content_size.map_or(0, |c| c.w);
        let resized = std::mem::replace(&mut self.state.folder_strip_w, width) != width;
        if !std::mem::take(&mut self.state.folder_reveal) && !resized { return false; }
        let Some(chosen) = self.laid.get(key_of(active(&self.model, &self.state).map(|f| f.id))) else { return false };
        let offset = self.state.tree.scroll.get(&strip_key()).copied().unwrap_or_default().x;
        let left = chosen.rect.x - strip.rect.x + offset;
        let wanted = in_view(offset, view, left, left + chosen.rect.w).clamp(0, (content - view).max(0));
        if wanted == offset { return false; }
        self.state.tree.scroll.insert(strip_key(), Offset { x: wanted, y: 0 });
        true
    }
    /// The dialog that asks the name of a new folder; it holds the project `project` when one is given.
    pub(super) fn ask_new_folder(&mut self, project: Option<u64>, cx: &mut Cx) {
        self.open_dialog(Dialog::prompt(tr("New folder"), tr("Name"), "", tr("Create"), DialogAct::NewFolder(project)), cx);
    }
    pub(super) fn ask_rename_folder(&mut self, id: u64, cx: &mut Cx) {
        let Some(name) = self.model.folders.iter().find(|f| f.id == id).map(|f| f.name.clone()) else { return };
        self.open_dialog(Dialog::prompt(tr("Rename folder"), tr("Name"), &name, tr("Rename"), DialogAct::RenameFolder(id)), cx);
    }
    /// A new folder named `name` (holding the project `project`, when given), made in the registry.
    pub(super) fn create_folder(&mut self, name: &str, project: Option<u64>, cx: &mut Cx) -> bool {
        if !self.registry_writable() { return false; }
        let dirs: Vec<std::path::PathBuf> = project.and_then(|id| self.model.projects.iter().find(|p| p.id == id)).map(|p| p.dir.clone()).into_iter().collect();
        let name = name.trim().to_owned();
        if name.is_empty() { return false; }
        self.registry_write("folder", cx, move |sink| sink.create_folder(&name, &dirs).map(|_| ()))
    }
    pub(super) fn rename_folder(&mut self, id: u64, name: &str, cx: &mut Cx) -> bool {
        if !self.registry_writable() || name.trim().is_empty() || !self.model.folders.iter().any(|f| f.id == id) { return false; }
        let name = name.trim().to_owned();
        self.registry_write("folder", cx, move |sink| sink.rename_folder(id, &name))
    }
    pub(super) fn delete_folder(&mut self, id: u64, cx: &mut Cx) -> bool {
        if !self.registry_writable() || !self.model.folders.iter().any(|f| f.id == id) { return false; }
        self.registry_write("folder", cx, move |sink| sink.delete_folder(id))
    }
    /// The tab of a folder (`None`: "All") goes one place left or right among all the tabs.
    pub(super) fn move_tab(&mut self, tab: Option<u64>, left: bool, cx: &mut Cx) -> bool {
        if !self.registry_writable() || self.model.folders.is_empty() { return false; }
        if tab.is_some_and(|id| !self.model.folders.iter().any(|f| f.id == id)) { return false; }
        let Some((at, tabs)) = tab_place(&self.model, tab) else { return false };
        let to = if left { at.saturating_sub(1) } else { (at + 1).min(tabs - 1) };
        if to == at { return false; }
        self.state.folder_reveal = true;
        self.registry_write("folder", cx, move |sink| sink.move_tab(tab, to))
    }
    /// The project `project` goes into the folder `id` (`value`) or out of it.
    pub(super) fn put_in_folder(&mut self, id: u64, project: u64, value: bool, cx: &mut Cx) -> bool {
        if !self.registry_writable() || !self.model.folders.iter().any(|f| f.id == id) { return false; }
        let Some(dir) = self.model.projects.iter().find(|p| p.id == project).map(|p| p.dir.clone()).filter(|d| !d.as_os_str().is_empty()) else { return false };
        self.registry_write("folder", cx, move |sink| sink.set_in_folder(id, std::slice::from_ref(&dir), value))
    }
    /// A pick in the list of "Add to folder": the project is put into the folder, or taken out when it is in.
    pub(super) fn toggle_in_folder(&mut self, id: u64, project: u64, cx: &mut Cx) -> bool {
        let Some(dir) = self.model.projects.iter().find(|p| p.id == project).map(|p| p.dir.clone()) else { return false };
        let inside = self.model.folders.iter().find(|f| f.id == id).is_some_and(|f| f.projects.contains(&dir));
        self.put_in_folder(id, project, !inside, cx)
    }
    pub(super) fn script_folder(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let folder = |ui: &Self, n: usize| ui.model.folders.get(n).map(|f| f.id);
        let project = |ui: &Self, n: usize| ui.model.projects.get(n).map(|p| p.id);
        let changed = match step {
            Step::Select(n) => self.select_folder(match n { Some(n) => match folder(self, n) { Some(id) => Some(id), None => return (0, 0) }, None => None }),
            Step::Menu(n) => {
                let tab = match n { Some(n) => folder(self, n), None => None };
                if n.is_some() && tab.is_none() { return (0, 0); }
                let key = key_of(tab);
                let Some(rect) = self.laid.get(key).map(|i| i.rect) else { return (0, 0) };
                self.open_menu(key, Point { x: rect.x + rect.w / 2, y: rect.y + rect.h / 2 })
            }
            Step::New(p, name) => self.create_folder(&name, p.and_then(|p| project(self, p)), cx),
            Step::Rename(n, name) => folder(self, n).is_some_and(|id| self.rename_folder(id, &name, cx)),
            Step::Delete(n) => folder(self, n).is_some_and(|id| self.delete_folder(id, cx)),
            Step::Move(None, left) => self.move_tab(None, left, cx),
            Step::Move(Some(n), left) => folder(self, n).is_some_and(|id| self.move_tab(Some(id), left, cx)),
            Step::Put(n, p, value) => match (folder(self, n), project(self, p)) { (Some(f), Some(p)) => self.put_in_folder(f, p, value, cx), _ => false },
        };
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustam_tree::Leaf;
    use std::cell::RefCell;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::Arc;
    use crate::app::{Content, Size};
    use crate::ui::registry::{Gate, Sink};
    use crate::ui::{UiStats, parse_script};
    use crate::ui::view::{project_key, section_entries};
    use crate::wl::input::InputEvent;

    type Calls = Rc<RefCell<Vec<String>>>;
    /// The registry as a record of the calls made to it; only the folders' are of interest here.
    struct Rec(Calls);
    impl Sink for Rec {
        fn set_pinned(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_archived(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_title(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn set_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn move_pinned(&mut self, _: &Path, _: usize) -> io::Result<()> { Ok(()) }
        fn set_session_name(&mut self, _: &str, _: String) -> io::Result<()> { Ok(()) }
        fn create_folder(&mut self, name: &str, projects: &[PathBuf]) -> io::Result<u64> {
            self.0.borrow_mut().push(format!("create {name} [{}]", projects.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(","))); Ok(1)
        }
        fn rename_folder(&mut self, id: u64, name: &str) -> io::Result<()> { self.0.borrow_mut().push(format!("rename {id} {name}")); Ok(()) }
        fn delete_folder(&mut self, id: u64) -> io::Result<()> { self.0.borrow_mut().push(format!("delete {id}")); Ok(()) }
        fn move_tab(&mut self, tab: Option<u64>, to: usize) -> io::Result<()> { self.0.borrow_mut().push(format!("move {} {to}", tab.map_or("all".to_owned(), |id| id.to_string()))); Ok(()) }
        fn set_in_folder(&mut self, id: u64, projects: &[PathBuf], value: bool) -> io::Result<()> {
            self.0.borrow_mut().push(format!("in {id} {} {value}", projects.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(","))); Ok(())
        }
        fn delete_session(&mut self, _: &str, _: bool, _: &[rustam_data::store::BgSession]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn project_delete_blocker(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> Option<String> { None }
        fn delete_project(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> io::Result<usize> { Ok(0) }
        fn move_session(&mut self, _: &str, _: &Path, _: &[String]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn apply_generated_summary(&mut self, _: &Path, _: &str, _: &str) -> io::Result<bool> { Ok(false) }
        fn set_claude_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>> { Ok(Vec::new()) }
        fn registration_blocker(&mut self, _: &Path) -> Option<String> { None }
        fn register_project(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
        fn set_icon(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn touch_opened(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
    }
    fn dir(id: u64) -> PathBuf { PathBuf::from(format!("/p/{id}")) }
    fn folder(id: u64, name: &str, projects: &[u64]) -> Folder { Folder { id, name: name.into(), projects: projects.iter().map(|p| dir(*p)).collect() } }
    /// The sample's forty projects with folders: "Work" (1..=14, two of them wait), "Home" (8, 15 wait, 20 does not), "Empty".
    fn model(folders: Vec<Folder>) -> Model {
        let mut model = Model::sample();
        for p in &mut model.projects { p.dir = dir(p.id); }
        model.folders = folders;
        model
    }
    fn three() -> Vec<Folder> { vec![folder(7, "Work", &(1..=14).collect::<Vec<_>>()), folder(9, "Home", &[8, 15, 20]), folder(12, "Empty", &[])] }
    struct Rig { ui: Ui, cx: Cx, calls: Calls }
    fn rig_sized(folders: Vec<Folder>, w: u32) -> Rig {
        let now = std::time::Instant::now();
        let mut ui = Ui::new_at(model(folders), Arc::new(UiStats::default()), Arc::default(), Vec::new(), now);
        let calls: Calls = Rc::default();
        let c = calls.clone();
        ui.registry = Gate::granted(Box::new(move || Ok(Box::new(Rec(c.clone())))));
        let mut cx = Cx::new(now);
        ui.resize(Size { w, h: 942 }, 120, &mut cx);
        Rig { ui, cx, calls }
    }
    fn rig(folders: Vec<Folder>) -> Rig { rig_sized(folders, 1405) }
    fn run(r: &mut Rig, line: &str) { for a in parse_script(line).unwrap() { r.ui.run_script(a, &mut r.cx); } }
    fn calls(r: &Rig) -> Vec<String> { r.calls.borrow().clone() }
    fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
    fn words(node: &Node) -> String {
        let mut out = String::new();
        if let Kind::Leaf(Leaf::Text(spec)) = &node.kind { for s in &spec.spans { out.push_str(&s.text); } }
        for c in &node.children { out.push_str(&words(c)); }
        out
    }
    fn state_with(folder: Option<u64>) -> ViewState { ViewState { folder, ..ViewState::default() } }
    fn shown_ids(model: &Model, state: &ViewState, section: usize) -> Vec<u64> { shown_sections(model, state)[section].iter().map(|&i| model.projects[i].id).collect() }

    /// Critic 6.12: a chosen folder without projects left the column black and wordless; it says how a project comes in.
    #[test]
    fn an_empty_folder_says_so_and_how_a_project_comes_in() {
        let m = model(three());
        let rows = section_entries(&m, &state_with(Some(12)), &crate::ui::reorder::Lane::default());
        assert_eq!(rows.len(), 1);
        assert!(words(&rows[0].1).starts_with("Empty: “Add to folder”"), "{}", words(&rows[0].1));
        // a folder with projects and "All" have no such row
        assert!(section_entries(&m, &state_with(Some(9)), &crate::ui::reorder::Lane::default()).iter().all(|(_, n)| n.key != Key::from_text("folder-empty")));
    }

    /// Critic 6.12: the folded column with a folder chosen showed fewer badges and nothing that said why: it shows the
    /// folder's letters with its name in the tooltip; with "All" its place stays empty.
    #[test]
    fn the_rail_shows_the_chosen_folder() {
        let m = model(three());
        let shown = head(&m, &state_with(Some(9)), true, false).expect("the rail's place");
        assert_eq!(words(&shown), "ho", "the letters of the rail's rows (`widgets::abbreviation`)");
        assert_eq!(shown.behave.tooltip.as_deref(), Some("Folder “Home”: the list shows its projects"));
        let all = head(&m, &state_with(None), true, false).expect("the rail's place");
        assert!(all.children.is_empty() && all.behave.tooltip.is_none());
    }

    #[test]
    fn a_folder_shows_its_projects_in_the_same_sections_and_all_shows_everything() {
        let m = model(three());
        // "All": as before the folders (forty projects: four pinned, eight recent)
        assert_eq!((shown_ids(&m, &state_with(None), 0).len(), shown_ids(&m, &state_with(None), 1).len(), shown_ids(&m, &state_with(None), 2).len()), (4, 8, 40));
        // "Work": 1..=14. Pinned 1, 2, 3 (the sample pins 0..4); recent are the first eight of the rest (4..=11), every project is under "All projects" by name
        let work = state_with(Some(7));
        assert_eq!(shown_ids(&m, &work, 0), vec![1, 2, 3]);
        assert_eq!(shown_ids(&m, &work, 1), (4..=11).collect::<Vec<_>>());
        let mut by_name: Vec<u64> = (1..=14).collect();
        by_name.sort_by_key(|id| m.projects[*id as usize].name.to_lowercase());
        assert_eq!(shown_ids(&m, &work, 2), by_name);
        assert!(shown_ids(&m, &work, 3).is_empty());
        // "Home": three projects, none pinned, all three recent
        assert_eq!((shown_ids(&m, &state_with(Some(9)), 0), shown_ids(&m, &state_with(Some(9)), 1)), (vec![], vec![8, 15, 20]));
        // a folder the model does not have shows as "All"
        assert_eq!(shown_ids(&m, &state_with(Some(99)), 2).len(), 40);
        // the rows of the list and of the rail are the folder's only
        let state = state_with(Some(9));
        let entries = section_entries(&m, &state, &crate::ui::reorder::Lane::default());
        let has = |id: u64| entries.iter().any(|(_, n)| n.key == project_key(id) || n.key == crate::ui::view::project_all_key(id));
        assert!(has(8) && has(15) && has(20) && !has(0) && !has(9) && !has(1));
        let rail = crate::ui::view::project_rail_entries(&m, &state);
        assert!(rail.iter().any(|(_, n)| n.key == project_key(15)) && !rail.iter().any(|(_, n)| n.key == project_key(9)));
    }
    #[test]
    fn the_search_looks_through_all_projects_whatever_the_folder() {
        let mut r = rig(three());
        run(&mut r, "folder 2");
        assert!(r.ui.state.folder == Some(12), "the third tab is chosen");
        run(&mut r, "search Project 30");
        assert!(words(&r.ui.root).contains("Project 30"), "a project of no folder is found while the empty folder is chosen");
        assert!(r.ui.laid.get(strip_key()).is_none(), "no strip over the results of the search");
    }
    #[test]
    fn a_tab_shows_the_sessions_of_its_projects_per_status_and_a_status_no_project_has_is_not_drawn() {
        let m = model(three());
        let s = state_with(None);
        let n = strip(&m, &s);
        // The sample's projects: i % 7 = 0 at work, 1 waits, 2 finished, 3 no session, else idle.
        let count = |tab: Key, slug: &str| find(&n, tab.child_text("status").child_text(slug).child_text("count")).map(words);
        let seen = |tab: Key| ["blocked", "working", "done", "idle"].map(|slug| count(tab, slug));
        let some = |v: &str| Some(v.to_owned());
        assert_eq!(seen(tab_key(7)), [some("2"), some("2"), some("2"), some("6")], "Work 1..=14: waits 1, 8; works 7, 14; done 2, 9; idle 4-6, 11-13");
        assert_eq!(seen(tab_key(9)), [some("2"), None, None, None], "Home: 8 and 15 wait, 20 idle: one, a dot with no number");
        let dots = |tab: Key| ["blocked", "working", "done", "idle"].map(|slug| find(&n, tab.child_text("status").child_text(slug).child_text("dot")).is_some());
        assert_eq!(dots(tab_key(9)), [true, false, false, true], "Home: nothing at work or done is drawn");
        assert_eq!(dots(tab_key(12)), [false; 4], "Empty: no dots");
        assert_eq!(count(all_key(), "blocked"), some("6"), "All: 1, 8, 15, 22, 29, 36 wait");
        // The dot is the one of the rows: a working session's blinks, a waiting one's is the colour of waiting.
        let dot = |slug: &str| find(&n, tab_key(7).child_text("status").child_text(slug).child_text("dot")).expect("the dot");
        assert!(matches!(dot("working").kind, Kind::Leaf(Leaf::Anim(_))), "at work blinks");
        assert_eq!(dot("blocked").style.fill.as_ref().map(|f| f.normal), Some(rustam_style::Role::StatusBlocked.color()));
        let tip = |tab: Key| find(&n, tab).and_then(|t| t.behave.tooltip.clone());
        assert_eq!(tip(tab_key(9)).as_deref(), Some("Waiting for you: 2 · Idle: 1"));
        assert_eq!(tip(tab_key(12)), None, "a short name and no sessions: no tooltip");
        assert!(find(&n, key_of(Some(9))).is_some() && tab_of_key(&m, tab_key(9)) == Some(Some(9)) && tab_of_key(&m, all_key()) == Some(None) && tab_of_key(&m, tab_key(5)).is_none());
    }
    #[test]
    fn without_folders_the_column_is_as_before_and_with_them_the_list_stands_under_the_strip() {
        let none = rig(vec![]);
        assert!(none.ui.laid.get(strip_key()).is_none());
        let some = rig(three());
        let strip = some.ui.laid.get(strip_key()).expect("the strip is laid out").rect;
        let list = |r: &Rig| r.ui.laid.get(PROJECT_SCROLL).unwrap().rect;
        assert_eq!(strip.h, 36, "the strip is as high as it says");
        assert_eq!(list(&some).y, list(&none).y + strip.h, "the list stands under the strip, not under the head");
        let head = |r: &Rig| { let h = r.ui.laid.get(Key::from_text("project-top-clip")).unwrap().rect; h.y + h.h };
        assert_eq!(list(&none).y, head(&none), "no folders: the list stands under the head, as before");
        assert_eq!(list(&some).y, head(&some) + strip.h);
    }
    #[test]
    fn a_click_on_a_tab_chooses_the_folder_and_it_is_kept_for_the_next_start() {
        let path = crate::ui::test_dir::TestDir::new("folders", "kept").file("window.json");
        let mut r = rig(three());
        r.ui.open_state(path.clone());
        r.ui.rebuild(&mut r.cx);
        let tab = r.ui.laid.get(tab_key(9)).unwrap().rect;
        let (x, y) = (f64::from(tab.x + tab.w / 2), f64::from(tab.y + tab.h / 2));
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut r.cx);
        assert_eq!(r.ui.state.folder, Some(9));
        assert!(r.ui.laid.get(project_key(15)).is_some() && r.ui.laid.get(project_key(9)).is_none(), "the list is Home's");
        r.ui.flush_state();
        assert_eq!(rustam_state::Store::open(path.clone()).0.state().selected_folder, Some(9));
        // the next start: the choice is back; a file written before folders reads as "All"
        let mut next = rig(three());
        next.ui.open_state(path.clone());
        assert_eq!(next.ui.state.folder, Some(9));
        // a folder that is gone from the model is let go, not kept as an empty list
        next.ui.rebuild(&mut next.cx);
        let mut gone = model(vec![folder(7, "Work", &[1])]);
        gone.loading = false;
        next.ui.apply_model(gone, &mut next.cx);
        assert_eq!(next.ui.state.folder, None);
    }
    use crate::ui::menu::{body_key, item_key, sub_key};
    /// The key of the line `k` of the list beside the open menu.
    fn sub_item_key(r: &Rig, k: usize) -> Key { crate::ui::menu::sub_key_at(r.ui.menu.as_ref().expect("a menu"), k).expect("the line of the list") }
    use rustam_tree::RectPx;
    fn rect(r: &Rig, key: Key) -> RectPx { r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect }
    fn centre(r: &Rig, key: Key) -> (f64, f64) { let b = rect(r, key); (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2)) }
    fn pointer(r: &mut Rig, x: f64, y: f64) { r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx); }
    /// A press and a release of the left button where the pointer is told to be (no move before it: a move onto an item that
    /// opens a list opens it, as the owner's pointer does on its way).
    fn click(r: &mut Rig, x: f64, y: f64) {
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut r.cx);
    }
    fn click_on(r: &mut Rig, key: Key) { let (x, y) = centre(r, key); click(r, x, y); }
    fn esc(r: &mut Rig) {
        for pressed in [true, false] { r.ui.event(InputEvent::Key { raw: 1, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: crate::wl::input::Modifiers::default(), pressed, repeat: false }, &mut r.cx); }
    }
    /// The project 8's menu and its "Add to folder" at 4 (the script's way, so the tree has laid it out).
    fn menu_of_8(r: &mut Rig) -> usize {
        run(r, "menu project 8");
        let menu = r.ui.menu.as_ref().expect("the menu of the project");
        let at = menu.items.iter().position(|i| i.label == "Add to folder").expect("the item is in the menu");
        assert!(menu.items[at].act.is_some() && menu.items[at].sub == Some(Target::ProjectFolders(8)));
        at
    }
    fn sub_shown(r: &Rig) -> Vec<String> {
        r.ui.menu.as_ref().and_then(|m| m.sub.as_ref()).expect("the list beside the menu").items.iter().map(|i| format!("{}{}", match i.tick { Some(true) => "✓ ", Some(false) => "- ", None => "" }, i.shown.as_deref().unwrap_or(i.label))).collect()
    }
    #[test]
    fn a_click_on_add_to_folder_keeps_the_menu_and_opens_the_list_beside_it_level_with_the_item() {
        let mut r = rig(three());
        let at = menu_of_8(&mut r);
        assert!(r.ui.menu.as_ref().unwrap().sub.is_none());
        click_on(&mut r, item_key(at));
        let menu = r.ui.menu.as_ref().expect("the project's menu stays open");
        assert_eq!(menu.target, Target::Project(8));
        assert_eq!(sub_shown(&r), vec!["✓ Work", "✓ Home", "- Empty", "- New folder…"], "project 8 is in Work and Home, not in Empty");
        // The tick has a place of its own at the start of every row: the names stand in one column, ticked or not.
        let name_x = |k: usize| rect(&r, sub_item_key(&r, k).child_text("label")).x;
        assert!(name_x(0) == name_x(2) && name_x(0) == name_x(3), "{} {} {}", name_x(0), name_x(2), name_x(3));
        assert!(rect(&r, sub_item_key(&r, 0).child_text("tick")).right() <= name_x(0));
        let (item, body, sub) = (rect(&r, item_key(at)), rect(&r, body_key()), rect(&r, sub_key()));
        assert_eq!(sub.x, body.right() - 1, "to the right of the menu, its edge over the menu's: {sub:?} {body:?}");
        let first = rect(&r, sub_item_key(&r, 0));
        assert_eq!(first.y, item.y, "the first row is level with the item: {first:?} {item:?}");
        assert!(sub.w >= 160 && first.w == sub.w - 8, "at least the least width, its rows are the box's: {sub:?} {first:?}");
        assert!(r.ui.laid.get(item_key(at)).is_some(), "the menu is still laid out under it");
    }
    #[test]
    fn where_the_menu_stands_at_the_right_edge_the_list_stands_on_the_left_of_the_item() {
        let mut r = rig(three());
        // the menu of the project 8 opened by a point at the right edge: the menu turns left there, and so must its list
        let items = crate::ui::menu::items_of(&r.ui.model, Target::Project(8), r.ui.rights()).expect("items");
        r.ui.show_menu(crate::ui::menu::Menu { anchor: rustam_tree::Point { x: 1400, y: 300 }, around: None, target: Target::Project(8), items, actions: false, sends: false, width: crate::ui::menu::WIDTH, finger: false, sub: None });
        run(&mut r, "menu-item 4");
        let (item, body, sub) = (rect(&r, item_key(4)), rect(&r, body_key()), rect(&r, sub_key()));
        assert!(body.right() > 1405 - 40, "the menu is at the right edge: {body:?}");
        assert_eq!(sub.right(), body.x + 1, "on the left of the menu, its edge over the menu's: {sub:?} {body:?}");
        assert!(sub.x >= 0 && sub.right() <= 1405, "inside the window: {sub:?}");
        let first = rect(&r, sub_item_key(&r, 0));
        assert_eq!(first.y, item.y, "level with the item: {first:?} {item:?}");
    }
    #[test]
    fn a_click_on_a_folder_of_the_list_puts_the_project_in_or_takes_it_out_and_closes_both_boxes() {
        let mut r = rig(three());
        let at = menu_of_8(&mut r);
        click_on(&mut r, item_key(at));
        let line = sub_item_key(&r, 1);
        click_on(&mut r, line);
        assert_eq!(calls(&r), vec!["in 9 /p/8 false"], "a ticked folder takes it out");
        assert!(r.ui.menu.is_none(), "both boxes closed");
        run(&mut r, "menu project 8;menu-item 4;menu-sub-item 2");
        assert_eq!(calls(&r).last().map(String::as_str), Some("in 12 /p/8 true"), "an unticked folder puts it in");
        assert!(r.ui.menu.is_none());
        let at = menu_of_8(&mut r);
        click_on(&mut r, item_key(at));
        let line = sub_item_key(&r, 3);
        click_on(&mut r, line);
        assert!(r.ui.dialog.is_some() && r.ui.menu.is_none(), "\"New folder…\" asks a name");
        run(&mut r, "dialog-type Fresh;dialog-key enter");
        assert_eq!(calls(&r).last().map(String::as_str), Some("create Fresh [/p/8]"), "the new folder holds the project");
    }
    #[test]
    fn the_list_has_the_rows_of_the_menu_a_fingers_menu_has_forty_point_rows_in_both_boxes() {
        let mut r = rig(three());
        let at = menu_of_8(&mut r);
        run(&mut r, &format!("menu-item {at}"));
        assert_eq!((rect(&r, item_key(0)).h, rect(&r, sub_item_key(&r, 0)).h), (30, 30));
        r.ui.menu.as_mut().unwrap().finger = true;
        r.ui.rebuild(&mut r.cx);
        assert_eq!((rect(&r, item_key(0)).h, rect(&r, sub_item_key(&r, 0)).h), (40, 40));
    }
    #[test]
    fn the_scripts_sub_item_step_does_what_the_clicks_do() {
        let mut r = rig(three());
        run(&mut r, "menu project 8;menu-item 4;menu-sub-item 0");
        assert_eq!(calls(&r), vec!["in 7 /p/8 false"]);
        assert!(r.ui.menu.is_none());
    }
    #[test]
    fn the_tick_follows_the_model_and_the_list_goes_with_its_project() {
        let mut r = rig(three());
        let at = menu_of_8(&mut r);
        click_on(&mut r, item_key(at));
        // Work lets the project go: its tick is gone at the next layout, the list stays
        r.ui.apply_model(model(vec![folder(7, "Work", &[1, 2]), folder(9, "Home", &[8, 15, 20]), folder(12, "Empty", &[])]), &mut r.cx);
        assert_eq!(sub_shown(&r)[0], "- Work");
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.sub.is_some()), "the list stays");
        // the item that opened it stops opening it: the list goes, the menu stays
        r.ui.menu.as_mut().unwrap().sub.as_mut().unwrap().by = 0;
        r.ui.apply_model(model(three()), &mut r.cx);
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.sub.is_none()), "no item opens it any more");
        click_on(&mut r, item_key(at));
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.sub.is_some()));
        let mut gone = model(three());
        gone.projects.retain(|p| p.id != 8);
        r.ui.apply_model(gone, &mut r.cx);
        assert!(r.ui.menu.is_none(), "the project is gone and takes both boxes");
    }
    #[test]
    fn the_pointer_coming_onto_the_item_opens_the_list_and_other_items_and_clicks_on_it_keep_it() {
        let mut r = rig(three());
        let at = menu_of_8(&mut r);
        let (x, y) = centre(&r, item_key(at));
        pointer(&mut r, x, y);
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.sub.is_some()), "opened at once, no click");
        let (ox, oy) = centre(&r, item_key(1));
        pointer(&mut r, ox, oy);
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.sub.is_some()), "another item of the menu does not close it");
        assert!(r.ui.laid.get(sub_key()).is_some());
        click(&mut r, x, y);
        click(&mut r, x, y);
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.target == Target::Project(8) && m.sub.is_some()), "clicks on the item keep the list and the menu");
        // With no pointer coming first (a finger's tap, the script) the click opens it, and a second one keeps it.
        run(&mut r, "menu project 8");
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.sub.is_none()), "a menu opened again has no list");
        run(&mut r, &format!("menu-item {at}"));
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.sub.is_some()), "a click with no pointer coming opens it");
        run(&mut r, &format!("menu-item {at}"));
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.sub.is_some()), "and the next click keeps it");
    }
    #[test]
    fn the_parent_item_stays_lit_while_its_list_is_open() {
        let mut r = rig(three());
        let at = menu_of_8(&mut r);
        let lit = |r: &Rig| {
            fn find(n: &Node, key: Key) -> Option<&Node> { if n.key == key { Some(n) } else { n.children.iter().find_map(|c| find(c, key)) } }
            let tree = crate::ui::menu::over(r.ui.menu.as_ref().unwrap(), &r.ui.state.tree.scroll, r.ui.state.viewport, r.ui.state.scale120);
            find(&tree, item_key(at)).and_then(|n| n.style.fill.as_ref()).is_some_and(|f| f.normal == rustam_style::Role::Hover.color())
        };
        assert!(!lit(&r));
        click_on(&mut r, item_key(at));
        assert!(lit(&r), "lit while the list is open");
    }
    #[test]
    fn esc_and_a_click_outside_close_both_boxes_and_a_click_on_the_list_is_not_a_dismissal() {
        let mut r = rig(three());
        let at = menu_of_8(&mut r);
        click_on(&mut r, item_key(at));
        // on the list's own edge (its padding, no item): the menu and the list stay
        let sub = rect(&r, sub_key());
        click(&mut r, f64::from(sub.x) + 1.0, f64::from(sub.y) + 1.0);
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.sub.is_some()), "a click inside the list is not a click outside");
        esc(&mut r);
        assert!(r.ui.menu.is_none(), "Esc closes both");
        let at = menu_of_8(&mut r);
        click_on(&mut r, item_key(at));
        click(&mut r, 1300.0, 800.0);
        assert!(r.ui.menu.is_none(), "a click outside closes both");
        assert!(calls(&r).is_empty());
    }
    #[test]
    fn a_dimmed_add_to_folder_opens_nothing_and_says_why() {
        let mut r = rig(three());
        r.ui.model.registry_unreadable = Some("broken".into());
        let at = menu_of_8_dimmed(&mut r);
        let (x, y) = centre(&r, item_key(at));
        pointer(&mut r, x, y);
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.sub.is_none()), "the pointer opens nothing");
        click(&mut r, x, y);
        assert!(r.ui.menu.as_ref().is_some_and(|m| m.sub.is_none()), "a click opens nothing");
        assert_eq!(r.ui.toasts.current().map(|(t, _)| t.to_owned()), Some(crate::i18n::tr_known(crate::ui::registry::UNREADABLE_OFF).into_owned()), "it says why");
    }
    /// The owner's screen is 1.4 times (6.12: the list beside the menu showed a scroll bar with nothing to scroll): at any
    /// scale a box of a menu that shows all its rows has exactly their height, so there is nothing to scroll and no bar.
    #[test]
    fn at_every_scale_the_menu_and_its_list_have_nothing_to_scroll() {
        use crate::ui::menu::{scroll_key, sub_scroll_key};
        for scale in [120, 132, 144, 150, 168, 180, 210, 240] {
            let mut r = rig(three());
            r.ui.resize(Size { w: 1405 * scale / 120, h: 942 * scale / 120 }, scale, &mut r.cx);
            let at = menu_of_8(&mut r);
            run(&mut r, &format!("menu-item {at}"));
            for key in [scroll_key(), sub_scroll_key()] {
                let (area, content) = (rect(&r, key), rect(&r, key.child_text("content")));
                assert_eq!(content.h, area.h, "scale {scale}: the rows of {key:?} against its area");
            }
        }
    }
    fn menu_of_8_dimmed(r: &mut Rig) -> usize {
        run(r, "menu project 8");
        let menu = r.ui.menu.as_ref().expect("the menu of the project");
        let at = menu.items.iter().position(|i| i.label == "Add to folder").expect("the item is in the menu");
        assert!(menu.items[at].act.is_none() && menu.items[at].sub.is_some(), "dimmed, and still the item that opens the list");
        at
    }
    #[test]
    fn the_menu_of_a_tab_renames_moves_and_deletes_and_all_makes_a_folder() {
        let mut r = rig(three());
        run(&mut r, "folder-menu 1");
        let labels: Vec<_> = r.ui.menu.as_ref().unwrap().items.iter().map(|i| (i.label, i.act.is_some())).collect();
        assert_eq!(labels, vec![("Rename…", true), ("Move left", true), ("Move right", true), ("Delete folder", true)]);
        // the places are among all the tabs, "All" first: Home is the third
        run(&mut r, "menu-item 1");
        run(&mut r, "folder-menu 1;menu-item 2");
        run(&mut r, "folder-menu 1;menu-item 3");
        assert_eq!(calls(&r), vec!["move 9 1", "move 9 3", "delete 9"]);
        // the first folder goes left of "All", which is not the main tab; the last tab has no way further
        run(&mut r, "folder-menu 0;menu-item 1");
        assert_eq!(calls(&r).last().map(String::as_str), Some("move 7 0"), "Work goes before All");
        run(&mut r, "folder-menu 2");
        assert!(!r.ui.menu.as_ref().unwrap().items[2].act.is_some(), "the last tab cannot go right");
        run(&mut r, "folder-menu 0;menu-item 0");
        assert!(r.ui.dialog.is_some());
        run(&mut r, "dialog-key esc;folder-menu 0;menu-item 0;dialog-type Office;dialog-key enter");
        assert_eq!(calls(&r).last().map(String::as_str), Some("rename 7 Office"), "the name is the dialog's answer");
        run(&mut r, "folder-menu all");
        let labels: Vec<_> = r.ui.menu.as_ref().unwrap().items.iter().map(|i| (i.label, i.act.is_some())).collect();
        assert_eq!(labels, vec![("Move left", false), ("Move right", true), ("New folder…", true)], "All moves as a folder's tab");
        run(&mut r, "menu-item 1");
        assert_eq!(calls(&r).last().map(String::as_str), Some("move all 1"));
        run(&mut r, "folder-menu all;menu-item 2;dialog-type Plain;dialog-key enter");
        assert_eq!(calls(&r).last().map(String::as_str), Some("create Plain []"));
        run(&mut r, "folder-move all right;folder-move all left");
        assert_eq!(calls(&r).last().map(String::as_str), Some("move all 1"), "All at the first place cannot go left: the right step only");
    }
    #[test]
    fn all_stands_where_the_registry_puts_it_and_its_menu_knows_the_ends() {
        let mut m = model(three());
        m.all_at = 2;
        let n = strip(&m, &state_with(None));
        let tabs = find(&n, strip_key().child_text("tabs")).expect("the tabs");
        assert_eq!(tabs.children.iter().map(|t| t.key).collect::<Vec<_>>(), vec![tab_key(7), tab_key(9), all_key(), tab_key(12)]);
        let acts = |items: Vec<Item>| items.iter().map(|i| i.act.is_some()).collect::<Vec<_>>();
        assert_eq!(acts(all_tab_items(&m, true, false)), [true, true, true]);
        m.all_at = 9;
        assert_eq!(acts(all_tab_items(&m, true, false)), [true, false, true], "past the folders is the last place");
        assert_eq!(acts(tab_items(&m, 7, true, false).unwrap())[1..3], [false, true], "Work stands first now");
        let n = strip(&m, &state_with(None));
        assert_eq!(find(&n, strip_key().child_text("tabs")).unwrap().children.last().map(|t| t.key), Some(all_key()));
    }
    #[test]
    fn every_action_is_a_step_of_the_script() {
        let mut r = rig(three());
        run(&mut r, "folder 1");
        assert_eq!(r.ui.state.folder, Some(9));
        run(&mut r, "folder all");
        assert_eq!(r.ui.state.folder, None);
        run(&mut r, "folder-new Fresh;folder-new-with 3 Mine;folder-rename 0 Job;folder-move 0 right;folder-delete 2;folder-put 1 4;folder-take 0 4");
        assert_eq!(calls(&r), vec!["create Fresh []", "create Mine [/p/3]", "rename 7 Job", "move 7 2", "delete 12", "in 9 /p/4 true", "in 7 /p/4 false"]);
        for bad in ["folder", "folder x", "folder-new", "folder-new-with 3", "folder-rename 1", "folder-move 1 up", "folder-put 1"] {
            assert!(parse_script(bad).is_err(), "{bad}");
        }
        assert!(matches!(parse_script("folder-menu all").unwrap().as_slice(), [crate::ui::ScriptAction::Folder(Step::Menu(None))]));
    }
    #[test]
    fn a_registry_that_may_not_be_written_dims_the_items_and_nothing_is_called() {
        let mut r = rig(three());
        r.ui.registry = Gate::default();
        run(&mut r, "folder-new Fresh;folder-delete 0");
        assert!(calls(&r).is_empty());
        run(&mut r, "folder-menu 0");
        assert!(r.ui.menu.as_ref().unwrap().items.iter().all(|i| i.act.is_none()));
    }
    #[test]
    fn a_finger_swiping_sideways_on_the_strip_scrolls_it_and_a_hold_on_a_tab_opens_its_menu() {
        use crate::ui::touch::Sample;
        use crate::wl::input::TouchPhase;
        let folders: Vec<Folder> = (0..14).map(|i| folder(100 + i, &format!("Folder number {i}"), &[i])).collect();
        let mut r = rig_sized(folders, 500);
        let tab = r.ui.laid.get(tab_key(101)).unwrap().rect;
        let (x, y) = (f64::from(tab.x + tab.w / 2), f64::from(tab.y + tab.h / 2));
        let now = std::time::Instant::now();
        let sample = |phase, x: f64, ms| Sample { id: 1, phase, x, y, time_ms: ms };
        r.ui.finger_event(sample(TouchPhase::Down, x, 0), now, &mut r.cx);
        for (k, dx) in [10.0, 30.0, 60.0].into_iter().enumerate() { r.ui.finger_event(sample(TouchPhase::Move, x - dx, 20 * (k as u32 + 1)), now, &mut r.cx); }
        r.ui.finger_event(sample(TouchPhase::Up, x - 60.0, 100), now, &mut r.cx);
        assert!(r.ui.state.tree.scroll.get(&strip_key()).copied().unwrap_or_default().x > 0, "the tabs followed the finger");
        assert_eq!(r.ui.state.folder, None, "a swipe chooses nothing");
        // a finger that stays: the menu of the tab, as the right button opens it
        let tab = r.ui.laid.get(tab_key(102)).unwrap().rect;
        let (x, y) = (f64::from(tab.x + tab.w / 2), f64::from(tab.y + tab.h / 2));
        r.ui.finger_event(Sample { id: 2, phase: TouchPhase::Down, x, y, time_ms: 1000 }, now, &mut r.cx);
        r.ui.touch_timer(now + crate::ui::touch::LONG_PRESS, &mut r.cx);
        assert_eq!(r.ui.menu.as_ref().map(|m| m.target), Some(Target::Folder(102)), "the hold opens the menu of the tab");
    }
    #[test]
    fn many_tabs_scroll_sideways_with_the_wheel_and_the_chosen_tab_is_always_in_view() {
        let folders: Vec<Folder> = (0..14).map(|i| folder(100 + i, &format!("Folder number {i}"), &[i])).collect();
        let mut r = rig_sized(folders, 500);
        let strip = r.ui.laid.get(strip_key()).unwrap().rect;
        let inside = |r: &Rig, id: u64| { let t = r.ui.laid.get(tab_key(id)).unwrap().rect; let s = r.ui.laid.get(strip_key()).unwrap().rect; t.x >= s.x && t.x + t.w <= s.x + s.w };
        assert!(inside(&r, 100) || r.ui.laid.get(tab_key(100)).is_some());
        assert!(!inside(&r, 113), "the last tab is past the edge");
        // the wheel's up and down move the strip, not the list under it
        let (x, y) = (f64::from(strip.x + 40), f64::from(strip.y + strip.h / 2));
        r.ui.event(InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: 3.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut r.cx);
        assert!(r.ui.state.tree.scroll.get(&strip_key()).copied().unwrap_or_default().x > 0, "the strip moved");
        // choosing the last tab (by the script, as by the keyboard) brings it into view
        run(&mut r, "folder 13");
        assert!(inside(&r, 113), "the chosen tab is in view");
        // and back to the first
        run(&mut r, "folder all");
        assert!(inside(&r, 100) || r.ui.laid.get(all_key()).is_some());
        let all = r.ui.laid.get(all_key()).unwrap().rect;
        assert!(all.x >= strip.x, "\"All\" is in view again");
    }
    /// The owner 6.12: a sideways scroll of two fingers over the project list (on a touchpad) steps the folder, one tab a
    /// touch until the fingers lift, to the right when it scrolls right; an up and down one with a little drift steps
    /// nothing and still scrolls the list; the detents of a tilted wheel step one by one; the ends stop it.
    #[test]
    fn a_sideways_scroll_over_the_list_steps_the_folder_once_a_touch() {
        let mut r = rig(three());
        let list = r.ui.laid.get(PROJECT_SCROLL).unwrap().rect;
        let (x, y) = (f64::from(list.x + 40), f64::from(list.y + 200));
        let pad = |r: &mut Rig, h: f64, v: f64| r.ui.event(InputEvent::Wheel { x, y, horizontal_steps: h / 15.0, vertical_steps: v / 15.0, horizontal_pixels: h, vertical_pixels: v }, &mut r.cx);
        let swipe = |r: &mut Rig, h: f64| { for _ in 0..30 { pad(r, h, 0.0); } r.ui.event(InputEvent::WheelStop, &mut r.cx); };
        assert_eq!(r.ui.state.folder, None);
        swipe(&mut r, 6.0);
        assert_eq!(r.ui.state.folder, Some(7), "one touch, one tab: \"All\" → Work, though the fingers went 180 points");
        assert!(r.ui.laid.get(project_key(15)).is_none(), "the list shows Work's projects");
        swipe(&mut r, 6.0);
        swipe(&mut r, 6.0);
        assert_eq!(r.ui.state.folder, Some(12), "a touch each: Home, Empty");
        swipe(&mut r, 6.0);
        assert_eq!(r.ui.state.folder, Some(12), "the last tab stays");
        swipe(&mut r, -6.0);
        assert_eq!(r.ui.state.folder, Some(9), "to the left: the tab before");
        // a short one steps nothing
        for _ in 0..5 { pad(&mut r, 6.0, 0.0); }
        r.ui.event(InputEvent::WheelStop, &mut r.cx);
        assert_eq!(r.ui.state.folder, Some(9), "30 points is not a swipe");
        // up and down with a drift sideways: the list scrolls, the tab stays
        run(&mut r, "folder all");
        for _ in 0..30 { pad(&mut r, 2.0, 6.0); }
        r.ui.event(InputEvent::WheelStop, &mut r.cx);
        assert_eq!(r.ui.state.folder, None, "an up and down scroll steps no tab");
        assert!(r.ui.state.tree.scroll.get(&PROJECT_SCROLL).is_some_and(|o| o.y > 0), "and it scrolled the list");
        // a tilted wheel: a detent a tab
        let tilt = |r: &mut Rig, steps: f64| r.ui.event(InputEvent::Wheel { x, y, horizontal_steps: steps, vertical_steps: 0.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut r.cx);
        tilt(&mut r, 1.0);
        tilt(&mut r, 1.0);
        assert_eq!(r.ui.state.folder, Some(9), "two detents, two tabs");
        tilt(&mut r, -1.0);
        assert_eq!(r.ui.state.folder, Some(7));
        // critic 6.12: parts of a detent left on the list do not add up after the pointer went elsewhere
        tilt(&mut r, 0.6);
        r.ui.event(InputEvent::PointerMove { x: 900.0, y: 300.0 }, &mut r.cx);
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        tilt(&mut r, 0.6);
        assert_eq!(r.ui.state.folder, Some(7), "0.6 and 0.6 with a trip between are no detent");
        tilt(&mut r, 0.6);
        assert_eq!(r.ui.state.folder, Some(9), "without one they are");
        // over the strip the sideways scroll stays the strip's: no tab is stepped
        let strip = r.ui.laid.get(strip_key()).unwrap().rect;
        let on_strip = (f64::from(strip.x + 40), f64::from(strip.y + strip.h / 2));
        for _ in 0..30 { r.ui.event(InputEvent::Wheel { x: on_strip.0, y: on_strip.1, horizontal_steps: 0.4, vertical_steps: 0.0, horizontal_pixels: 6.0, vertical_pixels: 0.0 }, &mut r.cx); }
        assert_eq!(r.ui.state.folder, Some(9), "the strip is no swipe's place");
    }
    /// The owner 6.12: on the touch screen one finger going sideways over the project list steps the folder at its lift
    /// (to the left: the next tab, as the picture viewer's); up and down it scrolls the list as before.
    #[test]
    fn a_finger_swiping_sideways_over_the_list_steps_the_folder() {
        use crate::ui::touch::Sample;
        use crate::wl::input::TouchPhase;
        let mut r = rig(three());
        let now = std::time::Instant::now();
        let list = r.ui.laid.get(PROJECT_SCROLL).unwrap().rect;
        let (x, y) = (f64::from(list.x + 120), f64::from(list.y + 200));
        let swipe = |r: &mut Rig, dx: f64, dy: f64, ms: u32| {
            r.ui.finger_event(Sample { id: 1, phase: TouchPhase::Down, x, y, time_ms: ms }, now, &mut r.cx);
            for k in 1..=3 { let f = f64::from(k) / 3.0; r.ui.finger_event(Sample { id: 1, phase: TouchPhase::Move, x: x + dx * f, y: y + dy * f, time_ms: ms + 20 * k }, now, &mut r.cx); }
            r.ui.finger_event(Sample { id: 1, phase: TouchPhase::Up, x: x + dx, y: y + dy, time_ms: ms + 300 }, now, &mut r.cx);
        };
        swipe(&mut r, -70.0, 8.0, 0);
        assert_eq!(r.ui.state.folder, Some(7), "to the left: the next tab");
        swipe(&mut r, -70.0, 0.0, 1000);
        assert_eq!(r.ui.state.folder, Some(9));
        swipe(&mut r, 70.0, -5.0, 2000);
        assert_eq!(r.ui.state.folder, Some(7), "to the right: the tab before");
        swipe(&mut r, -30.0, 0.0, 3000);
        assert_eq!(r.ui.state.folder, Some(7), "too short");
        swipe(&mut r, 10.0, -150.0, 4000);
        assert_eq!(r.ui.state.folder, Some(7), "up and down steps no tab");
        let scrolled = r.ui.state.tree.scroll.get(&PROJECT_SCROLL).map_or(0, |o| o.y);
        assert!(scrolled > 0, "it scrolls the list");
        // critic 6.12: a finger that starts a little sideways and then goes up scrolls the list after all
        r.ui.finger_event(Sample { id: 1, phase: TouchPhase::Down, x, y: y + 100.0, time_ms: 5000 }, now, &mut r.cx);
        r.ui.finger_event(Sample { id: 1, phase: TouchPhase::Move, x: x + 9.0, y: y + 99.0, time_ms: 5020 }, now, &mut r.cx);
        for k in 1..=5 { r.ui.finger_event(Sample { id: 1, phase: TouchPhase::Move, x: x + 9.0, y: y + 99.0 - 30.0 * f64::from(k), time_ms: 5020 + 20 * k }, now, &mut r.cx); }
        r.ui.finger_event(Sample { id: 1, phase: TouchPhase::Up, x: x + 9.0, y: y - 51.0, time_ms: 5400 }, now, &mut r.cx);
        assert_eq!(r.ui.state.folder, Some(7), "no tab");
        assert!(r.ui.state.tree.scroll.get(&PROJECT_SCROLL).map_or(0, |o| o.y) >= scrolled + 140, "the whole way up is scrolled");
    }
}
