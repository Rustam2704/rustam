//! "Icon…" of a project's menu: the old hub's icon chooser (`sidebar.rs`, `icon_picker`) — the search field "Search
//! icons or emoji", the pages "Icons" and "Emoji" of the old hub's sets (the same lists in the same order, the same
//! filter), the field "Paste an emoji and press Enter", "Image file…" and "Reset to initials".
//!
//! Who owns what:
//! - "the chooser is open, for this project": `IconPicker.open`, one field; the branch over the window is made from it
//!   at every rebuild (`icon_branch`), so there is no second copy to forget. It closes with Esc, a click outside, the
//!   window losing the keyboard, and a badge written;
//! - "the system's file chooser was asked for this project's picture": `IconPicker.waiting` (the request's number and
//!   the project's folder). It is apart from `open` on purpose: the file chooser takes the keyboard and the popup closes,
//!   as the old hub's popover did, and the answer still writes the badge (`picker.rs` hands it over by its number);
//! - the badge itself: the registry, through its one owner in the window (`Ui.registry`, `Sink::set_icon`); the list
//!   shows the new badge when the window's watch brings the new model. The right to write and the folder the pictures are
//!   copied to (`Gate::icons_dir`) are the gate's.
use std::path::{Path, PathBuf};
use rustam_client::portal::{Answer, Filter, Pattern, Request};
use rustam_edit::Editor;
use rustam_tree::{Align, Anchor, Behave, Color, Cursor, Edges, Fills, Flex, ImageSpec, Justify, Key, Kind, Leaf, Node, Overlay, Point, ScrollAxis, ScrollSpec, Side, Span, Stroke, TextSpec};
use super::Ui;
use super::icons;
use super::overview::{edit_key, edit_spans_with};
use super::view::project_key;
use super::widgets::{fixed, text_button};
use crate::app::{Cx, Pasted};
use crate::i18n::{tr, tr_key, trf};
use crate::wl::input::InputEvent;

// Verified with ls /usr/share/icons/Adwaita/symbolic/*/<name>.svg for every entry (81 found). — the old hub's set.
pub const PROJECT_ICONS: &[&str] = &[
    "folder-symbolic", "folder-projects-symbolic", "folder-documents-symbolic", "folder-download-symbolic",
    "folder-pictures-symbolic", "folder-music-symbolic", "folder-videos-symbolic", "folder-templates-symbolic",
    "user-home-symbolic", "user-desktop-symbolic", "user-bookmarks-symbolic", "document-new-symbolic",
    "document-open-symbolic", "document-save-symbolic", "document-edit-symbolic", "document-properties-symbolic",
    "document-print-symbolic", "text-x-generic-symbolic", "image-x-generic-symbolic", "audio-x-generic-symbolic",
    "video-x-generic-symbolic", "application-x-executable-symbolic", "applications-engineering-symbolic",
    "applications-games-symbolic", "applications-graphics-symbolic", "applications-multimedia-symbolic",
    "applications-science-symbolic", "applications-system-symbolic", "applications-utilities-symbolic",
    "computer-symbolic", "network-server-symbolic", "network-workgroup-symbolic", "drive-harddisk-symbolic",
    "drive-removable-media-symbolic", "camera-photo-symbolic", "camera-video-symbolic", "camera-web-symbolic",
    "audio-headphones-symbolic", "audio-input-microphone-symbolic", "media-playback-start-symbolic",
    "media-playback-pause-symbolic", "media-optical-symbolic", "mail-message-new-symbolic", "mail-read-symbolic",
    "mail-send-symbolic", "mail-attachment-symbolic", "bookmark-new-symbolic", "emblem-important-symbolic",
    "emblem-system-symbolic", "dialog-information-symbolic", "dialog-warning-symbolic", "dialog-question-symbolic",
    "help-about-symbolic", "help-browser-symbolic", "font-x-generic-symbolic", "font-select-symbolic",
    "insert-image-symbolic", "insert-link-symbolic", "insert-object-symbolic", "insert-text-symbolic",
    "edit-find-symbolic", "edit-copy-symbolic", "edit-paste-symbolic", "edit-undo-symbolic",
    "view-list-symbolic", "view-grid-symbolic", "view-refresh-symbolic", "system-search-symbolic",
    "system-run-symbolic", "system-file-manager-symbolic", "security-high-symbolic", "network-wireless-symbolic",
    "network-wired-symbolic", "weather-clear-symbolic", "weather-few-clouds-symbolic", "star-new-symbolic",
    "x-office-calendar-symbolic", "x-office-document-symbolic", "x-office-spreadsheet-symbolic",
    "x-office-presentation-symbolic", "package-x-generic-symbolic",
];
pub const PROJECT_EMOJI: &[(&str, &str)] = &[
    ("💻","laptop code"),("🖥️","desktop computer"),("⌨️","keyboard"),("🖱️","mouse"),
    ("🛠️","tools build"),("🔧","wrench fix"),("⚙️","gear settings"),("🧪","test science"),
    ("🔬","microscope research"),("🤖","robot ai"),("🧠","brain ideas"),("💡","idea light"),
    ("🚀","rocket launch"),("🛰️","satellite"),("🌐","web globe"),("📱","phone app"),
    ("📦","package"),("🗂️","files folder"),("📁","folder"),("📄","document"),
    ("📝","notes writing"),("📚","books study"),("📖","book read"),("🔖","bookmark"),
    ("📌","pin"),("📅","calendar"),("⏰","clock time"),("🗓️","schedule"),
    ("📊","chart data"),("📈","growth chart"),("🧮","math calculator"),("💰","money finance"),
    ("🎨","art design"),("🖌️","paint brush"),("📷","camera photo"),("🎬","movie video"),
    ("🎵","music"),("🎧","audio headphones"),("🎮","game controller"),("🕹️","joystick game"),
    ("🏠","home"),("🏢","office"),("🏗️","construction"),("🌱","plant growth"),
    ("🌳","tree"),("🌻","flower"),("⭐","star"),("🔥","fire"),
    ("⚡","lightning energy"),("☀️","sun"),("🌙","moon"),("☁️","cloud"),
    ("🐱","cat"),("🐶","dog"),("🦊","fox"),("🐻","bear"),
    ("🐼","panda"),("🐢","turtle"),("🦉","owl"),("🐙","octopus"),
    ("🦋","butterfly"),("🐝","bee"),("🐧","penguin"),("🐲","dragon"),
];

/// The texts of the old hub.
const SEARCH_PLACEHOLDER: &str = tr_key("Search icons or emoji");
const CUSTOM_PLACEHOLDER: &str = tr_key("Paste an emoji and press Enter");
/// The custom emoji field holds at most this many characters (`set_max_length(12)`).
const CUSTOM_MAX: usize = 12;
const NOT_LOCAL: &str = tr_key("Choose a local image file");
const READ_ONLY: &str = tr_key("Registry is read-only");
const NOT_IMAGE: &str = tr_key("Choose a PNG, SVG, or JPEG image");

/// The sizes of the old hub's popover: 12 px around, 8 between the parts, a grid of 8 per line in 390 x 310 with 4
/// between the buttons, 34 px icons.
const PAD: f32 = 12.0;
const GAP: f32 = 8.0;
const GRID_W: f32 = 390.0;
const GRID_H: f32 = 310.0;
const COLS: usize = 8;
const CELL_GAP: f32 = 4.0;
const ICON_PX: f32 = 34.0;
const EMOJI_PX: f32 = 24.0;
const LINE: f32 = 30.0;
const TAB_W: f32 = 80.0;
const WIDTH: f32 = GRID_W + 2.0 * PAD;
/// The least a button of the grid is wide: a window narrower than the popover takes fewer to a line.
const CELL_LEAST: f32 = 40.0;
/// The width of a button of the actions row (`Image file…`, `Reset to initials`) and the gap between them.
const ACTION_W: f32 = 150.0;
const ACTION_GAP: f32 = 6.0;

/// The sizes of the popover in a window `window` points wide: never wider than the window. The grid takes as many buttons
/// to a line as its width gives (8 of the old hub's in its own 390, fewer in a narrow window, the buttons at least
/// `CELL_LEAST`), and the two action buttons stand under each other where they do not fit side by side.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Metrics { width: f32, grid: f32, cols: usize, cell: f32, stacked: bool }
impl Metrics {
    fn of(window: f32) -> Self {
        let width = WIDTH.min(window.max(0.0));
        let grid = (width - 2.0 * PAD).max(0.0);
        let cols = (((grid + CELL_GAP) / (CELL_LEAST + CELL_GAP)).floor() as usize).clamp(1, COLS);
        let cell = (grid - CELL_GAP * (cols as f32 - 1.0)) / cols as f32;
        Self { width, grid, cols, cell, stacked: grid < 2.0 * ACTION_W + ACTION_GAP }
    }
    /// The popover's height: the actions are two lines where the buttons are stacked.
    fn height(&self) -> f32 {
        2.0 * PAD + 4.0 * LINE + GRID_H + 4.0 * GAP + if self.stacked { LINE + ACTION_GAP } else { 0.0 }
    }
}

/// The two pages of the grid (the old hub's stack and its switcher).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page { #[default] Icons, Emoji }
/// Which field has the keyboard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Field { #[default] Search, Custom }

/// The open chooser.
pub struct Popup { dir: PathBuf, at: Point, search: Editor, custom: Editor, field: Field, page: Page }
#[derive(Default)]
pub struct IconPicker { open: Option<Popup>, waiting: Option<(u64, PathBuf, rustam_client::portal::Owner)> }
impl IconPicker {
    pub fn is_open(&self) -> bool { self.open.is_some() }
    /// The file chooser's answer `id` is this chooser's.
    pub fn waits_for(&self, id: u64) -> bool { self.waiting.as_ref().is_some_and(|(w, _, _)| *w == id) }
}

/// One choice of a page: its value as the registry writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice { pub index: usize, pub value: String }
/// The choices of `page` the query keeps, in the set's order: the old hub's filter — the query trimmed and lowercased;
/// empty keeps all; otherwise the choice's keyword (an icon's name, an emoji's words) must hold it.
pub fn choices(page: Page, query: &str) -> Vec<Choice> {
    let q = query.trim().to_lowercase();
    let keep = |keyword: &str| q.is_empty() || keyword.to_lowercase().contains(&q);
    match page {
        Page::Icons => PROJECT_ICONS.iter().enumerate().filter(|(_, n)| keep(n)).map(|(index, n)| Choice { index, value: format!("icon:{n}") }).collect(),
        Page::Emoji => PROJECT_EMOJI.iter().enumerate().filter(|(_, (_, k))| keep(k)).map(|(index, (e, _))| Choice { index, value: format!("emoji:{e}") }).collect(),
    }
}

pub fn popup_key() -> Key { Key::from_text("icon-picker") }
pub fn search_key() -> Key { Key::from_text("icon-search") }
pub fn custom_key() -> Key { Key::from_text("icon-custom") }
pub fn grid_key() -> Key { Key::from_text("icon-grid") }
pub fn tab_key(page: Page) -> Key { Key::from_text("icon-tab").child_number(page as u64) }
pub fn cell_key(page: Page, index: usize) -> Key { Key::from_text("icon-cell").child_number(page as u64).child_number(index as u64) }
pub fn file_key() -> Key { Key::from_text("icon-file") }
pub fn reset_key() -> Key { Key::from_text("icon-reset") }

/// The file name of a picture copied for the project in `project`: the folder's name, its letters and digits kept
/// (lowercased), `-` and `_` kept, anything else `-`; with nothing left, "project". The old hub's rule.
pub fn base_name(project: &Path) -> String {
    let name = project.file_name().map(|v| v.to_string_lossy().into_owned()).unwrap_or_else(|| "project".into());
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' }).collect();
    let trimmed = name.trim_matches('-');
    if trimmed.is_empty() { "project".into() } else { trimmed.into() }
}
/// The kinds the old hub takes, by the file's extension (lowercased).
pub fn image_ext(source: &Path) -> Option<String> {
    let ext = source.extension().and_then(|v| v.to_str()).unwrap_or("").to_ascii_lowercase();
    ["png", "svg", "jpg", "jpeg"].contains(&ext.as_str()).then_some(ext)
}
/// The picture copied into `dir` as `<name>-<stamp>.<ext>`: written as `.<name>-<stamp>.<ext>.part` first and renamed
/// whole, so a badge never names half a file; a new name per pick, so the badge's value changes and the rows redraw.
pub fn copy_picture(dir: &Path, project: &Path, source: &Path, ext: &str, stamp: u128) -> std::io::Result<PathBuf> {
    let name = base_name(project);
    let target = dir.join(format!("{name}-{stamp}.{ext}"));
    let partial = dir.join(format!(".{name}-{stamp}.{ext}.part"));
    let copied = std::fs::create_dir_all(dir).and_then(|_| std::fs::copy(source, &partial)).and_then(|_| std::fs::rename(&partial, &target));
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    Ok(target)
}

/// A field of the popup: the label while it is empty and has no keyboard, the text and the caret otherwise.
fn field(key: Key, editor: &Editor, focused: bool, placeholder: &str, width: f32) -> Node { text_field(key, width, editor, focused, placeholder) }
/// The same field `width` wide: the search field of the other choosers of a row ("Move to project…").
pub(super) fn text_field(key: Key, width: f32, editor: &Editor, focused: bool, placeholder: &str) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = rustam_tree::AxisRule { rule: rustam_tree::SizeRule::Fill(1), min: None, max: Some(width) }; n.size.h = fixed(LINE);
    n.flex.align = Align::Center;
    n.style.radius = 5.0;
    n.style.padding = Edges { left: 7.0, top: 0.0, right: 7.0, bottom: 0.0 };
    n.style.fill = Some(Fills { normal: rustam_style::Role::Panel.color(), hover: Some(rustam_style::Role::TileHover.color()), pressed: None, disabled: None, selected: None });
    if focused { n.style.stroke = Some(Stroke { color: rustam_style::Role::Accent.color(), width: 1.0 }); }
    n.behave = Behave { click: true, hover: true, cursor: Cursor::Text, ..Behave::default() };
    // An empty field shows its label, with the caret before it while it has the keyboard (a GTK entry's placeholder).
    let (mut spans, caret) = if focused || !editor.text().is_empty() || editor.preedit().is_some() {
        let (spans, caret) = edit_spans_with(editor, 11.0, if focused { rustam_style::Role::Accent.color() } else { Color { r: 0, g: 0, b: 0, a: 0 } });
        (spans, Some(caret))
    } else { (Vec::new(), None) };
    if editor.text().is_empty() && editor.preedit().is_none() {
        spans.push(Span { text: placeholder.into(), color: rustam_style::Role::TextMuted.color(), size: 11.0, weight: 400, italic: false, image: None, family: None });
    }
    let mut body = Node::new(key.child_text("text"), Kind::Leaf(Leaf::Text(TextSpec { spans, wrap: false, ellipsis: true, caret, ..TextSpec::default() })));
    body.size.w = super::widgets::fill();
    n.children.push(body);
    n
}
/// `text_field` as a GTK search entry (the old hub's choosers' `gtk::SearchEntry`): the theme's magnifier before the
/// text and, while the field holds text, the clear icon at its right end (`clear_key`), whose click empties it. The field's
/// width does not change with the icon: only the text's room narrows.
pub(super) fn search_field(key: Key, width: f32, editor: &Editor, focused: bool, placeholder: &str) -> Node {
    let mut n = text_field(key, width, editor, focused, placeholder);
    search_icons(&mut n, key, !editor.text().is_empty());
    n
}
/// The search entry's icons put into the field `n` (keyed `key`): the magnifier first, the clear icon last when `filled`.
pub(super) fn search_icons(n: &mut Node, key: Key, filled: bool) {
    n.flex.gap = 6.0;
    n.children.insert(0, super::theme_icons::symbol(key.child_text("icon"), "system-search-symbolic", "⌕", rustam_style::Role::TextMuted.color()));
    if filled {
        let mut clear = super::theme_icons::symbol(clear_key(key), "edit-clear-symbolic", "✕", rustam_style::Role::TextMuted.color());
        clear.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(tr("Clear").into_owned()), ..Behave::default() };
        n.children.push(clear);
    }
}
/// The clear icon of the search field `field`.
pub fn clear_key(field: Key) -> Key { field.child_text("clear") }
fn tab(page: Page, label: &str, shown: Page) -> Node {
    let key = tab_key(page);
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fixed(TAB_W); n.size.h = fixed(LINE);
    n.flex = Flex { align: Align::Center, justify: Justify::Center, ..Flex::default() };
    n.style.radius = 5.0;
    n.style.fill = Some(Fills { normal: rustam_style::Role::Choice.color(), hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: Some(rustam_style::Role::Selected.color()) });
    n.behave = Behave { hover: true, click: true, selected: page == shown, cursor: Cursor::Arrow, ..Behave::default() };
    n.children.push(super::widgets::text(key.child_text("label"), label, rustam_style::Role::Text.color(), 13.0, false));
    n
}
fn cell(page: Page, choice: &Choice, cell: f32) -> Node {
    let key = cell_key(page, choice.index);
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fixed(cell); n.size.h = fixed(cell);
    n.flex = Flex { align: Align::Center, justify: Justify::Center, ..Flex::default() };
    n.style.radius = 5.0;
    n.style.fill = Some(Fills { normal: Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
    let side = if page == Page::Icons { ICON_PX } else { EMOJI_PX };
    let mut image = Node::new(key.child_text("image"), Kind::Leaf(Leaf::Image(ImageSpec { source: icons::grid_source(&choice.value), tint: None, round: false })));
    image.size.w = fixed(side); image.size.h = fixed(side);
    n.children.push(image);
    n
}
fn grid(page: Page, query: &str, m: Metrics) -> Node {
    let mut content = Node::new(grid_key().child_text("content"), Kind::Col);
    content.size.w = fixed(m.grid);
    content.flex.gap = CELL_GAP;
    for (i, line) in choices(page, query).chunks(m.cols).enumerate() {
        let mut row = Node::new(grid_key().child_text("line").child_number(i as u64), Kind::Row);
        row.size.w = fixed(m.grid); row.size.h = fixed(m.cell);
        row.flex.gap = CELL_GAP;
        row.children = line.iter().map(|c| cell(page, c, m.cell)).collect();
        content.children.push(row);
    }
    if content.children.is_empty() { content.children.push(super::move_picker::nothing_found(grid_key(), m.grid)); }
    let mut scroll = Node::new(grid_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
    scroll.size.w = fixed(m.grid); scroll.size.h = fixed(GRID_H);
    scroll.children.push(content);
    scroll
}
/// The popup over the window, under the project's row (the old hub's popover at the row).
fn branch(p: &Popup, window: f32) -> Node {
    let m = Metrics::of(window);
    let mut col = Node::new(popup_key(), Kind::Col);
    col.size.w = fixed(m.width); col.size.h = fixed(m.height());
    col.flex.gap = GAP;
    col.style.padding = Edges { left: PAD, top: PAD, right: PAD, bottom: PAD };
    col.style.radius = 8.0;
    col.style.fill = Some(Fills { normal: rustam_style::Role::Popup.color(), hover: None, pressed: None, disabled: None, selected: None });
    col.style.stroke = Some(Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 });
    col.overlay = Some(Overlay { anchor: Anchor::Point(p.at), min_width_of_anchor: false, prefer: Side::Below, modal: true });
    col.children.push(search_field(search_key(), m.grid, &p.search, p.field == Field::Search, &tr(SEARCH_PLACEHOLDER)));
    let mut tabs = Node::new(Key::from_text("icon-tabs"), Kind::Row);
    tabs.size.w = fixed(m.grid); tabs.size.h = fixed(LINE);
    tabs.flex = Flex { justify: Justify::Center, ..Flex::default() };
    tabs.children = vec![tab(Page::Icons, &tr("Icons"), p.page), tab(Page::Emoji, &tr("Emoji"), p.page)];
    col.children.push(tabs);
    col.children.push(grid(p.page, &p.search.text(), m));
    col.children.push(field(custom_key(), &p.custom, p.field == Field::Custom, &tr(CUSTOM_PLACEHOLDER), m.grid));
    // Side by side as the old hub's two buttons; one under the other, each as wide as the popover, where they do not fit.
    let mut actions = Node::new(Key::from_text("icon-actions"), if m.stacked { Kind::Col } else { Kind::Row });
    actions.size.w = fixed(m.grid); actions.size.h = fixed(if m.stacked { 2.0 * LINE + ACTION_GAP } else { LINE });
    actions.flex.gap = ACTION_GAP;
    for (key, label) in [(file_key(), tr("Image file…")), (reset_key(), tr("Reset to initials"))] {
        let mut b = text_button(key, &label);
        b.size.w = fixed(if m.stacked { m.grid } else { ACTION_W }); b.size.h = fixed(LINE);
        actions.children.push(b);
    }
    col.children.push(actions);
    col
}

/// A step of the script.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// `icon-open N`: the chooser of the N-th project of the list (from 0). It opens on the sample data too, to be
    /// looked at; a choice there is refused by the registry's owner with its reason.
    Open(usize),
    /// `icon-search TEXT` (`icon-search` alone empties the field).
    Search(String),
    /// `icon-page icons|emoji`.
    Page(Page),
    /// `icon-pick K`: the K-th choice (from 0) the shown page shows now.
    Pick(usize),
    /// `icon-emoji TEXT`: TEXT in the field "Paste an emoji…", then Enter.
    Emoji(String),
    /// `icon-reset`: "Reset to initials".
    Reset,
    /// `icon-file PATH`: as if the system's file chooser answered PATH.
    File(PathBuf),
    /// `icon-close`: Esc.
    Close,
}
/// The step of a script part, when it is one of the chooser's.
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let part = part.trim();
    let (word, rest) = part.split_once(' ').map_or((part, ""), |(w, r)| (w, r));
    let rest_trimmed = rest.trim();
    Some(match word {
        "icon-open" => rest_trimmed.parse().map(Step::Open).map_err(|_| format!("invalid project number: {rest_trimmed}")),
        "icon-search" => Ok(Step::Search(rest.to_owned())),
        "icon-page" => match rest_trimmed { "icons" => Ok(Step::Page(Page::Icons)), "emoji" => Ok(Step::Page(Page::Emoji)), other => Err(format!("invalid icon page: {other}")) },
        "icon-pick" => rest_trimmed.parse().map(Step::Pick).map_err(|_| format!("invalid choice number: {rest_trimmed}")),
        "icon-emoji" => Ok(Step::Emoji(rest_trimmed.to_owned())),
        "icon-reset" if rest_trimmed.is_empty() => Ok(Step::Reset),
        "icon-file" if !rest_trimmed.is_empty() => Ok(Step::File(rest_trimmed.into())),
        "icon-close" if rest_trimmed.is_empty() => Ok(Step::Close),
        _ => return None,
    })
}

fn first_line(text: &str) -> &str { text.split(['\r', '\n']).next().unwrap_or("") }

impl Ui {
    /// "Icon…" of the project `id`: the chooser opens under the row its menu was opened on (`row`: the project's first row
    /// or its second one under "All projects"; `None` or a row not laid out: its first row), the search field has the
    /// keyboard. Nothing opens for a project whose folder is not known. True when it opened.
    pub(super) fn icon_open(&mut self, id: u64, row: Option<Key>, cx: &mut Cx) -> bool { self.icon_open_for(id, row, false, cx) }
    /// `look`: the script's `icon-open` on data that may not be written (the sample's projects have no folder): the
    /// chooser opens to be looked at; every choice is refused by the registry's owner with its reason.
    fn icon_open_for(&mut self, id: u64, row: Option<Key>, look: bool, cx: &mut Cx) -> bool {
        let look = look && !self.registry_writable();
        let Some(dir) = self.model.projects.iter().find(|p| p.id == id).map(|p| p.dir.clone()).filter(|d| look || !d.as_os_str().is_empty()) else { return false };
        let row = row.filter(|&key| super::view::project_of_key(&self.model, key).is_some_and(|(of, _)| of == id) && self.laid.get(key).is_some()).unwrap_or(project_key(id));
        let at = self.laid.get(row).map_or(Point { x: self.state.viewport.w / 4, y: self.state.viewport.h / 8 }, |row| Point { x: row.rect.x, y: row.rect.y + row.rect.h });
        self.close_menu();
        self.end_edit(true, cx);
        self.search_blur();
        // The modal branch dims the window by default; this one does not (a popover).
        self.state.tree.set_overlay_dim(popup_key(), Color { r: 0, g: 0, b: 0, a: 0 });
        self.state.tree.scroll.remove(&grid_key());
        self.icon_picker.open = Some(Popup { dir, at, search: Editor::new(), custom: Editor::new(), field: Field::Search, page: Page::Icons });
        true
    }
    /// The chooser closes (true when it was open); the input method is let go.
    pub(super) fn icon_close(&mut self, cx: &mut Cx) -> bool {
        if self.icon_picker.open.take().is_none() { return false; }
        cx.ime(None);
        true
    }
    /// For `compose`: the popup when it is open.
    pub(super) fn icon_branch(&self) -> Option<Node> { self.icon_picker.open.as_ref().map(|p| branch(p, self.state.logical_width())) }
    /// The badge `icon` written for the project in `dir`; written, the chooser closes. An error is the old hub's
    /// message "Could not set icon: …" and the chooser stays.
    fn icon_apply(&mut self, dir: &Path, icon: Option<String>, cx: &mut Cx) -> bool {
        if self.registry_call(&tr("Could not set icon"), cx, |sink| sink.set_icon(dir, icon)) { self.icon_close(cx); }
        true
    }
    /// A click in the popup; `None` when the key is not one of its parts.
    /// The editor of the search field (`custom` false) or of the custom emoji field, and whether it has the keyboard, for the
    /// pointer (`field_mouse.rs`).
    pub(super) fn icon_field(&mut self, custom: bool) -> Option<(&mut Editor, bool)> {
        let p = self.icon_picker.open.as_mut()?;
        let focused = p.field == if custom { Field::Custom } else { Field::Search };
        Some((if custom { &mut p.custom } else { &mut p.search }, focused))
    }
    pub(super) fn icon_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        let p = self.icon_picker.open.as_mut()?;
        // The search field's clear icon: the field is emptied and takes the keyboard, the grid shows everything from its top.
        if key == clear_key(search_key()) {
            p.field = Field::Search;
            p.search.set_text("");
            self.state.tree.scroll.remove(&grid_key());
            return Some(true);
        }
        if key == search_key() || key == custom_key() {
            let field = if key == search_key() { Field::Search } else { Field::Custom };
            return Some(std::mem::replace(&mut p.field, field) != field);
        }
        if let Some(page) = [Page::Icons, Page::Emoji].into_iter().find(|pg| tab_key(*pg) == key) {
            if p.page == page { return Some(false); }
            p.page = page;
            self.state.tree.scroll.remove(&grid_key());
            return Some(true);
        }
        let dir = p.dir.clone();
        if key == reset_key() { return Some(self.icon_apply(&dir, None, cx)); }
        if key == file_key() { self.icon_ask_file(dir, cx); return Some(true); }
        let page = p.page;
        let choice = choices(page, &p.search.text()).into_iter().find(|c| cell_key(page, c.index) == key)?;
        Some(self.icon_apply(&dir, Some(choice.value), cx))
    }
    /// "Image file…": the system's file chooser (the old hub's title and filter); its answer comes to `icon_answer`.
    fn icon_ask_file(&mut self, dir: PathBuf, cx: &mut Cx) {
        let filter = Filter { name: tr("Images (PNG, SVG, JPEG)").into_owned(), patterns: ["image/png", "image/svg+xml", "image/jpeg"].into_iter().map(|m| Pattern::Mime(m.into())).collect() };
        match self.pick_ask(Request::file(&tr("Choose project icon"), None, vec![filter])) {
            // A request asked before is replaced: its owner's side goes, so its system window is closed.
            Some((id, owner)) => self.icon_picker.waiting = Some((id, dir, owner)),
            None => self.toast_error(tr("Could not open the file chooser: the window is not attached to its loop"), cx),
        }
    }
    /// The file chooser's answer to the request this chooser waits for (see `picker.rs`).
    pub(super) fn icon_answer(&mut self, answer: Answer, cx: &mut Cx) {
        let Some((_, dir, _)) = self.icon_picker.waiting.take() else { return };
        self.icon_file(&dir, answer, cx);
        self.rebuild(cx);
    }
    /// The old hub's steps after the file chooser: a cancel does nothing; a file that is not local, a registry that may
    /// not be written, a kind that is not PNG, SVG or JPEG, a copy that failed — each says its message; otherwise the
    /// picture is copied into the settings' `icons` and the badge `file:<copy>` is written.
    fn icon_file(&mut self, dir: &Path, answer: Answer, cx: &mut Cx) {
        let source = match answer {
            Answer::Cancelled => return,
            Answer::Failed(error) if error.starts_with("not a file URI") => return self.toast_error(tr(NOT_LOCAL), cx),
            Answer::Failed(error) => return self.toast_error(trf("Could not open the file chooser: {0}", &[&error]), cx),
            Answer::Chosen(path) => path,
        };
        let Some(icons) = self.registry.icons_dir().map(Path::to_path_buf).filter(|_| self.registry_writable()) else { return self.toast_error(tr(READ_ONLY), cx) };
        let Some(ext) = image_ext(&source) else { return self.toast_error(tr(NOT_IMAGE), cx) };
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        // A file of any size: copied on the registry's worker; its answer is `icon_copied` (at once without a loop).
        let project = dir.to_path_buf();
        self.registry.run_job(move || { let result = copy_picture(&icons, &project, &source, &ext, stamp).map_err(|e| e.to_string()); super::registry::Done::Copied { dir: project, result } });
        self.take_registry(cx);
    }
    /// The answer of the copy (`icon_file`): the badge `file:<copy>` is written, or "Could not copy image: …".
    pub(super) fn icon_copied(&mut self, dir: &Path, result: Result<PathBuf, String>, cx: &mut Cx) {
        match result {
            Ok(target) => { self.icon_apply(dir, Some(format!("file:{}", target.display())), cx); }
            Err(e) => self.toast_error(trf("Could not copy image: {0}", &[&e]), cx),
        }
    }
    /// Enter in the custom field: a value with no blank is written as an emoji (the old hub's rule).
    fn icon_custom_enter(&mut self, cx: &mut Cx) {
        let Some(p) = self.icon_picker.open.as_ref() else { return };
        let value = p.custom.text().trim().to_string();
        if value.is_empty() || value.chars().any(char::is_whitespace) { return; }
        let dir = p.dir.clone();
        self.icon_apply(&dir, Some(format!("emoji:{value}")), cx);
    }
    /// While the chooser is open it takes the keyboard and the input method whole: Esc closes it, Enter in the custom
    /// field writes the emoji, the rest edits the field that has the keyboard. The pointer goes to the tree (the modal
    /// branch: a click outside closes it). True when the event was taken.
    pub(super) fn icon_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        let Some(p) = self.icon_picker.open.as_mut() else { return false };
        let before = p.search.text();
        let custom_before = p.custom.text();
        let editor = match p.field { Field::Search => &mut p.search, Field::Custom => &mut p.custom };
        match ev {
            InputEvent::Key { keysym: 0xff1b, pressed: true, .. } => { self.icon_close(cx); self.rebuild(cx); return true; }
            InputEvent::Key { keysym: 0xff0d | 0xff8d, pressed: true, .. } => {
                if p.field == Field::Custom { self.icon_custom_enter(cx); }
                self.rebuild(cx);
                return true;
            }
            InputEvent::Key { keysym, unshifted, mods, text, pressed: true, .. } => { edit_key(editor, *keysym, *unshifted, *mods, text.as_deref(), false, cx); }
            InputEvent::Key { .. } => return true,
            InputEvent::Pasted { content: Pasted::Text(t), .. } => editor.insert(first_line(t)),
            InputEvent::Pasted { .. } => return true,
            InputEvent::Preedit { text, cursor } => { if text.is_empty() { editor.clear_preedit(); } else { editor.set_preedit(text, cursor.map(|c| c.0)); } }
            InputEvent::Commit(t) => editor.commit_preedit(first_line(t)),
            _ => return false,
        }
        if p.custom.text().chars().count() > CUSTOM_MAX { p.custom.set_text(&custom_before); }
        if p.search.text() != before { self.state.tree.scroll.remove(&grid_key()); }
        self.rebuild(cx);
        true
    }
    /// After every layout: the input method stands at the caret of the field that has the keyboard (`caret::ime_area`).
    /// The field keeps the scroll its text is drawn with (`caret::scroll`).
    pub(super) fn icon_ime(&mut self, cx: &mut Cx) {
        let Some(p) = self.icon_picker.open.as_mut() else { return };
        let (field, editor) = if p.field == Field::Search { (search_key(), &mut p.search) } else { (custom_key(), &mut p.custom) };
        if let Some(px) = super::caret::scroll(&self.root, &self.laid, field.child_text("text"), self.state.scale120, cx) { editor.set_scroll(px); }
        let Some(area) = super::caret::ime_area(&self.root, &self.laid, field.child_text("text"), self.state.scale120, cx) else { return };
        cx.ime(Some(area));
    }
    /// The script's steps.
    pub(super) fn script_icon(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let changed = match step {
            Step::Open(n) => match self.model.projects.get(n).map(|p| p.id) { Some(id) => self.icon_open_for(id, None, true, cx), None => false },
            Step::Close => self.icon_close(cx),
            Step::File(path) => {
                // The request it waits for is answered by it; with none, the open chooser's project.
                let dir = self.icon_picker.waiting.take().map(|(_, d, _)| d).or_else(|| self.icon_picker.open.as_ref().map(|p| p.dir.clone()));
                match dir { Some(dir) => { self.icon_file(&dir, Answer::Chosen(path), cx); true } None => false }
            }
            Step::Search(text) => match self.icon_picker.open.as_mut() {
                Some(p) => { p.field = Field::Search; p.search.set_text(&text); self.state.tree.scroll.remove(&grid_key()); true }
                None => false,
            },
            Step::Page(page) => match self.icon_picker.open.as_ref() { Some(_) => self.icon_click(tab_key(page), cx).unwrap_or(false), None => false },
            Step::Pick(k) => {
                let key = self.icon_picker.open.as_ref().and_then(|p| choices(p.page, &p.search.text()).get(k).map(|c| cell_key(p.page, c.index)));
                match key { Some(key) => self.icon_click(key, cx).unwrap_or(false), None => false }
            }
            Step::Emoji(text) => match self.icon_picker.open.as_mut() {
                Some(p) => { p.field = Field::Custom; p.custom.set_text(&text.chars().take(CUSTOM_MAX).collect::<String>()); self.icon_custom_enter(cx); true }
                None => false,
            },
            Step::Reset => self.icon_click(reset_key(), cx).unwrap_or(false),
        };
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use calloop::channel;
    use rustam_client::portal::{Answer, Pattern, Request};
    use super::*;
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::menu::item_key;
    use super::super::registry::{Gate, Sink};
    use super::super::{ScriptAction, parse_script};
    use crate::app::Content;

    type Calls = Rc<RefCell<Vec<(PathBuf, Option<String>)>>>;
    /// The registry replaced by a record of the badges written.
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
        fn move_session(&mut self, _: &str, _: &Path, _: &[String]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn apply_generated_summary(&mut self, _: &Path, _: &str, _: &str) -> io::Result<bool> { Ok(false) }
        fn set_claude_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>> { Ok(Vec::new()) }
        fn registration_blocker(&mut self, _: &Path) -> Option<String> { None }
        fn register_project(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
        fn set_icon(&mut self, p: &Path, icon: Option<String>) -> io::Result<()> { self.0.borrow_mut().push((p.to_path_buf(), icon)); Ok(()) }
        fn touch_opened(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
    }
    /// A window with the right to write: the badges go to the record, the pictures to `icons` of the test's folder.
    fn writable(name: &str) -> (Rig, Calls, PathBuf) {
        let mut r = rig(name);
        let calls = Calls::default();
        let sink = calls.clone();
        let icons = r.dir.parent().unwrap().join("icons");
        r.ui.registry = Gate::granted(Box::new(move || Ok(Box::new(Rec(sink.clone())) as Box<dyn Sink>))).with_icons(icons.clone());
        r.ui.rebuild(&mut r.cx);
        (r, calls, icons)
    }
    fn run(r: &mut Rig, line: &str) { for a in parse_script(line).unwrap() { r.ui.run_script(a, &mut r.cx); } }
    /// The last message: the ones before it are dismissed (a message waits while another is shown).
    fn toast(r: &mut Rig) -> Option<String> {
        while r.ui.toasts.waiting() > 0 { r.ui.toasts.dismiss(std::time::Instant::now()); }
        r.ui.toasts.current().map(|(t, _)| t.to_owned())
    }
    fn open(r: &Rig) -> bool { r.ui.icon_picker.is_open() }

    #[test]
    fn icon_works_only_with_the_right_to_write_and_opens_the_chooser_under_the_row() {
        let mut r = rig("icon-right");
        run(&mut r, "menu project 0");
        assert!(r.ui.laid.get(item_key(3)).is_some_and(|i| i.behave.disabled), "sample data: Icon… is dimmed");
        run(&mut r, "menu-item 3");
        assert!(!open(&r), "a dimmed item opens nothing");
        let (mut r, _, _) = writable("icon-right-w");
        run(&mut r, "menu project 0");
        assert!(r.ui.laid.get(item_key(3)).is_some_and(|i| !i.behave.disabled));
        run(&mut r, "menu-item 3");
        assert!(open(&r) && r.ui.menu.is_none(), "the menu gave way to the chooser");
        let row = r.ui.laid.get(project_key(0)).unwrap().rect;
        let popup = r.ui.laid.get(popup_key()).expect("the chooser is laid out").rect;
        assert!(popup.y >= row.y + row.h - 1 || popup.y + popup.h <= row.y + 1, "under the row (or over it at the bottom edge): {popup:?} {row:?}");
        assert!(r.ui.laid.get(cell_key(Page::Icons, 0)).is_some() && r.ui.laid.get(reset_key()).is_some() && r.ui.laid.get(file_key()).is_some());
        // The keyboard is the search field's; Esc closes.
        for c in "zz".chars() { r.ui.event(InputEvent::Key { raw: 3, keysym: c as u32, unshifted: c as u32, base: c as u32, keypad: false, text: Some(c.to_string()), mods: Default::default(), pressed: true, repeat: false }, &mut r.cx); }
        assert_eq!(r.ui.icon_picker.open.as_ref().unwrap().search.text(), "zz");
        r.ui.event(InputEvent::Key { raw: 4, keysym: 0xff1b, unshifted: 0xff1b, base: 0xff1b, keypad: false, text: None, mods: Default::default(), pressed: true, repeat: false }, &mut r.cx);
        assert!(!open(&r) && !r.cx.take_quit());
    }
    /// RU-109 (3): a pinned project stands twice; Icon… from its row under "All projects" opens the chooser by that row,
    /// not by its first one.
    #[test]
    fn icon_from_the_second_row_opens_the_chooser_by_that_row() {
        let (mut r, _, _) = writable("icon-second-row");
        r.ui.model.projects.truncate(3);
        for (i, p) in r.ui.model.projects.iter_mut().enumerate() { p.pinned = i == 0; }
        r.ui.rebuild(&mut r.cx);
        let id = r.ui.model.projects[0].id;
        let second = super::super::view::project_all_key(id);
        let (first_row, row) = (r.ui.laid.get(project_key(id)).expect("the first row").rect, r.ui.laid.get(second).expect("the row under All projects").rect);
        assert!(row.y > first_row.y + first_row.h, "two rows apart: {first_row:?} {row:?}");
        assert!(r.ui.open_menu(second, Point { x: row.x + 10, y: row.y + 10 }));
        r.ui.rebuild(&mut r.cx);
        run(&mut r, "menu-item 3");
        assert!(open(&r), "Icon… opened the chooser");
        let popup = r.ui.laid.get(popup_key()).expect("the chooser is laid out").rect;
        assert!(popup.y >= row.y + row.h - 1 || popup.y + popup.h <= row.y + 1, "by the row the menu was opened on: {popup:?} {row:?}");
        assert!(popup.y + popup.h <= first_row.y || popup.y >= row.y, "not by the first row: {popup:?} {first_row:?}");
    }
    #[test]
    fn the_search_narrows_the_grid_by_the_old_rule() {
        assert_eq!(choices(Page::Icons, "").len(), 81);
        assert_eq!(choices(Page::Emoji, "").len(), 64);
        let folders: Vec<String> = choices(Page::Icons, "  FOLDER-").into_iter().map(|c| c.value).collect();
        assert_eq!(folders.len(), 8, "{folders:?}");
        assert_eq!(folders[0], "icon:folder-symbolic", "the set's order");
        let fire: Vec<String> = choices(Page::Emoji, "fire").into_iter().map(|c| c.value).collect();
        assert_eq!(fire, ["emoji:🔥"]);
        assert_eq!(choices(Page::Emoji, "game").into_iter().map(|c| c.value).collect::<Vec<_>>(), ["emoji:🎮", "emoji:🕹️"], "the words of an emoji");
        assert!(choices(Page::Emoji, "🔥").is_empty(), "the emoji itself is not a keyword");
        let mut r = rig("icon-search");
        run(&mut r, "icon-open 0;icon-search camera");
        assert!(r.ui.laid.get(cell_key(Page::Icons, 34)).is_some() && r.ui.laid.get(cell_key(Page::Icons, 0)).is_none(), "camera-photo shown, folder hidden");
        run(&mut r, "icon-page emoji");
        assert!(r.ui.laid.get(cell_key(Page::Emoji, 34)).is_some() && r.ui.laid.get(cell_key(Page::Icons, 34)).is_none(), "the emoji page with its own filter");
        assert!(r.ui.laid.get(grid_key().child_text("none")).is_none());
        run(&mut r, "icon-search zzqqxx");
        assert!(r.ui.laid.get(grid_key().child_text("none")).is_some(), "\"Nothing found\" instead of an empty grid");
    }
    #[test]
    fn a_named_icon_an_emoji_a_custom_emoji_and_reset_are_written_and_the_chooser_closes() {
        let (mut r, calls, _) = writable("icon-pick");
        let dir = r.dir.clone();
        run(&mut r, "icon-open 0;icon-search camera;icon-pick 0");
        assert!(!open(&r), "written: closed");
        run(&mut r, "icon-open 0");
        click(&mut r, tab_key(Page::Emoji));
        click(&mut r, cell_key(Page::Emoji, 2));
        run(&mut r, "icon-open 0;icon-page emoji;icon-search fox;icon-pick 0");
        run(&mut r, "icon-open 0;icon-emoji has space;icon-emoji 🦀");
        run(&mut r, "icon-open 0;icon-reset");
        assert_eq!(*calls.borrow(), vec![
            (dir.clone(), Some("icon:camera-photo-symbolic".into())),
            (dir.clone(), Some("emoji:⌨️".into())),
            (dir.clone(), Some("emoji:🦊".into())),
            (dir.clone(), Some("emoji:🦀".into())),
            (dir, None),
        ], "a value with a blank is not written");
        assert!(!open(&r));
    }
    #[test]
    fn on_the_sample_data_the_chooser_opens_to_look_and_a_choice_says_why_it_is_refused() {
        let mut r = rig("icon-sample");
        run(&mut r, "icon-open 0;icon-pick 0");
        assert!(open(&r), "refused: the chooser stays");
        assert_eq!(toast(&mut r).as_deref(), Some("Could not set icon: sample data"));
        run(&mut r, "icon-file /tmp/x.png");
        assert_eq!(toast(&mut r).as_deref(), Some("Registry is read-only"));
    }
    #[test]
    fn an_image_file_is_copied_into_the_icons_folder_and_its_copy_written() {
        let (mut r, calls, icons) = writable("icon-file");
        let (tx, _loop) = channel::channel();
        r.ui.picker.tx = Some(tx);
        let asked: Rc<RefCell<Vec<(Request, u64)>>> = Rc::default();
        let log = asked.clone();
        r.ui.link.hooks.pick = Box::new(move |request, reply| log.borrow_mut().push((request, reply.id())));
        let source = r.dir.parent().unwrap().join("My Pic.PNG");
        std::fs::write(&source, b"picture").unwrap();
        run(&mut r, "icon-open 0");
        click(&mut r, file_key());
        let (request, id) = asked.borrow().last().cloned().expect("the chooser was asked");
        assert_eq!((request.title.as_str(), request.folder, request.filters.len()), ("Choose project icon", false, 1));
        assert_eq!(request.filters[0].name, "Images (PNG, SVG, JPEG)");
        assert_eq!(request.filters[0].patterns, ["image/png", "image/svg+xml", "image/jpeg"].map(|m| Pattern::Mime(m.into())));
        // The file chooser takes the keyboard: the popup closes, the answer still writes the badge.
        r.ui.event(InputEvent::KeyboardFocus(false), &mut r.cx);
        assert!(!open(&r));
        r.ui.picked(id, Answer::Chosen(source.clone()), &mut r.cx);
        let written = calls.borrow().last().cloned().expect("a badge was written");
        let value = written.1.expect("a file badge");
        let copy = PathBuf::from(value.strip_prefix("file:").expect("file:"));
        assert_eq!(copy.parent(), Some(icons.as_path()));
        let name = copy.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("p-") && name.ends_with(".png"), "{name}");
        assert_eq!(std::fs::read(&copy).unwrap(), b"picture");
        assert!(std::fs::read_dir(&icons).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".part")), "no half file is left");
        assert!(!r.ui.icon_picker.waits_for(id), "answered");
        r.ui.picked(id, Answer::Chosen(source), &mut r.cx);
        assert_eq!(calls.borrow().len(), 1, "a second answer to the same request writes nothing");
    }
    #[test]
    fn each_of_the_four_file_errors_says_the_old_hubs_text() {
        let (mut r, calls, icons) = writable("icon-errors");
        let text = r.dir.parent().unwrap().join("notes.txt");
        std::fs::write(&text, b"x").unwrap();
        run(&mut r, "icon-open 0");
        r.ui.icon_file(&r.dir.clone(), Answer::Failed("not a file URI: https://x/y.png".into()), &mut r.cx);
        assert_eq!(toast(&mut r).as_deref(), Some("Choose a local image file"));
        run(&mut r, &format!("icon-file {}", text.display()));
        assert_eq!(toast(&mut r).as_deref(), Some("Choose a PNG, SVG, or JPEG image"));
        // The folder of the pictures is a file: the copy fails.
        std::fs::write(&icons, b"in the way").unwrap();
        let png = r.dir.parent().unwrap().join("a.png");
        std::fs::write(&png, b"x").unwrap();
        run(&mut r, &format!("icon-file {}", png.display()));
        assert!(toast(&mut r).is_some_and(|t| t.starts_with("Could not copy image: ")), "{:?}", toast(&mut r));
        assert!(calls.borrow().is_empty());
        r.ui.registry = Gate::off("the reason");
        run(&mut r, &format!("icon-file {}", png.display()));
        assert_eq!(toast(&mut r).as_deref(), Some("Registry is read-only"));
        std::fs::remove_file(&icons).unwrap();
        let mut cancelled = rig("icon-cancel");
        cancelled.ui.icon_file(&PathBuf::from("/p"), Answer::Cancelled, &mut cancelled.cx);
        assert_eq!(toast(&mut cancelled), None, "a cancel says nothing");
    }
    /// The chooser is never wider than the window: the grid takes as many buttons to a line as its width gives (8 in the
    /// old hub's 390, 4 at 200 points), the action buttons stand under each other where they do not fit side by side, and
    /// nothing of it, the grid's lines and the buttons, passes the window's edge.
    #[test]
    fn the_chooser_is_never_wider_than_the_window_and_the_grid_takes_the_columns_its_width_gives() {
        assert_eq!([1500.0, 414.0, 350.0, 300.0, 200.0].map(|w| Metrics::of(w).cols), [8, 8, 7, 6, 4]);
        assert_eq!([1500.0, 414.0, 350.0, 300.0, 200.0].map(|w| Metrics::of(w).stacked), [false, false, false, true, true]);
        assert!(Metrics::of(200.0).cell >= CELL_LEAST && Metrics::of(200.0).width <= 200.0);
        let (mut r, _, _) = writable("icon-narrow");
        for w in [1500, 500, 350, 200] {
            r.ui.resize(crate::app::Size { w, h: 900 }, 120, &mut r.cx);
            run(&mut r, "icon-open 0");
            let m = Metrics::of(w as f32);
            let at = r.ui.laid.index[&popup_key()];
            let under = |mut i: usize| loop { if i == at { break true; } match r.ui.laid.items[i].parent { Some(p) => i = p, None => break false } };
            let popup = r.ui.laid.items[at].rect;
            assert!(popup.w <= w as i32 && popup.x >= 0 && popup.right() <= w as i32, "at {w}: the chooser {popup:?} is inside the window");
            let outside: Vec<_> = r.ui.laid.items.iter().enumerate().filter(|(n, i)| under(*n) && i.rect.w > 0 && (i.rect.x < 0 || i.rect.right() > w as i32)).map(|(_, i)| (i.key, i.rect)).collect();
            assert!(outside.is_empty(), "at {w}: past the window's edge: {outside:?}");
            let line = r.ui.laid.get(grid_key().child_text("line").child_number(0)).expect("the grid's first line").rect;
            let first = r.ui.laid.items.iter().filter(|i| i.rect.y == line.y && i.key != grid_key().child_text("line").child_number(0) && i.rect.h == line.h && i.rect.w > 0 && i.rect.x >= line.x && i.rect.right() <= line.right()).count();
            assert!(first >= m.cols, "at {w}: {} buttons stand on the first line of the grid, {} to a line", first, m.cols);
            assert_eq!(r.ui.laid.get(cell_key(Page::Icons, m.cols)).map(|i| i.rect.y > line.y), Some(true), "at {w}: the next button is on the next line");
            // The two buttons of the actions row: side by side where they fit, one under the other where they do not.
            let (file, reset) = (r.ui.laid.get(file_key()).unwrap().rect, r.ui.laid.get(reset_key()).unwrap().rect);
            assert_eq!(file.y == reset.y, !m.stacked, "at {w}: {file:?} {reset:?}");
            run(&mut r, "icon-close");
        }
    }
    #[test]
    fn the_names_of_the_copies_follow_the_old_rule() {
        assert_eq!(base_name(Path::new("/w/Dr Manhattan.v2")), "dr-manhattan-v2");
        assert_eq!(base_name(Path::new("/w/мой")), "project");
        assert_eq!(base_name(Path::new("/w/a_b-C")), "a_b-c");
        assert_eq!(image_ext(Path::new("/x/a.JPEG")).as_deref(), Some("jpeg"));
        assert_eq!(image_ext(Path::new("/x/a.gif")), None);
        assert_eq!(image_ext(Path::new("/x/a")), None);
    }
    #[test]
    fn the_script_steps_parse() {
        let steps = parse_script("icon-open 2;icon-search Camera Web;icon-page emoji;icon-pick 3;icon-emoji 🦀;icon-reset;icon-file /a b.png;icon-close;icon-search").unwrap();
        let steps: Vec<Step> = steps.into_iter().map(|s| match s { ScriptAction::Icon(step) => step, other => panic!("{other:?}") }).collect();
        assert_eq!(steps, vec![Step::Open(2), Step::Search("Camera Web".into()), Step::Page(Page::Emoji), Step::Pick(3), Step::Emoji("🦀".into()), Step::Reset, Step::File("/a b.png".into()), Step::Close, Step::Search(String::new())]);
        assert!(parse_script("icon-open x").is_err() && parse_script("icon-page other").is_err() && parse_script("icon-file").is_err());
    }
}
