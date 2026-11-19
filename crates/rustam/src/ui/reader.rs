//! The reader of a saved conversation: the work area of a row without a terminal.
//!
//! Who owns what:
//! - which conversation is open, and everything about it (the read result, the paragraphs, the "Tool output"
//!   switch, the search text): `Host.open`, one value held by `Ui` in one field. The tree is made from it on every
//!   rebuild; nothing is kept in the tree;
//! - the row the reader follows is the selected row of the window (`view::selected_reader`); `Host::sync` is called
//!   wherever the terminal node follows the row, and opens or drops the reader. One reading per opening;
//! - the file is read once, on one worker thread that ends with the reading; the result comes to the loop through
//!   a channel (as the data load does) and is taken in `Ui::wake`;
//! - what is visible, the heights and the scroll position: the `Pager` (`rustam-pager`) of the open conversation. The
//!   tree's scroll offset of `READER_SCROLL` is written from it before every layout; a wheel turn is read back from
//!   the tree (`Host::scrolled`). The hits of the search are the pager's too; the painted boxes are made from them
//!   for the paragraphs that are in the tree;
//! - what has the keyboard: `Reader.focus`, one value for the reader (the text, the search field or the composer). Ctrl+F,
//!   Esc and a click move it; the keys, the paste and the input method go to the field that has it and to no other;
//! - the search field: `Ready.find` (a `rustam_edit::Editor`, as the composer's), and the text searched for, `Ready.query` (its first
//!   line). Every edit of the field makes the query follow it (`sync_query`); the pager finds the hits;
//! - the selection of the conversation's text: `Ready.chosen`, two places (block, byte of the paragraph's whole text, `Spot`), not
//!   points of the screen, so scrolling, zoom and a new layout keep it; a reading of the same file keeps it when the paragraphs it
//!   covers did not change, another conversation has none. A press of the left button on a paragraph begins it (`Ready.drag`), the
//!   moves of the pointer carry it (above or below the text they scroll the reader, one step a move), the release puts it in the
//!   primary selection; Ctrl+C copies it; Ctrl+A in the text selects all that is shown, Esc in the text lets it go (before
//!   Esc clears the search). Its text is made from the conversation, never from the screen;
//! - the size of the text: the config's `font` size (`Settings`, given to every layout) times the zoom; the tool output is 0.9 of it;
//! - the message being written: `Reader.compose` (`Composer`: the `rustam_edit::Editor`, the scroll of the field, whether the
//!   message is on its way). It lives as long as the reader is open. Sending asks `Ui` to start a session that resumes the
//!   conversation with the text as its first message (`reader_send`); the field is emptied by the `Added` of that session,
//!   and keeps its text when the start fails (`launch.rs` tells it, `compose_done` / `compose_failed`);
//! - which file the reader shows, and what the last reading of it saw (its size and time): `Reader.shown` / `Reader.stamp`; the
//!   row's own file is `Reader.origin`. A reading in flight is `Reader.reading` (one at a time). "Refresh" and a second choice of the
//!   row read the file again only when its stamp changed; "Previous transcript" reads the file the conversation says it continues
//!   (when it is an existing file other than the one shown), and choosing the row again goes back to the row's own file. Nothing
//!   watches the transcript files: this window has no event for them, so the owner asks;
//! - the font zoom of the reader and the composer: `Host.zoom`, one value for every reader of the window (it lives as long as the
//!   window); a change makes the pager forget the heights and keep the first visible paragraph;
//! - pasted pictures and attached picture files (the old hub's `connect_attachments`): the composer asks the board with
//!   `Cx::paste_picture`, so a bare picture comes as its bytes (the terminal asks with `Cx::paste` and never gets them). The
//!   picture is saved as a PNG in the old hub's paste folder on a worker; the worker's answer comes through the reader's work
//!   channel (`Work`) and its `@path` is put at the caret. A picture file's thumbnail is made on a worker too;
//! - the thumbnails: each stands in the editor's text as one character of its own, its anchor (the old hub's child anchor),
//!   so the editor's edits and undo carry it; `Composer.thumbs` (each anchor's `@path` and size) and `Composer.pictures`
//!   (their pixels, which the painter draws through `Host::thumbs`) are kept until the field is emptied. An anchor is drawn as
//!   its picture while its `@path` follows it unchanged (`Composer::with_thumbs`) and is never part of the text sent or copied;
//! - files dropped on the composer (`InputEvent::Dropped` over its box): taken as a paste of copied files (`compose_paste`);
//! - the paste folder's old files: removed once, at the window's start, on a worker (`Host::attach`).
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration as Interval, Instant, SystemTime};
use crate::term::Look;
use calloop::{LoopHandle, channel};
use unicode_segmentation::UnicodeSegmentation;
use chrono::{Duration, Local, Utc};
use rustam_data::store::transcript::{self, Block, Role, Transcript};
use rustam_edit::{Editor, Move, Pos};
use rustam_pager::{Hit, Item, Pager};
use rustam_tree::{Align, Behave, Caret, Color, Cursor, Edges, Fills, Flex, ImageRef, ImageSource, Key, Kind, Leaf, Measure, Node, Offset, RectPx, ScrollAxis, ScrollSpec, Span, Stroke, TextSpec, Point, logical_px};
use tiny_skia::{IntSize, Pixmap};
use crate::app::{Board, Cx, Pasted};
use crate::panel_render::text::TextStyle;
use crate::wl::Win;
use super::Ui;
use super::menu::{Act, Target};
use super::overview::{edit_spans_with, offset as text_offset};
use super::text::{self, MeasureCache, TextMeasure, rgba};
use super::view::{READER_SCROLL, ViewState, dimmed};
use super::widgets::{ACCENT, MUTED, TEXT, fill, fixed, panel, text as text_node, text_button};
use crate::wl::input::{InputEvent, Modifiers};

/// The key of the "Tool output" switch in the reader's bar.
pub const READER_TOOLS: &str = "reader-tools";
/// The box of the composer (a click on it gives it the keyboard), its scrolling text and its "Send" button.
pub fn compose_field_key() -> Key { Key::from_text("reader-compose") }
/// The composer's text leaf (inside its scroll).
fn compose_text_key() -> Key { Key::from_text("reader-compose-text") }
pub fn compose_scroll_key() -> Key { Key::from_text("reader-compose-scroll") }
pub fn compose_send_key() -> Key { Key::from_text("reader-compose-send") }
pub fn find_key() -> Key { Key::from_text("reader-find") }
fn find_text_key() -> Key { Key::from_text("reader-find-text") }
/// The key of a paragraph of the conversation in the tree (its id is its block's index) and of its text.
fn para_key(id: u64) -> Key { Key::from_text("para").child_number(id) }
/// The size of the search field's text, and its padding on the left.
const FIND_SIZE: f32 = 12.0;
const FIND_PAD: f32 = 8.0;
/// The buttons of the reader's bar (the "Tool output" switch is `READER_TOOLS`).
pub fn resume_key() -> Key { Key::from_text("reader-resume") }
pub fn refresh_key() -> Key { Key::from_text("reader-refresh") }
pub fn previous_key() -> Key { Key::from_text("reader-previous") }
pub fn top_key() -> Key { Key::from_text("reader-top") }
pub fn actions_key() -> Key { Key::from_text("reader-actions") }
/// The most blocks of one conversation the reader takes.
pub const LIMIT: usize = 20_000;
const PAD: f32 = 18.0;
const BAR: f32 = 44.0;
/// The header: the name of the conversation and the line under it.
const HEAD: f32 = 46.0;
/// The font zoom: a step multiplies or divides by `ZOOM_STEP`; the limits are the old hub's.
const ZOOM_STEP: f32 = 1.2;
const ZOOM_MIN: f32 = 0.5;
const ZOOM_MAX: f32 = 4.0;
const NOTE: f32 = 22.0;
const GAP: f32 = 14.0;
const ESTIMATE: f32 = 48.0;
const MARGIN: f32 = 240.0;
/// The composer: the box grows with the text from `FIELD_MIN` to `FIELD_MAX`, then its text scrolls after the caret.
const FIELD_MIN: f32 = 48.0;
const FIELD_MAX: f32 = 144.0;
const FIELD_PAD_X: f32 = 10.0;
const FIELD_PAD_Y: f32 = 6.0;
const COMPOSE_PAD: f32 = 8.0;
const SEND_W: f32 = 72.0;
const COMPOSE_GAP: f32 = 8.0;
const HINT: &str = "Message — sending resumes this session";
const TEXT_SIZE: f32 = 13.0;
const CLEAR: Color = Color { r: 0, g: 0, b: 0, a: 0 };

/// The result of one reading: the number of its request (`Reading::ask`), and the conversation or the error text.
pub type Done = (u64, Result<Transcript, String>);

/// The path the sample model (`--sample`) gives its conversation: it is made in memory, no file is read.
pub fn sample_path() -> PathBuf { PathBuf::from("/rustam-sample/transcript.jsonl") }
/// A conversation of 300 blocks, made in memory.
pub fn sample_transcript() -> Transcript {
    // The sample is one file read again and again: its times are the same at every reading (taken at the first one), as a file's are.
    static FIRST_READ: std::sync::LazyLock<chrono::DateTime<Utc>> = std::sync::LazyLock::new(Utc::now);
    let now = *FIRST_READ;
    let blocks = (0..300).map(|i| {
        let role = match i % 6 { 0 => Role::User, 1 | 4 => Role::Assistant, 2 => Role::Tool, 3 => Role::ToolResult, 5 => Role::Assistant, _ => Role::System };
        let text = match role {
            Role::User => format!("Sample question {i}: why does the reader keep the sample word in every message?"),
            Role::Tool => format!("Read(file_{i}.rs)"),
            Role::ToolResult => format!("line one of the output {i}\nline two of the output {i}\nthe sample output ends here"),
            _ => format!("Sample answer {i}. {}", "This is a longer paragraph of the sample conversation, made to wrap over several lines of the work area. ".repeat(1 + (i % 4) as usize)),
        };
        Block { role, time: Some(now - Duration::minutes(300 - i64::from(i))), text }
    }).collect();
    Transcript { blocks, previous: None, truncated: false, total_lines: 300 }
}

fn name_of(role: Role) -> Option<&'static str> {
    match role { Role::User => Some("You"), Role::Assistant => Some("Claude"), Role::ToolResult => Some("Tool output"), Role::System => Some("System"), Role::Summary => Some("Summary"), Role::Tool => None }
}
fn label_color(role: Role) -> Color {
    match role { Role::User => ACCENT, Role::Assistant => TEXT, _ => MUTED }
}
/// The label line of a paragraph as the old hub's text has it: the role and the local time, then a new line; none for a tool call.
fn label_of(block: &Block) -> Option<String> {
    let name = name_of(block.role)?;
    Some(block.time.map_or_else(|| format!("{name}\n"), |t| format!("{name} · {}\n", t.with_timezone(&Local).format("%H:%M"))))
}
/// The whole text of a paragraph, its label line and its text: what the selection counts its places in.
fn full_of(block: &Block) -> String {
    let mut full = label_of(block).unwrap_or_default();
    full.push_str(&block.text);
    full
}
/// The tool output is smaller: the old hub's `tool_result` tag has the scale 0.9.
const TOOL_SCALE: f32 = 0.9;
/// The size of the reader's text, logical px: the size of the config's `font` (pt, at 96 dpi, as GTK takes it) times the zoom.
fn text_px(pt: f64, zoom: f32) -> f32 { (pt * 96.0 / 72.0) as f32 * zoom }
/// The text of a paragraph at the size `size` (logical px): the label line (role and local time; none for a tool call) and the
/// text, both of the paragraph's size, as one tag of the old hub covers both. The second number is where the text begins in the
/// joined string (what the hits count from). `family`: the config's font family (the old hub's text view is monospace in it); `None`:
/// the interface font.
fn spec_of(block: &Block, size: f32, family: Option<&Arc<str>>) -> (TextSpec, usize) {
    let size = if block.role == Role::ToolResult { size * TOOL_SCALE } else { size };
    let mut spans = Vec::new();
    let mut body_at = 0;
    if let Some(line) = label_of(block) {
        body_at = line.len();
        spans.push(Span { text: line, color: label_color(block.role), size, weight: 700, italic: false, image: None, family: family.cloned() });
    }
    let color = match block.role { Role::User | Role::Assistant => TEXT, _ => MUTED };
    spans.push(Span { text: block.text.clone(), color, size, weight: 400, italic: matches!(block.role, Role::System | Role::Summary), image: None, family: family.cloned() });
    (TextSpec { spans, wrap: true, ellipsis: false, selectable: false, caret: None }, body_at)
}

/// The font zoom of the readers and their composers, a factor between `ZOOM_MIN` and `ZOOM_MAX`; 1.0 is the size they have at the start.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Zoom(f32);
impl Default for Zoom { fn default() -> Self { Self(1.0) } }
impl Zoom {
    /// One step bigger (`dir` above 0), smaller (below 0), or back to 1.0 (0).
    fn stepped(self, dir: i32) -> Self {
        match dir.signum() { 1 => Self((self.0 * ZOOM_STEP).min(ZOOM_MAX)), -1 => Self((self.0 / ZOOM_STEP).max(ZOOM_MIN)), _ => Self(1.0) }
    }
}

/// What the reading of a file saw of it: its size and time of change. A file is read again only when the stamp is another one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp { modified: Option<SystemTime>, len: u64 }
/// The stamp of the regular file at `path`; `None` when there is no such file.
fn stat(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some(Stamp { modified: meta.modified().ok(), len: meta.len() })
}
fn px(logical: f32, scale: u32) -> i32 { logical_px(logical, scale) }
fn logical(device: i32, scale: u32) -> f32 { device as f32 * 120.0 / scale.max(1) as f32 }

/// A box under the text, device pixels inside the paragraph, and whether it is the current hit.
type Box4 = (i32, i32, i32, i32, bool);
/// Where each piece of a layout begins in the joined text of its spans (the pieces leave the new lines out).
fn piece_starts(full: &str, pieces: &[text::Piece]) -> Vec<usize> {
    let mut at = 0;
    pieces.iter().map(|piece| {
        while full[at..].starts_with('\n') { at += 1; }
        let start = at;
        at += piece.text.len();
        start
    }).collect()
}
/// The boxes under the byte ranges `ranges` of the joined text of `spec`, device pixels inside the paragraph, each with the
/// number of its range; from the same layout the painter makes.
fn range_boxes(spec: &TextSpec, (width, scale): (i32, u32), cx: &Cx, ranges: &[(usize, usize)]) -> Vec<(usize, i32, i32, i32, i32)> {
    let measure = |s: &str, st: &TextStyle| cx.measure_text(s, st);
    let lines = text::layout(spec, Some(width), scale, measure);
    let full: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
    let starts = piece_starts(&full, &lines.pieces);
    let mut out = Vec::new();
    for (k, &(start, end)) in ranges.iter().enumerate() {
        for (piece, &from) in lines.pieces.iter().zip(&starts) {
            let to = from + piece.text.len();
            let (a, b) = (start.max(from), end.min(to));
            if a >= b { continue; }
            let st = text::style(&piece.span, 1.0);
            let (Some(head), Some(upto)) = (piece.text.get(..a - from), piece.text.get(..b - from)) else { continue };
            let x0 = measure(head, &st).w as i32;
            let x1 = measure(upto, &st).w as i32;
            let height = measure("Mg", &st).h as i32;
            out.push((k, piece.x + x0, piece.y, (x1 - x0).max(1), height.max(1)));
        }
    }
    out
}
/// The boxes of the hits `hits` of one paragraph: where the text of each lies.
fn hit_boxes(spec: &TextSpec, body_at: usize, size: (i32, u32), cx: &Cx, hits: &[Hit], (first, current): (usize, Option<usize>)) -> Vec<Box4> {
    let ranges: Vec<_> = hits.iter().map(|h| (h.start + body_at, h.end + body_at)).collect();
    range_boxes(spec, size, cx, &ranges).into_iter().map(|(k, x, y, w, h)| (x, y, w, h, current == Some(first + k))).collect()
}
/// The place in the joined text of a laid-out paragraph nearest to the point (`x`, `y`), device pixels inside the paragraph: on
/// the line the point is on, the boundary of characters nearest to it; above the first line the beginning, below the last the end.
fn spot_in(full: &str, lines: &text::Lines, measure: impl Fn(&str, &TextStyle) -> crate::app::Size, (x, y): (i32, i32)) -> usize {
    let starts = piece_starts(full, &lines.pieces);
    if y >= lines.size.h { return full.len(); }
    let Some(line) = lines.pieces.iter().map(|p| p.y).filter(|&top| top <= y).max() else { return 0 };
    let on: Vec<usize> = (0..lines.pieces.len()).filter(|&k| lines.pieces[k].y == line).collect();
    let Some(&last) = on.last() else { return 0 };
    for &k in &on {
        let piece = &lines.pieces[k];
        let st = text::style(&piece.span, 1.0);
        if k != last && x >= piece.x + measure(&piece.text, &st).w as i32 { continue; }
        let mut left = 0;
        for (i, g) in piece.text.grapheme_indices(true) {
            let right = measure(&piece.text[..i + g.len()], &st).w as i32;
            if x < piece.x + (left + right) / 2 { return starts[k] + i; }
            left = right;
        }
        return starts[k] + piece.text.len();
    }
    starts[last] + lines.pieces[last].text.len()
}
/// The word of `full` at the byte `at` (the boundaries of words as Unicode gives them; a run of blanks is a word of its own).
fn word_at(full: &str, at: usize) -> (usize, usize) {
    let mut found = (full.len(), full.len());
    for (start, word) in full.split_word_bound_indices() {
        found = (start, start + word.len());
        if at < start + word.len() { break; }
    }
    found
}
/// The line of `full` at the byte `at`: from the new line before it to the new line after it.
fn line_at(full: &str, at: usize) -> (usize, usize) {
    let at = at.min(full.len());
    let start = full[..at].rfind('\n').map_or(0, |n| n + 1);
    let end = full[at..].find('\n').map_or(full.len(), |n| at + n);
    (start, end)
}
/// The lines on screen of a laid-out paragraph: for each line of the layout, the bytes of the joined text it shows (its
/// pieces, with the blank a wrap leaves at its end). An empty line has no pieces and so no line here.
fn display_rows(full: &str, lines: &text::Lines) -> Vec<(usize, usize)> {
    let mut rows: Vec<(i32, usize, usize)> = Vec::new();
    for (piece, from) in lines.pieces.iter().zip(piece_starts(full, &lines.pieces)) {
        let to = from + piece.text.len();
        match rows.last_mut() { Some(row) if row.0 == piece.y => row.2 = to, _ => rows.push((piece.y, from, to)) }
    }
    rows.into_iter().map(|(_, a, b)| (a, b)).collect()
}
/// What three clicks at the byte `at` select, as the old hub's text view (`GtkTextView`) does: its line on screen, not the
/// line between new lines (`gtk_text_view_extend_selection`, `GTK_TEXT_EXTEND_SELECTION_LINE`, GTK 4.24). The line on screen
/// is the first of the place's line of text whose end is past the place (else its last); it is selected from its start to
/// its end, and a line that wraps ends before its last character (the blank where it wraps: `move_iter_to_line_end`). A place
/// at the very start of a line on screen (or on an empty line) selects nothing, as there.
fn display_line_at(full: &str, rows: &[(usize, usize)], at: usize) -> (usize, usize) {
    let at = at.min(full.len());
    let (start, end) = line_at(full, at);
    let mut found = None;
    for &(a, b) in rows.iter().filter(|&&(a, b)| a >= start && b <= end) {
        found = Some((a, b));
        if at < b { break; }
    }
    let Some((a, b)) = found.filter(|&(a, _)| a != at) else { return (at, at) };
    let b = if b < end { full[..b].chars().next_back().map_or(b, |c| b - c.len_utf8()) } else { b };
    (a, b.max(a))
}
/// The lines on screen of one paragraph (see `display_rows`), for three clicks on it.
type Rows = Vec<(usize, usize)>;

/// The place in a field's editor nearest to the device point (`x`, `y`) inside the field's text node: the text as the field
/// draws it (`edit_spans_with`: the input method's preview and the caret mark at the caret), laid out as the painter lays it
/// (`wrap` and `width` as the node's), the boundary of characters nearest (`spot_in`). The preview and the mark are not the
/// editor's text: a point on them is the caret's place. For any field of the window drawn with `edit_spans_with`.
pub(super) fn field_pos(editor: &Editor, look: (f32, bool, Option<i32>), scale: u32, cx: &Cx, point: (i32, i32)) -> Pos {
    field_pos_by(editor, look, scale, |s: &str, st: &TextStyle| cx.measure_text(s, st), point)
}
fn field_pos_by(editor: &Editor, (size, wrap, width): (f32, bool, Option<i32>), scale: u32, measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy, (x, y): (i32, i32)) -> Pos {
    let (spans, caret) = edit_spans_with(editor, size, TEXT);
    let spec = TextSpec { spans, wrap, ellipsis: false, selectable: false, caret: Some(caret) };
    let lines = text::layout(&spec, width, scale.max(1), measure);
    let drawn: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
    // A field of one line: wherever the point is in its height, it is on its line.
    let at = spot_in(&drawn, &lines, measure, (x, if wrap { y } else { 0 }));
    pos_of(editor, editor_byte(editor, |_| false, at))
}
/// The byte of the editor's text joined by new lines that the byte `at` of its drawn text stands for. The drawn text is the
/// editor's without the characters `hidden` (the composer's thumbnail anchors: a picture or nothing in their place), with the
/// input method's preview at the caret (the caret's mark adds no text). A place inside the preview is the caret's; a place at
/// hidden characters is after them.
fn editor_byte(editor: &Editor, hidden: impl Fn(char) -> bool, at: usize) -> usize {
    let full = editor.lines().join("\n");
    let caret = text_offset(editor.lines(), editor.caret()).min(full.len());
    let shown = |s: &str| s.chars().filter(|c| !hidden(*c)).map(char::len_utf8).sum::<usize>();
    let (caret_drawn, extra) = (shown(&full[..caret]), editor.preedit().map_or(0, |(p, _)| p.len()));
    let at = if at <= caret_drawn { at } else if at < caret_drawn + extra { caret_drawn } else { at - extra };
    let mut seen = 0;
    for (i, c) in full.char_indices() {
        if hidden(c) { continue; }
        if seen >= at { return i; }
        seen += c.len_utf8();
    }
    full.len()
}
/// The byte `byte` of the editor's text joined by new lines, as a line and a column of characters (graphemes, as the editor
/// counts).
fn pos_of(editor: &Editor, byte: usize) -> Pos {
    let mut rest = byte;
    for (line, text) in editor.lines().iter().enumerate() {
        if rest <= text.len() { return Pos { line, col: text.get(..rest).unwrap_or(text).graphemes(true).count() }; }
        rest -= text.len() + 1;
    }
    Pos { line: editor.lines().len().saturating_sub(1), col: editor.lines().last().map_or(0, |l| l.graphemes(true).count()) }
}
/// The left button in a field held by a `rustam_edit::Editor`, as a GTK entry takes it: one click puts the caret at the place
/// (with Shift it carries the selection there), two select the word, three the whole text; a drag with the button held carries
/// the selection to the pointer. It keeps the last press (to count the clicks) and whether the button is held since a press in
/// the field. For any field of the window: its owner keeps one of these next to the editor.
#[derive(Default)]
pub(super) struct FieldPointer { last: Option<(Instant, (f64, f64), u8)>, held: bool }
impl FieldPointer {
    /// A press of the left button at the logical point `at` on the place `pos` of `editor`.
    pub(super) fn press(&mut self, editor: &mut Editor, pos: Pos, at: (f64, f64), now: Instant, shift: bool) {
        match self.count(at, now) { 1 => editor.set_caret(pos, shift), 2 => editor.select_word_at(pos), _ => editor.select_all() }
    }
    /// A press at the logical point `at`: which click of a run it is (1, 2 or 3; a fourth begins again), the button held.
    fn count(&mut self, at: (f64, f64), now: Instant) -> u8 {
        let n = match self.last {
            Some((t, p, n)) if now.saturating_duration_since(t) <= MULTI_CLICK && (p.0 - at.0).abs() <= CLICK_SLOP && (p.1 - at.1).abs() <= CLICK_SLOP => if n >= 3 { 1 } else { n + 1 },
            _ => 1,
        };
        self.last = Some((now, at, n));
        self.held = true;
        n
    }
    /// The button is held since a press in the field.
    pub(super) fn held(&self) -> bool { self.held }
    /// The pointer moved with the button held, to the place `pos`: the selection runs from where it began to there.
    pub(super) fn drag(&mut self, editor: &mut Editor, pos: Pos) -> bool {
        if !self.held || editor.caret() == pos { return false; }
        editor.set_caret(pos, true);
        true
    }
    /// The button went up: the press is over. True when it was held.
    pub(super) fn release(&mut self) -> bool { std::mem::take(&mut self.held) }
}
/// The left button in the composer, as the old hub's text view (`GtkTextView`, `gtk_text_view_click_gesture_pressed` and
/// `gtk_text_view_extend_selection`, GTK 4.24) takes it: one click puts the caret at the place (with Shift it carries the
/// selection there from its other end), two select the word, three the line on screen (`display_line_at`); a drag with the
/// button held carries the selection on by the same unit, from the part the press selected. The clicks are counted as in
/// any field (`FieldPointer`); `origin`: the unit and the bytes of the editor's joined text the press selected.
#[derive(Default)]
struct ViewPointer { clicks: FieldPointer, origin: Option<(Unit, usize, usize)> }
impl ViewPointer {
    fn held(&self) -> bool { self.clicks.held() }
    /// The button went up (or the window let the gesture go). True when it was held.
    fn release(&mut self) -> bool { self.origin = None; self.clicks.release() }
}

/// A place in the text of the conversation: the block (its index in the conversation, which is also its paragraph's id) and the
/// byte in the paragraph's whole text (`full_of`). Not a place on the screen: scrolling, zoom and a new layout do not move it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Spot { block: usize, at: usize }
/// What a drag selects by: characters (one click), words (two) or lines (three), as a text view of GTK does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit { Char, Word, Line }
/// A press of the left button on the text that is waiting for its release: what it selects by, the part it selected first,
/// whether the pointer moved since, and whether the selection stays when it did not (two or three clicks, Shift). `edge`: the
/// pointer is above or below the reader and the last step scrolled it: the device point and the moment of the next step
/// (one moment of the window's shared slot, `Host::edge_due`; it goes with the drag).
struct Drag { unit: Unit, origin: (Spot, Spot), moved: bool, keep: bool, edge: Option<(Point, Instant)> }
/// The time between two steps of the scroll while the pointer is held still above or below the reader: GTK's text view scrolls
/// again at every frame there (the scroll moves its scrollbar, the window lays out anew and sends the pointer's place again,
/// `gtk_window_native_layout` → `gdk_surface_request_motion`), so one frame of 60 Hz.
const EDGE_STEP: Interval = Interval::from_millis(16);
/// The last press on the text, to count two and three clicks.
struct Clicks { at: Instant, block: usize, point: (f64, f64), n: u8 }
/// Clicks closer in time than this, on the same place, are one double or triple click (the terminal's value).
const MULTI_CLICK: Interval = Interval::from_millis(400);
/// ... and closer than this, logical points.
const CLICK_SLOP: f64 = 4.0;
/// The colour under the selected text.
const CHOSEN: Color = Color { r: 38, g: 79, b: 120, a: 255 };

/// One paragraph in the tree: its text, its height, the boxes of the hits and of the selection under its text.
struct Para { id: u64, spec: TextSpec, height: i32, boxes: Vec<Box4>, chosen: Vec<(i32, i32, i32, i32)> }
/// What is in the tree now: the paragraphs of the window and the room before and after them.
#[derive(Default)]
struct Frame { scale: u32, first_y: i64, total: i64, paras: Vec<Para> }

/// Where the next layout puts the view of a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Where the pager stands.
    Kept,
    /// At the end of the conversation.
    End,
    /// The paragraph of block `id` at `screen` device px (at most zero) from the top of the view, as measured at `scale`.
    At { id: u64, screen: i64, scale: u32 },
}
/// The pager to `place` (`shown`: the blocks that are its paragraphs; `scale`: the scale now).
fn put(pager: &mut Pager, shown: &[usize], place: Place, viewport: i32, scale: u32) {
    match place {
        Place::Kept => {}
        Place::End => pager.scroll_to_end(viewport),
        Place::At { id, screen, scale: was } => {
            // The block, or the first one shown after it when the switch hides it now.
            let index = shown.partition_point(|&b| (b as u64) < id);
            if index >= pager.len() { pager.scroll_to_end(viewport); return; }
            let screen = screen * i64::from(scale) / i64::from(was.max(1));
            pager.scroll_by(pager.y_of(index) - screen - pager.offset(), viewport);
        }
    }
}
/// What a reader keeps of its conversation while its row is not shown (the text itself is read again when the row comes back):
/// the "Tool output" switch, the search field and its current hit, the selection with the fingerprint of the blocks it
/// covers, and the place of the view.
struct Held { tools: bool, find: Editor, hit: Option<usize>, chosen: Option<((Spot, Spot), u64)>, place: Place }
/// The fingerprint of `blocks`: the selection given back to a text read again stays only on the same blocks.
fn fingerprint(blocks: &[Block]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for b in blocks { (b.role as u8).hash(&mut h); b.time.hash(&mut h); b.text.hash(&mut h); }
    h.finish()
}
/// The text searched for: the first line of the search field.
fn query_of(find: &Editor) -> String { find.text().split(['\r', '\n']).next().unwrap_or("").to_string() }

struct Ready {
    blocks: Vec<Block>,
    truncated: bool,
    total_lines: usize,
    /// "Tool output" is shown. Off at the opening, as in the old hub.
    tools: bool,
    /// The blocks that are paragraphs now (indices into `blocks`).
    shown: Vec<usize>,
    pager: Pager,
    /// The text searched for (the first line of the field), and the field it is typed in; the pager holds the hits.
    query: String,
    find: Editor,
    /// The left button in the search field (where it puts the caret, the clicks counted, the drag).
    find_pointer: FieldPointer,
    /// The selection of the text, as (where it began, where it ends); none when nothing is selected. A press of the button on the
    /// text that is waiting for its release, and the last press (for double and triple clicks).
    chosen: Option<(Spot, Spot)>,
    drag: Option<Drag>,
    clicks: Option<Clicks>,
    /// The size of the config's font the heights were measured at, pt.
    pt: f64,
    /// The family of the config's font the heights were measured at.
    family: Option<Arc<str>>,
    /// What the pager was made for (0: not yet).
    scale: u32,
    width: i32,
    viewport: i32,
    /// Where the next layout puts the view: the reader just opened goes to the end of the conversation; one given back to its
    /// row, or at another scale, to the paragraph that was at the top.
    place: Place,
    frame: Frame,
    /// The file this conversation says it continues, when that is an existing file other than the one shown.
    previous: Option<PathBuf>,
    /// The zoom the heights of the pager were measured at.
    zoom: f32,
    /// How many paragraphs the layouts have measured (the pager asks for the heights it does not have).
    #[cfg_attr(not(test), allow(dead_code))]
    measured: u64,
}
impl Ready {
    fn new(t: Transcript, zoom: f32, (pt, family): (f64, Option<Arc<str>>)) -> Self {
        let mut ready = Self { blocks: t.blocks, truncated: t.truncated, total_lines: t.total_lines, tools: false, shown: Vec::new(), pager: Pager::new(0, 0), query: String::new(), find: Editor::new(), find_pointer: FieldPointer::default(), chosen: None, drag: None, clicks: None, pt, family, scale: 0, width: 0, viewport: 0, place: Place::End, frame: Frame::default(), previous: t.previous, zoom, measured: 0 };
        ready.reshow();
        ready
    }
    /// The same file, read again: the paragraphs are the new ones, the switch and the search stay, the first visible paragraph stays
    /// where it is on the screen, and a reader that was at the end stays at the end. The selection stays when the paragraphs it
    /// covers are the same; else it goes.
    fn update(&mut self, t: Transcript) {
        let at_end = self.viewport > 0 && self.pager.at_end(self.viewport);
        if let Some((a, b)) = self.chosen {
            let (from, to) = (a.block.min(b.block), a.block.max(b.block));
            let same = to < t.blocks.len() && (from..=to).all(|i| { let (old, new) = (&self.blocks[i], &t.blocks[i]); old.role == new.role && old.time == new.time && old.text == new.text });
            if !same { self.chosen = None; self.drag = None; }
        }
        self.blocks = t.blocks; self.truncated = t.truncated; self.total_lines = t.total_lines; self.previous = t.previous;
        self.reshow();
        if at_end { self.pager.scroll_to_end(self.viewport); }
    }
    /// The logical px of the text now.
    fn size(&self) -> f32 { text_px(self.pt, self.zoom) }
    fn shown_block(&self, block: usize) -> bool { self.blocks.get(block).is_some_and(|b| self.tools || b.role != Role::ToolResult) }
    /// The selection in reading order, when it is not empty.
    fn ordered(&self) -> Option<(Spot, Spot)> {
        let (a, b) = self.chosen?;
        (a != b).then(|| (a.min(b), a.max(b)))
    }
    /// The part `unit` of the text around `spot`; `rows`: the lines on screen of its paragraph.
    fn unit_at(&self, spot: Spot, unit: Unit, rows: &[(usize, usize)]) -> (Spot, Spot) {
        let full = full_of(&self.blocks[spot.block]);
        let (a, b) = match unit { Unit::Char => (spot.at, spot.at), Unit::Word => word_at(&full, spot.at), Unit::Line => display_line_at(&full, rows, spot.at) };
        (Spot { block: spot.block, at: a }, Spot { block: spot.block, at: b })
    }
    /// How many clicks a press at `point` (logical) on `block` at `now` makes: two or three when the one before was close in
    /// time and place (a fourth begins again at one).
    fn count_click(&mut self, now: Instant, block: usize, point: (f64, f64)) -> u8 {
        let n = match &self.clicks {
            Some(c) if now.saturating_duration_since(c.at) <= MULTI_CLICK && c.block == block && (c.point.0 - point.0).abs() <= CLICK_SLOP && (c.point.1 - point.1).abs() <= CLICK_SLOP => if c.n >= 3 { 1 } else { c.n + 1 },
            _ => 1,
        };
        self.clicks = Some(Clicks { at: now, block, point, n });
        n
    }
    /// A press of the left button on the text: with Shift the selection is carried to `spot`; else one click puts its beginning
    /// there, two select the word, three the line on screen (`rows`: the lines on screen of the paragraph). The drag that
    /// follows goes on by the same unit.
    fn press(&mut self, spot: Spot, clicks: u8, shift: bool, rows: &[(usize, usize)]) {
        if shift && let Some((anchor, _)) = self.chosen {
            self.chosen = Some((anchor, spot));
            self.drag = Some(Drag { unit: Unit::Char, origin: (anchor, anchor), moved: false, keep: true, edge: None });
            return;
        }
        let unit = match clicks { 1 => Unit::Char, 2 => Unit::Word, _ => Unit::Line };
        let (a, b) = self.unit_at(spot, unit, rows);
        self.chosen = Some((a, b));
        self.drag = Some(Drag { unit, origin: (a, b), moved: false, keep: clicks >= 2, edge: None });
    }
    /// The pointer moved with the button held, to `spot` (`rows`: the lines on screen of its paragraph): the selection runs
    /// from the part first selected to the unit there.
    fn drag_to(&mut self, spot: Spot, rows: &[(usize, usize)]) -> bool {
        let Some(drag) = self.drag.as_ref() else { return false };
        let ((from, to), origin) = (self.unit_at(spot, drag.unit, rows), drag.origin);
        let next = if from < origin.0 { (origin.1, from) } else { (origin.0, to) };
        if let Some(d) = self.drag.as_mut() { d.moved = true; }
        let changed = self.chosen != Some(next);
        self.chosen = Some(next);
        changed
    }
    /// The button went up: a click without a move leaves no selection; else the selected text (for the primary selection).
    fn release(&mut self) -> (bool, Option<String>) {
        let Some(drag) = self.drag.take() else { return (false, None) };
        if !drag.moved && !drag.keep { let had = self.chosen.take().is_some(); return (had, None); }
        (false, self.selected_text())
    }
    /// The selected text, taken from the conversation (not from the screen): as the old hub's text view gives it, each paragraph is
    /// its label line and its text followed by an empty line; the paragraphs the "Tool output" switch hides are left out.
    fn selected_text(&self) -> Option<String> {
        let (a, b) = self.ordered()?;
        let mut out = String::new();
        for block in a.block..=b.block {
            if !self.shown_block(block) { continue; }
            let full = full_of(&self.blocks[block]);
            let from = if block == a.block { a.at.min(full.len()) } else { 0 };
            let to = if block == b.block { b.at.min(full.len()) } else { full.len() };
            out.push_str(full.get(from..to.max(from)).unwrap_or_default());
            if block != b.block { out.push_str("\n\n"); }
        }
        (!out.is_empty()).then_some(out)
    }
    /// The script's `reader-select A B`: from the beginning of the `first` word to the end of the `last` one, counting the words
    /// (runs of non-blanks) of the paragraphs shown, from 1.
    fn select_words(&mut self, first: usize, last: usize) -> bool {
        let (mut n, mut from, mut to) = (0usize, None, None);
        'blocks: for &block in &self.shown {
            let full = full_of(&self.blocks[block]);
            let mut start = None;
            for (i, c) in full.char_indices().chain(std::iter::once((full.len(), ' '))) {
                match (c.is_whitespace(), start) {
                    (false, None) => start = Some(i),
                    (true, Some(s)) => {
                        n += 1;
                        if n == first { from = Some(Spot { block, at: s }); }
                        if n == last { to = Some(Spot { block, at: i }); break 'blocks; }
                        start = None;
                    }
                    _ => {}
                }
            }
        }
        let (Some(a), Some(b)) = (from, to) else { return false };
        self.chosen = Some((a, b));
        // The words counted from the beginning are mostly far above the end, where the reader stands: the selection made is
        // brought on the screen (its beginning at a third of it, as a hit of the search), else nothing it did is seen.
        if let Some(index) = self.shown.iter().position(|&block| block == a.block) {
            let target = self.pager.y_of(index) - i64::from(self.viewport.max(0)) / 3;
            self.pager.scroll_by(target - self.pager.offset(), self.viewport);
        }
        true
    }
    /// Ctrl+A in the text: the whole conversation shown is selected (the paragraphs the "Tool output" switch hides are not
    /// shown and are not copied). False when there is nothing to select.
    fn select_all(&mut self) -> bool {
        let (Some(&first), Some(&last)) = (self.shown.first(), self.shown.last()) else { return false };
        self.drag = None;
        self.chosen = Some((Spot { block: first, at: 0 }, Spot { block: last, at: full_of(&self.blocks[last]).len() }));
        true
    }
    /// Esc in the text: the selection goes. True when there was a selection to see (else Esc goes on to the search).
    fn unselect(&mut self) -> bool {
        self.drag = None;
        self.chosen.take().is_some_and(|(a, b)| a != b)
    }
    /// The search text follows the field: when the first line of the field changed, the hits are found again and the first one shown.
    fn sync_query(&mut self, m: &dyn Measure, scale: u32) {
        let line = query_of(&self.find);
        if line == self.query { return; }
        self.query = line;
        if self.query.is_empty() { self.pager.search("", false); } else { self.research(m, scale); }
    }
    /// The paragraphs for the switch as it is now; the anchor stays, the search runs again.
    fn reshow(&mut self) {
        self.shown = (0..self.blocks.len()).filter(|&i| self.tools || self.blocks[i].role != Role::ToolResult).collect();
        let items = self.shown.iter().map(|&i| Item { id: i as u64, kind: self.blocks[i].role as u8, text: self.blocks[i].text.clone() }).collect();
        self.pager.set_items(items);
        if !self.query.is_empty() { self.pager.search(&self.query, false); }
    }
    fn research(&mut self, m: &dyn Measure, scale: u32) {
        self.pager.search(&self.query, false);
        self.step(1, m, scale);
    }
    /// The next (`dir` 1) or previous (-1) hit, round the ring, and the scroll to it.
    fn step(&mut self, dir: i32, m: &dyn Measure, scale: u32) {
        let found = if dir >= 0 { self.pager.next_hit().is_some() } else { self.pager.prev_hit().is_some() };
        let Some(hit) = self.pager.current_hit().filter(|_| found) else { return };
        let (blocks, size, family) = (&self.blocks, self.size(), self.family.as_ref());
        let mut measure = |item: &Item, w: i32| m.text(&spec_of(&blocks[item.id as usize], size, family).0, Some(w), scale).h;
        self.pager.reveal_hit(hit, self.viewport, &mut measure);
    }
    fn counter(&self) -> String { format!("{} of {}", self.pager.current_hit().map_or(0, |c| c + 1), self.pager.hits().len()) }
    /// The place of the view now: the end when it stands at the end (a conversation that grew meanwhile is seen at its new end),
    /// else the paragraph at the top. A place not laid out yet stays what it is.
    fn place_now(&self) -> Place {
        if self.scale == 0 || self.place != Place::Kept { return self.place; }
        if self.viewport > 0 && self.pager.at_end(self.viewport) { return Place::End; }
        self.pager.first_visible().map_or(Place::End, |(index, screen)| Place::At { id: self.pager.item(index).id, screen, scale: self.scale })
    }
    /// What the reader keeps while its row is not shown.
    fn held(&self) -> Held {
        let chosen = self.chosen.and_then(|(a, b)| self.blocks.get(a.block.min(b.block)..=a.block.max(b.block)).map(|covered| ((a, b), fingerprint(covered))));
        Held { tools: self.tools, find: self.find.clone(), hit: self.pager.current_hit(), chosen, place: self.place_now() }
    }
    /// The text of a row read again when the row came back: what the reader kept goes on it. The selection comes back only when
    /// the blocks it covers are the same.
    fn give_back(&mut self, held: Held) {
        self.tools = held.tools;
        self.query = query_of(&held.find);
        self.find = held.find;
        self.reshow();
        if let Some(hit) = held.hit { self.pager.set_current_hit(hit); }
        self.chosen = held.chosen.filter(|((a, b), print)| self.blocks.get(a.block.min(b.block)..=a.block.max(b.block)).is_some_and(|covered| fingerprint(covered) == *print)).map(|(c, _)| c);
        self.place = held.place;
    }
    /// Everything that depends on the window: scale, width, the font, the position, the paragraphs of the view.
    fn prepare(&mut self, state: &mut ViewState, cx: &Cx, cache: &MeasureCache, composer: i32, (zoom, pt, family): (f32, f64, &Option<Arc<str>>)) {
        let scale = state.scale120.max(1);
        if self.scale != scale {
            // Another scale: the estimate and the gap are other device px. The pager keeps its paragraphs, the search and its hit;
            // the paragraph at the top of the view stays at the top (the end stays the end).
            self.place = self.place_now();
            self.scale = scale;
            self.pager.set_metrics(px(ESTIMATE, scale), px(GAP, scale));
        }
        if self.zoom != zoom || self.pt != pt || self.family != *family {
            // A text of another size or font has other heights at the same width: the pager forgets them and keeps the first visible
            // paragraph.
            self.zoom = zoom; self.pt = pt; self.family.clone_from(family);
            self.pager.forget_heights();
        }
        let size = self.size();
        let width = (state.work_width_px() - 2 * px(PAD, scale)).max(1);
        if width != self.width { self.width = width; self.pager.set_width(width); }
        let note = if self.truncated { px(NOTE, scale) } else { 0 };
        let viewport = (state.viewport.h - px(BAR + HEAD, scale) - note - composer).max(1);
        self.viewport = viewport;
        let place = std::mem::replace(&mut self.place, Place::Kept);
        put(&mut self.pager, &self.shown, place, viewport, scale);
        let m = TextMeasure::new(cx, cache);
        let (blocks, mut asked, family) = (&self.blocks, 0u64, self.family.as_ref());
        let mut measure = |item: &Item, w: i32| { asked += 1; m.text(&spec_of(&blocks[item.id as usize], size, family).0, Some(w), scale).h };
        let mut window = self.pager.window(viewport, px(MARGIN, scale), &mut measure);
        // A paragraph put at its place by estimated heights is put there again once the paragraphs around it are measured.
        if matches!(place, Place::At { .. }) {
            put(&mut self.pager, &self.shown, place, viewport, scale);
            window = self.pager.window(viewport, px(MARGIN, scale), &mut measure);
        }
        self.measured += asked;
        state.tree.scroll.insert(READER_SCROLL, Offset { x: 0, y: i32::try_from(window.offset).unwrap_or(i32::MAX) });
        let current = self.pager.current_hit();
        let chosen = self.ordered();
        let paras = window.items.iter().map(|p| {
            let item = self.pager.item(p.index);
            let block = item.id as usize;
            let (spec, body_at) = spec_of(&self.blocks[block], size, self.family.as_ref());
            let hits = self.pager.hits_in(p.index);
            let first = self.pager.hits().partition_point(|h| h.item < p.index);
            let boxes = if hits.is_empty() { Vec::new() } else { hit_boxes(&spec, body_at, (width, scale), cx, hits, (first, current)) };
            // The part of this paragraph the selection covers: only a paragraph it touches gets boxes (and is drawn again).
            let range = chosen.filter(|(a, b)| (a.block..=b.block).contains(&block)).map(|(a, b)| {
                let len = spec.spans.iter().map(|s| s.text.len()).sum::<usize>();
                (if a.block == block { a.at.min(len) } else { 0 }, if b.block == block { b.at.min(len) } else { len })
            }).filter(|(from, to)| to > from);
            let chosen = range.map(|r| range_boxes(&spec, (width, scale), cx, &[r]).into_iter().map(|(_, x, y, w, h)| (x, y, w, h)).collect()).unwrap_or_default();
            Para { id: item.id, spec, height: p.height, boxes, chosen }
        }).collect();
        self.frame = Frame { scale, first_y: window.items.first().map_or(0, |p| p.y), total: window.total, paras };
    }
}

enum Body { Loading, Failed(String), Ready(Box<Ready>) }

/// What has the keyboard in the reader: one field at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus { #[default] Text, Search, Compose }

/// What a key did for the search field: nothing, an edit (the search follows it), or a step to the next (1) or previous (-1) hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindKey { Ignored, Edited, Step(i32) }

/// What a key did in the composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compose { Ignored, Edited, Send }

/// The message being written: its text and undo (the editor), where the field's text is scrolled to, and whether the message
/// is on its way (sent, and the session it starts has not come up yet).
struct Composer {
    editor: Editor,
    sending: bool,
    /// The scroll of the field's text, device pixels.
    top: i32,
    /// The editor's revision and caret when the scroll last followed the caret.
    seen: (u64, Pos),
    /// The height of the box, logical points (from the last `fit`).
    box_h: f32,
    /// The font zoom of the window, as the host told it before the last `fit`.
    zoom: f32,
    /// The caret's line inside the visible text, device pixels from its top, and the height of a line.
    caret_y: i32,
    line_h: i32,
    /// The thumbnails the text has had since the field was last emptied (their anchors, `@path`s and sizes), and their pixels by
    /// id. They are kept while their anchors are deleted: an undo puts an anchor back, and its thumbnail with it.
    thumbs: Vec<Thumb>,
    pictures: Thumbs,
    /// The left button held on the field (its caret and selection are the editor's).
    pointer: ViewPointer,
}
impl Composer {
    fn new() -> Self {
        Self { editor: Editor::new(), sending: false, top: 0, seen: (u64::MAX, Pos::START), box_h: FIELD_MIN, zoom: 1.0, caret_y: 0, line_h: 0, thumbs: Vec::new(), pictures: Thumbs::new(), pointer: ViewPointer::default() }
    }
    /// The place of the editor's joined text under the point (`x`, `y`), device pixels inside the field's text laid out
    /// `width` wide, as the painter lays it out (the thumbnails in it); with the lines on screen, as bytes of the same text.
    fn spot(&self, (x, y): (i32, i32), width: i32, scale: u32, measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy) -> (usize, Rows) {
        let spec = Self::wrapped(self.spans(TEXT_SIZE * self.zoom, TEXT));
        let lines = text::layout(&spec, Some(width), scale.max(1), measure);
        let drawn: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
        let hidden = |c: char| self.anchor_of(c).is_some();
        let to_editor = |at: usize| editor_byte(&self.editor, hidden, at);
        let rows = display_rows(&drawn, &lines).into_iter().map(|(a, b)| (to_editor(a), to_editor(b))).collect();
        (to_editor(spot_in(&drawn, &lines, measure, (x, y))), rows)
    }
    /// The part of the editor's joined text `full` that `unit` takes at the byte `at`.
    fn unit_at(full: &str, rows: &[(usize, usize)], unit: Unit, at: usize) -> (usize, usize) {
        match unit { Unit::Char => (at, at), Unit::Word => word_at(full, at), Unit::Line => display_line_at(full, rows, at) }
    }
    /// The selection from the byte `anchor` to the byte `caret` (the caret at the moving end).
    fn select_bytes(&mut self, anchor: usize, caret: usize) {
        let (a, c) = (pos_of(&self.editor, anchor), pos_of(&self.editor, caret));
        self.editor.set_caret(a, false);
        self.editor.set_caret(c, true);
    }
    /// A press of the left button at the point `at` (device pixels inside the field's text, see `spot`; `logical`: the same in
    /// logical points of the window, to count the clicks).
    fn press(&mut self, at: (i32, i32), width: i32, scale: u32, (logical, now, shift): ((f64, f64), Instant, bool), measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy) {
        let (byte, rows) = self.spot(at, width, scale, measure);
        let full = self.editor.lines().join("\n");
        let n = self.pointer.clicks.count(logical, now);
        if n == 1 && shift {
            // Shift: the selection runs from its other end (the anchor stays) to the place, and a drag goes on by characters.
            let pos = pos_of(&self.editor, byte);
            self.editor.set_caret(pos, true);
            let anchor = self.editor.selection().map_or(byte, |(a, b)| text_offset(self.editor.lines(), if a == pos { b } else { a }));
            self.pointer.origin = Some((Unit::Char, anchor, anchor));
            return;
        }
        let unit = match n { 1 => Unit::Char, 2 => Unit::Word, _ => Unit::Line };
        let (a, b) = Self::unit_at(&full, &rows, unit, byte);
        self.select_bytes(a, b);
        self.pointer.origin = Some((unit, a, b));
    }
    /// The pointer moved with the button held since a press in the field: the selection runs from the part the press selected
    /// to the unit under the pointer (`gtk_text_view_extend_selection`: before it, the caret at its start; after, at its end).
    /// True when the caret or the selection moved.
    fn drag(&mut self, at: (i32, i32), width: i32, scale: u32, measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy) -> bool {
        let Some((unit, a, b)) = self.pointer.origin.filter(|_| self.pointer.held()) else { return false };
        let (byte, rows) = self.spot(at, width, scale, measure);
        let (s, e) = Self::unit_at(&self.editor.lines().join("\n"), &rows, unit, byte);
        let before = (self.editor.caret(), self.editor.selection());
        if s < a { self.select_bytes(b, s) } else { self.select_bytes(a, e.max(b)) }
        before != (self.editor.caret(), self.editor.selection())
    }
    /// The button went up: the text the press selected (without the anchors), for the primary selection.
    fn release(&mut self) -> Option<String> {
        if !self.pointer.release() { return None; }
        self.editor.selected_text().map(|t| self.without_anchors(&t)).filter(|t| !t.is_empty())
    }
    /// The thumbnail whose anchor `c` is.
    fn anchor_of(&self, c: char) -> Option<&Thumb> { self.thumbs.iter().find(|t| t.anchor == c) }
    /// The anchor for the next thumbnail: one character of its own, none when the field has had all there are.
    fn free_anchor(&self) -> Option<char> {
        u32::try_from(self.thumbs.len()).ok().filter(|n| *n < ANCHORS).and_then(|n| char::from_u32(ANCHOR0 + n))
    }
    /// `s` without the thumbnails' anchors: what is sent and copied (the old hub's `buffer.text()` leaves the child anchors out).
    fn without_anchors(&self, s: &str) -> String {
        if self.thumbs.is_empty() { return s.to_owned(); }
        s.chars().filter(|c| self.anchor_of(*c).is_none()).collect()
    }
    /// The field's text as the owner reads it: the editor's, without the anchors.
    fn text(&self) -> String { self.without_anchors(&self.editor.text()) }
    /// The anchors whose thumbnail shows now: its pixels are made and its `@path` follows it unchanged (the old hub's
    /// `sync_thumbs`, which hid the picture of an anchor whose path was edited).
    fn shown(&self) -> Vec<char> {
        let text = self.editor.text();
        text.char_indices().filter(|(i, c)| self.anchor_of(*c).is_some_and(|t| {
            t.size.is_some() && self.pictures.contains_key(&t.id) && text[i + c.len_utf8()..].starts_with(&t.text)
        })).map(|(_, c)| c).collect()
    }
    /// The spans with every anchor in them replaced: by its thumbnail when it shows, by nothing when it does not; the caret
    /// goes with them (to the start of what follows its place: a picture whose anchor follows it, or the text).
    fn with_thumbs(&self, spans: Vec<Span>, caret: Option<Caret>) -> (Vec<Span>, Option<Caret>) {
        if self.thumbs.is_empty() { return (spans, caret); }
        let shown = self.shown();
        let mut out = Vec::new();
        let mut moved = None;
        let n = spans.len();
        for (k, span) in spans.into_iter().enumerate() {
            let mut run = String::new();
            let mut b = 0;
            for c in span.text.chars() {
                let anchor = self.anchor_of(c);
                let here = caret.is_some_and(|x| x.span == k && x.at == b);
                if (anchor.is_some() || here) && !run.is_empty() { out.push(Span { text: std::mem::take(&mut run), ..span.clone() }); }
                if here { moved = caret.map(|x| Caret { span: out.len(), at: 0, ..x }); }
                b += c.len_utf8();
                let Some(t) = anchor else { run.push(c); continue };
                if let Some((w, h)) = t.size.filter(|_| shown.contains(&c)) {
                    out.push(image_span(&span, ImageRef { source: ImageSource::Raster(t.id), width: w as f32, height: h as f32 }));
                }
            }
            if !run.is_empty() { out.push(Span { text: run, ..span }); }
            // At the span's end (or in an empty span): after what it gave.
            if moved.is_none() && caret.is_some_and(|x| x.span == k) { moved = caret.map(|x| Caret { span: out.len(), at: 0, ..x }); }
        }
        if caret.is_some_and(|x| x.span >= n) { moved = caret.map(|x| Caret { span: out.len(), at: 0, ..x }); }
        (out, moved)
    }
    /// Puts the pieces at the caret (replacing the selection), each as `text ` with a blank in front when the caret follows a
    /// non-blank; a picture's piece gets its thumbnail's anchor in front of its text (the old hub's `insert_pieces` and its
    /// `create_child_anchor`). Returns the thumbnails still to be made from files, as (id, file).
    fn insert_pieces(&mut self, pieces: Vec<Piece>, next: &mut u64) -> Vec<(u64, PathBuf)> {
        let lines = self.editor.lines();
        let at = text_offset(lines, self.editor.selection().map_or(self.editor.caret(), |(s, _)| s));
        let full = self.editor.text();
        let mut s = String::new();
        if full.get(..at).and_then(|head| head.chars().next_back()).is_some_and(|c| !c.is_whitespace() && self.anchor_of(c).is_none()) { s.push(' '); }
        let mut jobs = Vec::new();
        for piece in pieces {
            if let Some(source) = piece.thumb && let Some(anchor) = self.free_anchor() {
                let id = *next;
                *next += 1;
                let mut thumb = Thumb { id, anchor, text: piece.text.clone(), size: None };
                match source {
                    Source::Made(t) => { thumb.size = Some(t.size); self.pictures.insert(id, t.pixmap); }
                    Source::File(path) => jobs.push((id, path)),
                }
                self.thumbs.push(thumb);
                s.push(anchor);
            }
            s.push_str(&piece.text);
            s.push(' ');
        }
        self.editor.insert(&s);
        jobs
    }
    /// The field's text as spans (selection, caret) with the thumbnails in it.
    fn spans(&self, size: f32, caret: Color) -> (Vec<Span>, Option<Caret>) { let (spans, at) = edit_spans_with(&self.editor, size, caret); self.with_thumbs(spans, Some(at)) }
    fn wrapped((spans, caret): (Vec<Span>, Option<Caret>)) -> TextSpec { TextSpec { spans, wrap: true, ellipsis: false, selectable: false, caret } }
    fn plain(text: String, size: f32) -> Vec<Span> { vec![Span { text, color: TEXT, size, weight: 400, italic: false, image: None, family: None }] }
    /// Measure the field for this window: the height of the box, the scroll that keeps the caret in view and the caret's line.
    /// Returns the height of the whole composer, device pixels.
    fn fit(&mut self, state: &mut ViewState, m: &dyn Measure) -> i32 {
        let scale = state.scale120.max(1);
        let width = (state.work_width_px() - px(2.0 * PAD + SEND_W + COMPOSE_GAP + 2.0 * FIELD_PAD_X, scale)).max(1);
        let size = TEXT_SIZE * self.zoom;
        let total = m.text(&Self::wrapped(self.spans(size, CLEAR)), Some(width), scale).h;
        self.box_h = (logical(total, scale) + 2.0 * FIELD_PAD_Y).clamp(FIELD_MIN, FIELD_MAX);
        let visible = (px(self.box_h, scale) - px(2.0 * FIELD_PAD_Y, scale)).max(1);
        let lines = self.editor.lines();
        let full = lines.join("\n");
        let at = text_offset(lines, self.editor.caret()).min(full.len());
        let mut head = full[..at].to_string();
        if let Some((preview, _)) = self.editor.preedit() { head.push_str(preview); }
        let (head, _) = self.with_thumbs(Self::plain(head, size), None);
        let caret = Caret { span: head.len(), at: 0, color: CLEAR, size };
        let caret_bottom = m.text(&Self::wrapped((head, Some(caret))), Some(width), scale).h;
        self.line_h = m.text(&Self::wrapped((Self::plain("Mg".into(), size), None)), Some(width), scale).h.max(1);
        let mark = (self.editor.revision(), self.editor.caret());
        if mark != self.seen {
            self.seen = mark;
            if caret_bottom - self.line_h < self.top { self.top = caret_bottom - self.line_h; }
            if caret_bottom > self.top + visible { self.top = caret_bottom - visible; }
        }
        self.top = self.top.clamp(0, (total - visible).max(0));
        self.caret_y = caret_bottom - self.line_h - self.top;
        state.tree.scroll.insert(compose_scroll_key(), Offset { x: 0, y: self.top });
        px(self.box_h + 2.0 * COMPOSE_PAD, scale)
    }
    /// The text of the field when it may be sent: not blank.
    fn sendable(&self) -> Option<String> { Some(self.text().trim().to_owned()).filter(|t| !t.is_empty()) }
    fn clear(&mut self) {
        self.editor.set_text(""); self.sending = false; self.top = 0;
        self.thumbs.clear(); self.pictures.clear();
    }
    /// One key press. Esc is the reader's (it gives the keyboard back to the text).
    fn key(&mut self, keysym: u32, unshifted: u32, mods: Modifiers, typed: Option<&str>, cx: &mut Cx) -> Compose {
        let (ctrl, shift) = (mods.ctrl, mods.shift);
        let e = &mut self.editor;
        match keysym {
            0xff0d | 0xff8d => if shift { e.newline() } else { return Compose::Send },
            0xff08 => if ctrl { e.delete_word_left() } else { e.backspace() },
            0xffff => if ctrl { e.delete_word_right() } else { e.delete() },
            0xff51 => e.move_caret(if ctrl { Move::WordLeft } else { Move::Left }, shift),
            0xff53 => e.move_caret(if ctrl { Move::WordRight } else { Move::Right }, shift),
            0xff52 => e.move_caret(Move::Up, shift),
            0xff54 => e.move_caret(Move::Down, shift),
            0xff50 => e.move_caret(if ctrl { Move::TextStart } else { Move::LineStart }, shift),
            0xff57 => e.move_caret(if ctrl { Move::TextEnd } else { Move::LineEnd }, shift),
            // The composer takes a bare picture from the board too (the terminal does not read it: Claude Code does).
            0xff63 if shift => cx.paste_picture(Board::Clipboard),
            _ if ctrl && unshifted == 0x61 => e.select_all(),
            _ if ctrl && unshifted == 0x7a => { if shift { e.redo(); } else { e.undo(); } }
            _ if ctrl && unshifted == 0x79 => { e.redo(); }
            _ if ctrl && unshifted == 0x76 => cx.paste_picture(Board::Clipboard),
            _ if ctrl && unshifted == 0x63 => { if let Some(text) = e.selected_text() { cx.copy(Board::Clipboard, self.without_anchors(&text)); } }
            _ if ctrl && unshifted == 0x78 => { if let Some(text) = e.cut() { cx.copy(Board::Clipboard, self.without_anchors(&text)); } }
            _ if ctrl || mods.alt || mods.logo => return Compose::Ignored,
            _ => {
                let typed: String = typed.unwrap_or("").chars().filter(|c| !c.is_control()).collect();
                if typed.is_empty() { return Compose::Ignored; }
                e.insert(&typed);
            }
        }
        Compose::Edited
    }
}
/// Ctrl+Shift with `=` / `+` (or the keypad's plus): 1; with `-` / `_` (keypad minus): -1; with Backspace: 0. `keys` are the keysym as typed,
/// the key without Shift and the Latin key of the same place (for a layout that is not Latin).
fn zoom_chord(keys: &[u32], mods: Modifiers) -> Option<i32> {
    if !(mods.ctrl && mods.shift) || mods.alt || mods.logo { return None; }
    keys.iter().find_map(|k| match k { 0x3d | 0x2b | 0xffab => Some(1), 0x2d | 0x5f | 0xffad => Some(-1), 0xff08 => Some(0), _ => None })
}
/// A path as a terminal takes it: plainly when it is safe, else in single quotes.
fn shell_quote(path: &Path) -> String {
    let s = path.to_string_lossy();
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_~".contains(c)) { return s.into_owned(); }
    format!("'{}'", s.replace('\'', "'\\''"))
}

// ---- the composer's attachments: pasted pictures, picture files and their thumbnails (old hub transcript_page.rs:240-396) ----

/// Pasted pictures are saved here until the message is sent (and pruned after `PASTE_KEEP`). It is the old hub's folder
/// (`dirs::cache_dir()/demon-watcher/paste`), so the two windows share it.
pub fn paste_dir() -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(|| PathBuf::from("."));
    cache.join("demon-watcher").join("paste")
}
const PASTE_KEEP: std::time::Duration = std::time::Duration::from_secs(14 * 24 * 3600);
const THUMB_HEIGHT: i32 = 36;
/// A picture file bigger than this gets no thumbnail.
const THUMB_FILE_LIMIT: u64 = 20 << 20;
/// The pixels of a thumbnail are made at this many times its size in points (sharp up to a scale of 2).
const THUMB_DENSITY: u32 = 2;
const PNG_MAGIC: [u8; 4] = [0x89, b'P', b'N', b'G'];

/// `<dir>/<yyyymmdd-hhmmss-mmm>.png`
fn pasted_png_path(dir: &Path, now: chrono::DateTime<Local>) -> PathBuf {
    dir.join(format!("{}.png", now.format("%Y%m%d-%H%M%S-%3f")))
}
/// Claude Code's file mention: `@/abs/path` attaches the file to the message; a path with blanks needs `@"…"`.
fn mention(path: &Path) -> String {
    let p = path.to_string_lossy();
    if p.chars().any(char::is_whitespace) { format!("@\"{p}\"") } else { format!("@{p}") }
}
fn is_image_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| ["png", "jpg", "jpeg", "gif", "webp", "bmp"].contains(&e.to_ascii_lowercase().as_str()))
}
/// Thumbnail box: fixed height, width follows the aspect ratio within 24..=96 points.
fn thumb_size(width: i32, height: i32) -> (i32, i32) {
    if width <= 0 || height <= 0 { return (THUMB_HEIGHT, THUMB_HEIGHT); }
    ((i64::from(THUMB_HEIGHT) * i64::from(width) / i64::from(height)).clamp(24, 96) as i32, THUMB_HEIGHT)
}
/// The size the picture takes inside its box, keeping its aspect (as the old hub's `Pixbuf::from_file_at_scale` makes it).
fn fit_in(width: i32, height: i32, (bw, bh): (i32, i32)) -> (i32, i32) {
    if width <= 0 || height <= 0 { return (bw, bh); }
    let k = (f64::from(bw) / f64::from(width)).min(f64::from(bh) / f64::from(height));
    (((f64::from(width) * k).round() as i32).max(1), ((f64::from(height) * k).round() as i32).max(1))
}
/// The PNG files of the folder older than `PASTE_KEEP` at `now` are removed.
fn prune_pastes(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).ok()
            .and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age > PASTE_KEEP);
        if old && entry.path().extension().is_some_and(|e| e == "png") { let _ = std::fs::remove_file(entry.path()); }
    }
}

/// A thumbnail made on a worker: its size in points and its pixels (premultiplied, `THUMB_DENSITY` times the size).
pub struct Thumbnail { size: (i32, i32), pixmap: Pixmap }
/// The pixels of the thumbnails of the open composer, by the id their piece of text names (`ImageSource::Raster`).
pub type Thumbs = HashMap<u64, Pixmap>;

/// A premultiplied RGBA picture scaled to `dw`×`dh` by averaging the pixels each one covers.
fn shrink(sw: usize, sh: usize, src: &[u8], dw: u32, dh: u32) -> Option<Pixmap> {
    let (n, m) = (dw as usize, dh as usize);
    if sw == 0 || sh == 0 || n == 0 || m == 0 || src.len() < sw * sh * 4 { return None; }
    let (fx, fy) = (sw as f32 / n as f32, sh as f32 / m as f32);
    let mut out = vec![0u8; n * m * 4];
    for y in 0..m {
        let y0 = ((y as f32 * fy) as usize).min(sh - 1);
        let y1 = (((y + 1) as f32 * fy).ceil() as usize).clamp(y0 + 1, sh);
        for x in 0..n {
            let x0 = ((x as f32 * fx) as usize).min(sw - 1);
            let x1 = (((x + 1) as f32 * fx).ceil() as usize).clamp(x0 + 1, sw);
            let count = ((x1 - x0) * (y1 - y0)) as f32;
            let mut sum = [0u32; 4];
            for yy in y0..y1 { for xx in x0..x1 { for (k, s) in sum.iter_mut().enumerate() { *s += u32::from(src[(yy * sw + xx) * 4 + k]); } } }
            let at = (y * n + x) * 4;
            for (k, s) in sum.iter().enumerate() { out[at + k] = (*s as f32 / count).round() as u8; }
        }
    }
    Pixmap::from_vec(out, IntSize::from_wh(dw, dh)?)
}
/// The thumbnail of a decoded picture.
fn thumbnail(width: usize, height: usize, rgba: &[u8]) -> Option<Thumbnail> {
    let (w, h) = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
    let size = fit_in(w, h, thumb_size(w, h));
    let pixmap = shrink(width, height, rgba, size.0.unsigned_abs() * THUMB_DENSITY, size.1.unsigned_abs() * THUMB_DENSITY)?;
    Some(Thumbnail { size, pixmap })
}
/// Thumbnail of a picture file (files up to 20 MB; PNG, JPEG, GIF, WebP, BMP: the window's one decoder `icons::decode_picture`).
fn file_thumb(path: &Path) -> Option<Thumbnail> {
    if std::fs::metadata(path).ok()?.len() > THUMB_FILE_LIMIT { return None; }
    let bytes = std::fs::read(path).ok()?;
    let (w, h, rgba) = super::icons::decode_picture(&bytes)?;
    thumbnail(w, h, &rgba)
}
/// A picture from the board saved as a PNG in the paste folder (old files pruned first, as the old hub does), with its
/// thumbnail; or the old hub's toast text.
fn save_picture(dir: &Path, now: chrono::DateTime<Local>, mime: &str, bytes: &[u8]) -> Result<(PathBuf, Option<Thumbnail>), String> {
    let unreadable = || format!("Could not read the image: {mime} could not be decoded");
    let (w, h, rgba) = super::icons::decode_picture(bytes).ok_or_else(unreadable)?;
    let png = if bytes.starts_with(&PNG_MAGIC) { bytes.to_vec() } else {
        let size = IntSize::from_wh(u32::try_from(w).map_err(|_| unreadable())?, u32::try_from(h).map_err(|_| unreadable())?).ok_or_else(unreadable)?;
        Pixmap::from_vec(rgba.clone(), size).and_then(|p| p.encode_png().ok()).ok_or_else(unreadable)?
    };
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not save the pasted image: {}: {e}", dir.display()))?;
    prune_pastes(dir, SystemTime::now());
    let path = pasted_png_path(dir, now);
    std::fs::write(&path, png).map_err(|e| format!("Could not save the pasted image: {}: {e}", path.display()))?;
    Ok((path, thumbnail(w, h, &rgba)))
}

/// Where a piece's thumbnail comes from: made already (a pasted picture), or to be made from a file on a worker.
enum Source { Made(Thumbnail), File(PathBuf) }
/// One piece of a paste: the text to insert and, for a picture, its thumbnail.
struct Piece { text: String, thumb: Option<Source> }
/// A thumbnail of the composer: its anchor (the one character of the text it stands at, in front of its `@path`, as the old
/// hub's `TextChildAnchor`), that `@path`, and its size once its pixels are made. The anchor is a character of the text, so
/// the editor's own edits and undo carry it: Backspace after the thumbnail deletes it, an undo puts it back. It shows only
/// while its `@path` follows it unchanged; the anchors are never part of the text sent or copied.
struct Thumb { id: u64, anchor: char, text: String, size: Option<(i32, i32)> }
/// The anchors are characters of Unicode's Supplementary Private Use Area-B (no font, no input method, no icon set uses it),
/// one per thumbnail the field has had: `ANCHOR0`, `ANCHOR0 + 1`, … (`ANCHORS` of them).
const ANCHOR0: u32 = 0x10_0000;
const ANCHORS: u32 = 0xfffe;
/// What a worker did for the composer.
enum Work { Saved(Result<(PathBuf, Option<Thumbnail>), String>), Thumb(u64, Option<Thumbnail>) }

/// A picture as a piece of text: no characters, the size of the picture.
fn image_span(like: &Span, image: ImageRef) -> Span { Span { text: String::new(), color: CLEAR, size: like.size, weight: 400, italic: false, image: Some(image), family: like.family.clone() } }
/// Whether a picture file may get a thumbnail: it is a file of at most `THUMB_FILE_LIMIT` (the old hub's size check, made
/// before its anchor goes into the text; the file is read and decoded on a worker).
fn thumbable(path: &Path) -> bool { std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= THUMB_FILE_LIMIT) }

/// A reading that has been asked for and is not answered: the file, and what it looked like when the reading was asked.
/// `ask`: the number of the request; only the answer of the same number is taken (an older one for the row comes late).
struct Reading { ask: u64, path: PathBuf, stamp: Option<Stamp> }

/// A reader tab whose row is not shown (the old hub kept a reader's tab page, its composer with it, until the tab was closed):
/// its composer, what had the keyboard, the file it showed and what it kept of the text. The tab's closing (`Host::forget`) or
/// its row going from the model (`Host::retain`) takes it away.
struct Kept { compose: Composer, focus: Focus, shown: PathBuf, held: Option<Held> }

/// The readings asked of the reader's worker: one runs, the newest one asked meanwhile waits (an older waiting one is not
/// wanted any more: its row asked again or went).
#[derive(Default)]
struct Reads { running: bool, waiting: Option<(u64, PathBuf)> }
/// A job for the reader's worker thread.
type Job = Box<dyn FnOnce() + Send>;

struct Reader {
    row: u64,
    body: Body,
    focus: Focus,
    compose: Composer,
    /// The row's own file, and the file the body shows (or, while it loads, will show first): another file after "Previous transcript".
    origin: PathBuf,
    shown: PathBuf,
    /// What the reading of `shown` saw of the file.
    stamp: Option<Stamp>,
    /// The reading in flight. One at a time; the body stays as it is until it comes.
    reading: Option<Reading>,
    /// What the reader kept of the text while its row was not shown: it goes on the text when the reading comes.
    held: Option<Held>,
}

/// What "Refresh" (or a second choice of the row) came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refresh {
    /// A reading is on its way (or no conversation is open): nothing to do.
    Busy,
    /// The file is as it was when it was read.
    Unchanged,
    /// A reading was asked for.
    Asked,
}

/// What the header of the reader says of its row (made by `Ui::reader_head` from the model).
pub struct Head { title: String, cwd: String, resumable: bool }

/// The reader of the window: at most one conversation open, the reader tabs not shown, and the way its reading comes to the loop.
#[derive(Default)]
pub struct Host {
    open: Option<Reader>,
    /// The reader tabs whose rows are not shown, by row.
    kept: HashMap<u64, Kept>,
    /// The number of the last reading asked for.
    asks: u64,
    reads: Reads,
    /// The reader's one worker thread (readings, pictures saved, thumbnails made), one job after another; it ends with the window.
    jobs: Option<std::sync::mpsc::Sender<Job>>,
    inbox: Rc<RefCell<VecDeque<Done>>>,
    tx: Option<channel::Sender<Done>>,
    /// The input method was asked to stand at the composer's caret (and has to be let go when the composer loses the keyboard).
    ime_on: Cell<bool>,
    /// The font zoom, one for every reader of the window.
    zoom: Zoom,
    /// The size of the config's font (pt), as the last layout was told it (`Settings`, the one owner of it, gives it every layout).
    pt: f64,
    /// The family of the config's font, as the last layout was told it (the same owner); the text of the conversation is in it.
    family: Option<Arc<str>>,
    /// The modifiers held now (a Shift+click carries the selection).
    mods: Modifiers,
    /// The composer's work done on workers (pictures saved, thumbnails made) for a row, as the readings come.
    work: Rc<RefCell<VecDeque<(u64, Work)>>>,
    work_tx: Option<channel::Sender<(u64, Work)>>,
    /// What the work has to tell the owner (the old hub's toasts); `Ui::reader_wake` shows it.
    errors: Vec<String>,
    /// The id of the next thumbnail, one count for the window.
    next_thumb: u64,
    /// Where pasted pictures are saved; `None`: `paste_dir()` (a test gives its own folder).
    paste_dir: Option<PathBuf>,
    /// The readings given to the worker, as (request number, file), and the file stamps as the test gives them (no file is looked at when it is set).
    #[cfg(test)]
    asked: Vec<(u64, PathBuf)>,
    #[cfg(test)]
    fake_stat: Option<StatFn>,
}
#[cfg(test)]
type StatFn = Box<dyn Fn(&Path) -> Option<Stamp>>;
impl Host {
    /// Join the window's loop: a finished reading lands in the inbox and wakes the loop.
    pub fn attach(&mut self, handle: &LoopHandle<'static, Win>) {
        let (tx, rx) = channel::channel();
        let inbox = self.inbox.clone();
        if let Err(error) = handle.insert_source(rx, move |event, _, _| { if let channel::Event::Msg(done) = event { inbox.borrow_mut().push_back(done); } }) {
            eprintln!("rustam: reader channel: {error}");
            return;
        }
        self.tx = Some(tx);
        let (tx, rx) = channel::channel();
        let work = self.work.clone();
        match handle.insert_source(rx, move |event, _, _| { if let channel::Event::Msg(done) = event { work.borrow_mut().push_back(done); } }) {
            Ok(_) => self.work_tx = Some(tx),
            Err(error) => eprintln!("rustam: reader work channel: {error}"),
        }
        // The reader's one worker: the jobs one after another (a hundred pictures dropped at once are decoded one by one, not on
        // a hundred threads). A job that panics takes only itself; the thread ends when the window drops its end of the queue.
        let (jobs, queue) = std::sync::mpsc::channel::<Job>();
        std::thread::spawn(move || { for job in queue { let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)); } });
        // Old pasted pictures go when the window starts (the old hub's `prune_paste_cache`), as the worker's first job.
        let dir = self.paste_folder();
        let _ = jobs.send(Box::new(move || prune_pastes(&dir, SystemTime::now())));
        self.jobs = Some(jobs);
    }
    fn paste_folder(&self) -> PathBuf { self.paste_dir.clone().unwrap_or_else(paste_dir) }
    /// A job of the composer for `row`: on the reader's worker, the answer coming through the work channel. Without a loop (a
    /// test, a window not attached yet) it is done at once and waits in the inbox for `take`.
    fn run(&self, row: u64, job: impl FnOnce() -> Work + Send + 'static) {
        match (self.jobs.as_ref(), self.work_tx.clone()) {
            (Some(jobs), Some(tx)) => { let _ = jobs.send(Box::new(move || { let _ = tx.send((row, job())); })); }
            _ => self.work.borrow_mut().push_back((row, job())),
        }
    }
    /// The composer of `row`: the open reader's, or a kept tab's.
    fn composer_of<'a>(open: &'a mut Option<Reader>, kept: &'a mut HashMap<u64, Kept>, row: u64) -> Option<&'a mut Composer> {
        match open.as_mut().filter(|r| r.row == row) { Some(reader) => Some(&mut reader.compose), None => kept.get_mut(&row).map(|k| &mut k.compose) }
    }
    /// A job's answer: a saved picture is put at the caret of the row's composer (shown or kept), a made thumbnail shows, a
    /// failure is told.
    fn apply_work(&mut self, row: u64, work: Work) -> bool {
        let mut jobs = Vec::new();
        let changed = match work {
            Work::Saved(Err(why)) => { self.errors.push(why); true }
            Work::Saved(Ok((path, thumb))) => match Self::composer_of(&mut self.open, &mut self.kept, row) {
                Some(compose) => {
                    jobs = compose.insert_pieces(vec![Piece { text: mention(&path), thumb: thumb.map(Source::Made) }], &mut self.next_thumb);
                    true
                }
                None => false,
            },
            Work::Thumb(id, made) => {
                let Some(compose) = Self::composer_of(&mut self.open, &mut self.kept, row) else { return false };
                let Some(at) = compose.thumbs.iter().position(|t| t.id == id) else { return false };
                // No picture made (the file could not be decoded): the text stays and the anchor shows nothing.
                let Some(t) = made else { return false };
                compose.thumbs[at].size = Some(t.size);
                compose.pictures.insert(id, t.pixmap);
                true
            }
        };
        for (id, path) in jobs { self.run(row, move || Work::Thumb(id, file_thumb(&path))); }
        changed
    }
    /// The pixels of the open composer's thumbnails, for the painter.
    pub fn thumbs(&self) -> Option<&Thumbs> { self.open.as_ref().map(|r| &r.compose.pictures) }
    /// The selected text of the composer.
    fn compose_selection(&self) -> Option<String> { let c = &self.open.as_ref()?.compose; c.editor.selected_text().map(|t| c.without_anchors(&t)) }
    /// The selected text of the conversation.
    fn text_selection(&self) -> Option<String> { self.ready()?.selected_text() }
    /// The reader follows `want`: the same row keeps its reader (and reads nothing again); another row, or none, replaces it.
    /// The reader that goes is kept for its row (its composer, focus, file, switch, search, selection and place; its reading in
    /// flight is not wanted any more); a kept row that comes back gets all that back on its file read again. True when the open
    /// reader changed.
    pub fn sync(&mut self, want: Option<(u64, &Path)>) -> bool {
        if self.open.as_ref().map(|r| r.row) == want.map(|w| w.0) { return false; }
        if let Some(Reader { row, body, focus, compose, shown, held, .. }) = self.open.take() {
            let held = match body { Body::Ready(ready) => Some(ready.held()), Body::Loading => held, Body::Failed(_) => None };
            self.kept.insert(row, Kept { compose, focus, shown, held });
        }
        let Some((row, path)) = want else { return true };
        let (compose, focus, shown, held) = match self.kept.remove(&row) {
            Some(k) => (k.compose, k.focus, k.shown, k.held),
            None => (Composer::new(), Focus::Text, path.to_path_buf(), None),
        };
        self.open = Some(Reader { row, body: Body::Loading, focus, compose, origin: path.to_path_buf(), shown: shown.clone(), stamp: None, reading: None, held });
        self.request(shown);
        true
    }
    /// The reader tab of `row` was closed: what it kept goes.
    pub fn forget(&mut self, row: u64) { self.kept.remove(&row); }
    /// The rows of the model now (`alive`): a kept tab whose row went from the model goes with it.
    pub fn retain(&mut self, alive: impl Fn(u64) -> bool) { self.kept.retain(|row, _| alive(*row)); }
    /// The stamp of a file: looked at on disk (the test gives its own).
    fn stamp_of(&self, path: &Path) -> Option<Stamp> {
        #[cfg(test)]
        if let Some(fake) = &self.fake_stat { return fake(path); }
        stat(path)
    }
    /// Ask for the reading of `path` for the open row: its stamp is taken now, before the file is read, so a change during the reading
    /// is seen by the next "Refresh". The request gets the next number; the reading is a job of the reader's worker (one runs, the
    /// newest asked meanwhile waits); the sample conversation is made at once.
    fn request(&mut self, path: PathBuf) {
        let stamp = self.stamp_of(&path);
        let Some(reader) = self.open.as_mut() else { return };
        self.asks += 1;
        let ask = self.asks;
        reader.reading = Some(Reading { ask, path: path.clone(), stamp });
        if path == sample_path() { self.accept(ask, Ok(sample_transcript())); return; }
        self.reads.waiting = Some((ask, path));
        self.next_read();
    }
    /// The waiting reading goes to the worker when none runs. Without a loop (a test, a window not attached yet) the row waits
    /// for `finish`.
    fn next_read(&mut self) {
        if self.reads.running { return; }
        let Some((ask, path)) = self.reads.waiting.take() else { return };
        self.reads.running = true;
        #[cfg(test)]
        self.asked.push((ask, path.clone()));
        if let (Some(jobs), Some(tx)) = (self.jobs.as_ref(), self.tx.clone()) {
            let _ = jobs.send(Box::new(move || {
                let result = std::panic::catch_unwind(|| transcript::read(&path, LIMIT).map_err(|e| e.to_string())).unwrap_or_else(|_| Err("worker panicked".into()));
                let _ = tx.send((ask, result));
            }));
        }
    }
    /// The worker's answer to the reading `ask`: the next one waiting goes to the worker, the answer is shown when it is the open
    /// reader's own request.
    fn landed(&mut self, ask: u64, result: Result<Transcript, String>) -> bool {
        self.reads.running = false;
        let shown = self.accept(ask, result);
        self.next_read();
        shown
    }
    /// The test's stand-in for the worker: the answer to the reading the open reader of `row` waits for.
    #[cfg(test)]
    pub fn finish(&mut self, row: u64, result: Result<Transcript, String>) -> bool {
        let Some(ask) = self.open.as_ref().filter(|r| r.row == row).and_then(|r| r.reading.as_ref()).map(|g| g.ask) else { return false };
        // Answered before it went to the (absent) worker: it waits no more.
        if self.reads.waiting.as_ref().is_some_and(|w| w.0 == ask) { self.reads.waiting = None; }
        self.landed(ask, result)
    }
    /// A reading is done: it is shown only when it answers the open reader's request in flight (an answer to an older request of
    /// the row, or of another row, is thrown away). The same file read again keeps the place of the reader; another file (the
    /// previous transcript) opens as a reader of its own, at its end; a row given back gets what it kept.
    fn accept(&mut self, ask: u64, result: Result<Transcript, String>) -> bool {
        let Some(path) = self.open.as_ref().and_then(|r| r.reading.as_ref()).filter(|g| g.ask == ask).map(|g| g.path.clone()) else { return false };
        let result = result.map(|mut t| { t.previous = t.previous.take().filter(|p| *p != path && self.stamp_of(p).is_some()); t });
        let zoom = self.zoom.0;
        let Some(reader) = self.open.as_mut() else { return false };
        if let Some(reading) = reader.reading.take() { reader.stamp = reading.stamp; }
        let same = reader.shown == path;
        reader.shown = path;
        match result {
            Ok(t) => if let (true, Body::Ready(ready)) = (same, &mut reader.body) { ready.update(t); } else {
                let mut ready = Ready::new(t, zoom, (self.pt, self.family.clone()));
                if let Some(held) = reader.held.take() { ready.give_back(held); }
                reader.body = Body::Ready(Box::new(ready));
            },
            Err(e) => { reader.held = None; reader.body = Body::Failed(e); }
        }
        true
    }
    /// "Refresh": the file is read again when its size or time of change is not what the last reading saw.
    pub fn refresh(&mut self) -> Refresh {
        let Some(reader) = self.open.as_ref().filter(|r| r.reading.is_none() && !matches!(r.body, Body::Loading)) else { return Refresh::Busy };
        let path = reader.shown.clone();
        if matches!(reader.body, Body::Ready(_)) && self.stamp_of(&path) == reader.stamp { return Refresh::Unchanged; }
        self.request(path);
        Refresh::Asked
    }
    /// The row chosen again: from the previous transcript it goes back to the row's own file, from its own file it is "Refresh".
    pub fn again(&mut self) -> Refresh {
        let Some(reader) = self.open.as_ref().filter(|r| r.reading.is_none() && !matches!(r.body, Body::Loading)) else { return Refresh::Busy };
        if reader.shown == reader.origin { return self.refresh(); }
        let origin = reader.origin.clone();
        self.request(origin);
        Refresh::Asked
    }
    /// "Previous transcript": the file the conversation continues is read and shown. True when it was asked for.
    pub fn open_previous(&mut self) -> bool {
        let Some(path) = self.open.as_ref().filter(|r| r.reading.is_none()).and_then(|r| match &r.body { Body::Ready(ready) => ready.previous.clone(), _ => None }) else { return false };
        self.request(path);
        true
    }
    /// "Scroll to the beginning". True when the reader is ready.
    pub fn scroll_to_start(&mut self) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        let back = -ready.pager.offset();
        ready.pager.scroll_by(back, ready.viewport);
        true
    }
    /// The font zoom: one step bigger (`dir` above 0), smaller (below 0) or 1.0 (0). True when it changed.
    pub fn zoom(&mut self, dir: i32) -> bool {
        let next = self.zoom.stepped(dir);
        if next == self.zoom { return false; }
        self.zoom = next;
        true
    }
    /// Take the finished readings from the loop; true when the screen changes.
    pub fn take(&mut self) -> bool {
        let mut changed = false;
        loop {
            let done = self.inbox.borrow_mut().pop_front();
            let Some((ask, result)) = done else { break };
            changed |= self.landed(ask, result);
        }
        loop {
            let done = self.work.borrow_mut().pop_front();
            let Some((row, work)) = done else { break };
            changed |= self.apply_work(row, work);
        }
        changed
    }
    fn ready(&self) -> Option<&Ready> { match &self.open { Some(Reader { body: Body::Ready(r), .. }) => Some(r), _ => None } }
    fn ready_mut(&mut self) -> Option<&mut Ready> { match &mut self.open { Some(Reader { body: Body::Ready(r), .. }) => Some(r), _ => None } }
    #[cfg(test)]
    pub fn is_ready(&self) -> bool { self.ready().is_some() }
    /// The row of the open reader.
    pub fn row(&self) -> Option<u64> { self.open.as_ref().map(|r| r.row) }
    /// Before every layout: the paragraphs of the view and the scroll offset of the tree. `look`: the config's font (its size and
    /// family; the old hub's text view takes only these two of the font description, not its weight or style).
    pub fn prepare(&mut self, state: &mut ViewState, cx: &Cx, cache: &MeasureCache, look: &Look) {
        let zoom = self.zoom.0;
        self.pt = look.pt;
        self.family = look.family.split(':').next().filter(|f| !f.is_empty()).map(Arc::<str>::from);
        let Some(reader) = self.open.as_mut() else { return };
        reader.compose.zoom = zoom;
        let composer = reader.compose.fit(state, &TextMeasure::new(cx, cache));
        if let Body::Ready(ready) = &mut reader.body { ready.prepare(state, cx, cache, composer, (zoom, self.pt, &self.family)); }
    }
    pub fn is_open(&self) -> bool { self.open.is_some() }
    pub fn focus(&self) -> Focus { self.open.as_ref().map_or(Focus::Text, |r| r.focus) }
    /// The keyboard goes to `to`. True when that is a change. Going to the composer from elsewhere puts the caret at the end.
    pub fn set_focus(&mut self, to: Focus) -> bool {
        let Some(reader) = self.open.as_mut().filter(|r| r.focus != to) else { return false };
        reader.focus = to;
        if to == Focus::Compose { reader.compose.editor.move_caret(Move::TextEnd, false); }
        true
    }
    /// Ctrl+F: the search field takes the keyboard and its text is selected (as a GTK entry does when it takes the focus).
    pub fn focus_find(&mut self) -> bool {
        let Some(reader) = self.open.as_mut() else { return false };
        reader.focus = Focus::Search;
        if let Body::Ready(ready) = &mut reader.body { ready.find.select_all(); }
        true
    }
    /// A press of the left button at `point` (logical) on the place `spot` of the text. True when the selection changed.
    fn text_press(&mut self, (spot, rows): (Spot, Rows), point: (f64, f64), now: Instant) -> bool {
        let shift = self.mods.shift;
        let Some(ready) = self.ready_mut() else { return false };
        let n = ready.count_click(now, spot.block, point);
        let before = ready.chosen;
        ready.press(spot, n, shift, &rows);
        ready.chosen != before || ready.chosen.is_some_and(|(a, b)| a != b)
    }
    /// The button is held on the text: a drag is going on.
    fn dragging(&self) -> bool { self.ready().is_some_and(|r| r.drag.is_some()) }
    /// The moment of the next step of the scroll while the held pointer stays above or below the reader; none otherwise.
    pub fn edge_due(&self) -> Option<Instant> { self.ready()?.drag.as_ref()?.edge.map(|(_, due)| due) }
    /// The wheel turned the composer's text: the field keeps the place.
    pub fn compose_scrolled(&mut self, state: &ViewState) {
        let Some(reader) = self.open.as_mut() else { return };
        reader.compose.top = state.tree.scroll.get(&compose_scroll_key()).map_or(0, |o| o.y);
    }
    /// One key press for the composer.
    pub fn compose_key(&mut self, keysym: u32, unshifted: u32, mods: Modifiers, typed: Option<&str>, cx: &mut Cx) -> Compose {
        let Some(reader) = self.open.as_mut().filter(|r| r.focus == Focus::Compose) else { return Compose::Ignored };
        if keysym == 0xff1b { reader.focus = Focus::Text; return Compose::Edited; }
        reader.compose.key(keysym, unshifted, mods, typed, cx)
    }
    /// The board's answer to a paste: text at the caret; picture files as `@path` with a thumbnail, other files as quoted paths
    /// (each followed by a blank, as the old hub pastes them); a picture is saved on a worker and its `@path` comes with the answer.
    pub fn compose_paste(&mut self, content: &Pasted) {
        let dir = self.paste_folder();
        let Some(reader) = self.open.as_mut().filter(|r| r.focus == Focus::Compose) else { return };
        let row = reader.row;
        let jobs = match content {
            Pasted::Text(t) => { let t = reader.compose.without_anchors(&t.replace("\r\n", "\n")); reader.compose.editor.insert(&t); Vec::new() }
            Pasted::Files(files) => {
                let pieces = files.iter().map(|f| if is_image_file(f) { Piece { text: mention(f), thumb: thumbable(f).then(|| Source::File(f.clone())) } } else { Piece { text: shell_quote(f), thumb: None } }).collect();
                reader.compose.insert_pieces(pieces, &mut self.next_thumb)
            }
            Pasted::Picture { mime, bytes } => {
                let (mime, bytes, now) = (mime.clone(), bytes.clone(), Local::now());
                self.run(row, move || Work::Saved(save_picture(&dir, now, &mime, &bytes)));
                Vec::new()
            }
            Pasted::Image | Pasted::Empty => Vec::new(),
        };
        for (id, path) in jobs { self.run(row, move || Work::Thumb(id, file_thumb(&path))); }
    }
    pub fn compose_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) -> bool {
        let Some(reader) = self.open.as_mut().filter(|r| r.focus == Focus::Compose) else { return false };
        if text.is_empty() { reader.compose.editor.clear_preedit(); } else { reader.compose.editor.set_preedit(text, cursor.map(|c| c.0)); }
        true
    }
    pub fn compose_commit(&mut self, text: &str) -> bool {
        let Some(reader) = self.open.as_mut().filter(|r| r.focus == Focus::Compose) else { return false };
        reader.compose.editor.commit_preedit(text); true
    }
    /// The script's `compose TEXT`: the composer takes the keyboard and the text is typed at the caret.
    pub fn compose_type(&mut self, text: &str) -> bool {
        if self.open.is_none() { return false; }
        self.set_focus(Focus::Compose);
        if let Some(reader) = self.open.as_mut() { reader.compose.editor.insert(text); }
        true
    }
    /// The text to send, when there is some.
    pub fn compose_text(&self) -> Option<String> { self.open.as_ref()?.compose.sendable() }
    /// The message went into a start that is not answered yet.
    pub fn compose_sent(&mut self) { if let Some(reader) = self.open.as_mut() { reader.compose.sending = true; } }
    /// The message of `row`'s composer (shown or kept) reached its session: the field is empty.
    pub fn compose_done(&mut self, row: u64) { if let Some(compose) = Self::composer_of(&mut self.open, &mut self.kept, row).filter(|c| c.sending) { compose.clear(); } }
    /// The start of `row`'s message (shown or kept) failed: the text stays and can be sent again.
    pub fn compose_failed(&mut self, row: u64) { if let Some(compose) = Self::composer_of(&mut self.open, &mut self.kept, row) { compose.sending = false; } }
    #[cfg(test)]
    pub fn compose_value(&self) -> Option<String> { self.open.as_ref().map(|r| r.compose.text()) }
    /// Whether the open reader's field waits for the answer of its message.
    #[cfg(test)]
    pub fn compose_sending(&self) -> Option<bool> { self.open.as_ref().map(|r| r.compose.sending) }
    #[cfg(test)]
    pub fn compose_height(&self) -> Option<f32> { self.open.as_ref().map(|r| r.compose.box_h) }
    /// The wheel turned the tree's scroll: the pager takes the new offset.
    pub fn scrolled(&mut self, state: &ViewState) {
        let Some(ready) = self.ready_mut() else { return };
        let y = state.tree.scroll.get(&READER_SCROLL).map_or(0, |o| i64::from(o.y));
        let delta = y - ready.pager.offset();
        ready.pager.scroll_by(delta, ready.viewport);
    }
    /// The "Tool output" switch. True when something changed.
    pub fn tools(&mut self) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        ready.tools = !ready.tools;
        ready.reshow();
        true
    }
    /// A key for the search field when the composer has not the keyboard: the field's editing keys while it has it (the keys of
    /// the dialog's field and the composer: arrows, Home/End, Backspace/Delete with Ctrl by words, Ctrl+A/C/X/V, Ctrl+Z/Y, Shift+Insert);
    /// a character typed in the text goes into the field and gives it the keyboard; Enter / Shift+Enter go to the next / previous hit,
    /// Esc gives the keyboard back to the text and empties the field. A change of the field's text searches again. True when taken.
    pub fn key(&mut self, keysym: u32, unshifted: u32, mods: Modifiers, typed: Option<&str>, cx: &mut Cx) -> FindKey {
        let Some(Reader { body: Body::Ready(ready), focus, .. }) = self.open.as_mut().filter(|r| r.focus != Focus::Compose) else { return FindKey::Ignored };
        let (ctrl, shift, searching) = (mods.ctrl, mods.shift, *focus == Focus::Search);
        let typed: Option<String> = typed.map(|t| t.chars().filter(|c| !c.is_control()).collect()).filter(|t: &String| !t.is_empty());
        let e = &mut ready.find;
        match keysym {
            // Esc: the search field gives the keyboard back to the text (and its text goes); in the text it clears what was found.
            0xff1b => {
                if ready.query.is_empty() && e.is_empty() && !searching { return FindKey::Ignored; }
                e.set_text("");
                *focus = Focus::Text;
            }
            0xff0d | 0xff8d => return if ready.query.is_empty() { FindKey::Ignored } else { FindKey::Step(if shift { -1 } else { 1 }) },
            _ if !searching => match typed.filter(|_| !(ctrl || mods.alt || mods.logo)) {
                Some(t) => { *focus = Focus::Search; e.move_caret(Move::TextEnd, false); e.insert(&t); }
                None => return FindKey::Ignored,
            },
            0xff08 => if ctrl { e.delete_word_left() } else { e.backspace() },
            0xffff => if ctrl { e.delete_word_right() } else { e.delete() },
            0xff51 => e.move_caret(if ctrl { Move::WordLeft } else { Move::Left }, shift),
            0xff53 => e.move_caret(if ctrl { Move::WordRight } else { Move::Right }, shift),
            0xff50 => e.move_caret(if ctrl { Move::TextStart } else { Move::LineStart }, shift),
            0xff57 => e.move_caret(if ctrl { Move::TextEnd } else { Move::LineEnd }, shift),
            0xff63 if shift => cx.paste(Board::Clipboard),
            _ if ctrl && unshifted == 0x61 => e.select_all(),
            _ if ctrl && unshifted == 0x7a => { if shift { e.redo(); } else { e.undo(); } }
            _ if ctrl && unshifted == 0x79 => { e.redo(); }
            _ if ctrl && unshifted == 0x76 => cx.paste(Board::Clipboard),
            _ if ctrl && unshifted == 0x63 => { if let Some(text) = e.selected_text() { cx.copy(Board::Clipboard, text); } }
            _ if ctrl && unshifted == 0x78 => { if let Some(text) = e.cut() { cx.copy(Board::Clipboard, text); } }
            _ if ctrl || mods.alt || mods.logo => return FindKey::Ignored,
            _ => match typed { Some(t) => e.insert(&t), None => return FindKey::Ignored },
        }
        FindKey::Edited
    }
    /// After an edit of the search field: the search follows its text.
    pub fn find_sync(&mut self, m: &dyn Measure, scale: u32) { if let Some(ready) = self.ready_mut() { ready.sync_query(m, scale); } }
    /// The board's text for the search field: its first line goes in at the caret (as in the dialog's field).
    pub fn find_paste(&mut self, content: &str, m: &dyn Measure, scale: u32) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        let line = content.split(['\r', '\n']).next().unwrap_or("");
        if line.is_empty() { return false; }
        ready.find.insert(line);
        ready.sync_query(m, scale);
        true
    }
    /// The input method's preview in the search field (an empty one clears it), and its commit.
    pub fn find_preedit(&mut self, text: &str, cursor: Option<(usize, usize)>) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        if text.is_empty() { ready.find.clear_preedit(); } else { ready.find.set_preedit(text, cursor.map(|c| c.0)); }
        true
    }
    pub fn find_commit(&mut self, text: &str, m: &dyn Measure, scale: u32) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        ready.find.commit_preedit(text);
        ready.sync_query(m, scale);
        true
    }
    /// The script's `reader-search TEXT`: the field's text is replaced.
    pub fn search(&mut self, query: &str, m: &dyn Measure, scale: u32) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        ready.find.set_text(query);
        ready.sync_query(m, scale);
        true
    }
    pub fn step(&mut self, dir: i32, m: &dyn Measure, scale: u32) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        if ready.query.is_empty() { return false; }
        ready.step(dir, m, scale);
        true
    }
    #[cfg(test)]
    pub fn query(&self) -> Option<&str> { self.ready().map(|r| r.query.as_str()) }
    #[cfg(test)]
    pub fn counter(&self) -> Option<String> { self.ready().map(Ready::counter) }
    #[cfg(test)]
    pub fn current_block(&self) -> Option<u64> { let r = self.ready()?; r.pager.hits().get(r.pager.current_hit()?).map(|h| r.pager.item(h.item).id) }
    #[cfg(test)]
    pub fn paragraphs(&self) -> Vec<u64> { self.ready().map(|r| r.frame.paras.iter().map(|p| p.id).collect()).unwrap_or_default() }

    /// The work area for the open reader; `None` when none is open.
    pub fn node(&self, state: &ViewState, head: Option<&Head>) -> Option<Node> {
        let reader = self.open.as_ref()?;
        let (find, counter, tools, note) = match &reader.body {
            Body::Ready(r) => (Some(&r.find), (!r.query.is_empty()).then(|| r.counter()), r.tools, r.truncated.then(|| format!("Showing the first {} blocks of {} lines", spaced(LIMIT), r.total_lines))),
            _ => (None, None, false, None),
        };
        let ready = match &reader.body { Body::Ready(r) => Some(&**r), _ => None };
        let controls = Controls { find, counter, tools, searching: reader.focus == Focus::Search, previous: ready.is_some_and(|r| r.previous.is_some()), resumable: head.is_some_and(|h| h.resumable), ready: ready.is_some() };
        let mut work = panel(Key::from_text("reader"), None, vec![]);
        if let Some(head) = head { work.children.push(header(head, ready)); }
        work.children.push(bar(&controls));
        work.style.fill.as_mut()?.normal = rgba(9, 13, 17);
        if let Some(note) = note {
            let mut line = text_node(Key::from_text("reader-note"), note, MUTED, 11.0, true);
            line.size.h = fixed(NOTE); line.style.padding = Edges { left: PAD, top: 4.0, right: PAD, bottom: 0.0 };
            work.children.push(line);
        }
        match &reader.body {
            Body::Loading => work.children.push(message("Loading…")),
            Body::Failed(error) => work.children.push(message(&format!("Could not read transcript: {error}"))),
            Body::Ready(ready) => work.children.push(scroll(&ready.frame, state)),
        }
        if !matches!(reader.body, Body::Ready(_)) {
            // The composer stays at the bottom: the room between is a node of its own.
            let mut room = Node::new(Key::from_text("reader-room"), Kind::Col);
            room.size.w = fill(); room.size.h = fill();
            work.children.push(room);
        }
        work.children.push(composer(&reader.compose, reader.focus == Focus::Compose, state.launching));
        Some(work)
    }
}
fn spaced(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) { out.push(' '); }
        out.push(c);
    }
    out
}
fn message(line: &str) -> Node {
    let mut n = text_node(Key::from_text("reader-message"), line, MUTED, 13.0, true);
    n.style.padding = Edges { left: PAD, top: 16.0, right: PAD, bottom: 0.0 };
    n
}
/// What the bar shows: the search, and which buttons work now.
struct Controls<'a> { find: Option<&'a Editor>, counter: Option<String>, tools: bool, searching: bool, previous: bool, resumable: bool, ready: bool }
/// The title of the conversation and the line under it: where it ran, the day it ended, how many messages the owner and Claude wrote.
fn header(head: &Head, ready: Option<&Ready>) -> Node {
    let mut n = Node::new(Key::from_text("reader-head"), Kind::Col);
    n.size.w = fill(); n.size.h = fixed(HEAD);
    n.style.padding = Edges { left: PAD, top: 8.0, right: PAD, bottom: 0.0 };
    let mut parts = vec![head.cwd.clone()];
    if let Some(r) = ready {
        if let Some(time) = r.blocks.iter().rev().find_map(|b| b.time) { parts.push(time.with_timezone(&Local).format("%Y-%m-%d").to_string()); }
        parts.push(format!("{} messages", r.blocks.iter().filter(|b| matches!(b.role, Role::User | Role::Assistant)).count()));
    }
    n.children.push(text_node(Key::from_text("reader-title"), head.title.clone(), TEXT, 15.0, true));
    n.children.push(text_node(Key::from_text("reader-subtitle"), parts.join(" · "), MUTED, 11.0, true));
    n
}
/// A button of the bar: a label on a filled box; dimmed when it has nothing to do now.
fn button(key: Key, label: &'static str, width: f32, selected: bool, works: bool) -> Node {
    let mut button = Node::new(key, Kind::Row);
    button.size.w = fixed(width); button.size.h = fixed(32.0);
    button.flex.align = Align::Center;
    button.style.radius = 6.0; button.style.padding.left = 12.0;
    button.style.fill = Some(Fills { normal: rgba(18, 28, 34), hover: Some(rgba(28, 50, 62)), pressed: Some(rgba(20, 65, 87)), disabled: None, selected: Some(rgba(13, 52, 73)) });
    button.behave = Behave { hover: true, click: true, selected, cursor: Cursor::Arrow, ..Behave::default() };
    button.children.push(text_node(key.child_text("label"), label, TEXT, 12.0, false));
    if works { button } else { dimmed(button) }
}
fn bar(c: &Controls) -> Node {
    let mut n = Node::new(Key::from_text("reader-bar"), Kind::Row);
    n.size.w = fill(); n.size.h = fixed(BAR);
    n.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
    n.style.padding = Edges { left: PAD, top: 6.0, right: PAD, bottom: 6.0 };
    let (counter, searching) = (c.counter.clone(), c.searching);
    n.children.push(button(resume_key(), "Resume", 72.0, false, c.resumable));
    // The old hub's refresh, previous and top are the theme's icons alone with these tooltips (`transcript_page.rs:34-39`).
    let icon = |button: Node, name: &str, tip: &str| {
        let mut n = super::theme_icons::with_symbol(button, name);
        n.size.w = fixed(32.0); n.style.padding.left = 0.0; n.behave.tooltip = Some(tip.into());
        n
    };
    // The labels are the glyphs that stand in where no theme has the icon.
    n.children.push(icon(button(refresh_key(), "↻", 32.0, false, true), "view-refresh-symbolic", "Read the conversation from disk again"));
    if c.previous { n.children.push(icon(button(previous_key(), "←", 32.0, false, true), "go-previous-symbolic", "Previous transcript")); }
    n.children.push(button(Key::from_text(READER_TOOLS), "Tool output", 112.0, c.tools, true));
    n.children.push(icon(button(top_key(), "⤒", 32.0, false, c.ready), "go-top-symbolic", "Scroll to the beginning"));
    let mut field = Node::new(find_key(), Kind::Row);
    field.size.w = fill(); field.size.h = fixed(32.0);
    field.flex.align = Align::Center;
    field.style.radius = 5.0; field.style.padding.left = FIND_PAD;
    field.style.fill = Some(Fills { normal: rgba(23, 27, 31), hover: None, pressed: None, disabled: None, selected: None });
    if searching { field.style.stroke = Some(Stroke { color: ACCENT, width: 2.0 }); }
    // The field's text with its caret (drawn while it has the keyboard) and its selection, as the composer's; the hint while it is empty.
    match c.find.filter(|e| searching || !e.is_empty() || e.preedit().is_some()) {
        Some(editor) => {
            let (spans, caret) = edit_spans_with(editor, FIND_SIZE, if searching { ACCENT } else { CLEAR });
            let mut line = Node::new(find_text_key(), Kind::Leaf(Leaf::Text(TextSpec { spans, wrap: false, ellipsis: false, selectable: false, caret: Some(caret) })));
            line.size.w = fill();
            field.children.push(line);
        }
        // The old hub's hint (`transcript_page.rs`: `set_placeholder_text(Some("Find"))`).
        None => field.children.push(text_node(find_text_key(), "Find", MUTED, FIND_SIZE, true)),
    }
    n.children.push(field);
    if let Some(counter) = counter {
        let mut count = text_node(Key::from_text("reader-count"), counter, MUTED, 12.0, false);
        count.size.w = fixed(76.0);
        n.children.push(count);
    }
    n.children.push(button(actions_key(), "Actions", 80.0, false, true));
    n
}
/// The composer: the box of the message (its placeholder, or its text with the caret and the selection in a scroll of its
/// own) and the "Send" button, which stands at the bottom right and is dimmed while a session of ours is awaited.
fn composer(c: &Composer, focused: bool, waiting: bool) -> Node {
    let mut row = Node::new(Key::from_text("reader-composer"), Kind::Row);
    row.size.w = fill(); row.size.h = fixed(c.box_h + 2.0 * COMPOSE_PAD);
    row.flex = Flex { gap: COMPOSE_GAP, align: Align::End, ..Flex::default() };
    row.style.padding = Edges { left: PAD, top: COMPOSE_PAD, right: PAD, bottom: COMPOSE_PAD };
    let mut field = Node::new(compose_field_key(), Kind::Stack);
    field.size.w = fill(); field.size.h = fixed(c.box_h);
    field.style.radius = 6.0;
    field.style.padding = Edges { left: FIELD_PAD_X, top: FIELD_PAD_Y, right: FIELD_PAD_X, bottom: FIELD_PAD_Y };
    field.style.fill = Some(Fills { normal: rgba(14, 17, 20), hover: None, pressed: None, disabled: None, selected: None });
    field.style.stroke = Some(Stroke { color: if focused { ACCENT } else { rgba(58, 66, 73) }, width: if focused { 2.0 } else { 1.0 } });
    field.behave = Behave { click: true, cursor: Cursor::Text, ..Behave::default() };
    let size = TEXT_SIZE * c.zoom;
    if c.editor.is_empty() && c.editor.preedit().is_none() { field.children.push(text_node(Key::from_text("reader-compose-hint"), HINT, MUTED, size, true)); }
    let mut body = Node::new(compose_text_key(), Kind::Leaf(Leaf::Text(Composer::wrapped(c.spans(size, if focused { ACCENT } else { CLEAR })))));
    body.size.w = fill();
    let mut content = Node::new(Key::from_text("reader-compose-content"), Kind::Col);
    content.size.w = fill();
    content.children.push(body);
    let mut scroll = Node::new(compose_scroll_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: false }));
    scroll.size.w = fill(); scroll.size.h = fill();
    scroll.children.push(content);
    field.children.push(scroll);
    row.children.push(field);
    let mut send = text_button(compose_send_key(), "Send");
    send.size.w = fixed(SEND_W); send.size.h = fixed(32.0);
    row.children.push(if waiting { dimmed(send) } else { send });
    row
}
/// The scrolling text: the room before, the paragraphs of the window (each with its boxes under the text), the room after.
fn scroll(frame: &Frame, state: &ViewState) -> Node {
    let scale = frame.scale.max(1);
    let spacer = |name: &str, device: i64| { let mut s = Node::new(Key::from_text(name), Kind::Col); s.size.h = fixed(logical(i32::try_from(device).unwrap_or(i32::MAX), scale)); s };
    let gap = px(GAP, scale);
    let mut content = Node::new(Key::from_text("reader-content"), Kind::Col);
    content.size.w = fill();
    content.style.padding = Edges { left: PAD, top: 0.0, right: PAD, bottom: 0.0 };
    if frame.first_y > 0 { content.children.push(spacer("reader-before", frame.first_y)); }
    let mut end = frame.first_y;
    for para in &frame.paras { content.children.push(paragraph(para, gap, scale)); end += i64::from(para.height + gap); }
    if end < frame.total { content.children.push(spacer("reader-after", frame.total - end)); }
    let _ = state;
    let mut scroll = Node::new(READER_SCROLL, Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
    scroll.size.w = fill(); scroll.size.h = fill();
    scroll.children.push(content);
    scroll
}
fn paragraph(para: &Para, gap: i32, scale: u32) -> Node {
    let key = para_key(para.id);
    let mut n = Node::new(key, Kind::Stack);
    n.size.w = fill(); n.size.h = fixed(logical(para.height + gap, scale));
    n.style.padding.bottom = logical(gap, scale);
    // the old hub's read-only text view: the text bar over the text
    n.behave.cursor = Cursor::Text;
    // The selection under the text, a box a line, in a layer of its own under the hits.
    if !para.chosen.is_empty() {
        let mut layer = Node::new(key.child_text("chosen"), Kind::Stack);
        layer.size.w = fill(); layer.size.h = fill();
        for (i, &(x, y, w, h)) in para.chosen.iter().enumerate() {
            let mut place = Node::new(key.child_text("chosen-at").child_number(i as u64), Kind::Col);
            place.size.w = fill(); place.size.h = fill();
            place.flex.align = Align::Start;
            place.style.padding = Edges { left: logical(x, scale), top: logical(y, scale), right: 0.0, bottom: 0.0 };
            let mut mark = Node::new(key.child_text("chosen-box").child_number(i as u64), Kind::Col);
            mark.size.w = fixed(logical(w, scale)); mark.size.h = fixed(logical(h, scale));
            mark.style.fill = Some(Fills { normal: CHOSEN, hover: None, pressed: None, disabled: None, selected: None });
            place.children.push(mark);
            layer.children.push(place);
        }
        n.children.push(layer);
    }
    for (i, &(x, y, w, h, current)) in para.boxes.iter().enumerate() {
        let mut layer = Node::new(key.child_text("hit").child_number(i as u64), Kind::Col);
        layer.size.w = fill(); layer.size.h = fill();
        // Without this the column stretches its child across: the mark covered the row up to its right end (seen live 18.11).
        layer.flex.align = Align::Start;
        layer.style.padding = Edges { left: logical(x, scale), top: logical(y, scale), right: 0.0, bottom: 0.0 };
        let mut mark = Node::new(key.child_text("mark").child_number(i as u64), Kind::Col);
        mark.size.w = fixed(logical(w, scale)); mark.size.h = fixed(logical(h, scale));
        mark.style.radius = 2.0;
        mark.style.fill = Some(Fills { normal: if current { rgba(190, 140, 30) } else { rgba(107, 84, 32) }, hover: None, pressed: None, disabled: None, selected: None });
        layer.children.push(mark);
        n.children.push(layer);
    }
    let mut body = Node::new(key.child_text("text"), Kind::Leaf(Leaf::Text(para.spec.clone())));
    body.size.w = fill(); body.size.h = fill();
    n.children.push(body);
    n
}

impl Ui {
    /// What the reader does with an event, when one is open: the keyboard goes to the field that has it, the focus moves on
    /// Ctrl+F, Esc and a press of the pointer. True when the event was taken.
    pub(super) fn reader_key(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        // The modifiers are followed while the reader is closed too: a Shift held when it opens is known.
        match ev {
            InputEvent::Modifiers(mods) | InputEvent::Key { mods, .. } => self.reader.mods = *mods,
            _ => {}
        }
        if !self.reader.is_open() { return false; }
        let focus = self.reader.focus();
        let (composing, searching) = (focus == Focus::Compose, focus == Focus::Search);
        let used = match ev {
            InputEvent::Key { keysym, unshifted, base, mods, text, pressed: true, .. } => {
                let plain_ctrl = mods.ctrl && !mods.alt && !mods.logo;
                if let Some(dir) = zoom_chord(&[*keysym, *unshifted, *base], *mods) { self.reader.zoom(dir); true }
                else if plain_ctrl && !mods.shift && *unshifted == 0x66 { self.reader.focus_find() }
                // Ctrl+Shift+O (with Alt: open-path's menu); the key as typed or its Latin key in a layout that is not Latin.
                else if mods.ctrl && mods.shift && !mods.logo && (*unshifted == 0x6f || *base == 0x6f) { self.reader_open_path(mods.alt); true }
                else if composing {
                    match self.reader.compose_key(*keysym, *unshifted, *mods, text.as_deref(), cx) {
                        Compose::Ignored => false,
                        Compose::Edited => true,
                        Compose::Send => { self.reader_send(cx); true }
                    }
                }
                // Ctrl+C and Ctrl+Shift+C in the text copy its selection.
                else if !searching && plain_ctrl && *unshifted == 0x63 { self.reader_copy(cx) }
                // Ctrl+A in the text selects the whole conversation shown, as the old hub's text view does.
                else if !searching && plain_ctrl && !mods.shift && *unshifted == 0x61 { self.reader_select_all(cx) }
                // Esc in the text lets its selection go first; the next Esc clears the search (below).
                else if !searching && *keysym == 0xff1b && self.reader.ready_mut().is_some_and(Ready::unselect) { true }
                else {
                    let done = self.reader.key(*keysym, *unshifted, *mods, text.as_deref(), cx);
                    let m = TextMeasure::new(cx, &self.measures);
                    match done {
                        FindKey::Ignored => false,
                        FindKey::Edited => { self.reader.find_sync(&m, self.state.scale120); true }
                        FindKey::Step(dir) => self.reader.step(dir, &m, self.state.scale120),
                    }
                }
            }
            InputEvent::Pasted { board, content } if composing => {
                // A bare picture announced without its bytes: the composer asks for the picture itself.
                if *content == Pasted::Image { cx.paste_picture(*board); } else { self.reader.compose_paste(content); }
                true
            }
            // Files dropped on the composer's box: it takes the keyboard and the files go in as a paste of copied files.
            InputEvent::Dropped { x, y, content: content @ Pasted::Files(_) } if self.over_composer(*x, *y) => {
                self.reader.set_focus(Focus::Compose);
                self.reader.compose_paste(content);
                true
            }
            InputEvent::Pasted { content, .. } if searching => {
                if let Pasted::Text(text) = content { let m = TextMeasure::new(cx, &self.measures); self.reader.find_paste(text, &m, self.state.scale120); }
                true
            }
            InputEvent::Preedit { text, cursor } if composing => self.reader.compose_preedit(text, *cursor),
            InputEvent::Commit(t) if composing => self.reader.compose_commit(t),
            InputEvent::Preedit { text, cursor } if searching => self.reader.find_preedit(text, *cursor),
            InputEvent::Commit(t) if searching => { let m = TextMeasure::new(cx, &self.measures); self.reader.find_commit(t, &m, self.state.scale120) }
            InputEvent::PointerButton { x, y, button: 0x110, pressed: true } => {
                let point = self.point(*x, *y);
                let hit = rustam_tree::hit(&self.laid, point);
                // The field clicked gets the keyboard from its own click (`reader_click`); a press elsewhere takes it away.
                // A press on the search field also puts its caret under the pointer (`FieldPointer`).
                // A press on the composer puts its caret under the pointer, or selects (`ViewPointer`); it takes the keyboard
                // without its caret going to the end (`reader_click` then finds the focus there).
                let moved = if hit.contains(&find_key()) { self.reader.set_focus(Focus::Search) | self.reader_find_press(point, (*x, *y), cx) }
                    else if hit.contains(&compose_field_key()) { self.reader_compose_press(point, (*x, *y), cx) }
                    else if composing && !hit.contains(&compose_field_key()) && !hit.contains(&compose_send_key()) { self.reader.set_focus(Focus::Text) }
                    else { false };
                // A press on a paragraph gives the text the keyboard and begins a selection there.
                let on_text = self.reader.ready().is_some_and(|r| r.frame.paras.iter().any(|p| hit.contains(&para_key(p.id))));
                let moved = moved | (on_text && self.reader.set_focus(Focus::Text));
                let chose = on_text && self.reader_spot(point, cx).is_some_and(|spot| self.reader.text_press(spot, (*x, *y), cx.now()));
                if moved || chose { self.rebuild(cx); }
                return false;
            }
            // The right button on the text: its menu (the GTK view's own in the old hub), the selection kept.
            InputEvent::PointerButton { x, y, button: 0x111, pressed: true } if self.reader.ready().is_some() && !self.reader.dragging() => {
                let point = self.point(*x, *y);
                if !rustam_tree::hit(&self.laid, point).contains(&READER_SCROLL) { return false; }
                self.reader.set_focus(Focus::Text);
                let copy = self.reader.text_selection().is_some();
                self.open_reader_menu(point, copy, cx);
                return true;
            }
            InputEvent::PointerMove { x, y } if self.reader.open.as_ref().is_some_and(|r| r.compose.pointer.held()) => {
                if self.reader_compose_drag(self.point(*x, *y), cx) { self.rebuild(cx); }
                return true;
            }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if self.reader.open.as_ref().is_some_and(|r| r.compose.pointer.held()) => {
                // The selection made in the composer goes to the primary selection, as a GTK text view's does.
                if let Some(text) = self.reader.open.as_mut().and_then(|r| r.compose.release()) { cx.copy(Board::Primary, text); }
                return false;
            }
            InputEvent::PointerMove { x, y } if self.reader.ready().is_some_and(|r| r.find_pointer.held()) => {
                if self.reader_find_drag(self.point(*x, *y), cx) { self.rebuild(cx); }
                return true;
            }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if self.reader.ready().is_some_and(|r| r.find_pointer.held()) => {
                // The selection made in the field goes to the primary selection, as a GTK entry's does.
                if let Some(ready) = self.reader.ready_mut() && ready.find_pointer.release() && let Some(text) = ready.find.selected_text() { cx.copy(Board::Primary, text); }
                return false;
            }
            InputEvent::PointerMove { x, y } if self.reader.dragging() => { self.reader_drag(self.point(*x, *y), cx.now(), cx); return true; }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if self.reader.dragging() => {
                let (cleared, text) = self.reader.ready_mut().map_or((false, None), Ready::release);
                // The selection made goes to the primary selection, as the terminal's does when its button goes up.
                if let Some(text) = text { cx.copy(Board::Primary, text); }
                if cleared { self.rebuild(cx); }
                return false;
            }
            _ => false,
        };
        if used { self.rebuild(cx); }
        used
    }
    /// A click on the composer. `None` when the key is not its own.
    pub(super) fn reader_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        if key == compose_field_key() { return Some(self.reader.set_focus(Focus::Compose)); }
        if key == compose_send_key() { return Some(self.reader_send(cx)); }
        if key == resume_key() {
            // The same act as the "Resume" item of the row's menu.
            if let Some(row) = self.reader.row() { self.run_act(Act::Resume, Target::Session(row), cx); }
            return Some(true);
        }
        if key == refresh_key() { return Some(self.reader_refresh(false, cx)); }
        if key == previous_key() { return Some(self.reader.open_previous()); }
        if key == top_key() { return Some(self.reader.scroll_to_start()); }
        if key == actions_key() { return Some(self.reader_actions()); }
        None
    }
    /// "Refresh" (`again` false) or the row chosen a second time (`again` true). True when something changed on screen.
    pub(super) fn reader_refresh(&mut self, again: bool, cx: &mut Cx) -> bool {
        match if again { self.reader.again() } else { self.reader.refresh() } {
            Refresh::Busy => false,
            Refresh::Asked => true,
            Refresh::Unchanged => { self.toast("Nothing new in this conversation", cx); true }
        }
    }
    /// "Actions": the six items of the row's menu that act on the conversation, in a menu under the button.
    fn reader_actions(&mut self) -> bool {
        let Some(row) = self.reader.row() else { return false };
        let Some(rect) = self.laid.get(actions_key()).map(|i| i.rect) else { return false };
        self.open_actions(row, Point { x: rect.x, y: rect.bottom() })
    }
    /// The script's `reader-previous`, `reader-refresh`, `reader-actions`: the click on that button.
    pub(super) fn script_reader(&mut self, key: Key, cx: &mut Cx) -> (usize, u64) {
        if self.reader_click(key, cx).unwrap_or(false) { self.rebuild(cx) } else { (0, 0) }
    }
    /// The header of the open reader: the name of its row, the folder of the project, and whether the row has a conversation to resume.
    pub(super) fn reader_head(&self) -> Option<Head> {
        let row = self.reader.row()?;
        let session = self.model.sessions.iter().find(|s| s.id == row)?;
        let cwd = self.model.projects.iter().find(|p| p.id == session.project_id).map(|p| p.dir.display().to_string()).unwrap_or_default();
        Some(Head { title: session.name.clone(), cwd, resumable: session.claude.is_some() })
    }
    /// "Send" or Enter: a session that resumes this conversation starts, with the text as its first message (the launch of the
    /// "Resume" item, with a message and without a new name). Nothing is sent while the text is blank or an earlier start is
    /// awaited. The text stays in the field until the session comes up. True when something changed on screen.
    pub(super) fn reader_send(&mut self, cx: &mut Cx) -> bool {
        let Some(text) = self.reader.compose_text() else { return false };
        let Some(row) = self.reader.row() else { return false };
        // A tab of this window runs the conversation: the text goes into its input box, nothing starts (`launch.rs`).
        let running = self.model.sessions.iter().find(|s| s.id == row).and_then(|s| s.claude.clone());
        if let Some(done) = running.and_then(|c| self.reader_send_live(row, &c, text.clone(), cx)) { return done; }
        if self.link.is_waiting() { return false; }
        let Some((project_id, conversation)) = self.model.sessions.iter().find(|s| s.id == row).and_then(|s| s.claude.clone().map(|c| (s.project_id, c))) else {
            self.toast_error("This conversation has no id to resume", cx);
            return true;
        };
        let Some((dir, name)) = self.project_dir(project_id) else { self.toast_error("The project has no folder", cx); return true };
        self.launch_program(vec![self.settings.claude_bin.clone()], dir, project_id, &name, None, Some(conversation), None, false, Some(text), cx);
        if !self.reader_start_sent(row) {
            let why = self.state.note.clone().unwrap_or_else(|| "the session was not started".to_owned());
            self.toast_error(why, cx);
        }
        true
    }
    /// The loop woke the window: the readings and the composer's work that came are taken, what failed is told.
    pub(super) fn reader_wake(&mut self, cx: &mut Cx) {
        let changed = self.reader.take();
        for why in std::mem::take(&mut self.reader.errors) { self.toast_error(why, cx); }
        if changed { self.rebuild(cx); }
    }
    /// The script's `compose-attach PATH`: the composer takes the keyboard and the file is pasted into it, as a paste of copied files.
    pub(super) fn reader_attach(&mut self, path: PathBuf, cx: &mut Cx) -> bool {
        if !self.reader.is_open() { return false; }
        self.reader.set_focus(Focus::Compose);
        self.reader.compose_paste(&Pasted::Files(vec![path]));
        self.reader_wake(cx);
        true
    }
    /// Whether the window point (`x`, `y`) is over the open composer's box, nothing standing over it: a drop of files there is
    /// the composer's (`Content::accepts_drop` asks it while a drag moves).
    pub(super) fn over_composer(&self, x: f64, y: f64) -> bool {
        self.reader.is_open() && rustam_tree::hit(&self.laid, self.point(x, y)).contains(&compose_field_key())
    }
    /// The script's `compose-drop PATH`: the file is dropped at the middle of the composer's box, as a drag from a file manager
    /// ends there (the window is asked whether it takes it, then gets the drop).
    pub(super) fn script_compose_drop(&mut self, path: PathBuf, cx: &mut Cx) -> (usize, u64) {
        let Some(r) = self.laid.get(compose_field_key()).map(|i| i.rect) else { return (0, 0) };
        let k = f64::from(self.state.scale120.max(1)) / 120.0;
        let (x, y) = ((f64::from(r.x) + f64::from(r.w) / 2.0) / k, (f64::from(r.y) + f64::from(r.h) / 2.0) / k);
        if !crate::app::Content::accepts_drop(self, x, y) { return (0, 0); }
        crate::app::Content::event(self, InputEvent::Dropped { x, y, content: Pasted::Files(vec![path]) }, cx);
        self.reader_wake(cx);
        self.rebuild(cx)
    }
    /// The place of the text under the device point `p`: in the paragraph of the tree whose rectangle has its height (the gap
    /// under a paragraph is its own), on the line and between the characters nearest to it; above the paragraphs of the tree the
    /// beginning of the first, below them the end of the last. The layout is the painter's (the paragraph's own text and width).
    /// With the place, the lines on screen of its paragraph (for three clicks; none when its text is not laid out).
    fn reader_spot(&self, p: Point, cx: &Cx) -> Option<(Spot, Rows)> {
        let ready = self.reader.ready()?;
        let placed: Vec<(&Para, RectPx)> = ready.frame.paras.iter().filter_map(|q| self.laid.get(para_key(q.id)).map(|i| (q, i.rect))).collect();
        let (first, last) = (placed.first()?, placed.last()?);
        let (para, edge) = if p.y < first.1.y { (first.0, Some(0)) }
            else if p.y >= last.1.bottom() { (last.0, Some(full_of(&ready.blocks[last.0.id as usize]).len())) }
            else { (placed.iter().find(|(_, r)| p.y >= r.y && p.y < r.bottom())?.0, None) };
        let block = para.id as usize;
        let Some(text) = self.laid.get(para_key(para.id).child_text("text")).map(|i| i.rect) else {
            return edge.map(|at| (Spot { block, at }, Vec::new()));
        };
        let measure = |s: &str, st: &TextStyle| cx.measure_text(s, st);
        let lines = text::layout(&para.spec, Some(text.w), self.state.scale120.max(1), measure);
        let full: String = para.spec.spans.iter().map(|s| s.text.as_str()).collect();
        let at = edge.unwrap_or_else(|| spot_in(&full, &lines, measure, (p.x - text.x, p.y - text.y)));
        Some((Spot { block, at }, display_rows(&full, &lines)))
    }
    /// The pointer moved with the button held on the text, to the device point `p` (or it stays there and the moment of the
    /// next step came, `reader_edge`). Above or below the text the reader scrolls by the distance the pointer is out, and the
    /// selection runs to the edge of the text there. While the pointer stays out and the reader did scroll, the drag keeps the
    /// moment of the next step (`EDGE_STEP` on), as GTK's text view scrolls on at every frame; back inside, at the end of the
    /// conversation, or with the button up (the drag goes) there is no moment.
    fn reader_drag(&mut self, p: Point, now: Instant, cx: &mut Cx) {
        let Some(area) = self.laid.get(READER_SCROLL).map(|i| i.rect) else { return };
        let out = if p.y < area.y { p.y - area.y } else if p.y >= area.bottom() { p.y - area.bottom() + 1 } else { 0 };
        let mut scrolled = false;
        if out != 0 && let Some(ready) = self.reader.ready_mut() {
            let (viewport, before) = (ready.viewport, ready.pager.offset());
            ready.pager.scroll_by(i64::from(out), viewport);
            scrolled = ready.pager.offset() != before;
            self.rebuild(cx);
        }
        if let Some(drag) = self.reader.ready_mut().and_then(|r| r.drag.as_mut()) {
            drag.edge = scrolled.then(|| (p, now + EDGE_STEP));
        }
        let inside = Point { x: p.x, y: p.y.clamp(area.y, (area.bottom() - 1).max(area.y)) };
        if let Some((spot, rows)) = self.reader_spot(inside, cx) && self.reader.ready_mut().is_some_and(|r| r.drag_to(spot, &rows)) { self.rebuild(cx); }
        self.request_dues(cx);
    }
    /// The loop's slot came: when the moment of the drag's next step is here, the reader scrolls on to the held pointer
    /// (`reader_drag` at its last point). True when it was the drag's moment.
    pub(super) fn reader_edge(&mut self, now: Instant, cx: &mut Cx) -> bool {
        let Some((p, due)) = self.reader.ready().and_then(|r| r.drag.as_ref()?.edge) else { return false };
        if due > now { return false; }
        self.reader_drag(p, now, cx);
        true
    }
    /// The window lets go every gesture it holds (`Ui::event`: the pointer left the window or the window lost the keyboard, so
    /// the release will not come): the drag on the text ends as its release would, its selection kept and given to the primary
    /// selection, and with the drag goes the moment of its scroll past the edge (`edge_due`); a press held in the search field
    /// ends the same way. True when the view changed.
    pub(super) fn reader_let_go(&mut self, cx: &mut Cx) -> bool {
        // A press held in the composer ends the same way.
        if let Some(text) = self.reader.open.as_mut().and_then(|r| r.compose.release()) { cx.copy(Board::Primary, text); }
        let Some(ready) = self.reader.ready_mut() else { return false };
        let field = if ready.find_pointer.release() { ready.find.selected_text() } else { None };
        let (cleared, text) = ready.release();
        for text in field.into_iter().chain(text) { cx.copy(Board::Primary, text); }
        cleared
    }
    /// The place of the search field's editor under the device point `p` (see `field_pos`).
    fn find_pos_at(&self, p: Point, cx: &Cx) -> Option<Pos> {
        let text = self.laid.get(find_text_key())?.rect;
        Some(field_pos(&self.reader.ready()?.find, (FIND_SIZE, false, None), self.state.scale120, cx, (p.x - text.x, p.y - text.y)))
    }
    /// A press of the left button on the search field at the device point `p` (`at`: logical): its caret goes under the pointer,
    /// or two and three clicks select (`FieldPointer::press`). True when the reader is ready.
    fn reader_find_press(&mut self, p: Point, at: (f64, f64), cx: &Cx) -> bool {
        let (shift, pos) = (self.reader.mods.shift, self.find_pos_at(p, cx).unwrap_or(Pos::START));
        let Some(ready) = self.reader.ready_mut() else { return false };
        ready.find_pointer.press(&mut ready.find, pos, at, cx.now(), shift);
        true
    }
    /// A press of the left button on the composer at the device point `p` (`at`: logical): the field takes the keyboard (its caret
    /// staying where the press puts it) and the caret goes under the pointer, or two and three clicks select
    /// (`Composer::press`). The place is found in the field's text as laid out now (its content box, scrolled). True when a
    /// reader is open.
    fn reader_compose_press(&mut self, p: Point, at: (f64, f64), cx: &Cx) -> bool {
        let (scale, shift, now) = (self.state.scale120, self.reader.mods.shift, cx.now());
        let text = self.laid.get(compose_text_key()).map(|i| i.inner);
        let Some(reader) = self.reader.open.as_mut() else { return false };
        reader.focus = Focus::Compose;
        if let Some(t) = text { reader.compose.press((p.x - t.x, p.y - t.y), t.w, scale, (at, now, shift), |s: &str, st: &TextStyle| cx.measure_text(s, st)); }
        true
    }
    /// The pointer moved with the button held since a press in the composer: the selection runs on to the place under it.
    fn reader_compose_drag(&mut self, p: Point, cx: &Cx) -> bool {
        let scale = self.state.scale120;
        let Some(t) = self.laid.get(compose_text_key()).map(|i| i.inner) else { return false };
        self.reader.open.as_mut().is_some_and(|r| r.compose.drag((p.x - t.x, p.y - t.y), t.w, scale, |s: &str, st: &TextStyle| cx.measure_text(s, st)))
    }
    /// The script's `compose-press DX,DY` (and `compose-move`, `compose-release`): the pointer step at the point DX, DY logical
    /// points from the top left of the composer's text as laid out now.
    pub(super) fn script_compose_pointer(&mut self, step: super::PointerStep, (dx, dy): (f64, f64), cx: &mut Cx) -> (usize, u64) {
        let Some(t) = self.laid.get(compose_text_key()).map(|i| i.inner) else { return (0, 0) };
        let k = f64::from(self.state.scale120.max(1)) / 120.0;
        let (x, y) = (f64::from(t.x) / k + dx, f64::from(t.y) / k + dy);
        let ev = match step {
            super::PointerStep::Move => InputEvent::PointerMove { x, y },
            super::PointerStep::Press | super::PointerStep::Release => InputEvent::PointerButton { x, y, button: 0x110, pressed: step == super::PointerStep::Press },
        };
        crate::app::Content::event(self, ev, cx);
        (0, 0)
    }
    /// The pointer moved with the button held since a press in the search field: the selection runs to the place under it.
    fn reader_find_drag(&mut self, p: Point, cx: &Cx) -> bool {
        let Some(pos) = self.find_pos_at(p, cx) else { return false };
        self.reader.ready_mut().is_some_and(|r| r.find_pointer.drag(&mut r.find, pos))
    }
    /// Ctrl+C in the text: its selection goes to the clipboard. True when the reader is ready (the key is the reader's).
    fn reader_copy(&mut self, cx: &mut Cx) -> bool {
        if self.reader.ready().is_none() { return false; }
        if let Some(text) = self.reader.text_selection() { cx.copy(Board::Clipboard, text); }
        true
    }
    /// The script's `reader-select A B`: words A to B of the shown text are selected (and go to the primary selection).
    pub(super) fn reader_select(&mut self, first: usize, last: usize, cx: &mut Cx) -> bool {
        if !self.reader.ready_mut().is_some_and(|r| r.select_words(first, last)) { return false; }
        if let Some(text) = self.reader.text_selection() { cx.copy(Board::Primary, text); }
        true
    }
    /// Ctrl+A in the text: everything shown is selected and goes to the primary selection (as a selection made by the
    /// pointer does). True when the reader is ready (the key is the reader's).
    fn reader_select_all(&mut self, cx: &mut Cx) -> bool {
        let Some(ready) = self.reader.ready_mut() else { return false };
        if ready.select_all() && let Some(text) = ready.selected_text() { cx.copy(Board::Primary, text); }
        true
    }
    /// Whether the text the reader's menu (`Target::Reader`) was opened on is still shown.
    pub(super) fn reader_menu_holds(&self) -> bool { self.reader.ready().is_some() }
    /// An item of the text's menu: Copy is Ctrl+C, Select All is Ctrl+A.
    pub(super) fn reader_menu_act(&mut self, act: Act, cx: &mut Cx) {
        match act {
            Act::ReaderCopy => { self.reader_copy(cx); }
            Act::ReaderSelectAll if self.reader_select_all(cx) => { self.rebuild(cx); }
            _ => {}
        }
    }
    /// The script's `reader-menu X Y`: the right button at the point (X, Y) of the text (points from its top left corner),
    /// by the pointer's own route.
    pub(super) fn script_reader_menu(&mut self, x: f64, y: f64, cx: &mut Cx) -> (usize, u64) {
        let Some(r) = self.laid.get(READER_SCROLL).map(|i| i.rect) else { return (0, 0) };
        let k = f64::from(self.state.scale120) / 120.0;
        let (x, y) = (f64::from(r.x) / k + x, f64::from(r.y) / k + y);
        use crate::wl::input::InputEvent;
        for ev in [InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x111, pressed: true }, InputEvent::PointerButton { x, y, button: 0x111, pressed: false }] {
            crate::app::Content::event(self, ev, cx);
        }
        (0, 0)
    }
    /// The script's `reader-copy`: Ctrl+C in the text.
    pub(super) fn reader_copy_script(&mut self, cx: &mut Cx) -> bool { self.reader.set_focus(Focus::Text); self.reader_copy(cx) }
    /// Ctrl+Shift+O: the selected text of the composer (trimmed, `@` and quotes taken off) is opened with open-path, with its menu
    /// when `menu` (the old hub's `composer_chord` and `open_path_text`); without a selection in the composer that has the keyboard,
    /// the selection of the conversation. Nothing selected, or only blanks: nothing is started. True when open-path was asked.
    pub(super) fn reader_open_path(&mut self, menu: bool) -> bool {
        // The composer's selection while it has the keyboard and a selection; else the selection of the conversation.
        let own = if self.reader.focus() == Focus::Compose { self.reader.compose_selection() } else { None };
        let Some(selected) = own.or_else(|| self.reader.text_selection()) else { return false };
        let text = selected.trim().trim_start_matches('@').trim_matches('"').trim();
        if text.is_empty() { return false; }
        let mut command = std::process::Command::new(crate::term::OPEN_PATH);
        if menu { command.arg("--menu"); }
        command.arg(text);
        let dir = self.reader.row().and_then(|row| self.model.sessions.iter().find(|s| s.id == row))
            .and_then(|s| self.model.projects.iter().find(|p| p.id == s.project_id)).map(|p| p.dir.clone());
        if let Some(dir) = dir.filter(|d| d.is_dir()) { command.current_dir(dir); }
        if let Err(error) = (self.link.hooks.spawn)(self.handle.as_ref(), command) { eprintln!("rustam: {}: {error}", crate::term::OPEN_PATH); }
        true
    }
    /// A start the window waited for failed: the owner is told; when it carried a reader's message (`reader`, its row),
    /// that field keeps its text and can send again (another reader's field is not touched).
    pub(super) fn reader_start_failed(&mut self, reader: Option<u64>, cx: &mut Cx) {
        if let Some(reader) = reader { self.reader.compose_failed(reader); }
        if let Some(why) = self.state.note.clone() { self.toast_error(why, cx); }
    }
    /// After every layout: the input method stands at the caret of the field that has the keyboard (the composer or the search
    /// field), and is let go when neither has it.
    pub(super) fn reader_ime(&mut self, cx: &mut Cx) {
        let free = self.dialog.is_none() && self.menu.is_none();
        // The caret's place in the field's text as laid out now (`caret::ime_area`): the composer's scrolled with its text.
        let field = match (free, self.reader.open.as_ref()) {
            (true, Some(reader)) if reader.focus == Focus::Compose => Some(compose_text_key()),
            (true, Some(Reader { focus: Focus::Search, body: Body::Ready(_), .. })) => Some(find_text_key()),
            _ => None,
        };
        match field.and_then(|key| super::caret::ime_area(&self.root, &self.laid, key, self.state.scale120, cx)) {
            Some(area) => { cx.ime(Some(area)); self.reader.ime_on.set(true); }
            None => if self.reader.ime_on.replace(false) { cx.ime(None); },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use rustam_tree::{Action, Outcome};
    use crate::app::{Content, Rect, Size};
    use crate::ui::model::{Model, ProjectRow, SessionRow, Status};
    use crate::ui::view::{TERM_VIEW, session_key};
    use crate::ui::{ScriptAction, Ui, UiStats, key_events};
    use crate::wl::input::InputEvent;

    fn has_text(node: &Node, wanted: &str) -> bool {
        matches!(&node.kind, Kind::Leaf(Leaf::Text(spec)) if spec.spans.iter().any(|s| s.text.contains(wanted))) || node.children.iter().any(|c| has_text(c, wanted))
    }
    /// 1000 blocks: every third one is a tool output; "needle" is in blocks 10 and 990.
    fn transcript() -> Transcript {
        let blocks = (0..1000).map(|i| {
            let role = match i % 3 { 0 => Role::User, 1 => Role::Assistant, _ => Role::ToolResult };
            let text = if i == 10 || i == 990 { format!("message {i} with the needle inside") } else { format!("message {i}") };
            Block { role, time: None, text }
        }).collect();
        Transcript { blocks, previous: None, truncated: false, total_lines: 1000 }
    }
    fn row(id: u64, terminal: Option<&str>, path: Option<&str>) -> SessionRow {
        SessionRow { id, project_id: 0, name: format!("s{id}"), subtitle: String::new(), live: terminal.is_some(), status: Status::Idle, time: String::new(), terminal: terminal.map(str::to_string), card: None, own: None, claude: None, transcript: path.map(PathBuf::from), foreign_pid: None }
    }
    fn rig() -> (Ui, Cx) {
        let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/tmp/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
        let model = Model { projects: vec![project], sessions: vec![row(1, None, Some("/nowhere/a.jsonl")), row(2, Some("t2"), None)], ..Model::default() };
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        (ui, cx)
    }
    fn click_row(ui: &mut Ui, cx: &mut Cx, id: u64) { ui.apply(Outcome { actions: vec![Action::Click(session_key(id))], ..Outcome::default() }, cx); }
    fn open(ui: &mut Ui, cx: &mut Cx, t: Transcript) { click_row(ui, cx, 1); assert!(ui.reader.finish(1, Ok(t))); ui.rebuild(cx); }
    fn laid(ui: &Ui, id: u64) -> bool { ui.laid.get(Key::from_text("para").child_number(id)).is_some() }
    fn laid_count(ui: &Ui) -> usize { (0..1000).filter(|&i| laid(ui, i)).count() }
    fn press(ui: &mut Ui, cx: &mut Cx, keysym: u32, shift: bool) {
        let mods = crate::wl::input::Modifiers { shift, ..Default::default() };
        ui.event(InputEvent::Key { raw: 9, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods, pressed: true, repeat: false }, cx);
        ui.event(InputEvent::Key { raw: 9, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods, pressed: false, repeat: false }, cx);
    }

    #[test]
    fn choosing_a_saved_row_shows_the_bar_then_the_paragraphs_and_reads_once() {
        let (mut ui, mut cx) = rig();
        assert!(ui.laid.get(Key::from_text(READER_TOOLS)).is_none());
        click_row(&mut ui, &mut cx, 1);
        assert_eq!(ui.reader.row(), Some(1));
        assert!(ui.laid.get(Key::from_text(READER_TOOLS)).is_some() && ui.laid.get(Key::from_text("reader-message")).is_some(), "the bar and Loading…");
        assert!(ui.laid.get(TERM_VIEW).is_none());
        assert!(ui.reader.finish(1, Ok(transcript())));
        ui.rebuild(&mut cx);
        assert!(ui.laid.get(Key::from_text("reader-message")).is_none() && laid_count(&ui) > 0);
        // The same row again reads nothing and keeps the open reader.
        assert!(!ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl")))));
        assert!(ui.reader.is_ready());
        // A reading of another row is not shown.
        assert!(!ui.reader.finish(7, Ok(transcript())));
    }
    #[test]
    fn a_failed_reading_shows_its_text() {
        let (mut ui, mut cx) = rig();
        click_row(&mut ui, &mut cx, 1);
        assert!(ui.reader.finish(1, Err("no such file".into())));
        ui.rebuild(&mut cx);
        assert!(has_text(&ui.root, "Could not read transcript: no such file"));
    }
    #[test]
    fn the_tree_holds_the_window_of_a_thousand_blocks_at_the_end() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let n = laid_count(&ui);
        assert!((3..=120).contains(&n), "{n} paragraphs in the tree");
        assert!(laid(&ui, 999) || laid(&ui, 998) || laid(&ui, 997), "the end of the conversation");
        assert!(!laid(&ui, 0) && !laid(&ui, 1), "not the beginning");
        let paragraph = ui.laid.get(Key::from_text("para").child_number(*ui.reader.paragraphs().last().unwrap())).unwrap().rect;
        let text = ui.laid.get(Key::from_text("para").child_number(*ui.reader.paragraphs().last().unwrap()).child_text("text")).unwrap().rect;
        assert_eq!(text.w, ui.reader.ready().unwrap().width, "the width the pager measured is the width the text gets");
        assert!(paragraph.w >= text.w);
    }
    #[test]
    fn the_wheel_changes_the_visible_paragraphs() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let before = ui.reader.paragraphs();
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        ui.event(InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: -400.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
        let after = ui.reader.paragraphs();
        assert_ne!(before, after);
        assert!(after.iter().all(|a| !before.contains(a)) || after.first() < before.first(), "{before:?} -> {after:?}");
        ui.run_script(ScriptAction::ReaderScroll(3000), &mut cx);
        assert_ne!(ui.reader.paragraphs(), after);
    }
    #[test]
    fn a_finger_scrolls_the_reader() {
        use crate::wl::input::TouchPhase;
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let before = ui.reader.paragraphs();
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        let (x, y) = (f64::from(scroll.x + 60), f64::from(scroll.y + 200));
        let now = std::time::Instant::now();
        // the finger goes down: the text follows it, so the older paragraphs come into view
        let sample = |phase, y, time_ms| crate::ui::touch::Sample { id: 0, phase, x, y, time_ms };
        ui.finger_event(sample(TouchPhase::Down, y, 0), now, &mut cx);
        for k in 1..=40u32 { ui.finger_event(sample(TouchPhase::Move, y + 20.0 * f64::from(k), 10 * k), now, &mut cx); }
        ui.finger_event(sample(TouchPhase::Up, y + 800.0, 2000), now, &mut cx);
        let after = ui.reader.paragraphs();
        assert_ne!(before, after);
        assert!(after.first() < before.first(), "{before:?} -> {after:?}");
    }
    #[test]
    fn the_tool_output_switch_takes_blocks_out_and_brings_them_back() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let shown = |ui: &Ui| ui.reader.ready().unwrap().pager.len();
        assert_eq!(shown(&ui), 667, "off at the opening: the tool outputs are not paragraphs");
        assert!(ui.reader.paragraphs().iter().all(|id| id % 3 != 2));
        let button = ui.laid.get(Key::from_text(READER_TOOLS)).unwrap().rect;
        let (x, y) = (f64::from(button.x + 10), f64::from(button.y + 10));
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut cx);
        assert_eq!(shown(&ui), 1000);
        assert!(ui.reader.paragraphs().iter().any(|id| id % 3 == 2), "tool outputs are in the tree");
        ui.run_script(ScriptAction::ReaderTools, &mut cx);
        assert_eq!(shown(&ui), 667);
        assert!(ui.reader.paragraphs().iter().all(|id| id % 3 != 2));
    }
    #[test]
    fn search_counts_marks_the_hit_and_next_scrolls_to_one_off_screen() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        ui.run_script(ScriptAction::ReaderSearch("NEEDLE".into()), &mut cx);
        assert!(matches!(ui.reader.counter().as_deref(), Some("1 of 2" | "2 of 2")), "the counter in English: {:?}", ui.reader.counter());
        let first = ui.reader.current_block().unwrap();
        assert!(first == 10 || first == 990);
        assert!(laid(&ui, first), "the current hit is in the tree");
        let marks = (0..4).filter(|i| ui.laid.get(Key::from_text("para").child_number(first).child_text("mark").child_number(*i)).is_some()).count();
        assert_eq!(marks, 1, "one box under the text of the hit");
        ui.run_script(ScriptAction::ReaderStep(1), &mut cx);
        let second = ui.reader.current_block().unwrap();
        assert_ne!(first, second);
        assert!(laid(&ui, second) && !laid(&ui, first), "next scrolled to the hit that was off screen");
        ui.run_script(ScriptAction::ReaderStep(-1), &mut cx);
        assert_eq!(ui.reader.current_block(), Some(first));
    }
    #[test]
    fn typed_keys_make_the_query_and_escape_clears_it_without_quitting() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        for ev in "needle".chars().flat_map(key_events) { ui.event(ev, &mut cx); }
        assert_eq!(ui.reader.query(), Some("needle"));
        assert!(ui.reader.counter().unwrap().ends_with("of 2"));
        assert!(ui.laid.get(Key::from_text("reader-count")).is_some());
        press(&mut ui, &mut cx, 0xff0d, false);
        press(&mut ui, &mut cx, 0xff0d, true);
        press(&mut ui, &mut cx, 0xff08, false);
        assert_eq!(ui.reader.query(), Some("needl"));
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!(ui.reader.query(), Some(""));
        assert!(ui.laid.get(Key::from_text("reader-count")).is_none());
        assert!(!cx.take_quit(), "Esc cleared the search and did not quit the window");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert!(!cx.take_quit(), "Esc with an empty search does nothing: the hub closes by Ctrl+Q");
    }
    #[test]
    fn a_cut_conversation_says_so() {
        let (mut ui, mut cx) = rig();
        let mut t = transcript();
        t.truncated = true; t.total_lines = 25_000;
        open(&mut ui, &mut cx, t);
        assert!(ui.laid.get(Key::from_text("reader-note")).is_some());
        assert!(has_text(&ui.root, "Showing the first 20 000 blocks of 25000 lines"));
        assert_eq!(spaced(20_000), "20 000");
    }
    #[test]
    fn choosing_a_rustam_session_after_the_reader_brings_the_terminal_back() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        click_row(&mut ui, &mut cx, 2);
        assert_eq!(ui.reader.row(), None);
        assert!(ui.laid.get(READER_SCROLL).is_none() && ui.laid.get(TERM_VIEW).is_some());
        click_row(&mut ui, &mut cx, 1);
        assert_eq!(ui.reader.row(), Some(1));
        assert!(matches!(ui.reader.open.as_ref().map(|r| &r.body), Some(Body::Loading)), "opening again reads again");
    }
    #[test]
    fn the_script_names_the_reader_actions_and_the_sample_has_a_conversation() {
        let list = crate::ui::parse_script("reader-search two words;reader-next;reader-prev;reader-tools;reader-scroll -40").unwrap();
        assert!(matches!(&list[0], ScriptAction::ReaderSearch(t) if t == "two words"));
        assert!(matches!(list[1], ScriptAction::ReaderStep(1)) && matches!(list[2], ScriptAction::ReaderStep(-1)) && matches!(list[3], ScriptAction::ReaderTools) && matches!(list[4], ScriptAction::ReaderScroll(-40)));
        assert!(crate::ui::parse_script("reader-scroll x").is_err());
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.run_script(ScriptAction::SelectSession(12), &mut cx);
        assert!(ui.reader.is_ready(), "the sample conversation is made in memory");
        assert_eq!(ui.reader.ready().unwrap().blocks.len(), 300);
    }

    // ---- the composer ----
    use rustam_client::launch::{PendingSession, SessionRequest, StartError};
    use rustam_client::sessions::SessionEvent;
    use rustam_proto::{Agents, Welcome};
    use crate::app::Pasted;

    type Started = Rc<RefCell<Vec<SessionRequest>>>;
    /// A window with a saved conversation (row 1, Claude Code's id "conv-1") whose reader is open and read; starting a session
    /// is replaced by a log, and the state file lives in the temp folder.
    fn compose_rig(name: &str) -> (Ui, Cx, Started) {
        let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/tmp/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
        let mut saved = row(1, None, Some("/nowhere/a.jsonl"));
        saved.claude = Some("conv-1".into());
        let model = Model { projects: vec![project], sessions: vec![saved], ..Model::default() };
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let dir = std::env::temp_dir().join(format!("rustam-t40-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("window.json");
        let _ = std::fs::remove_file(&file);
        ui.open_state(file);
        let started: Started = Rc::default();
        let log = started.clone();
        ui.link.hooks.start = Box::new(move |request| { log.borrow_mut().push(request); Ok(PendingSession { id: "n1".into(), job: 7 }) });
        ui.link.trusts.work = std::sync::Arc::new(|_| Ok(true));
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        open(&mut ui, &mut cx, transcript());
        (ui, cx, started)
    }
    fn centre(ui: &Ui, key: Key) -> (f64, f64) { let b = ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect; (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2)) }
    fn click(ui: &mut Ui, cx: &mut Cx, (x, y): (f64, f64)) {
        ui.event(InputEvent::PointerMove { x, y }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, cx);
    }
    fn into_composer(ui: &mut Ui, cx: &mut Cx) { let at = centre(ui, compose_field_key()); click(ui, cx, at); assert_eq!(ui.reader.focus(), Focus::Compose); }
    fn type_in(ui: &mut Ui, cx: &mut Cx, text: &str) { for ev in text.chars().flat_map(key_events) { ui.event(ev, cx); } }
    fn chord(ui: &mut Ui, cx: &mut Cx, ch: char, shift: bool) {
        let mods = crate::wl::input::Modifiers { ctrl: true, shift, ..Default::default() };
        ui.event(InputEvent::Key { raw: 9, keysym: ch as u32, unshifted: ch as u32, base: ch as u32, keypad: false, text: None, mods, pressed: true, repeat: false }, cx);
    }
    fn shift_enter(ui: &mut Ui, cx: &mut Cx) {
        let mods = crate::wl::input::Modifiers { shift: true, ..Default::default() };
        ui.event(InputEvent::Key { raw: 9, keysym: 0xff0d, unshifted: 0xff0d, base: 0xff0d, keypad: false, text: None, mods, pressed: true, repeat: false }, cx);
    }
    fn value(ui: &Ui) -> String { ui.reader.compose_value().unwrap() }
    fn welcome() -> Welcome {
        Welcome { proto: 1, id: None, program_pid: Some(7), program_name: Some("claude".into()), cwd: Some("/tmp/p".into()), title: None, state: None, claude_session_id: Some("conv-1".into()), agents: Agents::default(), stream_status: None, cols: None, rows: None }
    }
    fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }

    #[test]
    fn the_composer_shows_its_hint_and_a_click_gives_it_the_keyboard() {
        let (mut ui, mut cx, _) = compose_rig("hint");
        assert!(has_text(&ui.root, "Message — sending resumes this session") && has_text(&ui.root, "Send"));
        assert_eq!(ui.reader.focus(), Focus::Text);
        into_composer(&mut ui, &mut cx);
        assert!(matches!(cx.take_ime(), Some(Some(_))), "the input method stands at the caret");
        type_in(&mut ui, &mut cx, "x");
        assert!(!has_text(&ui.root, "Message — sending resumes this session"), "the hint is gone with the text");
    }
    #[test]
    fn typing_and_shift_enter_make_two_lines_and_nothing_is_sent() {
        let (mut ui, mut cx, started) = compose_rig("lines");
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "one");
        shift_enter(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "two");
        assert_eq!(value(&ui), "one\ntwo");
        assert_eq!(ui.reader.open.as_ref().unwrap().compose.editor.lines().len(), 2);
        assert!(started.borrow().is_empty());
    }
    #[test]
    fn enter_sends_a_resume_with_the_text_as_the_first_message() {
        let (mut ui, mut cx, started) = compose_rig("send");
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "hello\n");
        let sent = started.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].resume.as_deref(), sent[0].prompt.as_deref(), sent[0].fork), (Some("conv-1"), Some("hello"), false));
        assert_eq!((sent[0].program.clone(), sent[0].project_dir.clone()), (vec!["claude".to_string()], PathBuf::from("/tmp/p")));
        drop(sent);
        assert_eq!(value(&ui), "hello", "the text stays until the session is up");
        assert!(ui.link.is_waiting());
    }
    #[test]
    fn the_send_button_sends_too_and_blank_text_is_not_sent() {
        let (mut ui, mut cx, started) = compose_rig("button");
        into_composer(&mut ui, &mut cx);
        let at = centre(&ui, compose_send_key());
        click(&mut ui, &mut cx, at);
        type_in(&mut ui, &mut cx, "  \n");
        shift_enter(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "\n");
        assert!(started.borrow().is_empty(), "empty and blank text asks for nothing");
        type_in(&mut ui, &mut cx, "ok");
        let at = centre(&ui, compose_send_key());
        click(&mut ui, &mut cx, at);
        assert_eq!(started.borrow().len(), 1);
        assert_eq!(started.borrow()[0].prompt.as_deref(), Some("ok"));
    }
    #[test]
    fn while_a_session_of_ours_is_awaited_the_button_is_dimmed_and_enter_sends_nothing() {
        let (mut ui, mut cx, started) = compose_rig("waiting");
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "a\n");
        assert!(find(&ui.root, compose_send_key()).is_some_and(|b| b.behave.disabled && !b.behave.click), "dimmed");
        type_in(&mut ui, &mut cx, "\n");
        assert_eq!(started.borrow().len(), 1, "the second Enter sent nothing");
        assert_eq!(value(&ui), "a");
    }
    #[test]
    fn the_field_is_empty_after_added_and_keeps_its_text_after_a_failed_start() {
        let (mut ui, mut cx, started) = compose_rig("outcome");
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "first\n");
        ui.session_event(SessionEvent::StartFailed(7), &mut cx);
        assert_eq!(value(&ui), "first", "a failed start leaves the text");
        assert!(!ui.link.is_waiting() && ui.toasts.current().is_some_and(|(_, error)| error), "and says so");
        type_in(&mut ui, &mut cx, "\n");
        assert_eq!(started.borrow().len(), 2, "it can be sent again");
        ui.session_event(SessionEvent::Added("n1".into(), welcome()), &mut cx);
        assert_eq!(value(&ui), "", "the session is up: the field is empty");
        assert!(!ui.reader.open.as_ref().unwrap().compose.sending);
    }
    #[test]
    fn a_start_that_cannot_be_made_keeps_the_text_and_tells() {
        let (mut ui, mut cx, _) = compose_rig("error");
        ui.link.hooks.start = Box::new(|_| Err(StartError::from("no bus")));
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "text\n");
        assert_eq!(value(&ui), "text");
        assert!(!ui.link.is_waiting());
        assert!(ui.toasts.current().is_some_and(|(text, error)| error && text.contains("no bus")), "{:?}", ui.toasts.current());
    }
    #[test]
    fn ctrl_f_escape_and_a_click_move_the_one_focus_and_the_fields_do_not_share_keys() {
        let (mut ui, mut cx, _) = compose_rig("focus");
        chord(&mut ui, &mut cx, 'f', false);
        assert_eq!(ui.reader.focus(), Focus::Search);
        type_in(&mut ui, &mut cx, "needle");
        assert_eq!((ui.reader.query(), value(&ui).as_str()), (Some("needle"), ""), "the keys went to the search");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!(ui.reader.focus(), Focus::Text);
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "abc");
        assert_eq!((ui.reader.query(), value(&ui).as_str()), (Some(""), "abc"), "the keys went to the composer, none to the search");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!((ui.reader.focus(), value(&ui).as_str()), (Focus::Text, "abc"), "Esc in the composer leaves the text in it");
        assert!(!cx.take_quit(), "and does not quit");
        assert_eq!(cx.take_ime(), Some(None), "the input method is let go");
        into_composer(&mut ui, &mut cx);
        chord(&mut ui, &mut cx, 'f', false);
        assert_eq!(ui.reader.focus(), Focus::Search, "Ctrl+F from the composer");
        into_composer(&mut ui, &mut cx);
        let at = centre(&ui, find_key());
        click(&mut ui, &mut cx, at);
        assert_eq!(ui.reader.focus(), Focus::Search, "a click on the search field");
        into_composer(&mut ui, &mut cx);
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        click(&mut ui, &mut cx, (f64::from(scroll.x + 40), f64::from(scroll.y + 40)));
        assert_eq!(ui.reader.focus(), Focus::Text, "a click on the text");
        assert_eq!(value(&ui), "abc");
    }
    /// A measurer that counts: 16 points a line, a line for every newline, nothing wraps (the test window has no fonts).
    struct Lines;
    impl Measure for Lines {
        fn text(&self, spec: &TextSpec, _: Option<i32>, scale120: u32) -> rustam_tree::SizePx {
            let lines = spec.spans.iter().map(|s| s.text.matches('\n').count()).sum::<usize>() as i32 + 1;
            rustam_tree::SizePx { w: 0, h: lines * px(16.0, scale120) }
        }
        fn image(&self, _: &rustam_tree::ImageSpec, _: u32) -> rustam_tree::SizePx { rustam_tree::SizePx { w: 0, h: 0 } }
    }
    #[test]
    fn the_box_grows_with_the_text_to_its_limit_and_then_follows_the_caret() {
        let mut state = ViewState::default();
        let mut c = Composer::new();
        assert_eq!(c.fit(&mut state, &Lines), px(FIELD_MIN + 2.0 * COMPOSE_PAD, 120));
        c.editor.insert("a\nb\nc");
        c.fit(&mut state, &Lines);
        assert_eq!(c.box_h, 3.0 * 16.0 + 2.0 * FIELD_PAD_Y, "three lines and the margins");
        c.editor.insert("\nd\ne\nf\ng\nh\ni\nj\nk");
        assert_eq!(c.fit(&mut state, &Lines), px(FIELD_MAX + 2.0 * COMPOSE_PAD, 120), "the whole composer is as high as the limit allows");
        assert_eq!(c.box_h, FIELD_MAX);
        let visible = px(FIELD_MAX - 2.0 * FIELD_PAD_Y, 120);
        assert_eq!(c.top, 11 * px(16.0, 120) - visible, "eleven lines, the caret on the last: the end of the text is in view");
        assert_eq!(state.tree.scroll.get(&compose_scroll_key()).map(|o| o.y), Some(c.top), "and the tree is told");
        assert_eq!(c.caret_y + c.line_h, visible);
        c.editor.move_caret(Move::TextStart, false);
        c.fit(&mut state, &Lines);
        assert_eq!((c.top, c.caret_y), (0, 0), "the caret went to the start: the text follows");
    }
    #[test]
    fn the_composer_is_a_row_under_the_text_of_the_conversation() {
        let (mut ui, mut cx, _) = compose_rig("height");
        into_composer(&mut ui, &mut cx);
        let outer = ui.laid.get(Key::from_text("reader-composer")).unwrap().rect;
        let h = ui.reader.compose_height().unwrap();
        assert_eq!(outer.h, px(h + 2.0 * COMPOSE_PAD, 120));
        let list = ui.laid.get(READER_SCROLL).unwrap().rect;
        assert!(list.bottom() <= outer.y, "the text of the conversation ends where the composer begins");
        assert_eq!(outer.bottom(), ui.laid.get(Key::from_text("reader")).unwrap().rect.bottom(), "and the composer is at the bottom");
        let send = ui.laid.get(compose_send_key()).unwrap().rect;
        assert!(send.x > ui.laid.get(compose_field_key()).unwrap().rect.right() - 1 && send.right() <= outer.right(), "Send is on the right");
    }
    #[test]
    fn a_paste_of_files_gives_mentions_and_quoted_paths_an_image_asks_for_the_picture_and_the_editing_keys_work() {
        let (mut ui, mut cx, _) = compose_rig("paste");
        into_composer(&mut ui, &mut cx);
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Files(vec!["/nowhere/a b.png".into(), "/tmp/c.txt".into()]) }, &mut cx);
        assert_eq!(value(&ui), "@\"/nowhere/a b.png\" /tmp/c.txt ", "a picture file is attached, another file is a quoted path");
        ui.reader_wake(&mut cx);
        assert!(ui.reader.open.as_ref().unwrap().compose.thumbs.is_empty(), "a file that cannot be read gets no thumbnail");
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Image }, &mut cx);
        assert_eq!(cx.take_picture_pastes(), vec![Board::Clipboard], "a bare picture: the composer asks for the picture itself");
        assert!(ui.toasts.current().is_none());
        assert_eq!(value(&ui), "@\"/nowhere/a b.png\" /tmp/c.txt ");
        chord(&mut ui, &mut cx, 'a', true);
        type_in(&mut ui, &mut cx, "q");
        assert_eq!(value(&ui), "q", "Ctrl+Shift+A selected all");
        chord(&mut ui, &mut cx, 'z', false);
        assert_ne!(value(&ui), "q");
        chord(&mut ui, &mut cx, 'z', true);
        assert_eq!(value(&ui), "q");
        chord(&mut ui, &mut cx, 'a', true);
        chord(&mut ui, &mut cx, 'c', false);
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "q".to_string())]);
        chord(&mut ui, &mut cx, 'x', false);
        assert_eq!((value(&ui).as_str(), cx.take_copies().len()), ("", 1));
        chord(&mut ui, &mut cx, 'v', false);
        assert_eq!((cx.take_picture_pastes(), cx.take_pastes()), (vec![Board::Clipboard], vec![]), "Ctrl+V reads a bare picture too");
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("l1\r\nl2".into()) }, &mut cx);
        assert_eq!(value(&ui), "l1\nl2");
        ui.event(InputEvent::Preedit { text: "ね".into(), cursor: Some((3, 3)) }, &mut cx);
        ui.event(InputEvent::Commit("ね".into()), &mut cx);
        assert_eq!(value(&ui), "l1\nl2ね");
    }
    #[test]
    fn the_script_composes_and_sends() {
        let list = crate::ui::parse_script("compose two words\\nnext;compose-send").unwrap();
        assert!(matches!(&list[0], ScriptAction::Compose(t) if t == "two words\nnext") && matches!(list[1], ScriptAction::ComposeSend));
        let (mut ui, mut cx, started) = compose_rig("script");
        ui.run_script(ScriptAction::Compose("hi".into()), &mut cx);
        assert_eq!((ui.reader.focus(), value(&ui).as_str()), (Focus::Compose, "hi"));
        ui.run_script(ScriptAction::ComposeSend, &mut cx);
        assert_eq!(started.borrow().len(), 1);
    }

    // ---- the previous transcript, reading again, the actions menu, the zoom ----
    use crate::ui::menu::{self, Rights};

    type Spawned = Rc<RefCell<Vec<(String, Vec<String>)>>>;
    /// A window with a saved conversation (row 1, file "/nowhere/a.jsonl") whose reader is open and read. No file is looked at or read:
    /// the readings asked for are in `ui.reader.asked`, every file has the size in `len` and "/nowhere/gone.jsonl" does not exist.
    fn file_rig(len: &Rc<Cell<u64>>, previous: Option<&str>) -> (Ui, Cx, Spawned) {
        let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/tmp/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
        let mut saved = row(1, None, Some("/nowhere/a.jsonl"));
        saved.claude = Some("conv-1".into());
        let model = Model { projects: vec![project], sessions: vec![saved], ..Model::default() };
        let mut ui = Ui::new(model, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let size = len.clone();
        ui.reader.fake_stat = Some(Box::new(move |p| (p != Path::new("/nowhere/gone.jsonl")).then(|| Stamp { modified: None, len: size.get() })));
        let spawned: Spawned = Rc::default();
        let log = spawned.clone();
        ui.link.hooks.spawn = Box::new(move |_, command| {
            log.borrow_mut().push((command.get_program().to_string_lossy().into_owned(), command.get_args().map(|a| a.to_string_lossy().into_owned()).collect()));
            Ok(1)
        });
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        let mut t = transcript();
        t.previous = previous.map(PathBuf::from);
        open(&mut ui, &mut cx, t);
        (ui, cx, spawned)
    }
    fn asked(ui: &Ui) -> Vec<String> { ui.reader.asked.iter().map(|(_, p)| p.display().to_string()).collect() }
    fn shown_file(ui: &Ui) -> String { ui.reader.open.as_ref().unwrap().shown.display().to_string() }
    fn more_blocks(t: &mut Transcript, to: u64) {
        t.blocks.extend((1000..to).map(|i| Block { role: match i % 3 { 0 => Role::User, 1 => Role::Assistant, _ => Role::ToolResult }, time: None, text: format!("message {i}") }));
    }

    #[test]
    fn the_previous_transcript_shows_only_for_an_existing_other_file_and_asks_to_read_it() {
        for (previous, visible) in [(None, false), (Some("/nowhere/a.jsonl"), false), (Some("/nowhere/gone.jsonl"), false), (Some("/nowhere/old.jsonl"), true)] {
            let (ui, _, _) = file_rig(&Rc::default(), previous);
            assert_eq!(ui.laid.get(previous_key()).is_some(), visible, "{previous:?}");
        }
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), Some("/nowhere/old.jsonl"));
        assert_eq!(asked(&ui), ["/nowhere/a.jsonl"]);
        let at = centre(&ui, previous_key());
        click(&mut ui, &mut cx, at);
        assert_eq!(asked(&ui), ["/nowhere/a.jsonl", "/nowhere/old.jsonl"]);
        assert_eq!(shown_file(&ui), "/nowhere/a.jsonl", "the body stays until the reading comes");
        ui.run_script(ScriptAction::ReaderPrevious, &mut cx);
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        assert_eq!(asked(&ui).len(), 2, "one reading at a time");
        let mut older = transcript();
        older.previous = Some("/nowhere/older.jsonl".into());
        assert!(ui.reader.finish(1, Ok(older)));
        ui.rebuild(&mut cx);
        assert_eq!(shown_file(&ui), "/nowhere/old.jsonl");
        assert_eq!(ui.reader.row(), Some(1), "the same row stays chosen");
        assert!(ui.laid.get(previous_key()).is_some(), "from the previous one the way goes on to its own previous");
        ui.run_script(ScriptAction::ReaderPrevious, &mut cx);
        assert_eq!(asked(&ui).last().map(String::as_str), Some("/nowhere/older.jsonl"));
        assert!(ui.reader.finish(1, Ok(transcript())));
        assert_eq!(shown_file(&ui), "/nowhere/older.jsonl");
        // Back: the row chosen again reads its own file.
        click_row(&mut ui, &mut cx, 1);
        assert_eq!(asked(&ui).last().map(String::as_str), Some("/nowhere/a.jsonl"));
        assert!(ui.reader.finish(1, Ok(transcript())));
        assert_eq!(shown_file(&ui), "/nowhere/a.jsonl");
    }
    #[test]
    fn refresh_reads_again_only_a_changed_file_and_stays_at_the_end() {
        let len = Rc::new(Cell::new(5));
        let (mut ui, mut cx, _) = file_rig(&len, None);
        assert_eq!(ui.reader.paragraphs().last(), Some(&999));
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        assert_eq!(asked(&ui).len(), 1, "the file is as it was: not read again");
        assert_eq!(ui.toasts.current(), Some(("Nothing new in this conversation", false)));
        ui.toasts.dismiss(std::time::Instant::now());
        click_row(&mut ui, &mut cx, 1);
        assert_eq!(asked(&ui).len(), 1, "the row chosen again is the same");
        assert_eq!(ui.toasts.current(), Some(("Nothing new in this conversation", false)));
        len.set(6);
        let at = centre(&ui, refresh_key());
        click(&mut ui, &mut cx, at);
        assert_eq!(asked(&ui).len(), 2, "the file changed: read again");
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        assert_eq!(asked(&ui).len(), 2, "one reading at a time");
        let mut more = transcript();
        more_blocks(&mut more, 1010);
        assert!(ui.reader.finish(1, Ok(more)));
        ui.rebuild(&mut cx);
        assert_eq!(ui.reader.ready().unwrap().blocks.len(), 1010);
        assert_eq!(ui.reader.paragraphs().last(), Some(&1009), "the reader was at the end and is still");
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        assert_eq!(asked(&ui).len(), 2, "after the reading the file is as it was");
        // Not at the end: the paragraph at the top of the screen stays where it is.
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        ui.event(InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: -400.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
        let top = *ui.reader.paragraphs().iter().find(|id| ui.laid.get(Key::from_text("para").child_number(**id)).is_some_and(|i| i.rect.bottom() > scroll.y)).unwrap();
        let y = ui.laid.get(Key::from_text("para").child_number(top)).unwrap().rect.y;
        len.set(7);
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        let mut again = transcript();
        more_blocks(&mut again, 1020);
        assert!(ui.reader.finish(1, Ok(again)));
        ui.rebuild(&mut cx);
        assert_eq!(ui.laid.get(Key::from_text("para").child_number(top)).map(|i| i.rect.y), Some(y), "the place of the reader is kept");
    }
    #[test]
    fn the_actions_menu_has_the_six_items_of_the_rows_menu_and_show_location_is_the_same_act() {
        let (mut ui, mut cx, spawned) = file_rig(&Rc::default(), None);
        let at = centre(&ui, actions_key());
        click(&mut ui, &mut cx, at);
        let open = ui.menu.clone().expect("the menu is open");
        assert!(open.actions && matches!(open.target, menu::Target::Session(1)));
        let labels: Vec<_> = open.items.iter().map(|i| i.label).collect();
        assert_eq!(labels, ["Fork", "Copy reference", "Send reference to current session", "Continue in new session…", "Rename…", "Show location"]);
        assert_eq!((0..16).filter(|k| ui.laid.get(menu::item_key(*k)).is_some()).count(), 6);
        let row_menu = menu::items_of(&ui.model, menu::Target::Session(1), Rights { write: false, delete: false }).unwrap();
        for item in &open.items { assert_eq!(row_menu.iter().find(|r| r.label == item.label), Some(item), "{}", item.label); }
        assert_eq!(open.items[5].act, Some(menu::Act::ShowLocation));
        ui.run_script(ScriptAction::MenuItem(5), &mut cx);
        assert_eq!(*spawned.borrow(), vec![("xdg-open".to_string(), vec!["/nowhere".to_string()])], "the act of the row menu's item");
        assert!(ui.menu.is_none());
        // The dimming rules are the row menu's: a row without a conversation id cannot be forked.
        ui.model.sessions[0].claude = None;
        let items = menu::actions_of(&ui.model, 1, Rights { write: false, delete: false }).unwrap();
        assert!(items[0].act.is_none() && items[1].act.is_none() && items[4].act.is_some() && items[5].act.is_some());
        ui.run_script(ScriptAction::ReaderActions, &mut cx);
        assert!(ui.menu.as_ref().is_some_and(|m| m.items[0].act.is_none()), "the open menu follows the model");
    }
    #[test]
    fn the_header_the_resume_button_and_the_beginning_button() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), None);
        assert!(has_text(&ui.root, "s1") && has_text(&ui.root, "/tmp/p · 667 messages"), "the title and the line under it");
        assert!(ui.laid.get(resume_key()).is_some_and(|b| !b.behave.disabled), "a row with a conversation id can be resumed");
        ui.model.sessions[0].claude = None;
        ui.rebuild(&mut cx);
        assert!(ui.laid.get(resume_key()).is_some_and(|b| b.behave.disabled), "and one without cannot");
        assert_ne!(ui.reader.paragraphs().first(), Some(&0));
        let at = centre(&ui, top_key());
        click(&mut ui, &mut cx, at);
        assert_eq!(ui.reader.paragraphs().first(), Some(&0), "scrolled to the beginning");
    }
    #[test]
    fn the_zoom_steps_between_half_and_four_resets_and_measures_the_paragraphs_again() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), None);
        let zoom = |ui: &Ui| ui.reader.zoom.0;
        let measured = |ui: &Ui| ui.reader.ready().unwrap().measured;
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        let visible = |ui: &Ui, last: bool| {
            let mut ids = ui.reader.paragraphs().into_iter().filter(|id| ui.laid.get(Key::from_text("para").child_number(*id)).is_some_and(|i| i.rect.bottom() > scroll.y && i.rect.y < scroll.bottom()));
            if last { ids.last() } else { ids.next() }.unwrap()
        };
        let on_screen = |ui: &Ui, id: u64| ui.laid.get(Key::from_text("para").child_number(id)).is_some_and(|i| i.rect.bottom() > scroll.y && i.rect.y < scroll.bottom());
        assert_eq!(zoom(&ui), 1.0);
        // At the end: the paragraph at the bottom stays on the screen.
        let (before, last) = (measured(&ui), visible(&ui, true));
        chord(&mut ui, &mut cx, '=', true);
        assert!((zoom(&ui) - 1.2).abs() < 1e-6);
        assert!(measured(&ui) >= before + 3, "the paragraphs of the screen were measured again: {before} -> {}", measured(&ui));
        assert!(on_screen(&ui, last));
        assert_eq!(ui.reader.open.as_ref().unwrap().compose.zoom, zoom(&ui), "the composer has the same zoom");
        let settled = measured(&ui);
        ui.rebuild(&mut cx);
        assert_eq!(measured(&ui), settled, "nothing is measured again while the zoom stays");
        // In the middle: the paragraph at the top of the screen stays on the screen.
        ui.event(InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: -400.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
        let (before, first) = (measured(&ui), visible(&ui, false));
        chord(&mut ui, &mut cx, '+', true);
        assert!((zoom(&ui) - 1.44).abs() < 1e-5);
        assert!(measured(&ui) > before && on_screen(&ui, first));
        // Out, the limits, reset.
        chord(&mut ui, &mut cx, '-', true);
        chord(&mut ui, &mut cx, '_', true);
        assert!((zoom(&ui) - 1.0).abs() < 1e-5);
        for _ in 0..12 { ui.run_script(ScriptAction::ReaderZoom(1), &mut cx); }
        assert_eq!(zoom(&ui), 4.0);
        assert!(!ui.reader.zoom(1), "four is the most");
        for _ in 0..30 { ui.run_script(ScriptAction::ReaderZoom(-1), &mut cx); }
        assert_eq!(zoom(&ui), 0.5);
        assert!(!ui.reader.zoom(-1), "half is the least");
        chord(&mut ui, &mut cx, '\u{ff08}', true);
        assert_eq!(zoom(&ui), 1.0);
        assert!(!ui.reader.zoom(0), "already 1.0");
        // The keys are the reader's in the composer too: Ctrl+Shift+Backspace does not delete a word there.
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "ab cd");
        chord(&mut ui, &mut cx, '=', true);
        assert!((zoom(&ui) - 1.2).abs() < 1e-6 && ui.reader.open.as_ref().unwrap().compose.zoom == zoom(&ui));
        chord(&mut ui, &mut cx, '\u{ff08}', true);
        assert_eq!((zoom(&ui), value(&ui).as_str()), (1.0, "ab cd"));
        // The zoom belongs to the window: the next reader has it.
        ui.run_script(ScriptAction::ReaderZoom(1), &mut cx);
        ui.reader.sync(None);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        assert!(ui.reader.finish(1, Ok(transcript())));
        assert_eq!(ui.reader.ready().unwrap().zoom, 1.2);
    }
    #[test]
    fn the_script_names_the_new_reader_actions() {
        let list = crate::ui::parse_script("reader-previous;reader-refresh;reader-actions;reader-zoom in;reader-zoom out;reader-zoom reset").unwrap();
        assert!(matches!(list.as_slice(), [ScriptAction::ReaderPrevious, ScriptAction::ReaderRefresh, ScriptAction::ReaderActions, ScriptAction::ReaderZoom(1), ScriptAction::ReaderZoom(-1), ScriptAction::ReaderZoom(0)]));
        assert!(crate::ui::parse_script("reader-zoom big").is_err());
    }

    // ---- pasted pictures, attached picture files, thumbnails, the paste folder, Ctrl+Shift+O ----
    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut p = Pixmap::new(w, h).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(200, 30, 30, 255));
        p.encode_png().unwrap()
    }
    /// A folder of the test's own, emptied.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustam-u-r1-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for entry in std::fs::read_dir(&dir).unwrap().flatten() { let _ = std::fs::remove_file(entry.path()); }
        dir
    }
    fn files_in(dir: &Path) -> Vec<PathBuf> { let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect(); v.sort(); v }
    fn tidy(dir: &Path) { for f in files_in(dir) { let _ = std::fs::remove_file(f); } let _ = std::fs::remove_dir(dir); }
    fn composer_spans(ui: &Ui) -> Vec<Span> {
        match &find(&ui.root, Key::from_text("reader-compose-text")).expect("the composer's text").kind { Kind::Leaf(Leaf::Text(spec)) => spec.spans.clone(), _ => panic!("the composer's text is a text") }
    }
    fn thumbs_of(ui: &Ui) -> &[Thumb] { &ui.reader.open.as_ref().unwrap().compose.thumbs }

    #[test]
    fn a_picture_on_the_board_is_saved_in_the_paste_folder_and_attached_with_its_thumbnail() {
        let (mut ui, mut cx, started) = compose_rig("picture");
        let dir = folder("picture");
        ui.reader.paste_dir = Some(dir.clone());
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "see");
        chord(&mut ui, &mut cx, 'v', false);
        assert_eq!(cx.take_picture_pastes(), vec![Board::Clipboard]);
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Picture { mime: "image/png".into(), bytes: png(80, 40) } }, &mut cx);
        ui.reader_wake(&mut cx);
        let files = files_in(&dir);
        assert_eq!(files.len(), 1);
        let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.len() == 23 && name.ends_with(".png") && name.chars().filter(char::is_ascii_digit).count() == 17 && &name[8..9] == "-" && &name[15..16] == "-", "{name}");
        assert!(std::fs::read(&files[0]).unwrap().starts_with(&PNG_MAGIC));
        let mention = format!("@{}", files[0].display());
        assert_eq!(value(&ui), format!("see {mention} "), "a blank before the path after a non-blank, one after it");
        let t = &thumbs_of(&ui)[0];
        assert_eq!((thumbs_of(&ui).len(), t.size), (1, Some((72, 36))));
        assert_eq!(ui.reader.open.as_ref().unwrap().compose.editor.text().find(t.anchor), Some(4), "its anchor stands in front of its path");
        let id = t.id;
        assert!(ui.reader.thumbs().is_some_and(|t| t.get(&id).is_some_and(|p| (p.width(), p.height()) == (144, 72))), "the painter has its pixels");
        let spans = composer_spans(&ui);
        let at = spans.iter().position(|s| s.image.is_some()).expect("the thumbnail is a piece of the text");
        assert_eq!(spans[at].image.as_ref().map(|i| (&i.source, i.width, i.height)), Some((&ImageSource::Raster(id), 72.0, 36.0)));
        assert!(spans[at].text.is_empty() && spans[at + 1].text.starts_with('@'), "it stands in front of its path");
        let text: String = spans.iter().map(|s| s.text.as_str()).collect::<String>();
        assert_eq!(text, value(&ui), "the thumbnail adds nothing to the text");
        assert_eq!(ui.reader.compose_text(), Some(format!("see {mention}")));
        type_in(&mut ui, &mut cx, "\n");
        assert_eq!(started.borrow()[0].prompt, Some(format!("see {mention}")), "the message sent is the text with the path");
        tidy(&dir);
    }
    #[test]
    fn editing_the_path_hides_its_thumbnail_and_the_text_carries_it() {
        let mut c = composer_with_thumb();
        let anchor = c.thumbs[0].anchor;
        assert_eq!(c.editor.text(), format!("ab {anchor}@/x/p.png "));
        assert_eq!(c.text(), "ab @/x/p.png ", "the anchor is not the owner's text");
        assert_eq!(c.shown(), [anchor]);
        c.editor.move_caret(Move::TextStart, false);
        c.editor.insert("zz");
        assert_eq!((c.shown().len(), c.editor.text().find(anchor)), (1, Some(5)), "typed in front of it: it moves with its path");
        c.editor.move_caret(Move::TextEnd, false);
        c.editor.insert("more");
        assert_eq!(c.shown().len(), 1, "typed after its path: it stays");
        for _ in 0..6 { c.editor.backspace(); }
        assert!(c.shown().is_empty(), "its path edited: hidden");
        c.editor.insert("g ");
        assert_eq!(c.shown().len(), 1, "its path whole again: shown");
        c.editor.select_all();
        c.editor.backspace();
        assert!(c.shown().is_empty() && c.text().is_empty(), "deleted with its text");
        c.editor.undo();
        assert_eq!((c.shown().len(), c.text()), (1, "zzab @/x/p.png ".to_owned()), "the undo puts it back with its text");
    }
    /// A composer with `ab ` and a picture's `@/x/p.png ` after it, its thumbnail made.
    fn composer_with_thumb() -> Composer {
        let mut c = Composer::new();
        c.editor.insert("ab");
        let made = thumbnail(4, 2, &[255; 32]).unwrap();
        assert!(c.insert_pieces(vec![Piece { text: "@/x/p.png".into(), thumb: Some(Source::Made(made)) }], &mut 0).is_empty());
        c
    }
    fn pieces_of(c: &Composer) -> Vec<(String, bool)> {
        c.with_thumbs(Composer::plain(c.editor.text(), 13.0), None).0.into_iter().map(|s| (s.text, s.image.is_some())).collect()
    }
    #[test]
    fn backspace_right_after_a_thumbnail_deletes_it_and_undo_puts_it_back() {
        let mut c = composer_with_thumb();
        let p = |s: &str, image| (s.to_owned(), image);
        assert_eq!(pieces_of(&c), [p("ab ", false), p("", true), p("@/x/p.png ", false)], "the picture between the text and its path");
        // the caret right after the thumbnail, in front of its path
        c.editor.move_caret(Move::TextStart, false);
        for _ in 0..4 { c.editor.move_caret(Move::Right, false); }
        c.editor.backspace();
        assert_eq!((c.editor.text().as_str(), c.shown().len()), ("ab @/x/p.png ", 0), "the thumbnail went, the text before it stayed");
        assert_eq!(pieces_of(&c), [p("ab @/x/p.png ", false)]);
        c.editor.undo();
        assert_eq!((c.shown().len(), c.editor.text().find(c.thumbs[0].anchor)), (1, Some(3)), "the undo puts it back in its place");
        c.editor.redo();
        assert!(c.shown().is_empty());
        // a hidden anchor draws nothing and is not sent; the next thumbnail gets an anchor of its own
        c.editor.undo();
        c.editor.move_caret(Move::TextEnd, false);
        let made = thumbnail(4, 2, &[255; 32]).unwrap();
        c.insert_pieces(vec![Piece { text: "@/y.png".into(), thumb: Some(Source::Made(made)) }], &mut 1);
        assert!(c.thumbs[0].anchor != c.thumbs[1].anchor && c.shown().len() == 2);
        assert_eq!(c.sendable().as_deref(), Some("ab @/x/p.png @/y.png"));
    }
    #[test]
    fn files_dropped_on_the_composer_go_in_as_a_paste_and_elsewhere_are_refused() {
        use crate::app::Content;
        let dir = folder("drop");
        let file = dir.join("shot.png");
        std::fs::write(&file, png(30, 60)).unwrap();
        let (mut ui, mut cx, _) = compose_rig("drop");
        let text = centre(&ui, READER_SCROLL);
        assert!(!ui.accepts_drop(text.0, text.1), "the conversation's text takes no drop");
        let (x, y) = centre(&ui, compose_field_key());
        assert!(ui.accepts_drop(x, y));
        ui.event(InputEvent::Dropped { x, y, content: Pasted::Files(vec![file.clone(), "/tmp/c d.txt".into()]) }, &mut cx);
        ui.reader_wake(&mut cx);
        assert_eq!((ui.reader.focus(), value(&ui)), (Focus::Compose, format!("@{} '/tmp/c d.txt' ", file.display())));
        assert!(composer_spans(&ui).iter().any(|s| s.image.is_some()), "the picture has its thumbnail");
        let list = crate::ui::parse_script("compose-drop /tmp/x y.png").unwrap();
        assert!(matches!(&list[0], ScriptAction::ComposeDrop(p) if p == Path::new("/tmp/x y.png")));
        ui.run_script(ScriptAction::ComposeDrop(file.clone()), &mut cx);
        assert!(value(&ui).ends_with(&format!("'/tmp/c d.txt' @{} ", file.display())) && thumbs_of(&ui).len() == 2, "{}", value(&ui));
        tidy(&dir);
    }
    #[test]
    fn thumbnails_keep_the_aspect_within_the_old_hubs_limits() {
        use chrono::TimeZone;
        assert_eq!(thumb_size(1920, 1080), (64, 36));
        assert_eq!(thumb_size(3840, 400), (96, 36));
        assert_eq!(thumb_size(10, 400), (24, 36));
        assert_eq!(thumb_size(0, 0), (36, 36));
        assert_eq!(fit_in(1920, 1080, thumb_size(1920, 1080)), (64, 36));
        assert_eq!(fit_in(3840, 400, thumb_size(3840, 400)), (96, 10), "inside its box, the aspect kept");
        assert_eq!(fit_in(10, 400, thumb_size(10, 400)), (1, 36));
        assert_eq!(thumbnail(1920, 1080, &vec![255; 1920 * 1080 * 4]).map(|t| (t.size, t.pixmap.width())), Some(((64, 36), 128)));
        assert_eq!(mention(Path::new("/a/x.png")), "@/a/x.png");
        assert_eq!(mention(Path::new("/a b/x.png")), "@\"/a b/x.png\"");
        assert!(is_image_file(Path::new("/a/Shot.PNG")) && is_image_file(Path::new("c.jpeg")) && !is_image_file(Path::new("/a/png")));
        let t = Local.with_ymd_and_hms(2026, 11, 3, 15, 8, 12).unwrap();
        assert_eq!(pasted_png_path(Path::new("/c/paste"), t), PathBuf::from("/c/paste/20261103-150812-000.png"));
        assert!(paste_dir().ends_with("demon-watcher/paste"));
    }
    #[test]
    fn a_big_file_gets_no_thumbnail_and_an_unreadable_or_unsavable_picture_says_the_old_hubs_text() {
        let dir = folder("errors");
        let small = dir.join("small.png");
        std::fs::write(&small, png(8, 8)).unwrap();
        assert!(file_thumb(&small).is_some());
        let big = dir.join("big.png");
        std::fs::write(&big, png(8, 8)).unwrap();
        std::fs::File::options().write(true).open(&big).unwrap().set_len(THUMB_FILE_LIMIT + 1).unwrap();
        assert!(file_thumb(&big).is_none(), "over 20 MB: no thumbnail");
        let bad = dir.join("bad.png");
        std::fs::write(&bad, b"not a picture").unwrap();
        assert!(file_thumb(&bad).is_none());
        let now = Local::now();
        assert_eq!(save_picture(&dir, now, "image/png", b"not a picture").err().as_deref(), Some("Could not read the image: image/png could not be decoded"));
        let blocked = small.join("paste");
        assert!(save_picture(&blocked, now, "image/png", &png(4, 4)).err().is_some_and(|e| e.starts_with("Could not save the pasted image: ")), "a folder under a file cannot be made");
        let (mut ui, mut cx, _) = compose_rig("errors");
        ui.reader.paste_dir = Some(dir.clone());
        into_composer(&mut ui, &mut cx);
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Picture { mime: "image/webp".into(), bytes: b"RIFF0000WEBP".to_vec() } }, &mut cx);
        ui.reader_wake(&mut cx);
        assert_eq!(ui.toasts.current(), Some(("Could not read the image: image/webp could not be decoded", true)));
        assert_eq!(value(&ui), "");
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Files(vec![big.clone()]) }, &mut cx);
        ui.reader_wake(&mut cx);
        assert_eq!(value(&ui), format!("@{} ", big.display()), "a big picture file is attached all the same");
        assert!(thumbs_of(&ui).is_empty());
        assert_eq!(files_in(&dir).len(), 3, "nothing was saved");
        tidy(&dir);
    }
    #[test]
    fn the_paste_folder_loses_its_pictures_older_than_fourteen_days() {
        let dir = folder("prune");
        let now = SystemTime::now();
        let made = |name: &str, days: u64| {
            let p = dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(now - std::time::Duration::from_secs(days * 24 * 3600)).unwrap();
            p
        };
        let (old, fresh, edge, text) = (made("old.png", 15), made("fresh.png", 1), made("edge.png", 13), made("old.txt", 30));
        prune_pastes(&dir, now);
        assert!(!old.exists() && fresh.exists() && edge.exists() && text.exists());
        tidy(&dir);
    }
    fn open_chord(ui: &mut Ui, cx: &mut Cx, alt: bool) {
        let mods = crate::wl::input::Modifiers { ctrl: true, shift: true, alt, ..Default::default() };
        ui.event(InputEvent::Key { raw: 9, keysym: 'O' as u32, unshifted: 'o' as u32, base: 'o' as u32, keypad: false, text: None, mods, pressed: true, repeat: false }, cx);
    }
    #[test]
    fn ctrl_shift_o_opens_the_selected_text_with_open_path_and_alt_asks_for_its_menu() {
        let (mut ui, mut cx, spawned) = file_rig(&Rc::default(), None);
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "  @\"/tmp/a b.txt\"  ");
        open_chord(&mut ui, &mut cx, false);
        assert!(spawned.borrow().is_empty(), "nothing selected: nothing started");
        chord(&mut ui, &mut cx, 'a', true);
        open_chord(&mut ui, &mut cx, false);
        open_chord(&mut ui, &mut cx, true);
        let program = crate::term::OPEN_PATH.to_string();
        assert_eq!(*spawned.borrow(), vec![(program.clone(), vec!["/tmp/a b.txt".to_string()]), (program, vec!["--menu".to_string(), "/tmp/a b.txt".to_string()])]);
        assert_eq!(value(&ui), "  @\"/tmp/a b.txt\"  ", "the chord does not edit the text");
        type_in(&mut ui, &mut cx, "   ");
        chord(&mut ui, &mut cx, 'a', true);
        open_chord(&mut ui, &mut cx, false);
        assert_eq!(spawned.borrow().len(), 2, "only blanks selected: nothing started");
    }
    // ---- the selection of the text, its copy, the font, the search field ----
    fn spot(block: usize, at: usize) -> Spot { Spot { block, at } }
    fn ready_of(ui: &Ui) -> &Ready { ui.reader.ready().unwrap() }
    fn chosen_text(ui: &Ui) -> Option<String> { ui.reader.text_selection() }

    #[test]
    fn a_point_of_a_laid_out_paragraph_is_a_place_in_its_text_and_words_and_lines_are_found() {
        fn stub(s: &str, _: &TextStyle) -> crate::app::Size { crate::app::Size { w: s.chars().count() as u32 * 8, h: 16 } }
        let spec = spec_of(&Block { role: Role::User, time: None, text: "hello world\nnext".into() }, 13.0, None).0;
        let full: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(full, "You\nhello world\nnext");
        let lines = text::layout(&spec, Some(1000), 120, stub);
        let at = |x, y| spot_in(&full, &lines, stub, (x, y));
        assert_eq!((at(0, 2), at(13, 2), at(100, 2)), (0, 2, 3), "the label line: between the characters nearest, its end on the right");
        assert_eq!(&full[at(8 * 6 + 1, 20)..], "world\nnext", "the second line, after `hello `");
        assert_eq!(at(3, 40), "You\nhello world\n".len(), "the third line's beginning");
        assert_eq!((at(5, -10), at(5, 500)), (0, full.len()), "above: the beginning; below: the end");
        assert_eq!(word_at(&full, 6), (4, 9), "hello");
        assert_eq!(&full[word_at(&full, 9).0..word_at(&full, 9).1], " ", "a blank is a word of its own");
        assert_eq!(line_at(&full, 6), (4, 15), "hello world");
        assert_eq!(line_at(&full, full.len()), (16, full.len()));
        // Narrow: `hello world` wraps after `hello `. Three clicks take the line on screen, a wrapped one without its blank.
        let narrow = text::layout(&spec, Some(64), 120, stub);
        let rows = display_rows(&full, &narrow);
        assert_eq!(rows, vec![(0, 3), (4, 10), (10, 15), (16, 20)]);
        let line = |at| { let (a, b) = display_line_at(&full, &rows, at); &full[a..b] };
        assert_eq!((line(6), line(12), line(18), line(1)), ("hello", "world", "next", "You"));
        assert_eq!((line(10), line(4)), ("", ""), "at the very start of a line on screen: nothing, as GTK's text view");
        assert_eq!(line(15), "world", "the end of the line of text: its last line on screen");
    }
    #[test]
    fn a_drag_selects_in_one_paragraph_and_across_three_two_clicks_a_word_three_a_line() {
        let mut r = Ready::new(transcript(), 1.0, (11.0, None));
        assert_eq!(full_of(&r.blocks[1]), "Claude\nmessage 1");
        // The lines on screen of a paragraph that does not wrap: its lines of text.
        let rows = |r: &Ready, block: usize| -> Rows { let full = full_of(&r.blocks[block]); let mut at = 0; full.split('\n').map(|l| { let row = (at, at + l.len()); at += l.len() + 1; row }).filter(|(a, b)| b > a).collect() };
        r.press(spot(1, 7), 1, false, &[]);
        assert!(r.drag_to(spot(1, 14), &[]));
        assert_eq!(r.release(), (false, Some("message".to_string())), "inside one paragraph");
        // Across three paragraphs: the tool output (block 2) is hidden and is not copied; an empty line between the paragraphs.
        r.press(spot(0, 2), 1, false, &[]);
        r.drag_to(spot(3, 4), &[]);
        assert_eq!(r.release().1.as_deref(), Some("u\nmessage 0\n\nClaude\nmessage 1\n\nYou\n"));
        r.tools = true; r.reshow();
        assert_eq!(r.selected_text().as_deref(), Some("u\nmessage 0\n\nClaude\nmessage 1\n\nTool output\nmessage 2\n\nYou\n"), "shown: copied");
        // Dragged back above where it began: from the press back to the pointer.
        r.press(spot(3, 11), 1, false, &[]);
        r.drag_to(spot(3, 4), &[]);
        assert_eq!(r.selected_text().as_deref(), Some("message"));
        r.release();
        r.press(spot(1, 9), 2, false, &[]);
        assert_eq!(r.release(), (false, Some("message".to_string())), "two clicks: the word, and it stays");
        let one = rows(&r, 1);
        r.press(spot(1, 9), 3, false, &one);
        assert_eq!(r.release().1.as_deref(), Some("message 1"), "three clicks: the line on screen");
        r.press(spot(1, 7), 3, false, &one);
        assert_eq!(r.release(), (false, None), "three clicks at the very start of a line on screen select nothing (GTK's text view)");
        r.press(spot(1, 9), 3, false, &one);
        r.drag_to(spot(0, 5), &rows(&r, 0));
        assert_eq!(r.release().1.as_deref(), Some("message 0\n\nClaude\nmessage 1"), "a drag of lines takes whole lines on screen");
        r.press(spot(1, 9), 2, false, &[]);
        r.drag_to(spot(4, 2), &[]);
        assert_eq!(r.release().1.as_deref(), Some("message 1\n\nTool output\nmessage 2\n\nYou\nmessage 3\n\nClaude"), "a drag of words ends at a whole word");
        r.press(spot(0, 0), 1, true, &[]);
        assert_eq!(r.release().1.as_deref(), Some("You\nmessage 0\n\nClaude\n"), "Shift+click carries the end, the beginning stays");
        r.press(spot(0, 1), 1, false, &[]);
        assert_eq!((r.release(), r.chosen), ((true, None), None), "a click without a move leaves nothing selected");
        let now = Instant::now();
        assert_eq!((r.count_click(now, 1, (5.0, 5.0)), r.count_click(now, 1, (6.0, 5.0)), r.count_click(now, 1, (6.0, 5.0)), r.count_click(now, 1, (6.0, 5.0))), (1, 2, 3, 1));
        assert_eq!(r.count_click(now + Interval::from_millis(500), 1, (6.0, 5.0)), 1, "too late");
        assert_eq!(r.count_click(now, 2, (6.0, 5.0)), 1, "another paragraph");
    }
    #[test]
    fn the_pointer_drags_a_selection_over_paragraphs_into_the_primary_selection_and_ctrl_c_copies_it() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let ids = ui.reader.paragraphs();
        let on_screen: Vec<u64> = ids.iter().copied().filter(|id| ui.laid.get(para_key(*id)).is_some_and(|i| { let s = ui.laid.get(READER_SCROLL).unwrap().rect; i.rect.y >= s.y && i.rect.bottom() <= s.bottom() })).collect();
        assert!(on_screen.len() >= 3, "{on_screen:?}");
        let (a, c) = (on_screen[0], on_screen[2]);
        let at = |ui: &Ui, id: u64| centre(ui, para_key(id).child_text("text"));
        let (from, to) = (at(&ui, a), at(&ui, c));
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerMove { x: to.0, y: to.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: to.0, y: to.1, button: 0x110, pressed: false }, &mut cx);
        // The test window has no fonts: a point inside a paragraph is the end of its text.
        let b = on_screen[1];
        let expected = format!("\n\n{}\n\n{}", full_of(&ready_of(&ui).blocks[b as usize]), full_of(&ready_of(&ui).blocks[c as usize]));
        assert_eq!(cx.take_copies(), vec![(Board::Primary, expected.clone())], "the selection is the primary selection");
        assert_eq!(ui.reader.focus(), Focus::Text);
        assert!(ui.laid.get(para_key(c).child_text("chosen")).is_some() && ui.laid.get(para_key(b).child_text("chosen")).is_some(), "drawn under the text");
        chord(&mut ui, &mut cx, 'c', false);
        chord(&mut ui, &mut cx, 'c', true);
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, expected.clone()), (Board::Clipboard, expected)], "Ctrl+C and Ctrl+Shift+C");
        // A drag above the text scrolls the reader up and selects to the beginning of what is there.
        let top = ui.laid.get(READER_SCROLL).unwrap().rect;
        let offset = ready_of(&ui).pager.offset();
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        for k in 1..=5 { ui.event(InputEvent::PointerMove { x: from.0, y: f64::from(top.y) - 30.0 * f64::from(k) }, &mut cx); }
        assert!(ready_of(&ui).pager.offset() < offset, "scrolled by the moves out of the text");
        ui.event(InputEvent::PointerButton { x: from.0, y: f64::from(top.y) - 150.0, button: 0x110, pressed: false }, &mut cx);
        let (s, e) = ready_of(&ui).chosen.unwrap();
        assert!(e.block < s.block, "the selection ends above where it began: {s:?} {e:?}");
    }
    /// The pointer held still above the reader: at every moment of the drag (the loop's shared slot) the reader scrolls one
    /// step more and the selection grows; the button up takes the moment away.
    #[test]
    fn a_pointer_held_still_out_of_the_reader_scrolls_it_at_every_moment_until_the_button_goes_up() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let ids = ui.reader.paragraphs();
        let from = centre(&ui, para_key(*ids.last().unwrap()).child_text("text"));
        let top = ui.laid.get(READER_SCROLL).unwrap().rect;
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        assert!(ui.reader.edge_due().is_none(), "inside: no moment");
        let above = f64::from(top.y) - 300.0;
        ui.event(InputEvent::PointerMove { x: from.0, y: above }, &mut cx);
        let offset = |ui: &Ui| ready_of(ui).pager.offset();
        let end = |ui: &Ui| { let (a, b) = ready_of(ui).chosen.unwrap(); a.min(b) };
        let (o1, e1) = (offset(&ui), end(&ui));
        let due = ui.reader.edge_due().expect("out and scrolled: the moment of the next step");
        assert!(cx.take_timer().is_some_and(|t| t <= due), "the moment goes to the loop's slot");
        ui.timer(due, &mut cx);
        let (o2, e2) = (offset(&ui), end(&ui));
        assert!(o2 < o1 && e2 < e1, "the first moment: scrolled up, the selection grew ({o1} {o2} {e1:?} {e2:?})");
        let next = ui.reader.edge_due().expect("still out: the next moment");
        assert!(next > due && cx.take_timer().is_some_and(|t| t <= next));
        ui.timer(next, &mut cx);
        let (o3, e3) = (offset(&ui), end(&ui));
        assert!(o3 < o2 && e3 < e2, "the second moment: again ({o2} {o3} {e2:?} {e3:?})");
        ui.event(InputEvent::PointerButton { x: from.0, y: above, button: 0x110, pressed: false }, &mut cx);
        assert!(ui.reader.edge_due().is_none(), "the button up: no moment");
        let o4 = offset(&ui);
        ui.timer(next + Interval::from_millis(100), &mut cx);
        assert_eq!(offset(&ui), o4, "a slot that comes later does nothing");
        // Back inside with the button held: no moment either.
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerMove { x: from.0, y: above }, &mut cx);
        assert!(ui.reader.edge_due().is_some());
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        assert!(ui.reader.edge_due().is_none(), "back inside: no moment");
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: false }, &mut cx);
    }
    /// The compositor broke the grab (the overview, Alt+Tab): the leave comes without the release. The drag on the text ends
    /// there as its release would (the selection kept, given to the primary selection), the scroll past the edge has no moment
    /// any more, and the moves after it select nothing; a press held in the search field ends the same way.
    #[test]
    fn the_pointer_leaving_mid_drag_ends_the_drag_its_scroll_and_the_press_in_the_search_field() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let ids = ui.reader.paragraphs();
        let from = centre(&ui, para_key(*ids.last().unwrap()).child_text("text"));
        let top = ui.laid.get(READER_SCROLL).unwrap().rect;
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        let above = f64::from(top.y) - 300.0;
        ui.event(InputEvent::PointerMove { x: from.0, y: above }, &mut cx);
        let due = ui.reader.edge_due().expect("out and scrolled: the moment of the next step");
        let chosen = ready_of(&ui).chosen;
        assert!(chosen.is_some());
        cx.take_copies();
        ui.event(InputEvent::PointerLeave, &mut cx);
        assert!(!ui.reader.dragging() && ui.reader.edge_due().is_none(), "the leave ends the drag and its moment");
        assert_eq!(ready_of(&ui).chosen, chosen, "the selection made stays");
        assert!(matches!(cx.take_copies().as_slice(), [(Board::Primary, _)]), "and goes to the primary selection, as at the release");
        let offset = ready_of(&ui).pager.offset();
        ui.timer(due, &mut cx);
        assert_eq!(ready_of(&ui).pager.offset(), offset, "the slot that comes after the leave scrolls nothing");
        ui.event(InputEvent::PointerEnter { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerMove { x: from.0, y: f64::from(top.y) + 5.0 }, &mut cx);
        assert_eq!(ready_of(&ui).chosen, chosen, "a move without the button selects nothing");
        // The same with the press in the search field.
        let field = centre(&ui, find_key());
        ui.event(InputEvent::PointerMove { x: field.0, y: field.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: field.0, y: field.1, button: 0x110, pressed: true }, &mut cx);
        assert!(ready_of(&ui).find_pointer.held());
        ui.event(InputEvent::PointerLeave, &mut cx);
        assert!(!ready_of(&ui).find_pointer.held(), "the leave ends the press in the field");
        // The window losing the keyboard lets the drag on the text go too.
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        assert!(ui.reader.dragging());
        ui.event(InputEvent::KeyboardFocus(false), &mut cx);
        assert!(!ui.reader.dragging(), "the focus lost ends the drag");
    }
    /// A click in the search field puts its caret between the characters nearest to the pointer (not on the caret's mark);
    /// two clicks select the word, three the whole text, a drag the characters to the pointer.
    #[test]
    fn a_click_in_the_search_field_puts_the_caret_under_the_pointer_and_a_drag_selects() {
        fn stub(s: &str, _: &TextStyle) -> crate::app::Size { crate::app::Size { w: s.chars().count() as u32 * 8, h: 16 } }
        let mut e = Editor::new();
        e.set_text("abcdef ghi");
        let at = |e: &Editor, x| field_pos_by(e, (FIND_SIZE, false, None), 120, stub, (x, 30));
        assert_eq!(at(&e, 17), Pos { line: 0, col: 2 }, "between b and c, the nearer boundary; below the text: its line");
        let mut p = FieldPointer::default();
        let t0 = Instant::now();
        let pos = at(&e, 17);
        p.press(&mut e, pos, (17.0, 5.0), t0, false);
        assert_eq!((e.caret(), e.selection()), (Pos { line: 0, col: 2 }, None));
        assert_eq!(at(&e, 41), Pos { line: 0, col: 5 }, "the caret's mark at col 2 takes no room: the text after it has not moved");
        assert_eq!(at(&e, 19), Pos { line: 0, col: 2 }, "next to the mark: the caret's place");
        let pos = at(&e, 41);
        assert!(p.drag(&mut e, pos) && p.release());
        assert_eq!(e.selected_text().as_deref(), Some("cde"), "the drag selects to the pointer");
        assert!(!p.drag(&mut e, Pos { line: 0, col: 0 }), "the button is up");
        let t1 = t0 + Interval::from_millis(1000);
        p.press(&mut e, Pos { line: 0, col: 8 }, (60.0, 5.0), t1, false);
        p.press(&mut e, Pos { line: 0, col: 8 }, (60.0, 5.0), t1, false);
        assert_eq!(e.selected_text().as_deref(), Some("ghi"), "two clicks: the word");
        p.press(&mut e, Pos { line: 0, col: 8 }, (60.0, 5.0), t1, false);
        assert_eq!(e.selected_text().as_deref(), Some("abcdef ghi"), "three: the whole text");
        p.press(&mut e, Pos { line: 0, col: 1 }, (9.0, 5.0), t1 + Interval::from_millis(1000), true);
        assert_eq!(e.selected_text().as_deref(), Some("a"), "Shift+click carries the selection's moving end (the caret)");
        // In the window: a press on the field gives it the keyboard and holds the pointer until the button goes up.
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let field = centre(&ui, find_key());
        ui.event(InputEvent::PointerMove { x: field.0, y: field.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: field.0, y: field.1, button: 0x110, pressed: true }, &mut cx);
        assert_eq!(ui.reader.focus(), Focus::Search);
        assert!(ready_of(&ui).find_pointer.held());
        ui.event(InputEvent::PointerButton { x: field.0, y: field.1, button: 0x110, pressed: false }, &mut cx);
        assert!(!ready_of(&ui).find_pointer.held());
    }
    /// A5a-04: the composer takes the pointer as the old hub's text view: a click puts the caret at the place, a drag selects,
    /// Shift+click carries the selection from its other end, two clicks select the word (a drag then goes by words), three the
    /// line on screen.
    #[test]
    fn a_click_in_the_composer_puts_the_caret_at_the_place_and_a_drag_two_and_three_clicks_select() {
        fn stub(s: &str, _: &TextStyle) -> crate::app::Size { crate::app::Size { w: s.chars().count() as u32 * 8, h: 16 } }
        let mut c = Composer::new();
        c.editor.set_text("hello world again");
        let x = |n: i32| 8 * n + 1;
        let t0 = Instant::now();
        let at = |s: u64| t0 + Interval::from_millis(s * 1000);
        let sel = |c: &Composer| c.editor.selected_text();
        c.press((x(3), 5), 1000, 120, ((25.0, 5.0), at(0), false), stub);
        assert_eq!((c.editor.caret(), sel(&c)), (Pos { line: 0, col: 3 }, None), "the caret under the pointer, not at the end");
        assert!(c.drag((x(9), 5), 1000, 120, stub));
        assert_eq!(c.release().as_deref(), Some("lo wor"), "the drag selects, and its text goes to the primary selection");
        assert!(!c.drag((x(1), 5), 1000, 120, stub), "the button is up");
        c.press((x(7), 5), 1000, 120, ((57.0, 5.0), at(1), true), stub);
        assert_eq!(sel(&c).as_deref(), Some("lo w"), "Shift+click: from the selection's other end to the place");
        assert!(c.drag((x(1), 5), 1000, 120, stub));
        assert_eq!(sel(&c).as_deref(), Some("el"), "a drag from there keeps that end");
        c.release();
        c.press((x(8), 5), 1000, 120, ((65.0, 5.0), at(2), false), stub);
        c.press((x(8), 5), 1000, 120, ((65.0, 5.0), at(2), false), stub);
        assert_eq!(sel(&c).as_deref(), Some("world"), "two clicks: the word");
        assert!(c.drag((x(13), 5), 1000, 120, stub));
        assert_eq!(sel(&c).as_deref(), Some("world again"), "a drag after two clicks goes by whole words");
        c.release();
        c.press((x(8), 5), 1000, 120, ((65.0, 5.0), at(2), false), stub);
        assert_eq!(sel(&c).as_deref(), Some("hello world again"), "three: the line");
        c.release();
        // Wrapped 12 characters wide: "hello world " / "again". Three clicks select the line on screen, without the blank where
        // it wraps (as `GtkTextView`).
        for (y, line) in [(5, "hello world"), (20, "again")] {
            for _ in 0..3 { c.press((x(1), y), 96, 120, ((9.0, f64::from(y)), at(10 + y as u64), false), stub); }
            assert_eq!(sel(&c).as_deref(), Some(line));
            c.release();
        }
        c.press((x(2), 20), 96, 120, ((17.0, 20.0), at(50), false), stub);
        assert_eq!((c.editor.caret(), sel(&c)), (Pos { line: 0, col: 14 }, None), "a click on the second line on screen");
    }
    /// The composer's drawn text leaves the thumbnails' anchors out (a picture or nothing in their place) and has the input
    /// method's preview at the caret: a place in it is turned back into the editor's.
    #[test]
    fn a_place_in_the_drawn_text_is_the_editors_place_past_anchors_and_the_preview() {
        let mut e = Editor::new();
        e.set_text("a\u{E000}@p bc");
        let anchor = |c: char| c == '\u{E000}';
        assert_eq!([0, 1, 2, 5].map(|d| editor_byte(&e, anchor, d)), [0, 4, 5, 8], "past the anchor (3 bytes) after \"a\"");
        e.set_caret(Pos { line: 0, col: 5 }, false);
        e.set_preedit("xy", None);
        assert_eq!([4, 5, 6, 7].map(|d| editor_byte(&e, anchor, d)), [7, 7, 7, 8], "the preview after \"a@p \" is the caret's place");
        assert_eq!(pos_of(&e, editor_byte(&e, anchor, 7)), Pos { line: 0, col: 6 });
    }
    /// In the window: a press on the composer while the text has the keyboard gives the composer the keyboard without moving
    /// the caret to the end (the old `set_focus` did), holds the pointer until the button goes up, and the window letting the
    /// gesture go ends it too. The script's `compose-press DX,DY` presses there.
    #[test]
    fn a_press_on_the_composer_takes_the_keyboard_where_it_is_and_holds_the_pointer_until_release() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        ui.run_script(ScriptAction::Compose("hi there".into()), &mut cx);
        ui.reader.open.as_mut().unwrap().compose.editor.set_caret(Pos::START, false);
        ui.reader.set_focus(Focus::Text);
        ui.rebuild(&mut cx);
        let held = |ui: &Ui| ui.reader.open.as_ref().unwrap().compose.pointer.held();
        assert!(matches!(crate::ui::parse_script("compose-press 0,4;compose-move 3,4;compose-release 3,4").unwrap().as_slice(), [ScriptAction::ComposePointer(crate::ui::PointerStep::Press, 0.0, 4.0), ScriptAction::ComposePointer(crate::ui::PointerStep::Move, 3.0, 4.0), ScriptAction::ComposePointer(crate::ui::PointerStep::Release, 3.0, 4.0)]));
        ui.run_script(ScriptAction::ComposePointer(crate::ui::PointerStep::Press, -1.0, 4.0), &mut cx);
        assert_eq!(ui.reader.focus(), Focus::Compose);
        assert!(held(&ui));
        assert_eq!(ui.reader.open.as_ref().unwrap().compose.editor.caret(), Pos::START, "before the text: its start, not the end");
        ui.run_script(ScriptAction::ComposePointer(crate::ui::PointerStep::Release, -1.0, 4.0), &mut cx);
        assert!(!held(&ui));
        ui.run_script(ScriptAction::ComposePointer(crate::ui::PointerStep::Press, -1.0, 4.0), &mut cx);
        ui.event(InputEvent::PointerLeave, &mut cx);
        assert!(!held(&ui), "the leave ends the press in the composer");
        // The input method stands at the caret's place in the composer's text, from the same layout the painter draws.
        let text = ui.laid.get(compose_text_key()).unwrap().inner;
        cx.take_ime();
        ui.rebuild(&mut cx);
        assert_eq!(cx.take_ime().flatten().map(|a| (a.rect.x0, a.rect.y0)), Some((text.x, text.y)), "at the start of the first line");
    }
    #[test]
    fn the_selection_lives_through_scrolling_zoom_and_the_same_reading_and_goes_with_another_conversation() {
        let len = Rc::new(Cell::new(5));
        let (mut ui, mut cx, _) = file_rig(&len, None);
        ui.run_script(ScriptAction::ReaderSelect(3, 5), &mut cx);
        assert_eq!(chosen_text(&ui).as_deref(), Some("0\n\nClaude\nmessage"), "words 3 to 5 (`You message 0 Claude message`)");
        assert_eq!(cx.take_copies(), vec![(Board::Primary, "0\n\nClaude\nmessage".to_string())]);
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        ui.event(InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: -400.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
        chord(&mut ui, &mut cx, '=', true);
        assert_eq!(chosen_text(&ui).as_deref(), Some("0\n\nClaude\nmessage"), "scrolled away and zoomed: the same text");
        ui.run_script(ScriptAction::ReaderCopy, &mut cx);
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "0\n\nClaude\nmessage".to_string())], "the selection was off screen and not measured");
        // Read again: the same paragraphs keep it; changed ones lose it.
        len.set(6);
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        let mut more = transcript();
        more_blocks(&mut more, 1010);
        assert!(ui.reader.finish(1, Ok(more)));
        assert!(chosen_text(&ui).is_some(), "more blocks at the end: kept");
        len.set(7);
        ui.run_script(ScriptAction::ReaderRefresh, &mut cx);
        let mut changed = transcript();
        changed.blocks[1].text = "another text".into();
        assert!(ui.reader.finish(1, Ok(changed)));
        assert!(chosen_text(&ui).is_none(), "its paragraph changed: gone");
        ui.run_script(ScriptAction::ReaderSelect(1, 1), &mut cx);
        assert!(chosen_text(&ui).is_some());
        ui.reader.sync(None);
        ui.reader.forget(1);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        assert!(ui.reader.finish(1, Ok(transcript())));
        assert!(chosen_text(&ui).is_none(), "the tab closed and opened again: nothing selected");
        let list = crate::ui::parse_script("reader-select 3 7;reader-copy").unwrap();
        assert!(matches!(list.as_slice(), [ScriptAction::ReaderSelect(3, 7), ScriptAction::ReaderCopy]));
        assert!(crate::ui::parse_script("reader-select 4 2").is_err() && crate::ui::parse_script("reader-select 0 2").is_err());
    }
    /// The paragraph at the top of the view (its block) and its place on the screen.
    fn top(ui: &Ui) -> (u64, i64) { let r = ready_of(ui); let (i, s) = r.pager.first_visible().unwrap(); (r.pager.item(i).id, s) }
    fn wheel(ui: &mut Ui, cx: &mut Cx, steps: f64) {
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        ui.event(InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: steps, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, cx);
    }
    fn ask_of(ui: &Ui) -> u64 { ui.reader.open.as_ref().unwrap().reading.as_ref().unwrap().ask }
    /// A5a-03: the answer of an older request of the row (the previous transcript asked, the row left and chosen again before
    /// it came) is thrown away, and the newest one is shown. A5a-14: while one reading runs, only the newest one asked waits.
    #[test]
    fn a_late_answer_of_an_older_request_is_thrown_away_and_only_the_newest_waits() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), Some("/nowhere/old.jsonl"));
        ui.run_script(ScriptAction::ReaderPrevious, &mut cx);
        let older = ask_of(&ui);
        assert_eq!(asked(&ui), ["/nowhere/a.jsonl", "/nowhere/old.jsonl"], "the previous one runs");
        for _ in 0..3 { ui.reader.sync(None); ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl")))); }
        let newest = ask_of(&ui);
        assert!(newest > older);
        assert_eq!(asked(&ui).len(), 2, "one runs: the others wait, and only the newest of them");
        let mut old = transcript();
        old.blocks[0].text = "the old file".into();
        assert!(!ui.reader.landed(older, Ok(old)), "the older answer is not shown");
        assert!(!ui.reader.is_ready());
        assert_eq!(asked(&ui), ["/nowhere/a.jsonl", "/nowhere/old.jsonl", "/nowhere/a.jsonl"], "the newest one went to the worker");
        assert_eq!(ui.reader.asked.last().map(|a| a.0), Some(newest));
        assert!(!ui.reader.landed(newest - 1, Ok(transcript())), "a number not in flight");
        assert!(ui.reader.landed(newest, Ok(transcript())));
        assert_eq!(shown_file(&ui), "/nowhere/a.jsonl");
        assert_eq!(ready_of(&ui).blocks[0].text, "message 0");
    }
    /// A5a-05: the reader of a row left for another and chosen again gets back its draft, its selection, its search and its
    /// place (the text itself is read again); a kept composer takes the work and the answers of its row; the closed tab and the
    /// row gone from the model lose it all.
    #[test]
    fn a_row_left_and_chosen_again_gives_back_its_draft_selection_search_and_place() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), None);
        ui.run_script(ScriptAction::ReaderSelect(3, 5), &mut cx);
        ui.run_script(ScriptAction::ReaderSearch("needle".into()), &mut cx);
        ui.run_script(ScriptAction::ReaderStep(1), &mut cx);
        wheel(&mut ui, &mut cx, -30.0);
        ui.reader.compose_type("draft");
        ui.rebuild(&mut cx);
        let (chosen, counter, place) = (chosen_text(&ui), ui.reader.counter(), top(&ui));
        assert!(chosen.is_some() && counter.as_deref().is_some_and(|c| c.ends_with(" of 2")) && !ready_of(&ui).pager.at_end(ready_of(&ui).viewport));
        ui.reader.compose_sent();
        ui.reader.sync(None);
        assert!(ui.reader.compose_value().is_none(), "nothing is open");
        // The kept composer: a picture saved meanwhile lands in it; the start of its message failed.
        ui.reader.apply_work(1, Work::Saved(Ok((PathBuf::from("/tmp/p.png"), None))));
        ui.reader.compose_failed(1);
        ui.reader.retain(|_| true);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        assert_eq!(asked(&ui).len(), 2, "the text is read again");
        assert_eq!((value(&ui).as_str(), ui.reader.compose_sending()), ("draft @/tmp/p.png ", Some(false)), "the draft is there before the text");
        assert!(ui.reader.finish(1, Ok(transcript())));
        ui.rebuild(&mut cx);
        assert_eq!(chosen_text(&ui), chosen, "the selection");
        assert_eq!((ui.reader.query(), ui.reader.counter()), (Some("needle"), counter), "the search and its hit");
        assert_eq!(top(&ui), place, "the paragraph at the top, at its place");
        // Changed blocks under the selection: it does not come back.
        ui.reader.sync(None);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        let mut changed = transcript();
        changed.blocks[1].text = "another text".into();
        assert!(ui.reader.finish(1, Ok(changed)));
        assert!(chosen_text(&ui).is_none() && ui.reader.query() == Some("needle"));
        // The row went from the model / the tab closed: nothing is kept.
        for gone in [true, false] {
            ui.reader.sync(None);
            if gone { ui.reader.retain(|row| row != 1); } else { ui.reader.forget(1); }
            ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
            assert!(ui.reader.finish(1, Ok(transcript())));
            assert_eq!((value(&ui).as_str(), ui.reader.query()), ("", Some("")), "gone: {gone}");
            ui.reader.compose_type("x");
        }
    }
    /// The sample conversation read again is the same file (a selection given back to it stays).
    #[test]
    fn the_sample_read_twice_is_the_same_text() {
        let a = sample_transcript();
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_eq!(fingerprint(&a.blocks), fingerprint(&sample_transcript().blocks));
    }
    /// A5a-11: another scale keeps the paragraph at the top of the view (at its place, in the new px) and the search's hit.
    #[test]
    fn a_new_scale_keeps_the_paragraph_at_the_top_and_the_hit() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), None);
        ui.run_script(ScriptAction::ReaderSearch("needle".into()), &mut cx);
        wheel(&mut ui, &mut cx, -30.0);
        let (id, screen) = top(&ui);
        let counter = ui.reader.counter();
        assert!(id > 0 && !ready_of(&ui).pager.at_end(ready_of(&ui).viewport));
        ui.resize(Size { w: 1405, h: 942 }, 168, &mut cx);
        assert_eq!(ready_of(&ui).scale, 168);
        assert_eq!(top(&ui), (id, screen * 168 / 120), "the same paragraph at the top");
        assert_eq!(ui.reader.counter(), counter);
        assert!(!ready_of(&ui).pager.at_end(ready_of(&ui).viewport), "not sent to the end");
    }
    /// The right button on the text opens its menu: Copy (dimmed without a selection) puts the selection on the clipboard,
    /// Select All selects all of it; the menu goes with the text.
    #[test]
    fn the_right_button_on_the_text_gives_copy_and_select_all() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), None);
        ui.reader.sync(None);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        assert!(ui.reader.finish(1, Ok(transcript())));
        ui.rebuild(&mut cx);
        let menu = |ui: &Ui| ui.menu.as_ref().map(|m| (m.target, m.items.iter().map(|i| (i.label, i.act)).collect::<Vec<_>>()));
        ui.run_script(ScriptAction::ReaderMenu(20.0, 20.0), &mut cx);
        assert_eq!(menu(&ui), Some((Target::Reader, vec![("Copy", None), ("Select All", Some(Act::ReaderSelectAll))])), "nothing selected: Copy is dimmed");
        ui.run_script(ScriptAction::MenuClose, &mut cx);
        ui.run_script(ScriptAction::ReaderSelect(1, 1), &mut cx);
        let word = chosen_text(&ui).unwrap();
        cx.take_copies();
        ui.run_script(ScriptAction::ReaderMenu(20.0, 20.0), &mut cx);
        assert_eq!(menu(&ui).map(|m| m.1[0]), Some(("Copy", Some(Act::ReaderCopy))));
        assert_eq!(chosen_text(&ui).as_deref(), Some(word.as_str()), "the right button keeps the selection");
        ui.run_script(ScriptAction::MenuItem(0), &mut cx);
        assert!(ui.menu.is_none());
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, word)]);
        ui.run_script(ScriptAction::ReaderMenu(20.0, 20.0), &mut cx);
        ui.run_script(ScriptAction::MenuItem(1), &mut cx);
        assert!(chosen_text(&ui).is_some_and(|t| t.contains("message 0") && t.contains("message 1")), "{:?}", chosen_text(&ui));
        // The menu goes with the text.
        ui.run_script(ScriptAction::ReaderMenu(20.0, 20.0), &mut cx);
        assert!(ui.menu.is_some());
        ui.reader.sync(None);
        ui.rebuild(&mut cx);
        assert!(ui.menu.is_none());
        assert!(matches!(crate::ui::parse_script("reader-menu 5 6").unwrap().as_slice(), [ScriptAction::ReaderMenu(5.0, 6.0)]));
    }
    #[test]
    fn ctrl_shift_o_takes_the_selection_of_the_conversation_when_the_composer_has_none() {
        let (mut ui, mut cx, spawned) = file_rig(&Rc::default(), None);
        let mut t = transcript();
        t.blocks[1].text = "see /tmp/x.txt".into();
        ui.reader.sync(None);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        assert!(ui.reader.finish(1, Ok(t)));
        ui.rebuild(&mut cx);
        ui.run_script(ScriptAction::ReaderSelect(6, 6), &mut cx);
        assert_eq!(chosen_text(&ui).as_deref(), Some("/tmp/x.txt"));
        open_chord(&mut ui, &mut cx, false);
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "@/tmp/own");
        open_chord(&mut ui, &mut cx, true);
        chord(&mut ui, &mut cx, 'a', true);
        open_chord(&mut ui, &mut cx, false);
        let program = crate::term::OPEN_PATH.to_string();
        assert_eq!(*spawned.borrow(), vec![(program.clone(), vec!["/tmp/x.txt".to_string()]), (program.clone(), vec!["--menu".to_string(), "/tmp/x.txt".to_string()]), (program, vec!["/tmp/own".to_string()])],
            "the conversation's selection, also from the composer without its own; the composer's when it has one");
    }
    #[test]
    fn the_font_size_of_the_config_reaches_the_paragraphs_and_the_tool_output_is_smaller() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let size_of = |ui: &Ui, id: u64| ready_of(ui).frame.paras.iter().find(|p| p.id == id).map(|p| p.spec.spans.iter().map(|s| s.size).collect::<Vec<_>>()).unwrap();
        let near = |sizes: Vec<f32>, want: f32| sizes.len() == 2 && sizes.iter().all(|s| (s - want).abs() < 1e-3);
        let last = *ui.reader.paragraphs().last().unwrap();
        assert!(near(size_of(&ui, last), 11.0 * 96.0 / 72.0), "the built-in `monospace 11` at 96 dpi: label and text {:?}", size_of(&ui, last));
        let before = ready_of(&ui).measured;
        ui.settings.look.pt = 14.0;
        ui.rebuild(&mut cx);
        let big = 14.0 * 96.0 / 72.0;
        assert!(near(size_of(&ui, last), big), "the config's size");
        assert!(ready_of(&ui).measured > before, "measured again at the new size");
        let laid = find(&ui.root, para_key(last).child_text("text")).map(|n| matches!(&n.kind, Kind::Leaf(Leaf::Text(s)) if (s.spans[1].size - big).abs() < 1e-3));
        assert_eq!(laid, Some(true), "the tree draws what was measured");
        ui.run_script(ScriptAction::ReaderTools, &mut cx);
        let tool = ui.reader.paragraphs().into_iter().find(|id| id % 3 == 2).unwrap();
        assert!(near(size_of(&ui, tool), big * 0.9), "Tool output: 0.9");
        ui.run_script(ScriptAction::ReaderZoom(1), &mut cx);
        let other = ui.reader.paragraphs().into_iter().find(|id| id % 3 != 2).unwrap();
        assert!(near(size_of(&ui, other), big * 1.2), "the zoom multiplies it");
    }
    /// The old hub's text view is monospace in the family of the config's `font` (its weight and style are not taken): the
    /// label and the text of every paragraph are in it, and another family measures the paragraphs again.
    #[test]
    fn the_conversation_is_in_the_family_of_the_config_font() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let last = *ui.reader.paragraphs().last().unwrap();
        let families = |ui: &Ui| ready_of(ui).frame.paras.iter().find(|p| p.id == last).map(|p| p.spec.spans.iter().map(|s| s.family.as_deref().map(str::to_string)).collect::<Vec<_>>()).unwrap();
        assert_eq!(families(&ui), vec![Some("monospace".to_string()); 2], "the built-in `monospace 11`");
        let before = ready_of(&ui).measured;
        ui.settings.look.family = "Consolas:bold".into();
        ui.rebuild(&mut cx);
        assert_eq!(families(&ui), vec![Some("Consolas".to_string()); 2], "`Consolas Bold 10`: the family alone");
        assert!(ready_of(&ui).measured > before, "measured again in the new family");
        let laid = find(&ui.root, para_key(last).child_text("text")).map(|n| matches!(&n.kind, Kind::Leaf(Leaf::Text(s)) if s.spans.iter().all(|s| s.family.as_deref() == Some("Consolas"))));
        assert_eq!(laid, Some(true), "the tree draws it in that family");
    }
    #[test]
    fn the_search_field_edits_like_a_field_and_ctrl_f_selects_its_text() {
        let (mut ui, mut cx, _) = compose_rig("find");
        chord(&mut ui, &mut cx, 'f', false);
        assert_eq!(ui.reader.focus(), Focus::Search);
        type_in(&mut ui, &mut cx, "needlex");
        press(&mut ui, &mut cx, 0xff08, false);
        assert_eq!(ui.reader.query(), Some("needle"));
        assert!(ui.reader.counter().unwrap().ends_with("of 2"));
        let find_of = |ui: &Ui| ready_of(ui).find.text();
        // The caret and a selection: Shift+Left twice selects "le", a typed letter replaces it.
        press(&mut ui, &mut cx, 0xff51, true);
        press(&mut ui, &mut cx, 0xff51, true);
        assert_eq!(ready_of(&ui).find.selected_text().as_deref(), Some("le"));
        type_in(&mut ui, &mut cx, "z");
        assert_eq!((find_of(&ui).as_str(), ui.reader.query()), ("needz", Some("needz")));
        assert!(ui.reader.counter().unwrap().ends_with("of 0"));
        let caret = |ui: &Ui| ready_of(ui).find.caret();
        press(&mut ui, &mut cx, 0xff50, false);
        assert_eq!(caret(&ui), rustam_edit::Pos::START, "Home");
        assert!(find(&ui.root, find_text_key()).is_some_and(|n| matches!(&n.kind, Kind::Leaf(Leaf::Text(s)) if s.caret.is_some_and(|c| c.span == 0 && c.at == 0 && c.color == ACCENT))), "the caret is drawn in the field, at its start");
        // Copy, cut, paste.
        chord(&mut ui, &mut cx, 'a', false);
        chord(&mut ui, &mut cx, 'c', false);
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "needz".to_string())]);
        chord(&mut ui, &mut cx, 'x', false);
        assert_eq!((find_of(&ui).as_str(), cx.take_copies().len()), ("", 1));
        chord(&mut ui, &mut cx, 'v', false);
        assert_eq!(cx.take_pastes(), vec![Board::Clipboard]);
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("needle\nsecond line".into()) }, &mut cx);
        assert_eq!((find_of(&ui).as_str(), ui.reader.query()), ("needle", Some("needle")), "the first line of the board");
        assert_eq!(value(&ui), "", "nothing went to the composer");
        // Enter and Shift+Enter go round the hits.
        let first = ui.reader.current_block();
        press(&mut ui, &mut cx, 0xff0d, false);
        assert_ne!(ui.reader.current_block(), first);
        press(&mut ui, &mut cx, 0xff0d, true);
        assert_eq!(ui.reader.current_block(), first);
        // The input method types into the field and stands at it.
        ui.event(InputEvent::Preedit { text: "ね".into(), cursor: Some((3, 3)) }, &mut cx);
        assert!(matches!(cx.take_ime(), Some(Some(_))), "the input method is at the field");
        ui.event(InputEvent::Commit("ね".into()), &mut cx);
        assert_eq!(find_of(&ui), "needleね");
        // Ctrl+F again from the text selects the field's text; Esc empties it and gives the keyboard to the text.
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        click(&mut ui, &mut cx, (f64::from(scroll.x + 40), f64::from(scroll.y + 40)));
        assert_eq!(ui.reader.focus(), Focus::Text);
        chord(&mut ui, &mut cx, 'f', false);
        assert_eq!((ui.reader.focus(), ready_of(&ui).find.selected_text().as_deref()), (Focus::Search, Some("needleね")));
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!((ui.reader.focus(), find_of(&ui).as_str(), ui.reader.query()), (Focus::Text, "", Some("")));
        assert!(!cx.take_quit());
        assert_eq!(cx.take_ime(), Some(None), "let go");
    }
    #[test]
    fn a_change_of_the_selection_marks_only_the_paragraphs_it_touches() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let id = ui.reader.paragraphs()[ui.reader.paragraphs().len() / 2];
        let _ = cx.take_marks(Rect::new(0, 0, 1405, 942));
        ui.reader.ready_mut().unwrap().chosen = Some((spot(id as usize, 0), spot(id as usize, 5)));
        ui.rebuild(&mut cx);
        let marks = cx.take_marks(Rect::new(0, 0, 1405, 942));
        let p = ui.laid.get(para_key(id)).unwrap().rect;
        assert!(!marks.is_empty());
        for m in &marks { assert!(m.x0 >= p.x && m.y0 >= p.y && m.x1 <= p.right() && m.y1 <= p.bottom(), "{m:?} is outside the paragraph {p:?}"); }
    }
    #[test]
    fn the_script_attaches_a_picture_file_with_its_thumbnail() {
        let list = crate::ui::parse_script("compose-attach /tmp/x y.png;compose-send").unwrap();
        assert!(matches!(&list[0], ScriptAction::ComposeAttach(p) if p == Path::new("/tmp/x y.png")) && matches!(list[1], ScriptAction::ComposeSend));
        let dir = folder("attach");
        let file = dir.join("shot.png");
        std::fs::write(&file, png(30, 60)).unwrap();
        let (mut ui, mut cx, _) = compose_rig("attach");
        ui.run_script(ScriptAction::ComposeAttach(file.clone()), &mut cx);
        assert_eq!((ui.reader.focus(), value(&ui)), (Focus::Compose, format!("@{} ", file.display())));
        assert_eq!(thumbs_of(&ui)[0].size, Some((18, 36)), "a box of 24×36, the picture inside it");
        assert!(composer_spans(&ui).iter().any(|s| s.image.is_some()), "the thumbnail is in the text");
        tidy(&dir);
    }
    #[test]
    fn the_scripts_selection_far_above_the_end_is_brought_on_the_screen_and_drawn() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        assert!(!laid(&ui, 0), "the reader stands at the end");
        let _ = cx.take_marks(Rect::new(0, 0, 1405, 942));
        let (marks, area) = ui.run_script(ScriptAction::ReaderSelect(3, 5), &mut cx);
        assert!(marks > 0 && area > 0, "the step changed the screen: {marks} {area}");
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        let chosen = ui.laid.get(para_key(0).child_text("chosen-box").child_number(0)).map(|i| i.rect);
        assert!(chosen.is_some_and(|r| r.y >= scroll.y && r.bottom() <= scroll.bottom()), "the selection is drawn inside the visible text: {chosen:?} in {scroll:?}");
    }
    #[test]
    fn escape_in_the_text_lets_the_selection_go_before_the_search_and_ctrl_a_selects_all_shown() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        ui.run_script(ScriptAction::ReaderSearch("needle".into()), &mut cx);
        ui.run_script(ScriptAction::ReaderSelect(1, 2), &mut cx);
        assert!(chosen_text(&ui).is_some() && ui.laid.get(para_key(0).child_text("chosen")).is_some());
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!((chosen_text(&ui), ui.reader.query()), (None, Some("needle")), "the first Esc: the selection goes, the search stays");
        assert!(ui.laid.get(para_key(0).child_text("chosen")).is_none(), "and its boxes");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!(ui.reader.query(), Some(""), "the second Esc: the search");
        assert!(!cx.take_quit());
        let _ = cx.take_copies();
        chord(&mut ui, &mut cx, 'a', false);
        let r = ready_of(&ui);
        let shown: Vec<String> = r.blocks.iter().filter(|b| b.role != Role::ToolResult).map(full_of).collect();
        let all = shown.join("\n\n");
        assert_eq!(chosen_text(&ui).as_deref(), Some(all.as_str()), "every paragraph shown, the hidden tool outputs left out");
        assert_eq!(cx.take_copies(), vec![(Board::Primary, all)], "the selection is the primary selection");
        let last = *ui.reader.paragraphs().last().unwrap();
        assert!(ui.laid.get(para_key(last).child_text("chosen")).is_some(), "drawn on the paragraphs on screen");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert!(chosen_text(&ui).is_none());
    }
}
