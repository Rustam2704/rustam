use rustam_tree::{Align, AnimSpec, AxisRule, Behave, Color, Cursor, Edges, Fills, Flex, ImageSource, Justify, ImageSpec, Key, Kind, Leaf, Node, ScrollAxis, ScrollSpec, SizeRule, Span, Stroke, TextSpec, visible_range};
use super::model::Status;
use super::text::rgba;

pub const BG: Color = Color { r: 0, g: 0, b: 0, a: 255 };
pub const PANEL_BG: Color = Color { r: 14, g: 17, b: 20, a: 255 };
/// The accent of the old hub (`style.css`: selected row, suggested button, usage bar: `#1ba7e9`).
pub const ACCENT: Color = Color { r: 0x1b, g: 0xa7, b: 0xe9, a: 255 };
/// The ring of the focus the keyboard walk shows (libadwaita's `:focus-visible` of a row, a button, an entry: an outline
/// `2px`, `color-mix(in srgb, var(--accent-color) 50%, transparent)`, offset `-2px`, so inside the node's edge): the
/// accent at half its opacity.
pub const FOCUS_RING: Stroke = Stroke { color: Color { a: 128, ..ACCENT }, width: 2.0 };
/// The ring on a node filled with the accent (the chosen project's row): libadwaita's ring on a coloured ground (its OSD
/// `$osd_focus_ring_color`, white), inside the edge, at 85 % so it reads on the light accent (p-crit4 C1: the accent's
/// half-opaque ring 1 px out of the fill was hardly seen on the dark column).
pub const FOCUS_RING_ON_ACCENT: Stroke = Stroke { color: Color { r: 255, g: 255, b: 255, a: 217 }, width: 2.0 };
/// The text of the old hub's window (`style.css`: `window { color: #d8d8d8 }`).
pub const TEXT: Color = Color { r: 0xd8, g: 0xd8, b: 0xd8, a: 255 };
/// The dimmed text of the old hub (`style.css`: `.dim-label`, `.section-title { color: #8a8a8a }`).
pub const MUTED: Color = Color { r: 0x8a, g: 0x8a, b: 0x8a, a: 255 };
const CLEAR: Color = Color { r: 0, g: 0, b: 0, a: 0 };
/// The fill of a button, a menu item or a list choice under the pointer.
pub const HOVER: Color = Color { r: 28, g: 50, b: 62, a: 255 };
/// The fill of a pressed button, menu item or list choice (and of a chosen one in a dialog's list).
pub const PRESSED: Color = Color { r: 20, g: 65, b: 87, a: 255 };
/// The one-pixel edge of the popups, the fields and the dialogs' buttons.
pub const EDGE: Color = Color { r: 58, g: 66, b: 73, a: 255 };
/// The ground of the popups: the menus, the usage and account panels, the pickers, the dialogs.
pub const POPUP_BG: Color = Color { r: 24, g: 29, b: 33, a: 255 };
/// The red of an error and of a dangerous item.
pub const DANGER: Color = Color { r: 240, g: 106, b: 96, a: 255 };
/// The fill of a selected row, a chosen choice and the account plate.
pub const SELECTED: Color = Color { r: 13, g: 52, b: 73, a: 255 };
/// The ground under the selected text of a field with the keyboard. The old hub runs libadwaita (1.10, `ForceDark`, no
/// selection colours of its own in `style.css`): `selection:focus-within { background-color: color-mix(in srgb,
/// var(--accent-bg-color) 30%, transparent) }`, the accent "blue" `#3584e4`; the text keeps its colour (`color: transparent`).
pub const SELECTION_BG: Color = Color { r: 0x35, g: 0x84, b: 0xe4, a: 77 };
/// The same without the keyboard: `selection { background-color: color-mix(in srgb, var(--view-fg-color) 10%, transparent) }`,
/// the dark view's text `#ffffff`.
pub const SELECTION_BG_BACKDROP: Color = Color { r: 255, g: 255, b: 255, a: 26 };
/// The fill of a pressed list row and of the pressed account plate.
pub const ROW_PRESSED: Color = Color { r: 24, g: 58, b: 75, a: 255 };
/// The ground of a choice that is not chosen (the reader's tool buttons, the pickers' tiles).
pub const CHOICE_BG: Color = Color { r: 18, g: 28, b: 34, a: 255 };
/// The ground of a dialog's button.
pub const BUTTON_BG: Color = Color { r: 30, g: 38, b: 44, a: 255 };
/// The fill of a chosen dialog choice under the pointer.
pub const CHOSEN_HOVER: Color = Color { r: 24, g: 76, b: 102, a: 255 };
/// The ground of a dialog's dangerous button, plain, under the pointer and pressed.
pub const DANGER_BG: Color = Color { r: 78, g: 32, b: 32, a: 255 };
pub const DANGER_HOVER: Color = Color { r: 104, g: 40, b: 38, a: 255 };
pub const DANGER_PRESSED: Color = Color { r: 130, g: 48, b: 44, a: 255 };
/// The height of a row of the lists (projects, sessions, the rail) and of an icon button.
pub const ROW_H: f32 = 40.0;
/// The height of a section head of the lists (`section_header`).
pub const HEAD_H: f32 = 48.0;
/// The height of the head of a column (the project and session columns' tops with their "+").
pub const TOP_H: f32 = 52.0;

pub fn fixed(n: f32) -> AxisRule { AxisRule::new(SizeRule::Fixed(n)) }
pub fn fill() -> AxisRule { AxisRule::new(SizeRule::Fill(1)) }
pub fn text(key: Key, value: impl Into<String>, color: Color, size: f32, ellipsis: bool) -> Node {
    let mut n = Node::new(key, Kind::Leaf(Leaf::Text(TextSpec { spans: vec![Span::plain(value, color, size)], ellipsis, ..TextSpec::default() })));
    if ellipsis { n.size.w = fill(); }
    n
}
pub fn panel(key: Key, width: Option<f32>, children: Vec<Node>) -> Node {
    let mut n = Node::new(key, Kind::Col);
    n.size.w = width.map_or_else(fill, fixed);
    n.size.h = fill();
    n.style.fill = Some(Fills { normal: PANEL_BG, hover: None, pressed: None, disabled: None, selected: None });
    n.children = children;
    n
}
/// The strip between two columns: one line on its left edge, the rest is what the pointer takes to drag it.
pub fn divider(key: Key) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fixed(super::columns::DIVIDER); n.size.h = fill();
    n.behave = Behave { drag: true, cursor: Cursor::ResizeHorizontal, ..Behave::default() };
    let mut line = Node::new(key.child_text("line"), Kind::Col);
    line.size.w = fixed(1.0); line.size.h = fill();
    line.style.fill = Some(Fills { normal: rgba(40, 45, 50), hover: None, pressed: None, disabled: None, selected: None });
    n.children.push(line); n
}
pub fn icon_button(key: Key, label: &str) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fixed(40.0); n.size.h = fixed(ROW_H);
    n.flex.align = Align::Center;
    n.style.radius = 6.0;
    n.style.fill = Some(Fills { normal: CLEAR, hover: Some(HOVER), pressed: Some(PRESSED), disabled: None, selected: None });
    // A button is a stop of the keyboard walk, as a GtkButton is focusable (a dimmed one is passed over).
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tab_stop: true, tooltip: Some(label.into()), ..Behave::default() };
    n.children.push(text(key.child_text("label"), label, TEXT, 13.0, false)); n
}
/// The space on either side of a labelled button's label (`fit_label`).
pub const LABEL_PAD_X: f32 = 12.0;
/// A labelled button at least `least` wide and otherwise as wide as its label with `PAD_X` on either side: a longer word
/// (the label in another language, `crate::i18n`) widens the button instead of being cut at its edge.
pub fn fit_label(mut button: Node, least: f32) -> Node {
    button.size.w = AxisRule { rule: SizeRule::Content, min: Some(least), max: None };
    button.style.padding.left = LABEL_PAD_X; button.style.padding.right = LABEL_PAD_X;
    button
}
/// A labelled button for the work area (the icon button is a 40 px square).
pub fn text_button(key: Key, label: &str) -> Node {
    let mut n = icon_button(key, label);
    n.size.w = fixed(170.0); n.style.padding.left = 12.0;
    n.style.fill = Some(Fills { normal: rgba(18, 28, 34), hover: Some(HOVER), pressed: Some(PRESSED), disabled: None, selected: None });
    n.behave.tooltip = None;
    n
}
/// The fill of a button that opens and closes something (the bar's «Questions» and «Reports»): on — the look of a chosen
/// choice, as a pressed toggle (`dialog::choice`) — exactly while what it opens is shown; off, a text button's. A "new"
/// mark of the button is its own (a dot, a count) and does not change this.
pub fn toggle_fill(on: bool) -> Fills {
    if on { Fills { normal: PRESSED, hover: Some(CHOSEN_HOVER), pressed: Some(PRESSED), disabled: None, selected: None } }
    else { Fills { normal: CHOICE_BG, hover: Some(HOVER), pressed: Some(PRESSED), disabled: None, selected: None } }
}
/// The side of a section band's picture (the old hub's `SECTION_PX`).
pub const SECTION_PX: f32 = 44.0;
/// The band of a project section (Pinned, Recent, All projects), the same node in the full list and in the rail: the
/// old hub's `section-band` row (`sidebar.rs:658-681`, `375-387`): `HEAD_H` tall, the section's picture centred in it,
/// no words (the name is the tooltip); the whole band folds the section.
pub fn section_band(key: Key, section: super::icons::Section, name: &str) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(HEAD_H);
    n.flex = Flex { align: Align::Center, justify: Justify::Center, ..Flex::default() };
    // `.section-band { background-color: #161616 }`, `#242424` under the pointer.
    n.style.fill = Some(Fills { normal: rgba(22, 22, 22), hover: Some(rgba(0x24, 0x24, 0x24)), pressed: None, disabled: None, selected: None });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(name.into()), ..Behave::default() };
    let mut picture = Node::new(key.child_text("picture"), Kind::Leaf(Leaf::Image(ImageSpec { source: section.source(), tint: None, round: false })));
    picture.size.w = fixed(SECTION_PX); picture.size.h = fixed(SECTION_PX);
    n.children.push(picture);
    n
}
pub fn status_color(status: Status) -> Color {
    match status { Status::Working => rgba(232, 197, 71), Status::Blocked => rgba(240, 138, 60), Status::Done => rgba(82, 200, 120), Status::Gone => rgba(105, 111, 117), Status::Idle => rgba(27, 167, 233) }
}
fn rail_row(key: Key, title: &str, selected: bool) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(ROW_H);
    n.flex = Flex { gap: 2.0, align: Align::Center, ..Flex::default() };
    n.style.padding = Edges { left: 6.0, top: 3.0, right: 2.0, bottom: 3.0 };
    n.style.fill = Some(Fills { normal: CLEAR, hover: Some(rgba(28, 43, 50)), pressed: Some(rgba(24, 58, 75)), disabled: None, selected: Some(rgba(13, 52, 73)) });
    n.behave = Behave { hover: true, click: true, selected, cursor: Cursor::Arrow, tab_stop: true, tooltip: Some(title.into()), ..Behave::default() };
    n
}
/// The badge of a project in place of the plain plate of a row's first child (the image of `row_item` and `rail_badge`),
/// dimmed as the old hub's avatars of the project column (`icons::dimmed_source`).
pub fn with_badge(mut row: Node, name: &str, icon: Option<&str>) -> Node {
    // The rail's badge stands in a stack with its dot over its corner (`rail_badge`): the picture is the first leaf down
    // the first children.
    let mut first = row.children.first_mut();
    while let Some(c) = first.take_if(|c| !matches!(c.kind, Kind::Leaf(_))) { first = c.children.first_mut(); }
    if let Some(Kind::Leaf(Leaf::Image(spec))) = first.map(|c| &mut c.kind) { spec.source = super::icons::dimmed_source(name, icon); }
    row
}
/// A project's row of the full list (the list, its search results, the dragged row's ghost): `row_item` with the
/// project's badge, 12 px in from both edges as the old hub's row (`sidebar.rs:712`).
/// Its name is the old hub's `.project-name` (15 px, bold); under the pointer it is `#282828`, and chosen it is the
/// accent with black words (`style.css`: `.sidebar row:hover`, `.sidebar row:selected { background-color: #1ba7e9;
/// color: #000000 }`).
/// Its status dot is over its picture's corner as in the rail (`project_badge`), and its right column holds the time alone
/// (`row_item`'s right column of a row without a status).
pub fn project_row(key: Key, p: &super::model::ProjectRow, selected: bool) -> Node {
    let mut row = row_item(key, &p.name, &p.subtitle, &p.time, Status::Gone, selected, true);
    row.children[0] = project_badge(key, &p.name, p.status);
    let mut row = with_badge(row, &p.name, p.icon.as_deref());
    row.style.padding.left = 12.0; row.style.padding.right = 12.0;
    if let Some(fills) = &mut row.style.fill { fills.hover = Some(PROJECT_HOVER); fills.selected = Some(ACCENT); }
    fn words(node: &mut Node, title: Key, selected: bool) {
        if let Kind::Leaf(Leaf::Text(spec)) = &mut node.kind {
            for span in &mut spec.spans {
                if node.key == title { span.size = 15.0; span.weight = 700; }
                if selected { span.color = BG; }
            }
        }
        for child in &mut node.children { words(child, title, selected); }
    }
    words(&mut row, key.child_text("title"), selected);
    row
}
/// The fill of a row of the project column under the pointer (the old hub's `.sidebar row:hover`, `.rail-button:hover`).
pub const PROJECT_HOVER: Color = Color { r: 0x28, g: 0x28, b: 0x28, a: 255 };
/// The fill of the chosen project's row in the rail (the old hub's `.rail-row.rail-selected`).
pub const RAIL_SELECTED: Color = Color { r: 0x14, g: 0x38, b: 0x4a, a: 255 };
/// The status dot of a row: the film of the blinking dot for a working session or project, else the still disc.
fn status_dot(key: Key, status: Status) -> Node { dot(key, if status == Status::Working { Dot::Blink } else { Dot::Disc(status_color(status)) }) }
/// A project in the rail: the badge with the status dot over its bottom right corner, no text (the old hub's rail: the
/// dot on the avatar's overlay, aligned to its end both ways, 2 px past its edges, `sidebar.rs:396-402`, `.rail-dot`). A
/// working project's dot blinks, as in the list.
pub fn rail_badge(key: Key, title: &str, status: Status, selected: bool) -> Node {
    let mut n = rail_row(key, title, selected);
    n.children.push(project_badge(key, title, status));
    n
}
/// A project's picture with its status dot over its bottom right corner, the one look of the rail and of the full list
/// (the owner 26.11: the project's dot always by its picture; the rail's way, `sidebar.rs:396-402`). A project without a
/// status has no dot and the same square, so that the names of the list stand in one line.
pub fn project_badge(key: Key, title: &str, status: Status) -> Node {
    let mut icon = Node::new(key.child_text("icon"), Kind::Leaf(Leaf::Image(ImageSpec { source: ImageSource::Theme(title.into()), tint: None, round: true })));
    icon.size.w = fixed(32.0); icon.size.h = fixed(32.0);
    // A stack gives its children its whole square: the picture keeps its 32 px in a holder that leaves the 2 px free.
    let mut holder = Node::new(key.child_text("holder"), Kind::Col);
    holder.size.w = fixed(34.0); holder.size.h = fixed(34.0);
    holder.style.padding = Edges { left: 0.0, top: 0.0, right: 2.0, bottom: 2.0 };
    holder.children.push(icon);
    let mut badge = Node::new(key.child_text("badge"), Kind::Stack);
    badge.size.w = fixed(34.0); badge.size.h = fixed(34.0);
    badge.children.push(holder);
    if status != Status::Gone {
        let mut corner = Node::new(key.child_text("corner"), Kind::Col);
        corner.size.w = fixed(34.0); corner.size.h = fixed(34.0);
        corner.flex = Flex { justify: Justify::End, align: Align::End, ..Flex::default() };
        corner.children.push(status_dot(key.child_text("dot"), status));
        badge.children.push(corner);
    }
    badge
}
/// The side of the status marks of a row (the still dot, the blinking one, the ring; the stop is a theme icon, `stop`).
pub const DOT: f32 = 10.0;
/// How many times a second the picture of a film (the blinking dot, a button's spinner) changes (the owner, 19.11).
pub const FILM_FPS: u16 = 15;
/// The line of the ring: the old hub's `ring_width` of a dot `DOT` across (`(d * 0.12).max(1.0)`).
pub const RING_LINE: f32 = DOT * 0.12;
/// The theme icon of a tab whose program ended (the old hub's page icon, `sessions.rs`: `media-playback-stop-symbolic`).
pub const STOP_ICON: &str = "media-playback-stop-symbolic";
/// What stands in for `STOP_ICON` when no theme has it: a square of the text font.
pub const STOP_GLYPH: &str = "■";
/// The stop mark of an ended tab: the theme icon `STOP_ICON` (`theme_icons::SIZE` square, like every theme icon of the
/// window), in `color`; `STOP_GLYPH` stands in for it.
pub fn stop(key: Key, color: Color) -> Node { super::theme_icons::symbol(key, STOP_ICON, STOP_GLYPH, color) }
/// What a status mark is: a disc, the film of the blinking dot of a working session (from its TGS file) or a ring.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dot { Disc(Color), Blink, Ring(Color) }
/// A status mark `DOT` × `DOT`: its shape is the node's fill, stroke and radius; the film plays in the same square.
/// The parent places it (a column stretching its children across would make it a bar: `row_item` centres it).
pub fn dot(key: Key, look: Dot) -> Node {
    let plain = |color: Color| Some(Fills { normal: color, hover: None, pressed: None, disabled: None, selected: None });
    let mut n = match look {
        Dot::Blink => Node::new(key, Kind::Leaf(Leaf::Anim(AnimSpec { asset: crate::anim::number(crate::anim::STATUS_WORKING), running: true, fps: FILM_FPS }))),
        Dot::Disc(color) => { let mut n = Node::new(key, Kind::Col); n.style.fill = plain(color); n.style.radius = DOT / 2.0; n }
        Dot::Ring(color) => { let mut n = Node::new(key, Kind::Col); n.style.stroke = Some(Stroke { color, width: RING_LINE }); n.style.radius = DOT / 2.0; n }
    };
    n.size.w = fixed(DOT); n.size.h = fixed(DOT);
    n
}
/// The spinner of a button whose work runs: the old hub's `gtk::Spinner` (16 px, beside the label, 6 px apart).
pub fn spinner(key: Key) -> Node {
    let mut n = Node::new(key, Kind::Leaf(Leaf::Anim(AnimSpec { asset: crate::anim::number(crate::anim::SPINNER), running: true, fps: FILM_FPS })));
    n.size.w = fixed(SPINNER); n.size.h = fixed(SPINNER);
    n
}
/// The side of a button's spinner (GTK's spinner of 16 px).
pub const SPINNER: f32 = 16.0;
/// A session in the rail as the old hub's (`workspace.rs:497-503`, `style.css:53`, `.rail-abbr`): its letters in the
/// dimmed colour, bold, and its status dot beside them (3 px apart, blinking while it works), both in the middle.
pub fn rail_letters(key: Key, title: &str, status: Status, selected: bool) -> Node {
    let mut n = rail_row(key, title, selected);
    n.flex.gap = 3.0; n.flex.justify = Justify::Center;
    n.style.padding = Edges { left: 2.0, top: 0.0, right: 2.0, bottom: 0.0 };
    let mut letters = text(key.child_text("letters"), abbreviation(title), MUTED, 13.0, false);
    if let Kind::Leaf(Leaf::Text(spec)) = &mut letters.kind { for s in &mut spec.spans { s.weight = 700; } }
    n.children.push(letters);
    if status != Status::Gone {
        let look = if status == Status::Working { Dot::Blink } else { Dot::Disc(status_color(status)) };
        n.children.push(dot(key.child_text("dot"), look));
    }
    n
}
/// The old hub's letters of a session in the rail (`workspace.rs:12-26`, `session_abbr`): a trailing number keeps its
/// last two digits and the words before it give the rest of three places (two without a number) by their first letters,
/// one word without a number gives its first two; all lowercase ("setup-12" → "s12", "claude-hub" → "ch").
pub fn abbreviation(name: &str) -> String {
    let name = name.trim();
    let digit_start = name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (base, number) = if digit_start < name.len() { (name[..digit_start].trim_end_matches(['-', '_', ' ']), &name[digit_start..]) } else { (name, "") };
    let number = if number.len() > 2 { &number[number.len() - 2..] } else { number };
    let slots = if number.is_empty() { 2 } else { 3 - number.len() };
    let words: Vec<_> = base.split(['-', '_', '.', ' ']).filter(|w| !w.is_empty()).collect();
    let mut letters: String = words.iter().filter_map(|w| w.chars().next()).take(slots).collect();
    if number.is_empty() && letters.chars().count() < slots && let Some(first) = words.first() {
        letters.extend(first.chars().skip(1).take(slots - letters.chars().count()));
    }
    format!("{}{number}", letters.to_lowercase())
}
pub fn row_item(key: Key, title: &str, subtitle: &str, trailing: &str, status: Status, selected: bool, animated: bool) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(ROW_H);
    n.flex = Flex { gap: 7.0, align: Align::Center, ..Flex::default() };
    n.style.padding = Edges { left: 6.0, top: 3.0, right: 8.0, bottom: 3.0 };
    n.style.fill = Some(Fills { normal: CLEAR, hover: Some(rgba(28, 43, 50)), pressed: Some(rgba(24, 58, 75)), disabled: None, selected: Some(rgba(13, 52, 73)) });
    n.behave = Behave { hover: true, click: true, selected, cursor: Cursor::Arrow, tab_stop: true, ..Behave::default() };
    let mut icon = Node::new(key.child_text("icon"), Kind::Leaf(Leaf::Image(ImageSpec { source: ImageSource::Theme(title.into()), tint: None, round: true })));
    icon.size.w = fixed(32.0); icon.size.h = fixed(32.0);
    n.children.push(icon);
    let mut labels = Node::new(key.child_text("labels"), Kind::Col);
    labels.size.w = fill(); labels.size.h = fixed(34.0);
    labels.children.push(text(key.child_text("title"), title, TEXT, 13.0, true));
    // A row without a second line has no node for it, and its title stands in the middle (the old hub hides the empty label).
    if !subtitle.is_empty() { labels.children.push(text(key.child_text("subtitle"), subtitle, MUTED, 11.0, true)); }
    else { labels.flex.justify = Justify::Center; }
    n.children.push(labels);
    let mut right = Node::new(key.child_text("right"), Kind::Col);
    // At least the dot's width, else as wide as the time ("Nov 17"): the time is never cut, the name gives way (the old hub's
    // time label did not shrink).
    right.size.w = AxisRule { rule: SizeRule::Content, min: Some(27.0), max: None }; right.size.h = fixed(34.0);
    if status == Status::Gone {
        right.children.push(text(key.child_text("time"), trailing, MUTED, 11.0, false));
        n.children.push(right); return n;
    }
    let look = if animated && status == Status::Working { Dot::Blink } else { Dot::Disc(status_color(status)) };
    // Centred across the column: a column stretches its children across otherwise, and the dot was drawn 27 px wide.
    right.flex.align = Align::Center;
    right.children.push(dot(key.child_text("dot"), look)); n.children.push(right); n
}

/// The mark in place of a row's status dot: a tab whose program ended (the old hub's `media-playback-stop` icon of the
/// page) or a tab that came back without a session (the dormant tab's ring).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark { Stop, Ring }
/// The row of `row_item` with `mark` in its right column (instead of the dot or the time) and `tip` as its tooltip.
pub fn with_mark(mut row: Node, mark: Mark, tip: &str) -> Node {
    let key = row.key;
    let node = match mark {
        Mark::Stop => stop(key.child_text("stop"), MUTED),
        Mark::Ring => dot(key.child_text("ring"), Dot::Ring(MUTED)),
    };
    // Centred across the column, as the dot of `row_item` is.
    if let Some(right) = row.children.iter_mut().find(|c| c.key == key.child_text("right")) { right.flex.align = Align::Center; right.children = vec![node]; }
    row.behave.tooltip = Some(tip.to_string());
    row.behave.tooltip_when_cut = None;
    row
}

// Fixed-height rows permit a small overscan. Spacers preserve full scroll extent.
pub fn vscroll(key: Key, entries: Vec<(f32, Node)>, offset_px: i32, viewport_px: i32, scale120: u32) -> Node {
    let approximate = visible_range(entries.len(), (ROW_H as u32 * scale120 / 120) as i32, offset_px, viewport_px);
    let mut prefix = Vec::with_capacity(entries.len() + 1); prefix.push(0_i32);
    for (height, _) in &entries { prefix.push(prefix.last().copied().unwrap_or(0) + rustam_tree::logical_px(*height, scale120)); }
    let mut start = approximate.start.min(entries.len());
    while start > 0 && prefix[start] > offset_px.saturating_sub(50) { start -= 1; }
    while start + 1 < entries.len() && prefix[start + 1] < offset_px.saturating_sub(50) { start += 1; }
    let mut end = approximate.end.max(start).min(entries.len());
    while end < entries.len() && prefix[end] < offset_px.saturating_add(viewport_px).saturating_add(50) { end += 1; }
    let mut content = Node::new(key.child_text("content"), Kind::Col);
    content.size.w = fill();
    if start > 0 { let mut space = Node::new(key.child_text("before"), Kind::Col); space.size.h = fixed(prefix[start] as f32 * 120.0 / scale120 as f32); content.children.push(space); }
    content.children.extend(entries.into_iter().skip(start).take(end - start).map(|(_, node)| node));
    if end < prefix.len() - 1 { let mut space = Node::new(key.child_text("after"), Kind::Col); space.size.h = fixed((prefix[prefix.len()-1] - prefix[end]) as f32 * 120.0 / scale120 as f32); content.children.push(space); }
    let mut scroll = Node::new(key, Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
    scroll.size.w = fill(); scroll.size.h = fill(); scroll.children.push(content); scroll
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use rustam_tree::{Key, Kind, Leaf};
    use crate::app::{Content, Cx, Size};
    use super::super::model::{Model, Status};
    use super::super::view::{project_key, session_key};
    use super::super::{Ui, UiStats};

    /// Every kind of status mark in the session column (the sample: working sessions blink, then a blocked, a done and an
    /// idle one, the stop of the ended tab 14 and the ring of the dormant tab 15) is laid out as the same square, inside its
    /// row's right column; a project's dot is the same square over its picture's corner (`project_badge`).
    #[test]
    fn every_status_mark_is_the_same_square() {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        for project in [project_key(0), project_key(1)] {
            let (dot, icon) = (ui.laid.get(project.child_text("dot")).unwrap().rect, ui.laid.get(project.child_text("icon")).unwrap().rect);
            assert_eq!((dot.w, dot.h), (10, 10), "{project:?}");
            assert_eq!((dot.x + dot.w, dot.y + dot.h), (icon.x + icon.w + 2, icon.y + icon.h + 2), "{project:?}: over the picture's corner");
            let right = find(&ui.root, project.child_text("right")).expect("the right column");
            assert_eq!(right.children.iter().map(|c| c.key).collect::<Vec<_>>(), [project.child_text("time")], "{project:?}: the time alone on the right");
        }
        let marks = [(session_key(0), "dot"), (session_key(3), "dot"), (session_key(4), "dot"), (session_key(7), "dot"), (session_key(14), "stop"), (session_key(15), "ring")];
        let blinking = find(&ui.root, session_key(0).child_text("dot"));
        assert!(matches!(blinking.map(|n| &n.kind), Some(Kind::Leaf(Leaf::Anim(_)))), "session 1 works: its dot is the film");
        assert!(ui.model.sessions.iter().any(|s| s.id == 0 && s.status == Status::Working));
        for (row, name) in marks {
            let mark = ui.laid.get(row.child_text(name)).unwrap_or_else(|| panic!("{row:?} has no {name}")).rect;
            let right = ui.laid.get(row.child_text("right")).unwrap().rect;
            // The stop is the old hub's theme icon, 16 px as every theme icon; every other mark is 10 px.
            let side = if name == "stop" { 16 } else { 10 };
            assert_eq!((mark.w, mark.h), (side, side), "{row:?} {name}");
            assert!(mark.x > right.x && mark.x + mark.w < right.x + right.w, "{row:?} {name} lies inside its column: {mark:?} in {right:?}");
        }
    }
    /// The owner's word 25.11: the folded columns blink too. A working project's dot in the rail is the same film of the
    /// same size as in the list, over its badge's bottom right corner; a working session's rail row has it after its letters.
    #[test]
    fn the_folded_columns_have_the_same_blinking_dots() {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let working = ui.model.projects.iter().find(|p| p.status == Status::Working).map(|p| p.id).expect("the sample has a working project");
        let film = |ui: &Ui, key: Key| matches!(find(&ui.root, key).map(|n| &n.kind), Some(Kind::Leaf(Leaf::Anim(_))));
        assert!(film(&ui, project_key(working).child_text("dot")), "the list's dot of a working project blinks");
        ui.state.project_folded = true; ui.state.session_folded = true;
        ui.rebuild(&mut cx);
        assert!(ui.laid.get(project_key(working).child_text("labels")).is_none(), "the project column is the rail");
        assert!(film(&ui, project_key(working).child_text("dot")), "the rail's dot of a working project blinks");
        let (dot, icon) = (ui.laid.get(project_key(working).child_text("dot")).unwrap().rect, ui.laid.get(project_key(working).child_text("icon")).unwrap().rect);
        assert_eq!((dot.w, dot.h), (10, 10), "the same size as every dot");
        assert_eq!((dot.x + dot.w, dot.y + dot.h), (icon.x + icon.w + 2, icon.y + icon.h + 2), "over the badge's bottom right corner: {dot:?} {icon:?}");
        assert!(film(&ui, session_key(0).child_text("dot")), "the rail's dot of a working session blinks");
        let (dot, letters) = (ui.laid.get(session_key(0).child_text("dot")).unwrap().rect, ui.laid.get(session_key(0).child_text("letters")).unwrap().rect);
        assert_eq!((dot.w, dot.h), (10, 10));
        assert!(dot.x >= letters.x + letters.w, "after the letters");
    }
    /// The stop of an ended tab is the old hub's theme icon `media-playback-stop-symbolic` in the muted colour, drawn by
    /// the theme icons' path; a square glyph stands in for it where no theme has it (not a filled box of the tree).
    #[test]
    fn the_stop_of_an_ended_tab_is_the_theme_icon_with_a_square_standing_in() {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let stop = find(&ui.root, session_key(14).child_text("stop")).expect("the ended tab 14 has the stop");
        let Kind::Leaf(Leaf::Image(spec)) = &stop.kind else { panic!("the stop is a picture: {:?}", stop.kind) };
        let rustam_tree::ImageSource::Theme(text) = &spec.source else { panic!("a theme icon: {:?}", spec.source) };
        assert_eq!(super::super::theme_icons::decode(text), Some(("media-playback-stop-symbolic", "■")));
        assert_eq!(spec.tint, Some(super::MUTED));
        assert!(stop.style.fill.is_none(), "no square of the tree's own fill");
    }
    /// GTK's buttons and rows of the old hub keep the arrow (it sets no cursor; GTK gives the hand to links only, and
    /// the hub has none): no node of the window, its menus, popovers and dialogs asks for the hand.
    #[test]
    fn buttons_and_rows_keep_the_arrow_as_in_gtk() {
        fn hands(node: &rustam_tree::Node, out: &mut Vec<Key>) {
            if node.behave.cursor == rustam_tree::Cursor::Hand { out.push(node.key); }
            for c in &node.children { hands(c, out); }
        }
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let steps = ["account-menu", "usage-open", "menu session 1", "new-project"];
        let mut found = Vec::new();
        hands(&ui.root, &mut found);
        for step in steps {
            for action in super::super::parse_script(step).unwrap() { ui.run_script(action, &mut cx); }
            hands(&ui.root, &mut found);
        }
        assert!(found.is_empty(), "nodes with the hand: {found:?}");
    }
    fn find(node: &rustam_tree::Node, key: Key) -> Option<&rustam_tree::Node> {
        if node.key == key { return Some(node); }
        node.children.iter().find_map(|c| find(c, key))
    }
}
