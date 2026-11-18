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
//! - what is not here: pasted pictures and their thumbnails.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;
use calloop::{LoopHandle, channel};
use chrono::{Duration, Local, Utc};
use rustam_data::store::transcript::{self, Block, Role, Transcript};
use rustam_edit::{Editor, Move, Pos};
use rustam_pager::{Hit, Item, Pager};
use rustam_tree::{Align, Behave, Color, Cursor, Edges, Fills, Flex, Key, Kind, Leaf, Measure, Node, Offset, ScrollAxis, ScrollSpec, Span, Stroke, TextSpec, Point, logical_px};
use crate::app::{Board, Cx, ImeArea, Pasted, Rect};
use crate::panel_render::text::TextStyle;
use crate::wl::Win;
use super::Ui;
use super::menu::{Act, Target};
use super::overview::{CARET, edit_spans_with, offset as text_offset};
use super::text::{self, MeasureCache, TextMeasure, rgba};
use super::view::{READER_SCROLL, ViewState, dimmed};
use super::widgets::{ACCENT, MUTED, fill, fixed, panel, text as text_node, text_button};
use crate::wl::input::{InputEvent, Modifiers};

/// The key of the "Tool output" switch in the reader's bar.
pub const READER_TOOLS: &str = "reader-tools";
/// The box of the composer (a click on it gives it the keyboard), its scrolling text and its "Send" button.
pub fn compose_field_key() -> Key { Key::from_text("reader-compose") }
pub fn compose_scroll_key() -> Key { Key::from_text("reader-compose-scroll") }
pub fn compose_send_key() -> Key { Key::from_text("reader-compose-send") }
pub fn find_key() -> Key { Key::from_text("reader-find") }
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

/// The result of one reading: the row it was made for, and the conversation or the error text.
pub type Done = (u64, Result<Transcript, String>);

/// The path the sample model (`--sample`) gives its conversation: it is made in memory, no file is read.
pub fn sample_path() -> PathBuf { PathBuf::from("/rustam-sample/transcript.jsonl") }
/// A conversation of 300 blocks, made in memory.
pub fn sample_transcript() -> Transcript {
    let now = Utc::now();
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
    match role { Role::User => rgba(27, 167, 233), Role::Assistant => rgba(216, 216, 216), _ => rgba(138, 138, 138) }
}
/// The text of a paragraph: the label line (role and local time; none for a tool call) and the text. The second
/// number is where the text begins in the joined string (what the hits count from).
fn spec_of(block: &Block, zoom: f32) -> (TextSpec, usize) {
    let mut spans = Vec::new();
    let mut body_at = 0;
    if let Some(name) = name_of(block.role) {
        let label = block.time.map_or_else(|| name.to_string(), |t| format!("{name} · {}", t.with_timezone(&Local).format("%H:%M")));
        let line = format!("{label}\n");
        body_at = line.len();
        spans.push(Span { text: line, color: label_color(block.role), size: 12.0 * zoom, weight: 700, italic: false, image: None });
    }
    let (color, size) = match block.role {
        Role::User => (rgba(230, 238, 243), 13.0),
        Role::Assistant => (rgba(216, 216, 216), 13.0),
        Role::ToolResult => (rgba(138, 138, 138), 12.0),
        _ => (rgba(138, 138, 138), 13.0),
    };
    spans.push(Span { text: block.text.clone(), color, size: size * zoom, weight: 400, italic: matches!(block.role, Role::System | Role::Summary), image: None });
    (TextSpec { spans, wrap: true, ellipsis: false, selectable: false }, body_at)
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
/// The boxes of the hits `hits` of one paragraph: where the text of each lies, from the same layout the painter makes.
fn hit_boxes(spec: &TextSpec, body_at: usize, (width, scale): (i32, u32), cx: &Cx, hits: &[Hit], (first, current): (usize, Option<usize>)) -> Vec<Box4> {
    let measure = |s: &str, st: &TextStyle| cx.measure_text(s, st);
    let lines = text::layout(spec, Some(width), scale, measure);
    let full: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
    let mut out = Vec::new();
    for (k, hit) in hits.iter().enumerate() {
        let (start, end) = (hit.start + body_at, hit.end + body_at);
        let mut at = 0;
        for piece in &lines.pieces {
            while full[at..].starts_with('\n') { at += 1; }
            let (from, to) = (at, at + piece.text.len());
            at = to;
            let (a, b) = (start.max(from), end.min(to));
            if a >= b { continue; }
            let st = text::style(&piece.span, 1.0);
            let (Some(head), Some(upto)) = (piece.text.get(..a - from), piece.text.get(..b - from)) else { continue };
            let x0 = measure(head, &st).w as i32;
            let x1 = measure(upto, &st).w as i32;
            let height = measure("Mg", &st).h as i32;
            out.push((piece.x + x0, piece.y, (x1 - x0).max(1), height.max(1), current == Some(first + k)));
        }
    }
    out
}

/// One paragraph in the tree.
struct Para { id: u64, spec: TextSpec, height: i32, boxes: Vec<Box4> }
/// What is in the tree now: the paragraphs of the window and the room before and after them.
#[derive(Default)]
struct Frame { scale: u32, first_y: i64, total: i64, paras: Vec<Para> }

struct Ready {
    blocks: Vec<Block>,
    truncated: bool,
    total_lines: usize,
    /// "Tool output" is shown. Off at the opening, as in the old hub.
    tools: bool,
    /// The blocks that are paragraphs now (indices into `blocks`).
    shown: Vec<usize>,
    pager: Pager,
    /// The search text; the pager holds its hits.
    query: String,
    /// What the pager was made for (0: not yet).
    scale: u32,
    width: i32,
    viewport: i32,
    /// The reader has just been opened: the first layout puts it at the end of the conversation.
    to_end: bool,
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
    fn new(t: Transcript, zoom: f32) -> Self {
        let mut ready = Self { blocks: t.blocks, truncated: t.truncated, total_lines: t.total_lines, tools: false, shown: Vec::new(), pager: Pager::new(0, 0), query: String::new(), scale: 0, width: 0, viewport: 0, to_end: true, frame: Frame::default(), previous: t.previous, zoom, measured: 0 };
        ready.reshow();
        ready
    }
    /// The same file, read again: the paragraphs are the new ones, the switch and the search stay, the first visible paragraph stays
    /// where it is on the screen, and a reader that was at the end stays at the end.
    fn update(&mut self, t: Transcript) {
        let at_end = self.viewport > 0 && self.pager.at_end(self.viewport);
        self.blocks = t.blocks; self.truncated = t.truncated; self.total_lines = t.total_lines; self.previous = t.previous;
        self.reshow();
        if at_end { self.pager.scroll_to_end(self.viewport); }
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
        let (blocks, zoom) = (&self.blocks, self.zoom);
        let mut measure = |item: &Item, w: i32| m.text(&spec_of(&blocks[item.id as usize], zoom).0, Some(w), scale).h;
        self.pager.reveal_hit(hit, self.viewport, &mut measure);
    }
    fn counter(&self) -> String { format!("{} из {}", self.pager.current_hit().map_or(0, |c| c + 1), self.pager.hits().len()) }
    /// Everything that depends on the window: scale, width, the position, the paragraphs of the view.
    fn prepare(&mut self, state: &mut ViewState, cx: &Cx, cache: &MeasureCache, composer: i32, zoom: f32) {
        let scale = state.scale120.max(1);
        if self.scale != scale {
            self.scale = scale;
            self.pager = Pager::new(px(ESTIMATE, scale), px(GAP, scale));
            self.width = 0; self.to_end = true;
            self.reshow();
        }
        if self.zoom != zoom {
            // A text of another size has other heights at the same width: the pager forgets them and keeps the first visible paragraph.
            self.zoom = zoom;
            self.pager.forget_heights();
        }
        let width = (state.work_width_px() - 2 * px(PAD, scale)).max(1);
        if width != self.width { self.width = width; self.pager.set_width(width); }
        let note = if self.truncated { px(NOTE, scale) } else { 0 };
        let viewport = (state.viewport.h - px(BAR + HEAD, scale) - note - composer).max(1);
        self.viewport = viewport;
        if std::mem::take(&mut self.to_end) { self.pager.scroll_to_end(viewport); }
        let m = TextMeasure::new(cx, cache);
        let (blocks, mut asked) = (&self.blocks, 0u64);
        let mut measure = |item: &Item, w: i32| { asked += 1; m.text(&spec_of(&blocks[item.id as usize], zoom).0, Some(w), scale).h };
        let window = self.pager.window(viewport, px(MARGIN, scale), &mut measure);
        self.measured += asked;
        state.tree.scroll.insert(READER_SCROLL, Offset { x: 0, y: i32::try_from(window.offset).unwrap_or(i32::MAX) });
        let current = self.pager.current_hit();
        let paras = window.items.iter().map(|p| {
            let item = self.pager.item(p.index);
            let (spec, body_at) = spec_of(&self.blocks[item.id as usize], zoom);
            let hits = self.pager.hits_in(p.index);
            let first = self.pager.hits().partition_point(|h| h.item < p.index);
            let boxes = if hits.is_empty() { Vec::new() } else { hit_boxes(&spec, body_at, (width, scale), cx, hits, (first, current)) };
            Para { id: item.id, spec, height: p.height, boxes }
        }).collect();
        self.frame = Frame { scale, first_y: window.items.first().map_or(0, |p| p.y), total: window.total, paras };
    }
}

enum Body { Loading, Failed(String), Ready(Box<Ready>) }

/// What has the keyboard in the reader: one field at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus { #[default] Text, Search, Compose }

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
}
impl Composer {
    fn new() -> Self { Self { editor: Editor::new(), sending: false, top: 0, seen: (u64::MAX, Pos::START), box_h: FIELD_MIN, zoom: 1.0, caret_y: 0, line_h: 0 } }
    fn wrapped(spans: Vec<Span>) -> TextSpec { TextSpec { spans, wrap: true, ellipsis: false, selectable: false } }
    fn plain(text: String, size: f32) -> Vec<Span> { vec![Span { text, color: super::overview::TEXT, size, weight: 400, italic: false, image: None }] }
    /// Measure the field for this window: the height of the box, the scroll that keeps the caret in view and the caret's line.
    /// Returns the height of the whole composer, device pixels.
    fn fit(&mut self, state: &mut ViewState, m: &dyn Measure) -> i32 {
        let scale = state.scale120.max(1);
        let width = (state.work_width_px() - px(2.0 * PAD + SEND_W + COMPOSE_GAP + 2.0 * FIELD_PAD_X, scale)).max(1);
        let size = TEXT_SIZE * self.zoom;
        let total = m.text(&Self::wrapped(edit_spans_with(&self.editor, size, CLEAR)), Some(width), scale).h;
        self.box_h = (logical(total, scale) + 2.0 * FIELD_PAD_Y).clamp(FIELD_MIN, FIELD_MAX);
        let visible = (px(self.box_h, scale) - px(2.0 * FIELD_PAD_Y, scale)).max(1);
        let lines = self.editor.lines();
        let full = lines.join("\n");
        let at = text_offset(lines, self.editor.caret()).min(full.len());
        let mut head = full[..at].to_string();
        if let Some((preview, _)) = self.editor.preedit() { head.push_str(preview); }
        head.push_str(CARET);
        let caret_bottom = m.text(&Self::wrapped(Self::plain(head, size)), Some(width), scale).h;
        self.line_h = m.text(&Self::wrapped(Self::plain("Mg".into(), size)), Some(width), scale).h.max(1);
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
    fn sendable(&self) -> Option<String> { Some(self.editor.text().trim().to_owned()).filter(|t| !t.is_empty()) }
    fn clear(&mut self) { self.editor.set_text(""); self.sending = false; self.top = 0; }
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
            0xff63 if shift => cx.paste(Board::Clipboard),
            _ if ctrl && unshifted == 0x61 => e.select_all(),
            _ if ctrl && unshifted == 0x7a => { if shift { e.redo(); } else { e.undo(); } }
            _ if ctrl && unshifted == 0x79 => { e.redo(); }
            _ if ctrl && unshifted == 0x76 => cx.paste(Board::Clipboard),
            _ if ctrl && unshifted == 0x63 => { if let Some(text) = e.selected_text() { cx.copy(Board::Clipboard, text); } }
            _ if ctrl && unshifted == 0x78 => { if let Some(text) = e.cut() { cx.copy(Board::Clipboard, text); } }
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

/// A reading that has been asked for and is not answered: the file, and what it looked like when the reading was asked.
struct Reading { path: PathBuf, stamp: Option<Stamp> }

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

/// The reader of the window: at most one conversation open, and the way its reading comes to the loop.
#[derive(Default)]
pub struct Host {
    open: Option<Reader>,
    inbox: Rc<RefCell<VecDeque<Done>>>,
    tx: Option<channel::Sender<Done>>,
    /// The input method was asked to stand at the composer's caret (and has to be let go when the composer loses the keyboard).
    ime_on: Cell<bool>,
    /// The font zoom, one for every reader of the window.
    zoom: Zoom,
    /// The readings asked for, as (row, file), and the file stamps as the test gives them (no file is looked at when it is set).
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
    }
    /// The reader follows `want`: the same row keeps its reader (and reads nothing again); another row, or none, replaces it.
    /// True when the open reader changed.
    pub fn sync(&mut self, want: Option<(u64, &Path)>) -> bool {
        if self.open.as_ref().map(|r| r.row) == want.map(|w| w.0) { return false; }
        self.open = want.map(|(row, path)| Reader { row, body: Body::Loading, focus: Focus::Text, compose: Composer::new(), origin: path.to_path_buf(), shown: path.to_path_buf(), stamp: None, reading: None });
        if let Some((_, path)) = want { self.request(path.to_path_buf()); }
        true
    }
    /// The stamp of a file: looked at on disk (the test gives its own).
    fn stamp_of(&self, path: &Path) -> Option<Stamp> {
        #[cfg(test)]
        if let Some(fake) = &self.fake_stat { return fake(path); }
        stat(path)
    }
    /// Ask for the reading of `path` for the open row: its stamp is taken now, before the file is read, so a change during the reading
    /// is seen by the next "Refresh". The reading is made on one worker thread that ends with it; the sample conversation is made at once.
    fn request(&mut self, path: PathBuf) {
        let stamp = self.stamp_of(&path);
        let Some(reader) = self.open.as_mut() else { return };
        let row = reader.row;
        reader.reading = Some(Reading { path: path.clone(), stamp });
        #[cfg(test)]
        self.asked.push((row, path.clone()));
        if path == sample_path() { self.finish(row, Ok(sample_transcript())); return; }
        // Without a loop (a test, a window not attached yet) the row waits for `finish`.
        if let Some(tx) = self.tx.clone() {
            std::thread::spawn(move || {
                let result = std::panic::catch_unwind(|| transcript::read(&path, LIMIT).map_err(|e| e.to_string())).unwrap_or_else(|_| Err("worker panicked".into()));
                let _ = tx.send((row, result));
            });
        }
    }
    /// A reading is done: it is shown when its row is still the open one and it was waiting for one. The same file read again keeps
    /// the place of the reader; another file (the previous transcript) opens as a reader of its own, at its end.
    pub fn finish(&mut self, row: u64, result: Result<Transcript, String>) -> bool {
        let waiting = self.open.as_ref().filter(|r| r.row == row && (matches!(r.body, Body::Loading) || r.reading.is_some()));
        let Some(path) = waiting.map(|r| r.reading.as_ref().map_or_else(|| r.shown.clone(), |g| g.path.clone())) else { return false };
        let result = result.map(|mut t| { t.previous = t.previous.take().filter(|p| *p != path && self.stamp_of(p).is_some()); t });
        let zoom = self.zoom.0;
        let Some(reader) = self.open.as_mut() else { return false };
        if let Some(reading) = reader.reading.take() { reader.stamp = reading.stamp; }
        let same = reader.shown == path;
        reader.shown = path;
        match result {
            Ok(t) => if let (true, Body::Ready(ready)) = (same, &mut reader.body) { ready.update(t); } else { reader.body = Body::Ready(Box::new(Ready::new(t, zoom))); },
            Err(e) => reader.body = Body::Failed(e),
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
            let Some((row, result)) = done else { break };
            changed |= self.finish(row, result);
        }
        changed
    }
    #[cfg(test)]
    fn ready(&self) -> Option<&Ready> { match &self.open { Some(Reader { body: Body::Ready(r), .. }) => Some(r), _ => None } }
    fn ready_mut(&mut self) -> Option<&mut Ready> { match &mut self.open { Some(Reader { body: Body::Ready(r), .. }) => Some(r), _ => None } }
    #[cfg(test)]
    pub fn is_ready(&self) -> bool { self.ready().is_some() }
    /// The row of the open reader.
    pub fn row(&self) -> Option<u64> { self.open.as_ref().map(|r| r.row) }
    /// Before every layout: the paragraphs of the view and the scroll offset of the tree.
    pub fn prepare(&mut self, state: &mut ViewState, cx: &Cx, cache: &MeasureCache) {
        let zoom = self.zoom.0;
        let Some(reader) = self.open.as_mut() else { return };
        reader.compose.zoom = zoom;
        let composer = reader.compose.fit(state, &TextMeasure::new(cx, cache));
        if let Body::Ready(ready) = &mut reader.body { ready.prepare(state, cx, cache, composer, zoom); }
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
    /// The board's answer to a paste. `Some(message)` is what to tell the owner.
    pub fn compose_paste(&mut self, content: &Pasted) -> Option<&'static str> {
        let editor = &mut self.open.as_mut().filter(|r| r.focus == Focus::Compose)?.compose.editor;
        match content {
            Pasted::Text(t) => editor.insert(&t.replace("\r\n", "\n")),
            Pasted::Files(files) => editor.insert(&files.iter().map(|f| shell_quote(f)).collect::<Vec<_>>().join(" ")),
            Pasted::Image => return Some("Pasting images is not available yet"),
            Pasted::Empty => {}
        }
        None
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
    /// The session of the message came up: the field is empty.
    pub fn compose_done(&mut self) { if let Some(reader) = self.open.as_mut().filter(|r| r.compose.sending) { reader.compose.clear(); } }
    /// The start failed: the text stays and can be sent again.
    pub fn compose_failed(&mut self) { if let Some(reader) = self.open.as_mut() { reader.compose.sending = false; } }
    #[cfg(test)]
    pub fn compose_value(&self) -> Option<String> { self.open.as_ref().map(|r| r.compose.editor.text()) }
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
    /// A key for the search field. True when the reader took it.
    pub fn key(&mut self, keysym: u32, typed: Option<&str>, shift: bool, m: &dyn Measure, scale: u32) -> bool {
        let Some(Reader { body: Body::Ready(ready), focus, .. }) = self.open.as_mut().filter(|r| r.focus != Focus::Compose) else { return false };
        match keysym {
            // Esc: the search field gives the keyboard back to the text (and its text goes); in the text it clears what was found.
            0xff1b => {
                if ready.query.is_empty() && *focus != Focus::Search { return false; }
                if !ready.query.is_empty() { ready.query.clear(); ready.pager.search("", false); }
                *focus = Focus::Text;
                true
            }
            0xff08 => { if ready.query.pop().is_none() { return false; } ready.research(m, scale); true }
            0xff0d | 0xff8d => { if ready.query.is_empty() { return false; } ready.step(if shift { -1 } else { 1 }, m, scale); true }
            _ => match typed.filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) {
                Some(t) => { *focus = Focus::Search; ready.query.push_str(t); ready.research(m, scale); true }
                None => false,
            },
        }
    }
    /// The script's `reader-search TEXT`.
    pub fn search(&mut self, query: &str, m: &dyn Measure, scale: u32) -> bool {
        let Some(ready) = self.ready_mut() else { return false };
        ready.query = query.to_string();
        if query.is_empty() { ready.pager.search("", false); } else { ready.research(m, scale); }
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
        let (query, counter, tools, note) = match &reader.body {
            Body::Ready(r) => (r.query.as_str(), (!r.query.is_empty()).then(|| r.counter()), r.tools, r.truncated.then(|| format!("Showing the first {} blocks of {} lines", spaced(LIMIT), r.total_lines))),
            _ => ("", None, false, None),
        };
        let ready = match &reader.body { Body::Ready(r) => Some(&**r), _ => None };
        let controls = Controls { query, counter, tools, searching: reader.focus == Focus::Search, previous: ready.is_some_and(|r| r.previous.is_some()), resumable: head.is_some_and(|h| h.resumable), ready: ready.is_some() };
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
struct Controls<'a> { query: &'a str, counter: Option<String>, tools: bool, searching: bool, previous: bool, resumable: bool, ready: bool }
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
    n.children.push(text_node(Key::from_text("reader-title"), head.title.clone(), rgba(230, 238, 243), 15.0, true));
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
    button.behave = Behave { hover: true, click: true, selected, cursor: Cursor::Hand, ..Behave::default() };
    button.children.push(text_node(key.child_text("label"), label, rgba(225, 235, 240), 12.0, false));
    if works { button } else { dimmed(button) }
}
fn bar(c: &Controls) -> Node {
    let mut n = Node::new(Key::from_text("reader-bar"), Kind::Row);
    n.size.w = fill(); n.size.h = fixed(BAR);
    n.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
    n.style.padding = Edges { left: PAD, top: 6.0, right: PAD, bottom: 6.0 };
    let (query, counter, searching) = (c.query, c.counter.clone(), c.searching);
    n.children.push(button(resume_key(), "Resume", 72.0, false, c.resumable));
    n.children.push(button(refresh_key(), "Refresh", 72.0, false, true));
    if c.previous { n.children.push(button(previous_key(), "Previous transcript", 150.0, false, true)); }
    n.children.push(button(Key::from_text(READER_TOOLS), "Tool output", 112.0, c.tools, true));
    n.children.push(button(top_key(), "To start", 80.0, false, c.ready));
    let mut field = Node::new(find_key(), Kind::Row);
    field.size.w = fill(); field.size.h = fixed(32.0);
    field.flex.align = Align::Center;
    field.style.radius = 5.0; field.style.padding.left = 8.0;
    field.style.fill = Some(Fills { normal: rgba(23, 27, 31), hover: None, pressed: None, disabled: None, selected: None });
    if searching { field.style.stroke = Some(Stroke { color: ACCENT, width: 2.0 }); }
    let (shown, color) = if query.is_empty() { ("Type to find".to_string(), MUTED) } else { (query.to_string(), rgba(230, 238, 243)) };
    field.children.push(text_node(Key::from_text("reader-find-text"), shown, color, 12.0, true));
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
    field.behave = Behave { click: true, ..Behave::default() };
    let size = TEXT_SIZE * c.zoom;
    if c.editor.is_empty() && c.editor.preedit().is_none() { field.children.push(text_node(Key::from_text("reader-compose-hint"), HINT, MUTED, size, true)); }
    let mut body = Node::new(Key::from_text("reader-compose-text"), Kind::Leaf(Leaf::Text(Composer::wrapped(edit_spans_with(&c.editor, size, if focused { ACCENT } else { CLEAR })))));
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
    let key = Key::from_text("para").child_number(para.id);
    let mut n = Node::new(key, Kind::Stack);
    n.size.w = fill(); n.size.h = fixed(logical(para.height + gap, scale));
    n.style.padding.bottom = logical(gap, scale);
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
        if !self.reader.is_open() { return false; }
        let composing = self.reader.focus() == Focus::Compose;
        let used = match ev {
            InputEvent::Key { keysym, unshifted, base, mods, text, pressed: true, .. } => {
                if let Some(dir) = zoom_chord(&[*keysym, *unshifted, *base], *mods) { self.reader.zoom(dir); true }
                else if mods.ctrl && !mods.alt && !mods.logo && *unshifted == 0x66 { self.reader.set_focus(Focus::Search); true }
                else if composing {
                    match self.reader.compose_key(*keysym, *unshifted, *mods, text.as_deref(), cx) {
                        Compose::Ignored => false,
                        Compose::Edited => true,
                        Compose::Send => { self.reader_send(cx); true }
                    }
                } else if mods.ctrl || mods.alt || mods.logo { false }
                else {
                    let m = TextMeasure::new(cx, &self.measures);
                    self.reader.key(*keysym, text.as_deref(), mods.shift, &m, self.state.scale120)
                }
            }
            InputEvent::Pasted { content, .. } if composing => {
                if let Some(why) = self.reader.compose_paste(content) { self.toast_error(why, cx); }
                true
            }
            InputEvent::Preedit { text, cursor } if composing => self.reader.compose_preedit(text, *cursor),
            InputEvent::Commit(t) if composing => self.reader.compose_commit(t),
            InputEvent::PointerButton { x, y, button: 0x110, pressed: true } => {
                let hit = rustam_tree::hit(&self.laid, self.point(*x, *y));
                // The field clicked gets the keyboard from its own click (`reader_click`); a press elsewhere takes it away.
                let moved = if hit.contains(&find_key()) { self.reader.set_focus(Focus::Search) }
                    else if composing && !hit.contains(&compose_field_key()) && !hit.contains(&compose_send_key()) { self.reader.set_focus(Focus::Text) }
                    else { false };
                if moved { self.rebuild(cx); }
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
        if self.link.is_waiting() { return false; }
        let Some(text) = self.reader.compose_text() else { return false };
        let Some(row) = self.reader.row() else { return false };
        let Some((project_id, conversation)) = self.model.sessions.iter().find(|s| s.id == row).and_then(|s| s.claude.clone().map(|c| (s.project_id, c))) else {
            self.toast_error("This conversation has no id to resume", cx);
            return true;
        };
        let Some((dir, name)) = self.project_dir(project_id) else { self.toast_error("The project has no folder", cx); return true };
        self.launch_program(vec![self.settings.claude_bin.clone()], dir, project_id, &name, None, Some(conversation), None, false, Some(text));
        if self.link.is_waiting() { self.reader.compose_sent(); } else {
            let why = self.state.note.clone().unwrap_or_else(|| "the session was not started".to_owned());
            self.toast_error(why, cx);
        }
        true
    }
    /// The start of the message's session failed: the text stays; the owner is told.
    pub(super) fn reader_start_failed(&mut self, cx: &mut Cx) {
        self.reader.compose_failed();
        if let Some(why) = self.state.note.clone() { self.toast_error(why, cx); }
    }
    /// After every layout: the input method stands at the composer's caret while it has the keyboard, and is let go when it has not.
    pub(super) fn reader_ime(&mut self, cx: &mut Cx) {
        let wanted = self.reader.focus() == Focus::Compose && self.dialog.is_none() && self.menu.is_none();
        let field = self.laid.get(compose_field_key()).map(|f| f.rect);
        match (wanted, field, self.reader.open.as_ref()) {
            (true, Some(rect), Some(reader)) => {
                let scale = self.state.scale120;
                let left = rect.x + px(FIELD_PAD_X, scale);
                let top = rect.y + px(FIELD_PAD_Y, scale) + reader.compose.caret_y;
                cx.ime(Some(ImeArea { rect: Rect::new(left, top, left + 1, top + reader.compose.line_h.max(1)) }));
                self.reader.ime_on.set(true);
            }
            _ => if self.reader.ime_on.replace(false) { cx.ime(None); },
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
        assert!(ui.reader.counter().unwrap().ends_with("из 2"));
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
        assert!(ui.reader.counter().unwrap().ends_with("из 2"));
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
        assert!(cx.take_quit(), "Esc with an empty search is what it was");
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
        ui.link.hooks.trust = Box::new(|_| Ok(true));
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
    fn a_paste_of_files_gives_quoted_paths_an_image_a_message_and_the_editing_keys_work() {
        let (mut ui, mut cx, _) = compose_rig("paste");
        into_composer(&mut ui, &mut cx);
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Files(vec!["/tmp/a b.png".into(), "/tmp/c.txt".into()]) }, &mut cx);
        assert_eq!(value(&ui), "'/tmp/a b.png' /tmp/c.txt");
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Image }, &mut cx);
        assert_eq!(ui.toasts.current(), Some(("Pasting images is not available yet", true)));
        assert_eq!(value(&ui), "'/tmp/a b.png' /tmp/c.txt");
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
        assert_eq!(cx.take_pastes(), vec![Board::Clipboard]);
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
}
