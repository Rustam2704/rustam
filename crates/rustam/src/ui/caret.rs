//! The caret of a text field, as a GTK entry and text view draw theirs: a line over the text at the caret's place that takes
//! no room in the text (not a character in it), and the box the input method is asked to stand at, from the same place.
//!
//! The field says where its caret is (`TextSpec::caret`: a span and a byte in it). The layout (`text::layout`) gives its
//! place on its line (`Lines::caret`); the painter draws the line there (`line`), and `ime_area` takes the same place from
//! the layout of the field's text as laid out now. One place, from one layout, for both.

use crate::app::{Cx, ImeArea, Rect};
use crate::panel_render::text::TextStyle;
use rustam_tree::{Kind, Laid, Leaf, Node, RectPx, TextSpec, logical_px};
use super::text::{self, Lines};

/// The width of the line, logical points (GTK's caret is one pixel wide at the text sizes of the window: its width is the font's
/// height × `gtk-cursor-aspect-ratio` 0.04, rounded).
pub(super) const CARET_W: f32 = 1.0;

/// The room before an empty field's placeholder: the caret stands at the start of the empty text and is drawn rightwards
/// from there (`line`), so a placeholder from the same start had its first letter under the line ("|ession name", the
/// owner's word of 6.12: move the placeholder, not the caret). Kept whether the field has the keyboard or not, so the
/// placeholder does not move when it takes it.
pub(super) const HINT_ROOM: f32 = CARET_W + 2.0;

/// The placeholder of an empty field: one muted leaf `HINT_ROOM` right of the text's start, as wide as the field allows;
/// the field's own text leaf (with the caret) stays before it, empty. Every field's placeholder is this one.
pub(super) fn hint(key: rustam_tree::Key, text: &str, size: f32, wrap: bool) -> Node {
    let span = rustam_tree::Span::plain(text, rustam_style::Role::TextMuted.color(), size);
    let mut n = Node::new(key, Kind::Leaf(Leaf::Text(TextSpec { spans: vec![span], wrap, ellipsis: !wrap, ..TextSpec::default() })));
    n.size.w = super::widgets::fill();
    n.style.padding.left = HINT_ROOM;
    n
}

/// The text of a one-line field (the leaf `<key>/text`, as wide as the field, with its caret) and, while the field is
/// empty, its placeholder `hint` (text and size) under it in one stack (`<key>/stack`), `HINT_ROOM` in (`hint`): the caret
/// stands at the start of the empty text, the placeholder past it. Every one-line field's text is this one.
pub(super) fn one_line(key: rustam_tree::Key, spans: Vec<rustam_tree::Span>, caret: Option<rustam_tree::Caret>, placeholder: Option<(&str, f32)>) -> Node {
    let mut body = Node::new(key.child_text("text"), Kind::Leaf(Leaf::Text(TextSpec { spans, wrap: false, ellipsis: true, caret, ..TextSpec::default() })));
    body.size.w = super::widgets::fill();
    let Some((text, size)) = placeholder else { return body };
    let mut stack = Node::new(key.child_text("stack"), Kind::Stack);
    stack.size.w = super::widgets::fill();
    stack.children = vec![hint(key.child_text("hint"), text, size, false), body];
    stack
}

/// The drawn line of the caret of `lines` laid out with its top left at (`left`, `top`), device pixels of the window.
pub fn line(lines: &Lines, (left, top): (i32, i32), scale120: u32) -> Option<Rect> {
    let (x, y, h) = lines.caret?;
    let (x0, y0) = (left + x, top + y);
    Some(Rect::new(x0, y0, x0 + logical_px(CARET_W, scale120).max(1), y0 + h))
}

/// The box the input method stands at, from the caret's place: `left`, `top` and `height` in device pixels of the window.
/// Every field of the window asks for its box through this.
pub fn ime_box(left: i32, top: i32, height: i32) -> ImeArea { ImeArea { rect: Rect::new(left, top, left + 1, top + height.max(1)) } }

/// The input method's box at the caret of the text leaf `key` as the window laid it out and the painter draws it: its text
/// laid out again in its content box (as `CanvasPainter::text` does) and the caret's place taken from it. `None` when the leaf
/// is not laid out or has no caret.
pub fn ime_area(root: &Node, laid: &Laid, key: rustam_tree::Key, scale120: u32, cx: &Cx) -> Option<ImeArea> {
    let (spec, inner) = laid_text(root, laid, key)?;
    let (x, y, h) = text::layout(spec, Some(inner.w), scale120.max(1), |s: &str, st: &TextStyle| cx.measure_text(s, st)).caret?;
    Some(ime_box(inner.x + x, inner.y + y, h))
}

/// The scroll of the one-line field's text leaf `key` as the window laid it out and the painter draws it (`Lines::scroll`; 0
/// when it does not follow its caret now: no keyboard). Its owner keeps it in the field's editor (`Editor::set_scroll`) after
/// every layout, so the next layout moves the text from where it is on screen. `None` when the leaf is not laid out.
pub fn scroll(root: &Node, laid: &Laid, key: rustam_tree::Key, scale120: u32, cx: &Cx) -> Option<i32> {
    let (spec, inner) = laid_text(root, laid, key)?;
    Some(text::layout(spec, Some(inner.w), scale120.max(1), |s: &str, st: &TextStyle| cx.measure_text(s, st)).scroll)
}

/// The text leaf `key` of the tree `root` as laid out in `laid`: its text and its content box (where the painter lays it out).
pub(super) fn laid_text<'a>(root: &'a Node, laid: &Laid, key: rustam_tree::Key) -> Option<(&'a TextSpec, RectPx)> {
    let item = laid.get(key)?;
    let node = item.node.iter().try_fold(root, |node, &i| node.children.get(i))?;
    let Kind::Leaf(Leaf::Text(spec)) = &node.kind else { return None };
    Some((spec, item.inner))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Size;
    use rustam_tree::{Caret, ImageRef, ImageSource, Span, TextSpec};
    use super::super::text::{layout, rgba};
    fn stub(s: &str, _: &TextStyle) -> Size { Size { w: s.chars().count() as u32 * 8, h: 16 } }
    fn plain(s: &str) -> Span { Span::plain(s, rgba(255, 255, 255), 13.0) }
    fn at(span: usize, at: usize) -> Option<Caret> { Some(Caret { span, at, color: rgba(1, 2, 3), size: 13.0, scroll: None, selection: None }) }

    /// The caret inside a word takes no room: the text stands where it stands without it (the old "▏" took the width of a
    /// character and left a gap, "sa▏ mple"), and the caret's place is the end of the text before it.
    #[test]
    fn the_caret_takes_no_room_and_stands_after_the_text_before_it() {
        let with = TextSpec { spans: vec![plain("sample")], caret: at(0, 2), ..TextSpec::default() };
        let without = TextSpec { spans: vec![plain("sample")], ..TextSpec::default() };
        let (a, b) = (layout(&with, Some(500), 120, stub), layout(&without, Some(500), 120, stub));
        assert_eq!((a.size, a.pieces.len()), (b.size, b.pieces.len()), "the same text and size with the caret as without");
        assert_eq!(a.caret, Some((16, 0, 16)));
        assert_eq!(b.caret, None);
        assert_eq!(line(&a, (100, 50), 120), Some(Rect::new(116, 50, 117, 66)), "a line one pixel wide, a line of text high");
        let two = TextSpec { spans: vec![plain("sa"), plain("mple")], caret: at(1, 0), ..TextSpec::default() };
        assert_eq!(layout(&two, Some(500), 120, stub).caret, Some((16, 0, 16)), "at the start of the second span: the same place");
        let end = TextSpec { spans: vec![plain("sa"), plain("mple")], caret: at(2, 0), ..TextSpec::default() };
        assert_eq!(layout(&end, Some(500), 120, stub).caret, Some((48, 0, 16)), "after the last span");
    }
    /// On a wrapped text the caret stands on its line; after a new line at the start of the next; in an empty field at its
    /// start with a line's height.
    #[test]
    fn the_caret_stands_on_its_wrapped_line_and_an_empty_field_is_a_line_high() {
        let spec = TextSpec { spans: vec![plain("one two three")], wrap: true, caret: at(0, 11), ..TextSpec::default() };
        assert_eq!(layout(&spec, Some(64), 120, stub).caret, Some((24, 16, 16)), "\"thr\" on the second line, 3 × 8 from its start");
        let newline = TextSpec { spans: vec![plain("ab\n")], wrap: true, caret: at(0, 3), ..TextSpec::default() };
        let lines = layout(&newline, Some(64), 120, stub);
        assert_eq!((lines.caret, lines.size.h), (Some((0, 16, 16)), 32), "after the new line: the next line, which it makes high");
        let empty = layout(&TextSpec { wrap: true, caret: at(0, 0), ..TextSpec::default() }, Some(64), 120, stub);
        assert_eq!((empty.caret, empty.size.h), (Some((0, 0, 16)), 16));
    }
    /// A line that holds a thumbnail puts its text at its middle; the caret goes with the text, not with the picture.
    #[test]
    fn the_caret_on_a_line_with_a_picture_stands_with_its_text() {
        let picture = Span { text: String::new(), image: Some(ImageRef { source: ImageSource::Raster(1), width: 24.0, height: 36.0 }), ..plain("") };
        let spec = TextSpec { spans: vec![plain("ab"), picture, plain("cd")], wrap: true, caret: at(2, 0), ..TextSpec::default() };
        let lines = layout(&spec, Some(1000), 120, stub);
        let cd = lines.pieces.iter().find(|p| p.text == "cd").unwrap();
        assert_eq!(lines.caret, Some((cd.x, cd.y, 16)), "level with the text after it, right after the picture's room");
        assert_eq!(cd.y, 10);
    }
    /// A shortened line (an ellipsis) keeps the caret inside what is shown and loses one past it.
    #[test]
    fn a_shortened_line_keeps_a_caret_it_shows() {
        let spec = |c| TextSpec { spans: vec![plain("abcdefghij")], ellipsis: true, caret: at(0, c), ..TextSpec::default() };
        assert_eq!(layout(&spec(2), Some(48), 120, stub).caret, Some((16, 0, 16)));
        assert_eq!(layout(&spec(10), Some(48), 120, stub).caret, None);
    }
    /// A one-line field with the keyboard (`Caret::scroll`) is not shortened: a long text with the caret at its end scrolls so
    /// that the caret's line is inside the field; from there the text stays while the caret goes back inside it, and follows
    /// it past the left edge (`gtk_text_adjust_scroll`); a shorter text comes back to the start.
    #[test]
    fn a_field_with_the_keyboard_scrolls_its_text_to_the_caret() {
        let field = |text: &str, c, from| TextSpec { spans: vec![plain(text)], ellipsis: true, caret: Some(Caret { scroll: Some(from), ..at(0, c).unwrap() }), ..TextSpec::default() };
        let end = layout(&field("abcdefghij", 10, 0), Some(48), 120, stub);
        assert_eq!(end.pieces.iter().map(|p| (p.text.as_str(), p.x)).collect::<Vec<_>>(), [("abcdefghij", -33)], "no \"…\": the whole text, 80 wide, scrolled left");
        assert_eq!((end.scroll, end.caret), (33, Some((47, 0, 16))), "the caret's line, 1 wide, ends at the field's right edge, 48");
        let line = line(&end, (100, 0), 120).unwrap();
        assert!(line.x0 >= 100 && line.x1 <= 148, "the drawn caret is inside the field: {line:?}");
        let back = layout(&field("abcdefghij", 9, end.scroll), Some(48), 120, stub);
        assert_eq!((back.scroll, back.caret.map(|c| c.0)), (33, Some(39)), "one back: the text stays, the caret moves");
        let start = layout(&field("abcdefghij", 0, end.scroll), Some(48), 120, stub);
        assert_eq!((start.scroll, start.caret.map(|c| c.0)), (0, Some(0)), "to the start: the text follows it");
        assert_eq!(layout(&field("abc", 3, end.scroll), Some(48), 120, stub).scroll, 0, "a text that fits is not scrolled");
        let again = layout(&field("abcdefghij", 10, end.scroll), Some(48), 120, stub);
        assert_eq!((again.scroll, again.caret), (end.scroll, end.caret), "laid out again from its own scroll: the same place");
    }
    /// The selection is a box of its ground under exactly the selected characters, a line of text high, from the same layout
    /// as the caret (GTK's `selection` node): in a plain text, in a scrolled field (moved with the text), on two wrapped lines,
    /// and through the editor (`edit_spans_with`).
    #[test]
    fn the_selection_is_a_box_under_the_selected_characters_from_the_same_layout() {
        let ground = rgba(9, 9, 9);
        let spec = |spans: Vec<Span>, sel, scroll, wrap| TextSpec { spans, wrap, ellipsis: !wrap, caret: Some(Caret { scroll, selection: Some(sel), ..at(1, 0).unwrap() }), ..TextSpec::default() };
        let plain3 = || vec![plain("ab"), plain("cde"), plain("fg")];
        let laid = layout(&spec(plain3(), (1, 2, ground), None, false), Some(500), 120, stub);
        assert_eq!(laid.selection, [RectPx { x: 16, y: 0, w: 24, h: 16 }], "under \"cde\": after 2 × 8, 3 × 8 wide");
        assert_eq!(super::super::text::selection_boxes(&laid, (100, 50)).collect::<Vec<_>>(), [Rect::new(116, 50, 140, 66)]);
        let scrolled = layout(&spec(vec![plain("abcdefghij"), plain("kl")], (1, 2, ground), Some(0), false), Some(48), 120, stub);
        assert_eq!(scrolled.scroll, 33, "the caret before \"kl\" at 80 brought in at the right edge");
        assert_eq!(scrolled.selection, [RectPx { x: 80 - 33, y: 0, w: 16, h: 16 }], "the box moves with the scrolled text");
        let wrapped = layout(&spec(vec![plain("one "), plain("two three"), plain(" four")], (1, 2, ground), None, true), Some(64), 120, stub);
        assert_eq!(wrapped.selection, [RectPx { x: 32, y: 0, w: 32, h: 16 }, RectPx { x: 0, y: 16, w: 40, h: 16 }], "a box on each line of the selected text");
        assert!(layout(&TextSpec { spans: plain3(), caret: at(1, 0), ..TextSpec::default() }, Some(500), 120, stub).selection.is_empty(), "nothing selected: no box");
        let mut e = rustam_edit::Editor::new();
        e.set_text("hello world");
        e.set_caret(rustam_edit::Pos { line: 0, col: 0 }, false);
        e.set_caret(rustam_edit::Pos { line: 0, col: 5 }, true);
        let (spans, caret) = super::super::overview::edit_spans_with(&e, 13.0, rgba(1, 2, 3));
        let lines = layout(&TextSpec { spans, caret: Some(caret), ..TextSpec::default() }, Some(500), 120, stub);
        assert_eq!(lines.selection, [RectPx { x: 0, y: 0, w: 40, h: 16 }], "\"hello\" selected in the editor: the box under its five characters");
    }
    #[test]
    fn the_input_method_box_is_one_pixel_wide_and_at_least_one_high() {
        assert_eq!(ime_box(5, 7, 0).rect, Rect::new(5, 7, 6, 8));
        assert_eq!(ime_box(5, 7, 18).rect, Rect::new(5, 7, 6, 25));
    }
}
