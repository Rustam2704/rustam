//! The caret of a text field, as a GTK entry and text view draw theirs: a line over the text at the caret's place that takes
//! no room in the text (not a character in it), and the box the input method is asked to stand at, from the same place.
//!
//! The field says where its caret is (`TextSpec::caret`: a span and a byte in it). The layout (`text::layout`) gives its
//! place on its line (`Lines::caret`); the painter draws the line there (`line`), and `ime_area` takes the same place from
//! the layout of the field's text as laid out now. One place, from one layout, for both.

use crate::app::{Cx, ImeArea, Rect};
use crate::panel_render::text::TextStyle;
use rustam_tree::{Kind, Laid, Leaf, Node, logical_px};
use super::text::{self, Lines};

/// The width of the line, logical points (GTK's caret is one pixel wide at the text sizes of the window: its width is the font's
/// height × `gtk-cursor-aspect-ratio` 0.04, rounded).
const CARET_W: f32 = 1.0;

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
    let item = laid.get(key)?;
    let node = item.node.iter().try_fold(root, |node, &i| node.children.get(i))?;
    let Kind::Leaf(Leaf::Text(spec)) = &node.kind else { return None };
    let lines = text::layout(spec, Some(item.inner.w), scale120.max(1), |s: &str, st: &TextStyle| cx.measure_text(s, st));
    let (x, y, h) = lines.caret?;
    Some(ime_box(item.inner.x + x, item.inner.y + y, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Size;
    use rustam_tree::{Caret, ImageRef, ImageSource, Span, TextSpec};
    use super::super::text::{layout, rgba};
    fn stub(s: &str, _: &TextStyle) -> Size { Size { w: s.chars().count() as u32 * 8, h: 16 } }
    fn plain(s: &str) -> Span { Span::plain(s, rgba(255, 255, 255), 13.0) }
    fn at(span: usize, at: usize) -> Option<Caret> { Some(Caret { span, at, color: rgba(1, 2, 3), size: 13.0 }) }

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
    #[test]
    fn the_input_method_box_is_one_pixel_wide_and_at_least_one_high() {
        assert_eq!(ime_box(5, 7, 0).rect, Rect::new(5, 7, 6, 8));
        assert_eq!(ime_box(5, 7, 18).rect, Rect::new(5, 7, 6, 25));
    }
}
