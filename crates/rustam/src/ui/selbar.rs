//! The bar of the mode of selection. A set of ticked rows that is not empty (`ViewState::marks`, `selection.rs`) is the
//! window's mode of selection, as on a phone: while it lasts this bar stands in place of the head of the session column,
//! so the mode is seen at once and has its way out. "✕" ends the mode (as Esc), the count says how many rows are ticked,
//! "Close" closes the open tabs among them and the red "Delete" deletes them — the paths of the set's menu ("Close N
//! sessions", "Delete N…", `multisel.rs`).
//!
//! Who owns what:
//! - whether the bar is there and what it counts: the set alone. The bar is made from it at every layout (`Ui::selbar`),
//!   nothing here keeps a copy, so the bar goes with the set's last row;
//! - what it shows in the column's width: `Shape::of` — the words while they fit, the red bin for "Delete" and then an
//!   icon for "Close" too (each with its tooltip) in a narrower column, the bare number, and in the rail the "✕" alone.
//!   Nothing is cut with "…".
use rustam_tree::{Align, Cursor, Edges, Fills, Justify, Key, Kind, Leaf, Node};
use super::Ui;
use super::view::dimmed;
use super::widgets::{TOP_H, fixed, fill, icon_button, text};
use crate::app::Cx;
use crate::i18n::{tr, tr_key, trf};
use crate::wl::input::{InputEvent, Modifiers};

/// The tooltip of "✕".
pub(super) const EXIT_TIP: &str = tr_key("Exit selection (Esc)");
/// The side of the bar's square buttons: under a finger (the guideline's 40 pt and more).
const BUTTON: f32 = 40.0;
/// The bar's room at its edges and between its parts.
const PAD: f32 = 6.0;
const GAP: f32 = 4.0;
/// The room at either side of a word button's label.
const LABEL_PAD: f32 = 8.0;
/// The width of one character of the bar's 13 px labels, taken high (DejaVu Sans: "3 selected" is about 67 px, "Close"
/// 37, "Delete" 43), so a label counted to fit is not cut.
const CHAR_W: f32 = 7.5;
/// The width of a digit of the bare count (bold 15 px, about 9.5 px), taken high.
const DIGIT_W: f32 = 11.0;
/// The words wait for a column wider than this: a narrower one shows icons, as the owner asked (5.12).
const WORDS_FROM: f32 = 200.0;

/// The key of the bar.
pub fn bar_key() -> Key { Key::from_text("selbar") }
/// The count of the bar.
pub fn count_key() -> Key { bar_key().child_text("count") }
/// A button of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button { Exit, Close, Delete }
impl Button {
    const ALL: [Button; 3] = [Button::Exit, Button::Close, Button::Delete];
    pub fn key(self) -> Key { bar_key().child_text(match self { Button::Exit => "exit", Button::Close => "close", Button::Delete => "delete" }) }
    fn of(key: Key) -> Option<Button> { Button::ALL.into_iter().find(|b| b.key() == key) }
}

/// How the bar says how many rows are ticked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Count {
    /// "N selected".
    Words,
    /// The bare number, the words on its tooltip.
    Number,
    /// Not in the bar: the words are on the tooltip of "✕" (the rail, a column too narrow for the number).
    Tip,
}
/// What the bar shows in a column of a width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Shape {
    pub count: Count,
    /// "Close" and "Delete" are in the bar, each in words or as its icon; `None`: the set's menu alone holds them (a hold or
    /// the right button on a ticked row).
    pub acts: Option<Acts>,
}
/// How "Close" and "Delete" stand in the bar: true, in words; false, as the icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Acts { pub close: bool, pub delete: bool }
impl Shape {
    /// The fullest shape that fits in `width` (the column's, logical px) with `n` rows ticked and with or without "Close",
    /// in this order: both in words (only in a column wider than `WORDS_FROM`); "Delete" as the red bin, which reads alone,
    /// and "Close" still in words — the icon of a stop would be a riddle — with the count in words, then the bare number;
    /// both icons with the bare number; the count alone; the bare number alone; "✕" alone.
    pub(super) fn of(width: f32, n: usize, close: bool) -> Shape {
        let label = |s: &str| s.chars().count() as f32 * CHAR_W;
        let long = label(&trf("{0} selected", &[&n]));
        let short = n.to_string().len() as f32 * DIGIT_W;
        let word = |s: &str| label(s) + 2.0 * LABEL_PAD;
        let acts_w = |a: Acts| (if close { (if a.close { word(&tr("Close")) } else { BUTTON }) + GAP } else { 0.0 }) + if a.delete { word(&tr("Delete")) } else { BUTTON };
        let fits = |count: f32, acts: Option<Acts>| 2.0 * PAD + BUTTON + GAP + count + acts.map_or(0.0, |a| GAP + acts_w(a)) <= width;
        let (words, mixed, icons) = (Acts { close: true, delete: true }, Acts { close: true, delete: false }, Acts { close: false, delete: false });
        let shapes = [
            (Count::Words, Some(words)), (Count::Words, Some(mixed)), (Count::Number, Some(mixed)), (Count::Number, Some(icons)),
            (Count::Words, None), (Count::Number, None),
        ];
        let count_w = |c: Count| if c == Count::Words { long } else { short };
        shapes.into_iter()
            .find(|(count, acts)| fits(count_w(*count), *acts) && (width > WORDS_FROM || acts.is_none_or(|a| !a.delete)))
            .map_or(Shape { count: Count::Tip, acts: None }, |(count, acts)| Shape { count, acts })
    }
}

/// The bar of a set of `count` ticked rows, `open` of them open tabs, in a column `width` wide (`folded`: the rail, where
/// "✕" stands alone). `delete`: the window may delete; without the right "Delete" is dimmed and its tooltip says why.
pub(super) fn bar(count: usize, open: usize, delete: bool, width: f32, folded: bool) -> Node {
    let mut n = Node::new(bar_key(), Kind::Row);
    n.size.w = fill(); n.size.h = fixed(TOP_H);
    n.flex.align = Align::Center; n.flex.gap = GAP;
    n.style.padding = Edges { left: PAD, top: PAD, right: PAD, bottom: PAD };
    // The fill of a selected row: the mode reads apart from the column's plain head.
    n.style.fill = Some(Fills { normal: rustam_style::Role::Selected.color(), hover: None, pressed: None, disabled: None, selected: None });
    let words = trf("{0} selected", &[&count]);
    let shape = if folded { Shape { count: Count::Tip, acts: None } } else { Shape::of(width, count, open > 0) };
    n.children.push(exit_button(&words, shape.count == Count::Tip));
    let mut label = match shape.count {
        Count::Words => text(count_key(), &words, rustam_style::Role::Text.color(), 13.0, false),
        Count::Number => bold(text(count_key(), count.to_string(), rustam_style::Role::Text.color(), 15.0, false)),
        Count::Tip => return n,
    };
    // The count takes the room left, so the buttons stand at the right edge.
    label.size.w = fill();
    label.behave.tooltip = Some(words.clone());
    n.children.push(label);
    let Some(acts) = shape.acts else { return n };
    if open > 0 {
        let tip = if open == 1 { tr("Close 1 session").into_owned() } else { trf("Close {0} sessions", &[&open]) };
        n.children.push(act_button(Button::Close, &tr("Close"), (super::widgets::STOP_ICON, "■"), &tip, false, acts.close));
    }
    let tip = if count == 1 { tr("Delete 1 session").into_owned() } else { trf("Delete {0} sessions", &[&count]) };
    let delete_button = act_button(Button::Delete, &tr("Delete"), ("user-trash-symbolic", "🗑"), &tip, true, acts.delete);
    n.children.push(if delete { delete_button } else {
        let mut off = dimmed(delete_button);
        off.behave.tooltip = Some(tr(super::menu::NO_DELETE).into_owned());
        off
    });
    n
}
/// "✕": ends the mode; where the bar has no room for the count (`counts`) its tooltip counts the set too.
fn exit_button(words: &str, counts: bool) -> Node {
    let mut n = icon_button(Button::Exit.key(), "✕");
    n.size.w = fixed(BUTTON); n.size.h = fixed(BUTTON);
    n.flex.justify = Justify::Center;
    for child in &mut n.children { if let Kind::Leaf(Leaf::Text(spec)) = &mut child.kind { for s in &mut spec.spans { s.size = 18.0; } } }
    n.behave.tooltip = Some(if counts { format!("{}\n{words}", tr(EXIT_TIP)) } else { tr(EXIT_TIP).into_owned() });
    n
}
/// "Close" or "Delete": its words on a dialog's button 40 high (`danger`: the red one), or its icon on a flat square, the
/// words on the tooltip either way.
fn act_button(button: Button, label: &str, (icon, glyph): (&str, &str), tip: &str, danger: bool, words: bool) -> Node {
    let mut n = if words {
        let mut n = super::dialog::button_with(button.key(), label, danger, false);
        n.style.padding.left = LABEL_PAD; n.style.padding.right = LABEL_PAD;
        n
    } else {
        let mut n = super::theme_icons::with_symbol(icon_button(button.key(), glyph), icon);
        if danger { for child in &mut n.children { if let Kind::Leaf(Leaf::Image(spec)) = &mut child.kind { spec.tint = Some(rustam_style::Role::Danger.color()); } } }
        n
    };
    n.size.h = fixed(BUTTON);
    if !words { n.size.w = fixed(BUTTON); }
    n.behave.cursor = Cursor::Arrow;
    n.behave.tooltip = Some(tip.to_owned());
    n
}
fn bold(mut n: Node) -> Node {
    if let Kind::Leaf(Leaf::Text(spec)) = &mut n.kind { for s in &mut spec.spans { s.weight = 700; } }
    n
}

impl Ui {
    /// The bar of the set in place of the session column's head, while the set is not empty.
    pub(super) fn selbar(&self) -> Option<Node> {
        if self.state.marks.is_empty() { return None; }
        let column = self.state.shown_columns().1;
        Some(bar(self.state.marks.len(), self.marked_open().len(), self.rights().delete, column.shown(), column.folded))
    }
    /// A click on a button of the bar: "✕" lets the set go (the mode ends), "Close" and "Delete" ask their questions as the
    /// set's menu does. `None`: the key is no button of the bar.
    pub(super) fn selbar_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        let button = Button::of(key)?;
        match button {
            Button::Exit => Some(self.marks_clear()),
            Button::Close => { self.ask_close_marked(cx); Some(true) }
            Button::Delete => {
                if !self.rights().delete { return Some(false); }
                self.ask_delete_marked(cx);
                Some(true)
            }
        }
    }
    /// The script's `selection-exit`, `selection-close`, `selection-delete`: a press and a release of the left button on
    /// the middle of that button of the bar, by the window's own pointer path. Nothing without the bar or the button.
    pub(super) fn script_selbar(&mut self, button: Button, cx: &mut Cx) -> (usize, u64) {
        let Some(rect) = self.laid.get(button.key()).map(|i| i.rect) else { return (0, 0) };
        let k = f64::from(self.state.scale120) / 120.0;
        let (x, y) = (f64::from(rect.x + rect.w / 2) / k, f64::from(rect.y + rect.h / 2) / k);
        for ev in [InputEvent::Modifiers(Modifiers::default()), InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, InputEvent::PointerButton { x, y, button: 0x110, pressed: false }] {
            crate::app::Content::event(self, ev, cx);
        }
        self.rebuild(cx)
    }
}

/// The script's steps of the bar.
pub(super) fn parse_step(part: &str) -> Option<Button> {
    match part.trim() { "selection-exit" => Some(Button::Exit), "selection-close" => Some(Button::Close), "selection-delete" => Some(Button::Delete), _ => None }
}

#[cfg(test)]
mod tests;
