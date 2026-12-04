//! The account bar at the bottom of the project column, and its menu.
//!
//! Who owns what:
//! - the account (name, e-mail, plan) and whether its menu is open: `Strip` (the field `Ui.account`), nobody else.
//!   The bar and the menu are made from it on every rebuild;
//! - the account is read once, when the window starts, on one worker thread that ends with the reading; the result
//!   comes to the loop through a channel and is taken in `Ui::wake`. Nothing is read again, on no timer;
//! - the sample window (`--sample`) shows a made-up account and reads nothing;
//! - the menu is a branch "over" the root (a modal overlay of the tree, no surface of its own) that opens upward from
//!   the bar. It closes by a click outside, Esc, losing the window's keyboard focus and by a chosen item;
//! - the update rows come from `update.rs` (its state is the one owner of the fact); this file draws what they say.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use calloop::{LoopHandle, channel};
use rustam_data::store::account;
use rustam_tree::{Align, Anchor, Behave, Color, Cursor, Edges, Fills, Flex, Justify, Key, Kind, Leaf, Measure, Node, Overlay, Side, Stroke};
use crate::wl::Win;
use super::menu::{Item, Target};
use super::text::rgba;
use super::view::dimmed;
use super::widgets::{fill, fixed, text};
use crate::i18n::tr;

/// The height of the bar (the rail's plate sits in a row of the same height).
pub const BAR: f32 = 48.0;
/// The menu is a drop-up account menu as in Codex and Claude Desktop: a panel standing on the bar, as wide as the bar
/// (never narrower than `MENU_W`, and as wide as its widest line needs, `Strip::fit`, so that no item is cut; from the rail it is `MENU_W` wide, over the
/// column beside it), with the account's head
/// at the top and lines with an icon each under it.
const MENU_W: f32 = 248.0;
/// The panel's distance from the bar's sides and from its top edge.
const MARGIN: f32 = 6.0;
const GAP: f32 = 4.0;
const ROW: f32 = 32.0;
const HEAD: f32 = 52.0;
const PAD: f32 = 6.0;
/// What a line of the menu takes besides its label: the left padding, the icon, the gap after it and the right padding.
const ROW_PAD: f32 = 10.0 + super::theme_icons::SIZE + 10.0 + 8.0;
const MENU_BG: Color = Color { r: 22, g: 26, b: 30, a: 255 };
/// The bar while its menu is open (its hover colour, kept).
const BAR_OPEN: Color = Color { r: 28, g: 43, b: 50, a: 255 };

pub fn bar_key() -> Key { Key::from_text("account-bar") }
pub fn menu_key() -> Key { Key::from_text("account-menu") }
/// The rail's account area: one row, `BAR` high, the plate in its middle.
pub fn rail_key() -> Key { Key::from_text("account-rail") }
/// The chevron at the right of the full bar: ⌃ while the menu is closed, ⌄ while it is open.
pub fn chevron_key() -> Key { bar_key().child_text("chevron") }
/// The visible panel of the menu (the branch around it keeps the gap to the bar and the margins).
pub fn panel_key() -> Key { menu_key().child_text("panel") }
fn items_key() -> Key { Key::from_text("account-item") }
pub fn item_key(k: usize) -> Key { items_key().child_number(k as u64) }
/// The accent dot on the avatar of the bar (or of the rail's plate) while an update waits.
pub fn dot_key() -> Key { Key::from_text("account-update-dot") }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act { Settings, Restart, Check, Update, Notes }
/// One of the account's own items: what it says, what it does, whether the window can do it now, why or what about it (the
/// tooltip) and whether it is drawn muted. The list is made at every rebuild (`Ui::account_rows`: the update rows from
/// `update.rs`, then "Settings…" last). After it, past a separator, come the items of the old hub's header menu
/// (`header_menu.rs`, `header_items`; "Quit" is the last of them).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row { pub label: String, pub act: Act, pub works: bool, pub tip: Option<String>, pub muted: bool, pub icon: &'static str }
impl Row {
    pub fn new(label: impl Into<String>, act: Act, icon: &'static str) -> Self { Self { label: label.into(), act, works: true, tip: None, muted: false, icon } }
    pub fn off(mut self, tip: Option<String>) -> Self { self.works = false; self.tip = tip; self }
    pub fn muted(mut self) -> Self { self.muted = true; self }
}
/// The accent dot on the avatar says that an update is waiting.
const DOT: f32 = 9.0;
/// The position of the item that `key` is among the `count` items of the menu, when it is one (the one rule of every
/// menu, `menu::child_index`).
pub fn item_index(key: Key, count: usize) -> Option<usize> { super::menu::child_index(items_key(), key, count) }
/// An own row as it is drawn: a muted one keeps its click, a one that does not work is dimmed and, with a tip, still
/// shows it (it takes the click to do nothing, as an item of the header menu that knows why).
fn own_row(row: Node, own: &Row) -> Node {
    let mut row = if own.works && !own.muted { row } else { dimmed(row) };
    if own.works { row.behave.disabled = false; row.behave.click = true; row.behave.hover = true; }
    if let Some(tip) = &own.tip { row.behave.disabled = false; row.behave.click = own.works; row.behave.tooltip = Some(tip.clone()); }
    row
}
/// The separator between the groups of the menu: the head, the account's items, the summaries, "Quit".
const SEPARATOR: f32 = 9.0;
/// The theme icon of an item of the menu, by its label (the old hub's lines had a 16 px picture before the name,
/// `account.rs:26-40`).
fn item_icon(label: &str) -> &'static str {
    match label {
        super::header_menu::GENERATE => "document-edit-symbolic",
        super::header_menu::CANCEL => "process-stop-symbolic",
        "Quit" => "system-shutdown-symbolic",
        _ => "emblem-system-symbolic",
    }
}
/// "Quit" stands in a group of its own, last.
fn starts_group(label: &str) -> bool { label == "Quit" }
/// A row of the menu: the icon and the label at the left, the hover of the other menus.
fn menu_row(key: Key, label: &str, icon: &str) -> Node {
    let mut row = Node::new(key, Kind::Row);
    row.size.w = fill(); row.size.h = fixed(ROW);
    row.flex = Flex { gap: 10.0, align: Align::Center, ..Flex::default() };
    row.style.radius = 6.0;
    row.style.padding = Edges { left: 10.0, top: 0.0, right: 8.0, bottom: 0.0 };
    row.style.fill = Some(Fills { normal: Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
    row.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
    row.children.push(super::theme_icons::symbol(key.child_text("icon"), icon, "", rustam_style::Role::Text.color()));
    row.children.push(text(key.child_text("label"), label, rustam_style::Role::Text.color(), 13.0, true));
    row
}
/// A separator of the menu: a line of the menu's stroke across the middle of its strip.
fn separator(key: Key) -> Node {
    let mut strip = Node::new(key, Kind::Col);
    strip.size.w = fill(); strip.size.h = fixed(SEPARATOR);
    strip.flex.justify = Justify::Center;
    let mut line = Node::new(key.child_text("line"), Kind::Row);
    line.size.w = fill(); line.size.h = fixed(1.0);
    line.style.fill = Some(Fills { normal: rustam_style::Role::Edge.color(), hover: None, pressed: None, disabled: None, selected: None });
    strip.children.push(line);
    strip
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info { pub name: String, pub email: String, pub plan: String }

/// A channel into the loop: what a worker sends lands in `inbox`, and the loop wakes the window.
pub(super) fn pipe<T: 'static>(handle: &LoopHandle<'static, Win>, inbox: Rc<RefCell<VecDeque<T>>>, what: &str) -> Option<channel::Sender<T>> {
    let (tx, rx) = channel::channel();
    match handle.insert_source(rx, move |event, _, _| { if let channel::Event::Msg(message) = event { inbox.borrow_mut().push_back(message); } }) {
        Ok(_) => Some(tx),
        Err(error) => { eprintln!("rustam: {what} channel: {error}"); None }
    }
}

#[derive(Default)]
pub struct Strip {
    info: Option<Info>,
    /// The one reading was asked for (it is never asked twice).
    pub(super) asked: bool,
    pub open: bool,
    /// The panel's width, logical points, as `fit` measured it while the menu was open; `MENU_W` at least.
    menu_w: f32,
    inbox: Rc<RefCell<VecDeque<Option<Info>>>>,
    tx: Option<channel::Sender<Option<Info>>>,
    /// The test plays a window whose channel did not come up (see `ask`).
    #[cfg(test)]
    pub no_loop: bool,
}
impl Strip {
    /// The account of the `--sample` window.
    pub fn sample() -> Self { Self { info: Some(Info { name: "Sample User".into(), email: String::new(), plan: "Max".into() }), asked: true, ..Self::default() } }
    /// The panel is as wide as its widest line needs (the lines in another language are longer), never narrower than `MENU_W`.
    /// Called before every layout while the menu is open, as `menu::Menu::fit` is.
    pub fn fit(&mut self, rows: &[Row], window: &[Item], measure: &impl Measure, scale120: u32) {
        let labels = rows.iter().map(|own| own.label.clone()).chain(window.iter().map(|item| tr(item.label).into_owned()));
        let widest = labels.filter_map(|label| match &menu_row(Key::from_text("fit"), &label, "").children.get(1)?.kind {
            Kind::Leaf(Leaf::Text(spec)) => Some(measure.text(spec, None, scale120).w),
            _ => None,
        }).max().unwrap_or(0);
        let label = widest as f32 * 120.0 / scale120.max(1) as f32;
        self.menu_w = MENU_W.max((label + ROW_PAD + 2.0 * PAD).ceil());
    }
    pub fn attach(&mut self, handle: &LoopHandle<'static, Win>) { self.tx = pipe(handle, self.inbox.clone(), "account"); }
    /// Read the account, once, on a worker; it counts as asked only once the worker is on its way. Without the channel
    /// no answer could ever come: the reason is given back at once for the window to say (`Ui::attach`).
    pub fn ask(&mut self, places: &std::sync::Arc<rustam_data::load::Places>) -> Option<&'static str> {
        if self.asked { return None; }
        let Some(tx) = self.tx.clone() else {
            // A test without a loop answers by hand (`finish`), unless it plays a window whose channel did not come up.
            #[cfg(test)]
            if !self.no_loop { self.asked = true; return None; }
            return Some(super::usage::NO_LOOP);
        };
        self.asked = true;
        let places = places.clone();
        std::thread::spawn(move || {
            let info = std::panic::catch_unwind(|| account::read(&places.claude_json).map(|a| Info { name: a.name, email: a.email, plan: a.plan })).unwrap_or(None);
            let _ = tx.send(info);
        });
        None
    }
    /// The reading is done: an account that was not found leaves the bar as it was. True when the screen changes.
    pub fn finish(&mut self, info: Option<Info>) -> bool {
        if info.is_none() || self.info == info { return false; }
        self.info = info; true
    }
    /// Take the finished reading from the loop; true when the screen changes.
    pub fn take(&mut self) -> bool {
        let mut changed = false;
        loop {
            let done = self.inbox.borrow_mut().pop_front();
            let Some(info) = done else { break };
            changed |= self.finish(info);
        }
        changed
    }
    /// The name the bar and the head show: the signed-in name, else the word "Account" in the window's language.
    fn shown_name(&self) -> std::borrow::Cow<'_, str> {
        match &self.info { Some(i) => std::borrow::Cow::Borrowed(i.name.as_str()), None => tr("Account") }
    }
    pub fn letter(&self) -> String { self.shown_name().chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "A".into()) }
    fn plan(&self) -> &str { self.info.as_ref().map_or("", |i| i.plan.as_str()) }
    fn email(&self) -> &str { self.info.as_ref().map_or("", |i| i.email.as_str()) }
    /// The menu opens (true when the screen changed).
    pub fn open_menu(&mut self) -> bool { !std::mem::replace(&mut self.open, true) }
    /// The menu closes (true when it was open).
    pub fn close(&mut self) -> bool { std::mem::take(&mut self.open) }

    /// The avatar; with `dot`, an accent dot at its top right (a stack: the letter's row and the dot's row over each other).
    fn badge(&self, key: Key, side: f32, dot: bool) -> Node {
        let mut badge = Node::new(key, if dot { Kind::Stack } else { Kind::Row });
        badge.size.w = fixed(side); badge.size.h = fixed(side);
        badge.flex = Flex { align: Align::Center, justify: Justify::Center, ..Flex::default() };
        badge.style.radius = side / 2.0;
        badge.style.fill = Some(Fills { normal: rgba(13, 52, 73), hover: None, pressed: None, disabled: None, selected: None });
        let letter = text(key.child_text("letter"), self.letter(), rustam_style::Role::Text.color(), 13.0, false);
        if !dot { badge.children.push(letter); return badge; }
        let mut centre = Node::new(key.child_text("centre"), Kind::Row);
        centre.size.w = fill(); centre.size.h = fill();
        centre.flex = Flex { align: Align::Center, justify: Justify::Center, ..Flex::default() };
        centre.children.push(letter);
        let mut corner = Node::new(key.child_text("corner"), Kind::Row);
        corner.size.w = fill(); corner.size.h = fill();
        corner.flex = Flex { align: Align::Start, justify: Justify::End, ..Flex::default() };
        let mut mark = Node::new(dot_key(), Kind::Row);
        mark.size.w = fixed(DOT); mark.size.h = fixed(DOT);
        mark.style.radius = DOT / 2.0;
        mark.style.fill = Some(Fills { normal: rustam_style::Role::Accent.color(), hover: None, pressed: None, disabled: None, selected: None });
        mark.style.stroke = Some(Stroke { color: MENU_BG, width: 1.5 });
        corner.children.push(mark);
        badge.children.push(centre);
        badge.children.push(corner);
        badge
    }
    /// The bar of the project column: the plate, the name and the plan (the plan line is left out when there is none).
    /// In the rail only the plate is left.
    pub fn bar(&self, rail: bool, dot: bool) -> Node {
        let tooltip = if self.email().is_empty() { self.shown_name().into_owned() } else { self.email().to_string() };
        let hover = Fills { normal: Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rgba(28, 43, 50)), pressed: Some(rgba(24, 58, 75)), disabled: None, selected: None };
        let behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(tooltip), ..Behave::default() };
        if rail {
            let mut row = Node::new(rail_key(), Kind::Row);
            row.size.w = fill(); row.size.h = fixed(BAR);
            row.flex = Flex { align: Align::Center, justify: Justify::Center, ..Flex::default() };
            let mut plate = self.badge(bar_key(), 40.0, dot);
            // The plate of an open menu stays lit, as the full bar does.
            let normal = if self.open { rustam_style::Role::Pressed.color() } else { rustam_style::Role::Selected.color() };
            plate.style.fill = Some(Fills { normal, hover: Some(rustam_style::Role::Pressed.color()), pressed: Some(rustam_style::Role::RowPressed.color()), disabled: None, selected: None });
            plate.behave = behave;
            row.children.push(plate);
            return row;
        }
        let mut bar = Node::new(bar_key(), Kind::Row);
        bar.size.w = fill(); bar.size.h = fixed(BAR);
        bar.flex = Flex { gap: 10.0, align: Align::Center, ..Flex::default() };
        bar.style.padding = Edges { left: 10.0, top: 0.0, right: 10.0, bottom: 0.0 };
        bar.style.fill = Some(if self.open { Fills { normal: BAR_OPEN, ..hover } } else { hover });
        bar.behave = behave;
        bar.children.push(self.badge(bar_key().child_text("badge"), 28.0, dot));
        let mut labels = Node::new(bar_key().child_text("labels"), Kind::Col);
        labels.size.w = fill();
        labels.children.push(text(bar_key().child_text("name"), self.shown_name(), rustam_style::Role::Text.color(), 13.0, true));
        if !self.plan().is_empty() { labels.children.push(text(bar_key().child_text("plan"), self.plan(), rustam_style::Role::TextMuted.color(), 11.0, true)); }
        bar.children.push(labels);
        // The chevron says which way the bar goes: up to open the menu, down to close it.
        let (icon, glyph) = if self.open { ("pan-down-symbolic", "⌄") } else { ("pan-up-symbolic", "⌃") };
        bar.children.push(super::theme_icons::symbol(chevron_key(), icon, glyph, rustam_style::Role::TextMuted.color()));
        bar
    }
    /// The head of the menu: who is signed in — the plate, the name, the e-mail under it and the plan at the right.
    fn head(&self) -> Node {
        let key = menu_key().child_text("head");
        let mut head = Node::new(key, Kind::Row);
        head.size.w = fill(); head.size.h = fixed(HEAD);
        head.flex = Flex { gap: 10.0, align: Align::Center, ..Flex::default() };
        head.style.padding = Edges { left: 8.0, top: 0.0, right: 8.0, bottom: 0.0 };
        head.children.push(self.badge(key.child_text("badge"), 32.0, false));
        let mut labels = Node::new(key.child_text("labels"), Kind::Col);
        labels.size.w = fill();
        labels.children.push(text(key.child_text("name"), self.shown_name(), rustam_style::Role::Text.color(), 13.0, true));
        if !self.email().is_empty() { labels.children.push(text(menu_key().child_text("email"), self.email(), rustam_style::Role::TextMuted.color(), 11.0, true)); }
        head.children.push(labels);
        if !self.plan().is_empty() {
            let mut plan = text(key.child_text("plan"), self.plan(), rustam_style::Role::TextMuted.color(), 11.0, false);
            plan.style.padding = Edges { left: 7.0, top: 2.0, right: 7.0, bottom: 2.0 };
            plan.style.radius = 9.0;
            plan.style.stroke = Some(Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 });
            head.children.push(plan);
        }
        head
    }
    /// The menu as a branch over the root, opening upward from the bar; `None` when it is closed. `window`: the items of
    /// the old header menu as the window stands now, shown after a separator with the old menu's rules (a dimmed item
    /// that knows why says it in its tooltip and, clicked, in a message).
    /// `rail`: the menu stands on the rail's row instead of the full bar (the same menu, `MENU_W` wide, over the column
    /// beside the rail).
    pub fn menu_branch(&self, rows: &[Row], window: &[Item], rail: bool) -> Option<Node> {
        if !self.open { return None; }
        let mut panel = Node::new(panel_key(), Kind::Col);
        panel.size.w = fill();
        panel.style.padding = Edges { left: PAD, top: PAD, right: PAD, bottom: PAD };
        panel.style.radius = 10.0;
        panel.style.fill = Some(Fills { normal: MENU_BG, hover: None, pressed: None, disabled: None, selected: None });
        panel.style.stroke = Some(Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 });
        panel.children.push(self.head());
        panel.children.push(separator(menu_key().child_text("separator-head")));
        for (k, own) in rows.iter().enumerate() {
            let row = menu_row(item_key(k), &own.label, own.icon);
            panel.children.push(own_row(row, own));
        }
        // The old header menu's items, a group after a separator, "Quit" alone in the last group.
        for (k, item) in window.iter().enumerate() {
            if k == 0 { panel.children.push(separator(menu_key().child_text("separator"))); }
            if starts_group(item.label) { panel.children.push(separator(menu_key().child_text("separator").child_number(k as u64))); }
            let row = menu_row(item_key(rows.len() + k), &tr(item.label), item_icon(item.label));
            if item.act.is_some() { panel.children.push(row); continue; }
            // Dimmed to the eye; one that knows why still takes the click, to say so (as `menu.rs` `item_node`).
            let mut row = dimmed(row);
            if let Some(why) = item.why { row.behave.disabled = false; row.behave.click = true; row.behave.tooltip = Some(tr(why).into_owned()); }
            panel.children.push(row);
        }
        let separators = 1 + usize::from(!window.is_empty()) + window.iter().filter(|i| starts_group(i.label)).count();
        let height = 2.0 * PAD + HEAD + ROW * (rows.len() + window.len()) as f32 + SEPARATOR * separators as f32;
        panel.size.h = fixed(height);
        // The branch: the panel with the margins at the bar's sides and the gap above it; as wide as the bar it opens from
        // (the rail's row is narrower than `MENU_W`, so from the rail it is `MENU_W` wide).
        let mut branch = Node::new(menu_key(), Kind::Col);
        branch.size.w = fixed(self.menu_w.max(MENU_W) + 2.0 * MARGIN); branch.size.h = fixed(height + GAP);
        branch.style.padding = Edges { left: MARGIN, top: 0.0, right: MARGIN, bottom: GAP };
        let anchor = if rail { rail_key() } else { bar_key() };
        branch.overlay = Some(Overlay { anchor: Anchor::NodeRect(anchor), min_width_of_anchor: true, prefer: Side::Above, modal: true });
        branch.children.push(panel);
        Some(branch)
    }
}

impl super::Ui {
    /// The account's own items as the window stands now: the update rows, then "Settings…".
    pub(super) fn account_rows(&self) -> Vec<Row> {
        let mut rows = self.update.rows();
        rows.push(Row::new(tr("Settings…"), Act::Settings, "emblem-system-symbolic"));
        rows
    }
    /// The bar or the window of limits is open.
    pub(super) fn chrome_open(&self) -> bool { self.account.open || self.usage.open }
    /// Both close (true when one was open).
    pub(super) fn close_chrome(&mut self) -> bool { self.account.close() | self.usage.close() }
    /// The window of limits opens: the sources that are due are read (see `Usage::open_window`).
    pub(super) fn open_usage(&mut self, now: std::time::Instant) -> bool {
        let changed = self.close_menu() | self.account.close();
        // The modal branch dims the window by default; this one does not.
        self.state.tree.set_overlay_dim(super::usage::popup_key(), Color { r: 0, g: 0, b: 0, a: 0 });
        changed | self.usage.open_window(now)
    }
    pub(super) fn open_account_menu(&mut self, now: std::time::Instant) -> bool {
        let changed = self.close_menu() | self.usage.close();
        self.state.tree.set_overlay_dim(menu_key(), Color { r: 0, g: 0, b: 0, a: 0 });
        // Which build is the installed one is read at every opening; a check is made when the last began over an hour ago.
        self.update.opened(now);
        changed | self.account.open_menu()
    }
    /// A click on the ring, the bar or an item of the account menu; `None` when the key is none of them.
    pub(super) fn chrome_click(&mut self, key: Key, cx: &mut crate::app::Cx) -> Option<bool> {
        if key == super::usage::ring_key() { return Some(self.open_usage(cx.now())); }
        if key == super::usage::refresh_key() { return Some(self.usage.refresh()); }
        if key == bar_key() { return Some(self.open_account_menu(cx.now())); }
        if !self.account.open { return None; }
        let (rows, window) = (self.account_rows(), self.header_items());
        let k = item_index(key, rows.len() + window.len())?;
        if let Some(own) = rows.get(k) {
            // A row that is off (a check that runs, a build that does not exist) takes the click and does nothing.
            if !own.works { return Some(false); }
            self.account.close();
            match own.act {
                Act::Settings => self.open_settings(cx),
                Act::Restart => self.update_restart(cx),
                Act::Check => self.update_check_now(cx),
                Act::Update => self.update_download(cx),
                Act::Notes => self.update_notes(cx),
            }
            return Some(true);
        }
        match window[k - rows.len()] {
            Item { act: Some(act), .. } => { self.account.close(); self.run_act(act, Target::Window, cx); }
            // A dimmed item that knows why says so; the menu stays (the old menu's rule, `menu.rs` `choose_item`).
            Item { act: None, why: Some(why), .. } => self.toast(tr(why), cx),
            Item { act: None, why: None, .. } => return Some(false),
        }
        Some(true)
    }
    /// While the window of limits or the account menu is open it takes the keyboard whole (Esc closes it) and the
    /// pointer: nothing goes through it to the terminal or to the window's own key combinations.
    pub(super) fn chrome_event(&mut self, ev: &super::InputEvent, cx: &mut crate::app::Cx) -> bool {
        if !self.chrome_open() { return false; }
        match ev {
            super::InputEvent::Key { keysym, pressed, .. } => { if *pressed && *keysym == 0xff1b { self.close_chrome(); self.rebuild(cx); } true }
            super::InputEvent::Pasted { .. } | super::InputEvent::Preedit { .. } | super::InputEvent::Commit(_) => true,
            _ => false,
        }
    }
}
