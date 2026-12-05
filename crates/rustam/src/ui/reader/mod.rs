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
//!
//! The modules are the owners: `host` (the open reader, the readings, the kept tabs), `page` (the read conversation: its
//! paragraphs, the pager, the search, the nodes), `select` (the selection of the text), `field` (the pointer in a field of
//! one editor), `compose` (the composer), `attach` (pasted pictures and thumbnails), `glue` (what `Ui` does with the reader).
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration as Interval, Instant, SystemTime};
use crate::i18n::tr_key;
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
use super::text::{self, MeasureCache, TextMeasure};
use super::view::{READER_SCROLL, ViewState, dimmed};
use super::widgets::{fill, fixed, panel, text as text_node, text_button};
use crate::wl::input::{InputEvent, Modifiers};
// The window's modules the reader's own name by `super::` (`caret::ime_area`, `icons::decode_picture`, …).
use super::{PointerStep, caret, icons, theme_icons};

mod attach;
mod compose;
pub(in crate::ui) mod field;
mod glue;
mod host;
mod page;
mod select;
#[cfg(test)]
mod testing;
use self::{attach::*, compose::*, field::*, host::*, page::*, select::*};
pub(super) use self::{attach::Thumbs, compose::Focus, host::Host};
pub(super) use self::page::least_row as bar_least_row;
pub(super) use self::attach::{TermPictures, paste_dir};
// The gallery's pictures are decoded and scaled as the composer's thumbnails are (`gallery.rs`).
pub(super) use self::attach::{fit_in, is_image_file, shrink, thumbable};
pub(super) use self::field::{FieldPointer, Press, ViewPointer, field_pos, view_spot};
pub(super) use self::select::{EDGE_STEP, display_rows, range_boxes, spot_in};
// The read-only selection of a panel's texts finds its places and clicks as the conversation's (`read_select.rs`).
pub(super) use self::select::{CLICK_SLOP, MULTI_CLICK, word_at};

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
/// The clear icon at the right end of the search field, shown while it holds text (a GTK search entry's).
pub fn find_clear_key() -> Key { Key::from_text("reader-find-clear") }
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
const SEND_H: f32 = 32.0;
const COMPOSE_GAP: f32 = 8.0;
/// The hint of the composer of a stored conversation: Send starts a session that resumes it.
const HINT: &str = tr_key("Message — sending resumes this session");
/// The hint when a tab of this window runs the conversation: Send puts the text into that session's input box.
const HINT_RUNNING: &str = tr_key("Message — goes to the running session's input");
const TEXT_SIZE: f32 = 13.0;
pub(in crate::ui) const CLEAR: Color = Color { r: 0, g: 0, b: 0, a: 0 };

/// Why the reader cannot go to a message of the chat panel: it shows no thinking, or its text has no such message (the
/// chat follows the file, the reader read it before the message came).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotShown { Thinking, NotRead }

/// The result of one reading: the number of its request (`Reading::ask`), and the conversation or the error text.
pub type Done = (u64, Result<Read, String>);

/// The path the sample model (`--sample`) gives its conversation: it is made in memory, no file is read.
pub fn sample_path() -> PathBuf { PathBuf::from("/rustam-sample/transcript.jsonl") }
/// The transcript of the sample's saved conversation: a real file named by `RUSTAM_SAMPLE_TRANSCRIPT` (the rig measures the
/// reader on a big conversation with it), otherwise the one made in memory.
pub fn sample_conversation_path() -> PathBuf { std::env::var_os("RUSTAM_SAMPLE_TRANSCRIPT").map_or_else(sample_path, PathBuf::from) }
/// The session behind the sample's terminal tab: a live session named by `RUSTAM_SAMPLE_TAB` (the rig measures a terminal with
/// the Chat panel beside it with it: the tab's conversation is `sample_conversation_path`), otherwise "sample-tab", which no
/// session has.
pub fn sample_tab_session() -> String {
    std::env::var("RUSTAM_SAMPLE_TAB").ok().filter(|id| rustam_proto::names::valid_id(id)).unwrap_or_else(|| "sample-tab".into())
}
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
            // One tall answer (a long list, as real ones have): the view can stand deep inside a paragraph.
            Role::Assistant if i % 60 == 1 => (0..90).fold(format!("Sample answer {i}, a long list:"), |text, k| format!("{text}\n- item {k} of the list in the sample answer {i}")),
            // One answer with Markdown the panel and the reader show: italic words and a table.
            Role::Assistant if i == 4 => "Sample answer 4 with *italic words*, **bold words** and ***both***.\n\n| name | shows |\n|---|---|\n| reader | *italic* words |\n| chat | a table row |".to_owned(),
            _ => format!("Sample answer {i}. {}", "This is a longer paragraph of the sample conversation, made to wrap over several lines of the work area. ".repeat(1 + (i % 4) as usize)),
        };
        Block { role, time: Some(now - Duration::minutes(300 - i64::from(i))), text }
    }).collect::<Vec<_>>();
    // The end of a conversation renamed with `/rename`, with a shell line, closed with `/exit`: the records Claude Code
    // writes for them, read by the reader's own rule (`transcript::read_from`) — a command is the owner's line, its
    // output `Output`, the caveat and a record without content are not shown.
    let mut blocks = blocks;
    let mut tail = transcript::read_from(SAMPLE_TAIL.join("\n").as_bytes(), usize::MAX).map(|t| t.blocks).unwrap_or_default();
    for block in &mut tail { block.time = Some(now); }
    blocks.extend(tail);
    Transcript { blocks, previous: None, truncated: false, total_lines: 300 + SAMPLE_TAIL.len() }
}
/// The records of the sample conversation's end, in the forms Claude Code writes them.
const SAMPLE_TAIL: [&str; 11] = [
    r#"{"type":"user","message":{"role":"user","content":"Read this log:\n<pasted_content id=\"p1\">sample log line one\nsample log line two</pasted_content>"}}"#,
    r#"{"type":"system","subtype":"local_command","level":"info","isMeta":false,"content":"<command-name>/compact</command-name>\n            <command-message>compact</command-message>\n            <command-args></command-args>"}"#,
    r#"{"type":"system","subtype":"local_command","level":"info","isMeta":false,"content":"<local-command-stdout>\u001b[2mCompacted (ctrl+o to see full summary)\u001b[22m</local-command-stdout>"}"#,
    r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"<local-command-caveat>Caveat: The messages below were generated by the user while running local commands. DO NOT respond to these messages or otherwise consider them in your response unless the user explicitly asks you to.</local-command-caveat>"}}"#,
    r#"{"type":"system","subtype":"local_command","level":"info","isMeta":false,"content":"<command-name>/rename</command-name>\n            <command-message>rename</command-message>\n            <command-args>sample-renamed</command-args>"}"#,
    r#"{"type":"system","subtype":"local_command","level":"info","isMeta":false,"content":"<local-command-stdout>Session renamed to: sample-renamed</local-command-stdout>"}"#,
    r#"{"type":"user","message":{"role":"user","content":"<bash-input>echo sample</bash-input>"}}"#,
    r#"{"type":"user","message":{"role":"user","content":"<bash-stdout>sample</bash-stdout><bash-stderr></bash-stderr>"}}"#,
    r#"{"type":"user","message":{"role":"user","content":"<command-name>/exit</command-name>\n            <command-message>exit</command-message>\n            <command-args></command-args>"}}"#,
    r#"{"type":"user","message":{"role":"user","content":"<local-command-stdout>See ya!</local-command-stdout>"}}"#,
    r#"{"type":"system","subtype":"turn_duration","durationMs":1200,"isMeta":false}"#,
];

fn px(logical: f32, scale: u32) -> i32 { logical_px(logical, scale) }
fn logical(device: i32, scale: u32) -> f32 { device as f32 * 120.0 / scale.max(1) as f32 }

/// A box under the text, device pixels inside the paragraph, and whether it is the current hit.
type Box4 = (i32, i32, i32, i32, bool);
