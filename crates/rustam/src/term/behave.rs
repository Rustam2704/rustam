//! What the old hub's terminal does on top of drawing it: its key chords, mouse selection, the three kinds of paste,
//! Ctrl+click on a link or path, and the input box of Claude Code. Translated rule by rule from
//! `claude-hub/app/src/ui/terminal.rs`; the line of the original is in each comment.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustam_inputbox::{self as inputbox, LaidRow, SelectBox};
use rustam_keys::MouseMode;
use rustam_openpath::Target;
use rustam_term::{RowChar, SelectKind};
use rustam_tree::{Cursor, RectPx};

use super::input::cell_at;
use super::open::{Answer, Job, Opener, PathText, Search};
use super::{Pane, PaneState, Pending, glyphs_at};
use crate::app::{Board, Cx, Pasted};
use crate::i18n::tr_key;
use crate::wl::input::InputEvent;

/// What kitty sends for Shift+Enter: Claude Code treats it as a newline. (original :9)
const SHIFT_ENTER: &[u8] = b"\x1b\r";
/// Ctrl+Enter is "send now" in Claude Code: the kitty-protocol form. (original :11)
const CTRL_ENTER: &[u8] = b"\x1b[13;5u";
/// Ctrl+Z is undo (Ctrl+_), never a job suspend: no Ctrl+Z chord may reach the program. (original :16)
const CTRL_UNDERSCORE: &[u8] = b"\x1f";
/// Ctrl+Backspace: Claude Code's "delete word backward". (original :19)
const CTRL_W: &[u8] = b"\x17";
/// xterm-style Ctrl+Delete: Claude Code deletes the word after the cursor. (original :21)
const CTRL_DELETE: &[u8] = b"\x1b[3;5~";
const CTRL_A: &[u8] = b"\x01";
/// How many rows on each side of the clicked line may hold more of a path the program wrapped itself.
const GLUE_ROWS: usize = 4;
/// How many words on each side of the clicked one may belong to a name with blanks in it.
const SPACED_WORDS: usize = 3;
/// What open-path opens without looking for a file: no file says whether a glued reading of such a word is right.
const WEB_WORDS: [&str; 3] = ["http://", "https://", "mailto:"];
/// A press and release further apart than this (logical px) is a drag, not a click. (original :494)
const CLICK_SLOP: f64 = 4.0;
/// Two presses of the left button this close in time, on one cell, are a double click.
const MULTI_CLICK: Duration = Duration::from_millis(400);

/// One step of the font scale per chord. (original `FONT_STEP`, :28: kitty ±2 pt on a 10 pt font)
const FONT_STEP: f64 = 1.2;
/// VTE keeps its font scale between these two (`VTE_SCALE_MIN` / `VTE_SCALE_MAX`); the original sets none of its own.
const FONT_SCALE_MIN: f64 = 0.25;
const FONT_SCALE_MAX: f64 = 4.0;
/// What the old hub sends for Ctrl+Shift+Z to a claude started with its input-redo plugin: a character of the
/// private use area that no keyboard types. (original `store::mods::REDO_KEY`)
const REDO_KEY: char = '\u{E01A}';

pub(super) const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
pub(super) const BTN_MIDDLE: u32 = 0x112;

/// Ctrl+Shift+A found the input box with nothing typed in it. (original `select_input_box`, :311)
pub const INPUT_BOX_EMPTY: &str = tr_key("The input box is empty");
/// A paste found a picture on the board of a type the window cannot read.
pub const PICTURE_UNREADABLE: &str = tr_key("Could not read the image: its type is not supported");

/// The items of the terminal's context menu. (original `show_context_menu`, :451-487; the path's items are open-path's
/// own menu: "Open", "Show in file manager", "Copy path")
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAct {
    /// The menu's target shown in the file manager.
    ShowLocation,
    /// The menu's target opened.
    Open,
    /// The menu's target (its path or address, as resolved) put on the clipboard.
    CopyPath,
    Copy,
    Paste,
    SelectAll,
}

/// What the node asks of the window around it: what only the window can show. The window takes them after every call
/// it makes on the node (`Pane::take_asks`).
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// A message of the window (its toast).
    Toast(&'static str),
    /// A message of the window made at run time (its toast): "Nothing to open: …", a program that did not start.
    Say(String),
    /// The context menu at a point (device pixels of the window): each item's label, act and whether it works. `over`:
    /// the selection a finger made and lifted from (device pixels of the window) — the menu stands over it, pointing at
    /// it, not at the point; `None` for the right button and a long touch on a blank cell. `finger`: a finger asked for
    /// it (a long touch, the lift of its selection): the window makes its items a fingertip high (`Menu::finger`).
    Menu { at: (i32, i32), over: Option<RectPx>, items: Vec<(&'static str, MenuAct, bool)>, finger: bool },
    /// More items for the node's context menu opened at `at`, when it is still open: the path's items, which come
    /// after the menu, with the worker's answer. A menu that closed, or another one, takes nothing.
    MenuMore { at: (i32, i32), items: Vec<(&'static str, MenuAct, bool)> },
    /// A picture pasted from the board (no text there): the window saves it as a file and gives its path back
    /// (`Pane::paste_picture_file`).
    Picture { mime: String, bytes: Vec<u8> },
}

/// The path of a `file://` link, whatever its host (`ls --hyperlink` writes the machine's name there), as the original
/// took it from GIO (`gio::File::for_uri(..).path()`, :432): GIO's local files (`g_local_vfs_get_file_for_uri`) drop a
/// `#` fragment, and `g_filename_from_uri` takes `file:` in any case, `file:/path` and `file://host/path`, and gives no
/// path for an escape that is not two hex digits or stands for `/` or NUL (`g_unescape_string(.., "/")`).
fn file_uri_path(uri: &str) -> Option<String> {
    use std::os::unix::ffi::OsStringExt;
    let uri = uri.split('#').next().unwrap_or(uri);
    let rest = uri.get(..5).filter(|s| s.eq_ignore_ascii_case("file:")).and(uri.get(5..))?;
    let path = match rest.strip_prefix("//") {
        Some(host_and_path) => &host_and_path[host_and_path.find('/')?..],
        None => rest.starts_with('/').then_some(rest)?,
    };
    let b = path.as_bytes();
    let mut bytes = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = |at: usize| b.get(at).and_then(|c| (*c as char).to_digit(16));
            let byte = (hex(i + 1)? * 16 + hex(i + 2)?) as u8;
            if byte == 0 || byte == b'/' { return None; }
            bytes.push(byte);
            i += 3;
        } else {
            bytes.push(b[i]);
            i += 1;
        }
    }
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)).to_string_lossy().into_owned())
}

const KEY_RETURN: u32 = 0xff0d;
const KEY_KP_ENTER: u32 = 0xff8d;
const KEY_BACKSPACE: u32 = 0xff08;
const KEY_DELETE: u32 = 0xffff;
const KEY_KP_DELETE: u32 = 0xff9f;
const KEY_UP: u32 = 0xff52;
const KEY_DOWN: u32 = 0xff54;
const KEY_PAGE_UP: u32 = 0xff55;
const KEY_PAGE_DOWN: u32 = 0xff56;
const KEY_HOME: u32 = 0xff50;
const KEY_END: u32 = 0xff57;
const KEY_KP_HOME: u32 = 0xff95;
const KEY_KP_END: u32 = 0xff9c;
const KEY_INSERT: u32 = 0xff63;
const KEY_KP_INSERT: u32 = 0xff9e;
const KEY_EQUAL: u32 = b'=' as u32;
const KEY_PLUS: u32 = b'+' as u32;
const KEY_KP_ADD: u32 = 0xffab;
const KEY_MINUS: u32 = b'-' as u32;
const KEY_UNDERSCORE: u32 = b'_' as u32;
const KEY_KP_SUBTRACT: u32 = 0xffad;
const KEY_A: u32 = b'a' as u32;
const KEY_C: u32 = b'c' as u32;
const KEY_J: u32 = b'j' as u32;
const KEY_K: u32 = b'k' as u32;
const KEY_O: u32 = b'o' as u32;
const KEY_V: u32 = b'v' as u32;
const KEY_Z: u32 = b'z' as u32;
/// Control, Shift, Alt, Super, Meta, Level3 and Caps Lock: they do not dismiss the highlighted input box. (original :178)
const MODIFIER_KEYS: [u32; 12] =
    [0xffe3, 0xffe4, 0xffe1, 0xffe2, 0xffe9, 0xffea, 0xffeb, 0xffec, 0xffe7, 0xffe8, 0xfe03, 0xffe5];
/// The chord table of the original (:196-227), the part this node can run. A positive `Lines` / `Pages` goes towards
/// older history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Chord {
    ShiftEnter,
    CtrlEnter,
    /// Ctrl+C: copies when something is selected, otherwise the key goes on to the program (the interrupt).
    CopyOrInterrupt,
    Copy,
    Paste,
    /// Shift+Insert: the selection buffer (PRIMARY), as VTE.
    PastePrimary,
    Undo,
    /// Ctrl+Shift+Z: redo for a claude that has the input-redo plugin, otherwise nothing is sent.
    Redo,
    /// Ctrl+Shift+plus / minus: the font scale up / down by one step; Ctrl+Shift+Backspace: back to 1.
    FontBigger,
    FontSmaller,
    FontReset,
    /// Every other Ctrl+Z chord: nothing is sent.
    Swallow,
    WordBack,
    WordForward,
    SelectInputBox,
    Lines(i32),
    Pages(i32),
    Top,
    Bottom,
    OpenSelection { menu: bool },
}

pub(super) fn chord(ctrl: bool, shift: bool, alt: bool, key: u32) -> Option<Chord> {
    Some(match (ctrl, shift, alt, key) {
        (false, true, false, KEY_RETURN | KEY_KP_ENTER) => Chord::ShiftEnter,
        (true, false, false, KEY_RETURN | KEY_KP_ENTER) => Chord::CtrlEnter,
        (true, false, false, KEY_C) => Chord::CopyOrInterrupt,
        (true, true, false, KEY_C) => Chord::Copy,
        (true, _, false, KEY_V) => Chord::Paste,
        (true, false, false, KEY_Z) => Chord::Undo,
        (true, true, false, KEY_Z) => Chord::Redo,
        (true, _, _, KEY_Z) => Chord::Swallow,
        (true, false, false, KEY_BACKSPACE) => Chord::WordBack,
        (true, false, false, KEY_DELETE | KEY_KP_DELETE) => Chord::WordForward,
        (true, true, false, KEY_A) => Chord::SelectInputBox,
        (true, true, false, KEY_UP | KEY_K) => Chord::Lines(1),
        (true, true, false, KEY_DOWN | KEY_J) => Chord::Lines(-1),
        (true, true, false, KEY_PAGE_UP) => Chord::Pages(1),
        (true, true, false, KEY_PAGE_DOWN) => Chord::Pages(-1),
        // VTE's own keys, which the old hub's terminal had without naming them: Shift+Page Up / Page Down scroll a page.
        (false, true, false, KEY_PAGE_UP) => Chord::Pages(1),
        (false, true, false, KEY_PAGE_DOWN) => Chord::Pages(-1),
        (true, true, false, KEY_HOME) => Chord::Top,
        (true, true, false, KEY_END) => Chord::Bottom,
        // VTE's own: Shift+Home / Shift+End scroll to the top / bottom; Shift+Insert pastes the selection buffer,
        // Ctrl+Shift+Insert the clipboard, Ctrl+Insert copies.
        (false, true, false, KEY_HOME | KEY_KP_HOME) => Chord::Top,
        (false, true, false, KEY_END | KEY_KP_END) => Chord::Bottom,
        (false, true, false, KEY_INSERT | KEY_KP_INSERT) => Chord::PastePrimary,
        (true, true, false, KEY_INSERT | KEY_KP_INSERT) => Chord::Paste,
        (true, false, false, KEY_INSERT | KEY_KP_INSERT) => Chord::Copy,
        (true, true, false, KEY_EQUAL | KEY_PLUS | KEY_KP_ADD) => Chord::FontBigger,
        (true, true, false, KEY_MINUS | KEY_UNDERSCORE | KEY_KP_SUBTRACT) => Chord::FontSmaller,
        (true, true, false, KEY_BACKSPACE) => Chord::FontReset,
        (true, true, false, KEY_O) => Chord::OpenSelection { menu: false },
        (true, true, true, KEY_O) => Chord::OpenSelection { menu: true },
        _ => return None,
    })
}

/// One name for a letter key whatever the layout and the case: the lowercase Latin letter of the physical key.
/// (original `latin_key`, :273) `base` is the Latin letter the window's keymap gives the same physical key.
fn chord_name(keysym: u32, base: u32) -> u32 {
    if let Some(c) = char::from_u32(keysym).filter(char::is_ascii) {
        return u32::from(c.to_ascii_lowercase());
    }
    match char::from_u32(base).filter(char::is_ascii_alphabetic) {
        Some(c) => u32::from(c.to_ascii_lowercase()),
        None => keysym,
    }
}

/// The path of a saved picture as the program gets it, the node's paste or the session's (`Ui::paste_saved_picture`): in
/// shell quotes when it needs them, with a blank after it, as pasted files' paths (`pasted`), so the next typed letter
/// does not stick to the path.
pub fn picture_path_text(path: &Path) -> String { format!("{} ", shell_quote(path)) }
/// Pasted files as the program gets them, the node's paste or the session's (`Ui::paste_answer`): their quoted paths
/// with a blank between and after them; none for no files.
pub fn files_path_text(files: &[std::path::PathBuf]) -> Option<String> {
    let paths: Vec<String> = files.iter().map(|p| shell_quote(p)).collect();
    (!paths.is_empty()).then(|| format!("{} ", paths.join(" ")))
}
/// Paths in single quotes unless they are plainly safe. (original :423)
pub(super) fn shell_quote(path: &Path) -> String {
    let s = path.to_string_lossy();
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_~".contains(c)) {
        return s.into_owned();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A character of a path word: anything but a blank, a control character, the brackets and quotes that enclose a path
/// in a text, and the box-drawing frames a program draws around text. A name in any script (Cyrillic, CJK) is taken
/// whole; open-path's token is `[^\s<>\]\[()]`, and it trims the quotes and the punctuation around what it is given.
fn is_path_char(c: char) -> bool {
    !(rustam_openpath::resolve::py_isspace(c)
        || c.is_control()
        || matches!(c, '<' | '>' | '[' | ']' | '(' | ')' | '{' | '}' | '"' | '\'' | '`' | '“' | '”' | '‘' | '’' | '«' | '»')
        || ('\u{2500}'..='\u{259F}').contains(&c))
}

/// Where the text of a line begins: the cell after its indent.
fn text_start(cells: &[RowChar]) -> usize {
    cells.iter().position(|c| !c.c.is_whitespace()).unwrap_or(cells.len())
}

/// The path characters a line ends with, and whether they are all of its text.
fn tail_piece(cells: &[RowChar]) -> (String, bool) {
    let from = cells.iter().rposition(|c| !is_path_char(c.c)).map_or(0, |i| i + 1);
    (cells[from..].iter().map(|c| c.c).collect(), from == text_start(cells))
}

/// The path characters a line's text begins with, and whether they are all of its text.
fn head_piece(cells: &[RowChar]) -> (String, bool) {
    let from = text_start(cells);
    let to = cells[from..].iter().position(|c| !is_path_char(c.c)).map_or(cells.len(), |i| from + i);
    (cells[from..to].iter().map(|c| c.c).collect(), to == cells.len())
}

/// The runs of the word `k` of a line with up to `SPACED_WORDS` words on each side, the longest first (of two as long,
/// the one that reaches further back), the word alone left out: a name with blanks in it (`my notes.txt`) reads as
/// words to the eye, and only a file that exists says how far it goes. `words` are the words' cells on the line; only
/// blanks may stand between two words of a run.
fn spaced_runs(line: &[RowChar], words: &[(usize, usize)], k: usize) -> Vec<String> {
    let blanks = |a: usize, b: usize| line[a..b].iter().all(|c| c.c == ' ');
    let first = (k.saturating_sub(SPACED_WORDS)..=k).rev().take_while(|&i| i == k || blanks(words[i].1, words[i + 1].0)).last().unwrap_or(k);
    let last = (k..words.len().min(k + SPACED_WORDS + 1)).take_while(|&j| j == k || blanks(words[j - 1].1, words[j].0)).last().unwrap_or(k);
    let mut runs: Vec<(usize, usize)> = (first..=k).flat_map(|i| (k..=last).map(move |j| (i, j))).filter(|&run| run != (k, k)).collect();
    runs.sort_by_key(|&(i, j)| (std::cmp::Reverse(j - i), i));
    runs.into_iter().map(|(i, j)| line[words[i].0..words[j].1].iter().map(|c| c.c).collect()).collect()
}

/// The cells of each word of a line: the runs of path characters.
fn words_of(line: &[RowChar]) -> Vec<(usize, usize)> {
    let mut words = Vec::new();
    let mut at = 0;
    while at < line.len() {
        if !is_path_char(line[at].c) {
            at += 1;
            continue;
        }
        let to = line[at..].iter().position(|c| !is_path_char(c.c)).map_or(line.len(), |i| at + i);
        words.push((at, to));
        at = to;
    }
    words
}

/// The path word of a text that is not a screen — a paragraph of the conversation reader, a message of the Chat panel —
/// at its byte `at`, with its runs with the words beside it on its line (`spaced_runs`), read as `Pane::word_at` reads a
/// line of the terminal. Such a text has no rows a program wrapped, so nothing is glued. A place right after a word is
/// that word's: a click on the right half of its last letter puts the place there.
pub(crate) fn path_text_in(text: &str, at: usize) -> Option<PathText> {
    /// The letters of a long line read around the place: the columns of a line are 16 bits wide.
    const AROUND: usize = 2048;
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) { at -= 1; }
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let col = text[start..at].chars().count();
    let skip = col.saturating_sub(AROUND);
    let line: Vec<RowChar> = text[start..end].chars().skip(skip).take(2 * AROUND).enumerate()
        .map(|(i, c)| RowChar { c, col: u16::try_from(i).unwrap_or(u16::MAX), width: 1, faint: false }).collect();
    let col = col - skip;
    let words = words_of(&line);
    let k = word_under(&line, &words, col).or_else(|| col.checked_sub(1).and_then(|c| word_under(&line, &words, c)))?;
    let (from, to) = words[k];
    let word: String = line[from..to].iter().map(|c| c.c).collect();
    let spaced = if WEB_WORDS.iter().any(|w| word.contains(w)) { Vec::new() } else { spaced_runs(&line, &words, k) };
    Some(PathText { text: word, glued: Vec::new(), spaced })
}

/// Whether a line's text reaches the right edge of the screen: its last cell stands in the last column of its last row
/// (`rows` rows of `cols` columns, the line's cells counted on from row to row). Claude Code breaks a word longer than
/// its width — a long web address — at the edge and goes on after an indent on the next row: a row filled to the
/// edge is the sign that the piece on the next row is the same word (recorded from Claude Code 2.1.322).
fn fills_the_row(line: &[RowChar], rows: u16, cols: u16) -> bool {
    line.last().is_some_and(|c| u32::from(c.col) + u32::from(c.width.max(1)) >= u32::from(rows) * u32::from(cols))
}

/// Whether `piece`, the text a row begins with at the column `start` (after its indent), may go on a web address that
/// the row above broke at the right edge, the address having begun at the column `began` of its row. Kept on the safe
/// side, as an address that only happens to end at the edge must not take the next row's first word: only the
/// characters an address is written with, not indented deeper than the address began by more than a program's
/// indent of its continuation ([`CONTINUATION_INDENT`]: a new paragraph, an item of a list stand deeper), not a
/// capitalised word (the next sentence). The same rule holds from either row: a row that goes on looks at the row
/// above with these very conditions, as the row the address begins on looks at the row below.
fn continues_address(piece: &str, start: u16, began: u16) -> bool {
    let address_char = |c: char| c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c);
    let capitalised = piece.chars().next().is_some_and(char::is_uppercase) && piece.chars().all(char::is_alphabetic);
    !piece.is_empty() && start <= began.saturating_add(CONTINUATION_INDENT) && piece.chars().all(address_char) && !capitalised
}

/// How much deeper than the start of an address a program goes on with it on the next row: Claude Code goes on at
/// its message indent, two columns, also under an address that began its row at the first column.
const CONTINUATION_INDENT: u16 = 2;

/// The readings of `word` glued to the pieces before it (`before`, the nearest first) and after it (`after`, the
/// nearest first): every run of neighbouring pieces with the word in it, the longest first, the word alone left out.
/// A web address is opened as written, whatever exists, and open-path finds one anywhere in a text: a word that is
/// one is not glued, and no reading with one in it is offered.
fn glued_readings(word: &str, before: &[String], after: &[String]) -> Vec<String> {
    let web = |text: &str| WEB_WORDS.iter().any(|w| text.contains(w));
    if web(word) {
        return Vec::new();
    }
    let mut runs: Vec<(usize, usize)> =
        (0..=before.len()).flat_map(|b| (0..=after.len()).map(move |a| (b, a))).filter(|&run| run != (0, 0)).collect();
    // the longest first; of two as long, the one that reaches further back
    runs.sort_by_key(|&(b, a)| (std::cmp::Reverse(b + a), std::cmp::Reverse(b)));
    runs.into_iter()
        .map(|(b, a)| before[..b].iter().rev().map(String::as_str).chain([word]).chain(after[..a].iter().map(String::as_str)).collect::<String>())
        .filter(|text| !web(text))
        .collect()
}

/// A selected text as open-path gets it: its lines without the blanks around them. A path the program wrapped stands
/// on two rows with an indent before its second part, and open-path joins the lines as they are.
fn lines_without_indent(text: &str) -> String {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n")
}

/// What an OSC 8 link opens: a `file://` link the path it names (opened or shown as a file), any other its address.
fn link_target(url: String) -> Target {
    Target { path: file_uri_path(&url).unwrap_or(url), line: None }
}

/// A row of the core as the input box's rules read it: the core's columns and widths, and which characters are faint.
fn laid_row(cells: Vec<RowChar>) -> LaidRow {
    cells.into_iter().map(|c| (c.c, usize::from(c.col), usize::from(c.width), c.faint)).collect()
}

/// The press of the left button that is waiting for its release.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Left {
    #[default]
    None,
    /// Ctrl+click: opened a link or path, and no selection follows.
    Link,
    /// The press began a selection of this terminal.
    Select,
    /// The press went to the program as a mouse report; its release does too.
    Reported,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ClickMark {
    pub(super) at: Instant,
    pub(super) cell: (u32, u32),
    pub(super) n: u8,
}

/// Claude Code's input box highlighted by Ctrl+Shift+A: screen rows `first..=last` and the text typed in it.
/// (original `BoxSelection`, :287)
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BoxSelection {
    pub(super) first: u16,
    pub(super) last: u16,
    pub(super) draft: String,
}

/// What a paste of the clipboard (Ctrl+V, the menu's Paste) takes the place of, decided when the paste is asked, as a
/// text field decides it at Ctrl+V. The board answers later; whatever the program draws meanwhile does not change the
/// decision (RU-127(1): idle Claude Code's redrawing took the highlight away first and the paste went after the draft).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Replaces {
    /// The draft highlighted by Ctrl+Shift+A, by its text: the box's draft is removed when it still is that text.
    Draft(String),
    /// The mouse selection, when it still stands in the typed text of the input box.
    Selection,
}

/// Cells of the visible screen: `(row, from column, to column exclusive)` for each row, as `rustam_term::Link` has them.
type Spans = Vec<(u16, u16, u16)>;

/// What a Ctrl+click under the resting pointer would act on, shown while Ctrl is held (`Pane::hover_sync`): the cells of
/// the path word or of the OSC 8 link, and whether it names something (only then they are underlined and the pointer
/// is the hand).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HoverMark {
    /// `(visible row, from column, to column exclusive)` for each row the word or the link lies on.
    pub(super) spans: Spans,
    /// The word's text (a link's address): the same cells holding another text are another word.
    text: String,
    /// The number of the hover job asked for these cells (0: an OSC 8 link, asked of nobody).
    serial: u64,
    /// The worker said the text names something (a link: at once).
    pub(super) found: bool,
}

impl Local {
    /// The rows `first..=last` are to be drawn again (joined with any rows still waiting).
    fn mark_box_rows(&mut self, first: u16, last: u16) {
        self.box_marks = Some(self.box_marks.map_or((first, last), |(a, b)| (a.min(first), b.max(last))));
    }
}

/// The state this behaviour keeps between events; everything else lives in the core or in the pane.
#[derive(Default)]
pub(super) struct Local {
    pub(super) clicks: Option<ClickMark>,
    /// The press that is still a plain click, in device pixels.
    tap: Option<(f64, f64)>,
    left: Left,
    /// The pointer moved with the selecting button held.
    moved: bool,
    /// A double / triple click or a Shift+click: the selection stays when the button goes up without a move.
    keep: bool,
    /// The input box Ctrl+Shift+A highlighted: its screen rows and typed text (the original's `BoxSelection`). Not a
    /// selection of the core: the pane lays the role `TermHighlight` over these rows when it paints.
    pub(super) box_sel: Option<BoxSelection>,
    /// Screen rows (inclusive) whose highlight came or went since the pane last marked them for drawing; `settle`
    /// marks them.
    pub(super) box_marks: Option<(u16, u16)>,
    /// What the clipboard paste asked last takes the place of (`Replaces`), until its answer is pasted: set by the
    /// paste's ask (`run_chord`), taken by its answer (`pasted`, a picture's by `paste_picture_file` or
    /// `picture_not_saved`), dropped when a key empties the draft first (`delete_draft`).
    pub(super) paste_replaces: Option<Replaces>,
    /// Key symbols whose press a chord took: their release is not the program's either.
    swallowed: Vec<u32>,
    pub(super) cwd: Option<PathBuf>,
    /// Where a relative name is looked for after the session's folder and the home: the session's project and the
    /// project roots of the settings, as the window gave them (`Pane::set_roots`).
    roots: Vec<PathBuf>,
    /// The template that opens a file at a line, from the settings (`Pane::set_open_at_line`).
    open_at_line: Option<String>,
    /// The number of the last text this node asked its session to paste (`Message::Paste`).
    pub(super) pastes: u64,
    /// What the context menu shown last acts on ("Open", "Show in file manager", "Copy path"): the path or address its
    /// text resolved to, set when the menu opens.
    menu_target: Option<Target>,
    /// The number of the context menu asked for last: only its answer opens a menu (an older one is late).
    menu_serial: u64,
    /// What Ctrl over the cells shows a click would open (`Pane::hover_sync` owns it).
    pub(super) hover: Option<HoverMark>,
    /// The number of the hover job asked for last: only its answer underlines (an older one is late).
    hover_serial: u64,
    /// The way to the worker that resolves and opens paths (`open.rs`), made at the first job.
    opener: Option<Opener>,
    /// What the node asks of the window and the window has not taken yet.
    asks: Vec<Ask>,
    /// The jobs a test node would have given its worker.
    #[cfg(test)]
    pub(super) jobs: Vec<Job>,
}

impl Local {
    /// The screen these marks stood on is gone (the core was rebuilt after a panic): the clicks counted on it, a
    /// selection being made and the highlighted input box go with it. A press reported to the program
    /// keeps its release; the folder, the pastes, the menu and the swallowed keys are not the screen's.
    pub(super) fn forget_screen(&mut self) {
        self.clicks = None;
        self.tap = None;
        if self.left == Left::Select {
            self.left = Left::None;
        }
        self.moved = false;
        self.keep = false;
        self.box_sel = None;
        self.box_marks = None;
        self.paste_replaces = None;
    }
}

impl Pane {
    fn screen_rows(&self) -> Vec<LaidRow> {
        let rows = self.core.size().1;
        (0..rows).map(|r| laid_row(self.core.row_cells(r))).collect()
    }

    fn cell_and_half(&self, at: (f64, f64)) -> ((u32, u32), bool) {
        let cell = cell_at(at.0, at.1, self.rect, self.image.cell_w, self.image.cell_h, self.image.cols, self.image.rows);
        let within = (at.0 - f64::from(self.rect.x0)).max(0.0) as u32 % self.image.cell_w.max(1);
        (cell, within * 2 >= self.image.cell_w)
    }

    /// Give a job to the worker that resolves and opens paths, with the session's folder (`open.rs`): the disk, the
    /// programs and the bus are its, and its answer comes back as an event (`take_opened`). `false`: no worker can
    /// take it (the node has no loop yet).
    fn start_job(&mut self, job: Job) -> bool {
        if self.record_job(&job) {
            return true;
        }
        if self.local.opener.is_none() {
            self.local.opener = self.handle.as_ref().and_then(Opener::new);
        }
        let Some(opener) = &self.local.opener else {
            eprintln!("rustam: opening a path: the node has no event loop yet");
            return false;
        };
        opener.start(job, Search { cwd: self.local.cwd.clone(), roots: self.local.roots.clone(), open_at_line: self.local.open_at_line.clone() });
        true
    }

    /// The template of the settings that opens a file at a line (`Local::open_at_line`), from the window.
    pub fn set_open_at_line(&mut self, template: Option<String>) {
        self.local.open_at_line = template;
    }

    /// The search roots of the node's paths (`Local::roots`), from the window: the session's project, then the project
    /// roots of the settings.
    pub fn set_roots(&mut self, roots: Vec<PathBuf>) {
        self.local.roots = roots;
    }

    #[cfg(test)]
    fn record_job(&mut self, job: &Job) -> bool {
        if !matches!(self.sink, super::Sink::Record(_)) {
            return false;
        }
        self.local.jobs.push(job.clone());
        true
    }

    #[cfg(not(test))]
    fn record_job(&mut self, _job: &Job) -> bool {
        false
    }

    /// The worker's answers that came: a message is the window's toast; the context menu asked last opens with the
    /// target its text resolved to (an older menu's answer is late and dropped).
    pub(super) fn take_opened(&mut self) {
        let answers = self.local.opener.as_ref().map(Opener::take).unwrap_or_default();
        for answer in answers {
            self.opened(answer);
        }
    }

    /// One answer of the worker (`take_opened`; a test gives it directly). The answer of the menu asked last that found
    /// a path or an address adds the path's items to that menu; an older menu's answer is late and dropped.
    pub(super) fn opened(&mut self, answer: Answer) {
        match answer {
            Answer::Say(text) => self.local.asks.push(Ask::Say(text)),
            Answer::Menu { at, serial, target: Some(target) } if serial == self.local.menu_serial => {
                let web = WEB_WORDS.iter().any(|w| target.path.starts_with(w));
                let mut items = vec![(tr_key("Open"), MenuAct::Open, true)];
                if !web {
                    items.push((tr_key("Show in file manager"), MenuAct::ShowLocation, true));
                }
                items.push((if web { tr_key("Copy link") } else { tr_key("Copy path") }, MenuAct::CopyPath, true));
                self.local.menu_target = Some(target);
                self.local.asks.push(Ask::MenuMore { at, items });
            }
            Answer::Menu { .. } => {}
            Answer::Hover { serial, found } => self.hover_answer(serial, found),
        }
    }

    // ---- the input box highlight (Ctrl+Shift+A) ----

    /// The highlight is gone: output that changed the box (`box_after_output`), scrolling, a press or any other key.
    /// (original `clear_box_selection`, :159-162)
    pub(super) fn drop_box_selection(&mut self) {
        if let Some(sel) = self.local.box_sel.take() {
            self.local.mark_box_rows(sel.first, sel.last);
        }
    }

    /// Output came. The highlight stands for the draft, so it stays while the box holds the same draft on the same
    /// rows and goes when either changed. Idle Claude Code (2.1.322, recorded 01.12) still writes: a mark on its status
    /// line comes and goes, and it draws its box again with the same text; dropping the highlight on any output left
    /// Backspace a plain key a moment after Ctrl+Shift+A (RU-122(2)). The original dropped it on any output.
    pub(super) fn box_after_output(&mut self) {
        let Some(sel) = &self.local.box_sel else { return };
        let same = match inputbox::select_box(&self.screen_rows()) {
            SelectBox::Rows { first, last, draft } => usize::from(sel.first) == first && usize::from(sel.last) == last && draft == sel.draft,
            SelectBox::SendCtrlA | SelectBox::Empty => false,
        };
        if !same {
            self.drop_box_selection();
        }
    }

    /// Ctrl+Shift+A. (original `select_input_box`, :303)
    fn select_input_box(&mut self, cx: &mut Cx) {
        let rows = self.screen_rows();
        // a program that is not Claude Code has no input box, whatever its screen looks like (RU-130(1))
        let found = if self.claude { inputbox::select_box(&rows) } else { SelectBox::SendCtrlA };
        match found {
            SelectBox::SendCtrlA => self.send_input(CTRL_A.to_vec(), cx),
            SelectBox::Empty => self.local.asks.push(Ask::Toast(INPUT_BOX_EMPTY)),
            SelectBox::Rows { first, last, draft } => {
                let (first, last) = (first as u16, last as u16);
                // all of the draft selected is the one selection, as Select All in a text field: a mouse selection made
                // before goes, or it stood on after Backspace removed the draft under it (RU-127(5))
                if self.core.has_selection() {
                    self.core.select_clear();
                    self.unconsumed = true;
                }
                self.drop_box_selection();
                self.local.box_sel = Some(BoxSelection { first, last, draft });
                self.local.mark_box_rows(first, last);
            }
        }
    }

    // ---- keys ----

    fn consume(&mut self, keysym: u32) -> bool {
        if !self.local.swallowed.contains(&keysym) {
            self.local.swallowed.push(keysym);
        }
        true
    }

    /// The original's key handler (:171-229). `true`: the key is taken and does not go on to the encoder.
    pub(super) fn chord_key(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        let InputEvent::Key { keysym, base, text, mods, pressed, .. } = ev else { return false };
        if !*pressed {
            let taken = self.local.swallowed.iter().position(|k| k == keysym);
            return taken.map(|i| self.local.swallowed.remove(i)).is_some();
        }
        let key = chord_name(*keysym, *base);
        let plain = !mods.ctrl && !mods.alt;
        // Ctrl+Backspace / Ctrl+Delete remove a selection as the plain keys do, as in a text field: the word they take
        // otherwise (Ctrl+W, Ctrl+Delete) is for the caret with nothing selected. Ctrl+Shift+Backspace is the font's.
        let removes = !mods.alt && !(mods.ctrl && mods.shift) && matches!(key, KEY_BACKSPACE | KEY_DELETE | KEY_KP_DELETE);
        let printable = plain && text.as_deref().and_then(|t| t.chars().next()).is_some_and(|c| !c.is_control());
        if self.local.box_sel.is_some() && !MODIFIER_KEYS.contains(keysym) {
            // a highlighted input box behaves like a selection: Ctrl+C copies it, anything else dismisses it
            let copy = mods.ctrl && !mods.alt && key == KEY_C;
            if copy && let Some(sel) = self.local.box_sel.as_ref() {
                cx.copy(Board::Clipboard, sel.draft.clone());
            }
            // Ctrl+V keeps the highlight until the board answers: what is pasted takes the draft's place (`pasted`)
            if matches!(chord(mods.ctrl, mods.shift, mods.alt, key), Some(Chord::Paste)) {
                return self.run_chord(Chord::Paste, cx) && self.consume(*keysym);
            }
            // the highlighted draft is edited like a text field with all its text selected (owner 27.11): Backspace
            // and Delete remove it, a typed character takes its place
            if (removes || printable) && self.delete_draft(cx) {
                return removes && self.consume(*keysym);
            }
            self.drop_box_selection();
            if copy {
                return self.consume(*keysym);
            }
        }
        // a mouse selection inside the input box is edited like a text field's (original :185-195)
        if self.core.has_selection() && (removes || printable) && self.delete_selection_in_box(cx) {
            // the deletion is sent; a typed character still goes on and lands after it
            return removes && self.consume(*keysym);
        }
        let Some(chord) = chord(mods.ctrl, mods.shift, mods.alt, key) else { return false };
        // VTE scrolls by Shift+Page Up / Page Down / Home / End on the normal screen only: on the alternate one (a
        // full-screen program) the keys are the program's.
        if !mods.ctrl && matches!(chord, Chord::Pages(_) | Chord::Top | Chord::Bottom) && self.core.modes().alt_screen {
            return false;
        }
        self.run_chord(chord, cx) && self.consume(*keysym)
    }

    fn run_chord(&mut self, chord: Chord, cx: &mut Cx) -> bool {
        match chord {
            Chord::ShiftEnter => self.send_input(SHIFT_ENTER.to_vec(), cx),
            Chord::CtrlEnter => self.send_input(CTRL_ENTER.to_vec(), cx),
            Chord::CopyOrInterrupt => {
                let Some(text) = self.core.selection_text() else { return false };
                cx.copy(Board::Clipboard, text);
                self.core.select_clear();
                self.unconsumed = true;
            }
            Chord::Copy => {
                if let Some(text) = self.core.selection_text() {
                    cx.copy(Board::Clipboard, text);
                }
            }
            // A bare picture on the board is read too: the window saves it and the program gets its path. What it takes
            // the place of is decided now (`Replaces`), not by what stands when the board answers.
            Chord::Paste => {
                self.local.paste_replaces = match &self.local.box_sel {
                    Some(sel) => Some(Replaces::Draft(sel.draft.clone())),
                    None => self.core.has_selection().then_some(Replaces::Selection),
                };
                cx.paste_picture(Board::Clipboard);
            }
            Chord::PastePrimary => cx.paste(Board::Primary),
            Chord::Undo => self.send_input(CTRL_UNDERSCORE.to_vec(), cx),
            Chord::Redo => {
                if self.redo {
                    self.send_input(REDO_KEY.to_string().into_bytes(), cx);
                }
            }
            Chord::FontBigger => self.zoom(self.font_scale * FONT_STEP, cx),
            Chord::FontSmaller => self.zoom(self.font_scale / FONT_STEP, cx),
            Chord::FontReset => self.zoom(1.0, cx),
            Chord::Swallow => {}
            Chord::WordBack => self.send_input(CTRL_W.to_vec(), cx),
            Chord::WordForward => self.send_input(CTRL_DELETE.to_vec(), cx),
            Chord::SelectInputBox => self.select_input_box(cx),
            Chord::Lines(n) => self.scroll_view(n),
            Chord::Pages(n) => self.scroll_view(n.saturating_mul(i32::from(self.core.size().1))),
            Chord::Top => self.scroll_view(i32::try_from(self.core.history_len()).unwrap_or(i32::MAX)),
            Chord::Bottom => {
                self.drop_box_selection();
                self.scroll_to_bottom();
            }
            Chord::OpenSelection { menu } => {
                // the selection is not on the clipboard (no copy-on-select): ask the core for its text
                if let Some(text) = self.core.selection_text() {
                    self.open_path_text(&text, menu);
                }
            }
        }
        true
    }

    /// Move the view; positive = towards older lines.
    pub(super) fn scroll_view(&mut self, lines: i32) {
        self.drop_box_selection();
        // The owner moves the view himself: the chat panel's mark has done its work.
        self.core.clear_mark();
        self.core.scroll(lines);
        self.unconsumed = true;
    }

    /// Ctrl+Shift+O on a piece of text: what the text names is opened, its lines trimmed; with Alt, the context menu
    /// for it at the pointer (open-path's own menu was Open, Show in file manager, Copy path). (original
    /// `open_path_text`, :380)
    fn open_path_text(&mut self, text: &str, menu: bool) {
        let text = lines_without_indent(text);
        if text.is_empty() {
            return;
        }
        if menu {
            self.context_menu_for(vec![PathText::plain(text)], None, false);
        } else {
            self.start_job(Job::Open(PathText::plain(text)));
        }
    }

    /// Backspace / Delete / typed text with a selection standing in the typed text of the input box: the arrows and
    /// DEL that remove it. (original `delete_selection_in_box`, :847; there the place of the selection was looked up
    /// by its text around the press, here the core names its cells)
    pub(super) fn delete_selection_in_box(&mut self, cx: &mut Cx) -> bool {
        if !self.claude {
            return false;
        }
        let cell = |(row, col): (u16, u16)| (usize::from(row), usize::from(col));
        let span = self.core.selection_span().map(|(from, to)| (cell(from), cell(to)));
        let rows = self.screen_rows();
        let cols = usize::from(self.core.size().0);
        let caret = self.core.cursor_cell().map(cell);
        // a triple click took whole rows: they go with a row break
        let bytes = if self.core.selection_by_rows() { inputbox::delete_selected_rows(&rows, cols, caret, span) } else { inputbox::delete_selection(&rows, cols, caret, span) };
        let Some(bytes) = bytes else { return false };
        self.send_input(bytes, cx);
        self.core.select_clear();
        self.unconsumed = true;
        true
    }

    /// The input box highlighted by Ctrl+Shift+A is emptied: the keys that remove all its typed text, and the
    /// highlight goes. `false`: nothing was sent (no highlight, or the box is not what it was).
    fn delete_draft(&mut self, cx: &mut Cx) -> bool {
        let Some(draft) = self.local.box_sel.as_ref().map(|sel| sel.draft.clone()) else { return false };
        // a paste asked before this key would remove the draft again: it is gone now, the paste goes after the key
        self.local.paste_replaces = None;
        self.delete_draft_of(&draft, cx)
    }

    /// The box's typed text is removed when it is `draft` (the highlighted one, as the screen shows it now); the
    /// highlight goes either way. `false`: nothing was sent.
    fn delete_draft_of(&mut self, draft: &str, cx: &mut Cx) -> bool {
        let rows = self.screen_rows();
        let same = matches!(inputbox::select_box(&rows), SelectBox::Rows { draft: now, .. } if now == draft);
        let caret = self.core.cursor_cell().map(|(row, col)| (usize::from(row), usize::from(col)));
        let bytes = if same { inputbox::delete_draft(&rows, usize::from(self.core.size().0), caret) } else { None };
        self.drop_box_selection();
        let Some(bytes) = bytes else { return false };
        self.send_input(bytes, cx);
        true
    }

    /// What the owner typed in Claude Code's input box (`inputbox::typed_text`: text in the normal colour, wherever the
    /// caret stands); `None` for an empty box, one that shows only its faint suggestion, or no box. The caller knows the
    /// program is Claude Code (the session's row says so); the screen is the witness of the box.
    pub fn typed_in_box(&self) -> Option<String> {
        inputbox::typed_text(&self.screen_rows())
    }

    /// What comes in takes the place of what is selected in the input box, as in a text field: the highlighted draft
    /// (Ctrl+Shift+A), else a mouse selection in the typed text. Nothing is selected there: nothing is removed.
    pub(super) fn replace_selection(&mut self, cx: &mut Cx) {
        if self.local.box_sel.is_some() { self.delete_draft(cx); } else if self.core.has_selection() { self.delete_selection_in_box(cx); }
    }

    /// What the clipboard paste whose content comes now was asked to replace (`Replaces`, decided at its ask) is removed.
    fn replace_for_paste(&mut self, cx: &mut Cx) {
        match self.local.paste_replaces.take() {
            Some(Replaces::Draft(draft)) => { self.delete_draft_of(&draft, cx); }
            Some(Replaces::Selection) => { self.delete_selection_in_box(cx); }
            None => {}
        }
    }

    /// The window could not save the picture of a paste (`Ask::Picture`): nothing is pasted, so nothing is replaced.
    pub fn picture_not_saved(&mut self) {
        self.local.paste_replaces = None;
    }

    // ---- paste ----

    /// The answer to `Cx::paste_picture`. (original `paste_like_kitty`, :401: files as quoted paths, anything else as a
    /// normal paste; a picture there was Ctrl+V for the program to read the board itself, here the window reads it)
    ///
    /// `replaces`: the content is the clipboard's (Ctrl+V, the menu's Paste) and takes the place of what was selected in
    /// the input box when it was asked (owner 27.11; `Replaces`). A middle-click paste and dropped files do not: the
    /// selection is what they carry.
    pub(super) fn pasted(&mut self, content: Pasted, replaces: bool, cx: &mut Cx) {
        let comes = match &content { Pasted::Text(text) => !text.is_empty(), Pasted::Files(files) => files_path_text(files).is_some(), Pasted::Picture { .. } => false, Pasted::Image | Pasted::Empty => false };
        // a picture takes the selection's place when its file is saved (`paste_picture_file`): a failed save pastes
        // nothing and so removes nothing (`picture_not_saved`); an empty board or an unreadable picture removes nothing
        if replaces && !matches!(content, Pasted::Picture { .. }) {
            if comes { self.replace_for_paste(cx); } else { self.local.paste_replaces = None; }
        }
        match content {
            Pasted::Text(text) => {
                if !text.is_empty() {
                    // encoded by the modes of the screen it lands on: before the snapshot's end they are not known yet
                    self.scroll_to_bottom();
                    self.send_pending(Pending::Paste(text), cx);
                }
            }
            Pasted::Files(files) => {
                if let Some(text) = files_path_text(&files) { self.paste_into_input(text, cx); }
            }
            // The picture is not left for the program to find on the board by a side way (Claude Code reads the X
            // clipboard first, which another program may hold): the window saves it and the program gets its path.
            Pasted::Picture { mime, bytes } => self.local.asks.push(Ask::Picture { mime, bytes }),
            // A picture of a type the window cannot read: nothing goes to the program.
            Pasted::Image => self.local.asks.push(Ask::Toast(PICTURE_UNREADABLE)),
            Pasted::Empty => {}
        }
    }

    /// The file of a picture pasted into the node (saved by the window): its path as a normal paste (`picture_path_text`);
    /// Claude Code takes a pasted path of a picture as an attached image.
    pub fn paste_picture_file(&mut self, path: &Path, cx: &mut Cx) {
        self.replace_for_paste(cx);
        self.scroll_to_bottom();
        self.send_pending(Pending::Paste(picture_path_text(path)), cx);
    }

    /// The session's answer to a text this node asked it to paste: the box was not on screen — the window's toast
    /// says so, as the original's (`terminal.rs:412`); a text that went in shows the bottom.
    pub(super) fn paste_answered(&mut self, refused: Option<&str>) {
        match refused {
            Some(inputbox::NOT_AT_INPUT) => self.local.asks.push(Ask::Toast(inputbox::NOT_AT_INPUT)),
            Some(why) => eprintln!("rustam: {why}"),
            None => self.scroll_to_bottom(),
        }
    }

    /// Text of the node's own (dropped files' paths) into Claude Code's input box, now or never: the node asks its
    /// session, which alone owns the screen and the program and decides by the rules of `rustam-inputbox`
    /// (`rustam-session/src/paste.rs`). The session's refusal comes back as `Pasted` and is told the way the original
    /// told it. The view's own display goes to the bottom after acceptance. (original `paste_into_input`, :621)
    fn paste_into_input(&mut self, text: String, cx: &mut Cx) {
        if self.state != PaneState::Live {
            self.local.asks.push(Ask::Toast(inputbox::NOT_AT_INPUT));
            return;
        }
        self.local.pastes += 1;
        let id = self.local.pastes;
        self.send(rustam_proto::frame::Message::Paste(rustam_proto::Paste { id, text, wait: false, terminal: false }), cx);
    }

    /// The node's terms: the end of a synchronized-output block and the long touch of a finger. Every request names all
    /// of them (the window keeps one slot for the node, the last request's); when the timer comes, `timer` serves the
    /// due ones and asks again.
    pub(super) fn request_timer(&self, cx: &mut Cx) {
        if let Some(at) = self.due() {
            cx.request_timer_at(at);
        }
    }

    /// The earliest of the node's terms, `None` when it waits for none (a released trough, a lifted finger). A window
    /// that hosts the node reads it after every call, so a term the node dropped is dropped from the window's slot too.
    pub fn due(&self) -> Option<Instant> {
        // The terminal core keeps its synchronized update by `Instant` itself: told in the window's clock.
        let sync = self.core.sync_deadline().map(crate::clock::of_monotonic);
        [sync, self.touch_due(), self.bar_repeat_due()].into_iter().flatten().min()
    }

    /// The earliest of the node's frame ticks, `None` when it waits for none: a taken frame waits for its tick, and a
    /// glide of a lifted finger for its next line. A window that hosts the node reads it after every call, so a glide
    /// stopped by input takes no tick.
    pub fn tick_due(&self) -> Option<Instant> {
        [self.armed, self.glide_due()].into_iter().flatten().min()
    }

    // ---- font scale ----

    /// The font scale (a factor of the base size) of the original's `set_font_scale`, kept in VTE's limits. The glyphs
    /// are made again and the grid is counted anew from the node's rectangle, as for a change of the window's size.
    fn zoom(&mut self, scale: f64, cx: &mut Cx) {
        let scale = scale.clamp(FONT_SCALE_MIN, FONT_SCALE_MAX);
        if (scale - self.font_scale).abs() < f64::EPSILON {
            return;
        }
        match glyphs_at(&self.look, self.scale120, scale) {
            Ok(glyphs) => {
                self.glyphs = glyphs;
                self.font_scale = scale;
            }
            Err(e) => {
                eprintln!("rustam: font at scale {scale}: {e}");
                return;
            }
        }
        self.set_rect(self.rect, self.scale120, cx);
    }

    /// The claude of this node was started with the input-redo plugin: Ctrl+Shift+Z gives the redo key.
    pub fn set_redo(&mut self, redo: bool) {
        self.redo = redo;
    }

    /// The program of this node is Claude Code (the window's tab says so): the input box is its, and its keys go.
    pub fn set_claude(&mut self, claude: bool) {
        self.claude = claude;
        if !claude {
            self.drop_box_selection();
        }
    }
    #[cfg(test)]
    pub fn redo(&self) -> bool {
        self.redo
    }

    // ---- mouse ----

    fn count_click(&mut self, now: Instant, cell: (u32, u32)) -> u8 {
        let n = match self.local.clicks {
            Some(last) if now.duration_since(last.at) <= MULTI_CLICK && last.cell == cell => {
                if last.n >= 3 {
                    1
                } else {
                    last.n + 1
                }
            }
            _ => 1,
        };
        self.local.clicks = Some(ClickMark { at: now, cell, n });
        n
    }

    /// A button of the pointer. `true`: the node took it and nothing goes to the program as a mouse report.
    pub(super) fn local_button(&mut self, button: u32, pressed: bool, cx: &mut Cx) -> bool {
        match (button, pressed) {
            (BTN_LEFT, true) => self.left_press(cx.now()),
            (BTN_LEFT, false) => self.left_release(cx),
            // middle button: the menu of the path under the pointer, as open-path --menu gave it (original :118-123)
            (BTN_MIDDLE, true) => {
                let ((col, row), _) = self.cell_and_half(self.pointer);
                if let Some(text) = self.pointer_target(row as u16, col as u16) {
                    self.drop_box_selection();
                    self.context_menu_for(vec![text], None, false);
                }
                true
            }
            (BTN_MIDDLE, false) => true,
            // right button: the context menu, whatever the program asked of the mouse and with Shift too — the
            // original's click gesture runs in the capture phase and claims the press, so VTE never reports it (:124-127)
            (BTN_RIGHT, true) => {
                self.context_menu();
                true
            }
            (BTN_RIGHT, false) => true,
            _ => false,
        }
    }

    // ---- the context menu (right button, long touch) ----

    /// The text under the pointer that may name a path: the address of an OSC 8 link on the cell (a `file://` link's
    /// path), else the path word with its readings. (original `context_menu`, :429-439)
    fn pointer_target(&self, row: u16, col: u16) -> Option<PathText> {
        if let Some(link) = self.core.explicit_link(row, col) {
            return Some(PathText::plain(link_target(link.url).path));
        }
        self.word_at(row, col)
    }

    /// The menu at the pointer for the text under it, else the selected text. (original :429-487)
    pub(super) fn context_menu(&mut self) {
        self.context_menu_placed(None, false);
    }

    /// `context_menu`, standing at `over` instead of the pointer when given: the point the menu is anchored at and the
    /// box of the selection it points at (the menu of a finger lifted from its selection, `term/touch.rs`). `finger`: a
    /// finger asks for it (`Ask::Menu`).
    pub(super) fn context_menu_placed(&mut self, over: Option<((i32, i32), RectPx)>, finger: bool) {
        // any press takes the input box highlight away (:161-162); it is not a selection of the original
        self.drop_box_selection();
        let ((col, row), _) = self.cell_and_half(self.pointer);
        let selected = self.core.selection_text().map(|t| lines_without_indent(&t)).filter(|t| !t.is_empty());
        let texts = self.pointer_target(row as u16, col as u16).into_iter().chain(selected.map(PathText::plain)).collect();
        self.context_menu_for(texts, over, finger);
    }

    /// The menu at the pointer at once — Copy, Paste and Select all do not wait for the disk — and, for the first of
    /// `texts` that names a path or an address, the path's items later: the worker resolves the texts (the disk is its)
    /// and its answer adds them to this menu (`opened`). Each menu has its number: only the last one's answer counts.
    fn context_menu_for(&mut self, texts: Vec<PathText>, over: Option<((i32, i32), RectPx)>, finger: bool) {
        let (at, over) = match over {
            Some((at, rect)) => (at, Some(rect)),
            None => ((self.pointer.0.round() as i32, self.pointer.1.round() as i32), None),
        };
        self.local.menu_serial += 1;
        let serial = self.local.menu_serial;
        self.local.menu_target = None;
        self.local.asks.push(Ask::Menu {
            at,
            over,
            items: vec![
                (tr_key("Copy"), MenuAct::Copy, self.core.has_selection()),
                (tr_key("Paste"), MenuAct::Paste, true),
                (tr_key("Select all"), MenuAct::SelectAll, true),
            ],
            finger,
        });
        if !texts.is_empty() {
            self.start_job(Job::Menu { at, serial, texts });
        }
    }

    /// An item of the menu: each runs the action the node already has for it. The path's items act on the target the
    /// menu was made for, as it was resolved: it is not read again, so a name with a blank stays whole.
    pub fn menu_act(&mut self, act: MenuAct, cx: &mut Cx) {
        match act {
            MenuAct::ShowLocation => {
                if let Some(target) = self.local.menu_target.clone() {
                    self.start_job(Job::RevealTarget(target));
                }
            }
            MenuAct::Open => {
                if let Some(target) = self.local.menu_target.clone() {
                    self.start_job(Job::OpenTarget(target));
                }
            }
            MenuAct::CopyPath => {
                if let Some(target) = &self.local.menu_target {
                    cx.copy(Board::Clipboard, target.path.clone());
                }
            }
            MenuAct::Copy => {
                self.run_chord(Chord::Copy, cx);
            }
            MenuAct::Paste => {
                self.run_chord(Chord::Paste, cx);
            }
            MenuAct::SelectAll => {
                self.drop_box_selection();
                self.core.select_all();
                self.unconsumed = true;
            }
        }
        self.settle(cx);
    }

    /// The script's `term-text`: bytes on the screen as if the session had printed them (the stand has no session).
    pub fn script_output(&mut self, bytes: &[u8], cx: &mut Cx) {
        self.feed(bytes, cx);
        self.settle(cx);
    }
    /// A test of the window: the node takes input as a live one and keeps what it would send its session.
    #[cfg(test)]
    pub fn record_live(&mut self) {
        self.sink = super::Sink::Record(Vec::new());
        self.state = PaneState::Live;
    }
    /// The bytes for the program the node kept since `record_live`.
    #[cfg(test)]
    pub fn recorded_inputs(&self) -> Vec<Vec<u8>> {
        use rustam_proto::frame::Message;
        match &self.sink { super::Sink::Record(sent) => sent.iter().filter_map(|m| match m { Message::Input(b) => Some(b.clone()), _ => None }).collect(), _ => Vec::new() }
    }

    /// The pointer's shape at its place, as VTE's `apply_mouse_cursor` picks it (vte.cc; the old hub turns hyperlinks
    /// on, `terminal.rs:46`): over an OSC 8 link the hand, while the program has the mouse ("mousing", any tracking
    /// mode) the arrow, else the text bar. The scrollbar is a GtkScrollbar beside VTE: no cursor of its own, the arrow.
    /// A press held by the bar or by the cells keeps its owner's shape wherever the pointer goes (the grab).
    pub(super) fn pointer_shape(&self) -> Cursor {
        let held_by_cells = self.local.left != Left::None || self.held.is_some();
        if self.bar_pressed.is_some() || (!held_by_cells && self.over_bar()) {
            return Cursor::Arrow;
        }
        let ((col, row), _) = self.cell_and_half(self.pointer);
        if self.local.hover.as_ref().is_some_and(|h| h.found) || self.core.link_at(row as u16, col as u16).is_some() {
            Cursor::Hand
        } else if self.core.modes().mouse != MouseMode::Off {
            Cursor::Arrow
        } else {
            Cursor::Text
        }
    }

    /// Name the shape to the window while the pointer is over the node, when it differs from the one named last: on
    /// every move (the window named the text bar before it) and when the program turns its mouse on or off, or a
    /// link comes under a resting pointer (VTE calls `apply_mouse_cursor` on a change of the tracking mode).
    pub(super) fn sync_pointer_shape(&mut self, cx: &mut Cx) {
        if !self.pointer_in {
            return;
        }
        let shape = self.pointer_shape();
        if self.shape_said != Some(shape) {
            self.shape_said = Some(shape);
            cx.cursor(shape);
        }
    }

    /// The pointer left the node with a selection's drag going: it ends as at the button's release, without the
    /// click it is not (w63a's rule for the window): a dragged or kept selection stays and goes to PRIMARY, a press
    /// that never moved leaves none. A press reported to the program or a Ctrl+click has nothing held of the node's.
    pub(super) fn selection_let_go(&mut self, cx: &mut Cx) {
        self.local.tap = None;
        if std::mem::take(&mut self.local.left) != Left::Select {
            return;
        }
        if !self.local.moved && !self.local.keep {
            self.core.select_clear();
            self.unconsumed = true;
        } else if let Some(text) = self.core.selection_text() {
            cx.copy(Board::Primary, text);
        }
    }

    /// What was typed or pasted into the node and not sent yet (it waits for the connection), and what was sent: for a
    /// test that asks whether something reached the node.
    #[cfg(test)]
    pub fn input_seen(&self) -> usize {
        self.queue.len() + self.local.pastes as usize
    }

    /// What the node asked of the window since the last call.
    pub fn take_asks(&mut self) -> Vec<Ask> {
        std::mem::take(&mut self.local.asks)
    }

    fn left_press(&mut self, now: Instant) -> bool {
        let (cell, half) = self.cell_and_half(self.pointer);
        let (col, row) = cell;
        let n = self.count_click(now, (col, row));
        let m = self.mods;
        let plain = !(m.ctrl || m.shift || m.alt || m.logo);
        self.local.tap = (n == 1 && plain).then_some(self.pointer);
        self.drop_box_selection();
        if m.ctrl {
            self.open_under_pointer(row as u16, col as u16);
            self.local.left = Left::Link;
            return true;
        }
        let modes = self.core.modes();
        if self.state == PaneState::Live && modes.mouse != MouseMode::Off && !m.shift {
            self.local.left = Left::Reported;
            return false;
        }
        self.local.left = Left::Select;
        self.local.moved = false;
        if m.shift && self.core.has_selection() {
            self.core.select_update(row as u16, col as u16, half);
            self.local.keep = true;
        } else {
            let kind = match n {
                1 => SelectKind::Cell,
                2 => SelectKind::Word,
                _ => SelectKind::Line,
            };
            self.core.select_start(row as u16, col as u16, half, kind);
            self.local.keep = n >= 2;
        }
        self.unconsumed = true;
        true
    }

    /// A selection by words begins at the device point `at` — the one entry a finger's long touch makes, not a
    /// synthetic double click (that would leave its count in `local.clicks` for the next press). The selection is the
    /// terminal's own whatever the program asked of the mouse, as with Shift. `false`, and nothing selected, on a blank
    /// cell. The click count and the press of the mouse (`local.left`) are not touched.
    pub(super) fn select_word_at(&mut self, at: (f64, f64)) -> bool {
        let ((col, row), half) = self.cell_and_half(at);
        let (col, row) = (col as u16, row as u16);
        let cells = self.core.row_cells(row);
        let text = cells.iter().any(|c| c.width > 0 && col >= c.col && col < c.col + c.width && !c.c.is_whitespace());
        if !text {
            return false;
        }
        self.drop_box_selection();
        self.core.select_start(row, col, half, SelectKind::Word);
        self.unconsumed = true;
        true
    }

    /// The selection's moving end goes to the device point `at`, kept to the rows on screen (a finger's drag: the
    /// scroll past the edges is its own, by the frame, `term/touch.rs`). The selection's kind (words) is kept.
    pub(super) fn select_end_at(&mut self, at: (f64, f64)) {
        let ((col, row), half) = self.cell_and_half(at);
        self.core.select_update(row as u16, col as u16, half);
        self.unconsumed = true;
    }

    /// The pointer moved with the selecting button held. (selection by dragging; the history scrolls one line per
    /// event while the pointer is above or below the screen)
    pub(super) fn drag_to(&mut self) -> bool {
        if self.local.left != Left::Select {
            return false;
        }
        // A plain press is a click until the pointer leaves the click's slop: a hand's tremble between the press and
        // the release selects nothing (a selection left by it took the place of the next typed character).
        if let Some(press) = self.local.tap {
            if self.within_click_slop(press) {
                return true;
            }
            self.local.tap = None;
        }
        let at = self.pointer;
        let ((col, mut row), half) = self.cell_and_half(at);
        let top = f64::from(self.rect.y0);
        let bottom = top + f64::from(self.image.height());
        if at.1 < top {
            self.core.scroll(1);
            row = 0;
        } else if at.1 >= bottom {
            self.core.scroll(-1);
            row = u32::from(self.image.rows.max(1)) - 1;
        }
        self.core.select_update(row as u16, col as u16, half);
        self.local.moved = true;
        self.unconsumed = true;
        true
    }

    fn left_release(&mut self, cx: &mut Cx) -> bool {
        let state = std::mem::take(&mut self.local.left);
        match state {
            Left::None => return false,
            Left::Link => return true,
            Left::Select => {
                if !self.local.moved && !self.local.keep {
                    // a click without a drag leaves no selection
                    self.core.select_clear();
                    self.unconsumed = true;
                } else if let Some(text) = self.core.selection_text() {
                    cx.copy(Board::Primary, text);
                }
            }
            Left::Reported => {}
        }
        // the cell of the press: a tremble within the slop does not choose another character
        if let Some(press) = self.local.tap.take()
            && self.within_click_slop(press)
        {
            let ((col, row), _) = self.cell_and_half(press);
            self.click_to_move(row as usize, col as usize, cx);
        }
        state == Left::Select
    }

    /// The pointer stands within the click's slop of the press at `press` (device pixels).
    fn within_click_slop(&self, press: (f64, f64)) -> bool {
        let slop = CLICK_SLOP * f64::from(self.scale120) / 120.0;
        (self.pointer.0 - press.0).abs() <= slop && (self.pointer.1 - press.1).abs() <= slop
    }

    /// A plain click on a typed row of the input box: the arrows that carry Claude Code's caret there.
    /// (original `move_caret_to_click`, :769)
    fn click_to_move(&mut self, row: usize, col: usize, cx: &mut Cx) {
        if !self.claude {
            return;
        }
        let rows = self.screen_rows();
        let cols = usize::from(self.core.size().0);
        let caret = self.core.cursor_cell().map(|(row, col)| (usize::from(row), usize::from(col)));
        if let Some(bytes) = inputbox::click_to_move(&rows, cols, caret, (row, col)) {
            self.send_input(bytes, cx);
        }
    }

    // ---- Ctrl+click ----

    /// The rows of the line a row belongs to — the row and those the terminal wrapped it into — as one row: the
    /// columns of each go on after the row above. With them, the first and the last of these rows.
    fn line_of(&self, row: u16) -> (u16, u16, Vec<RowChar>) {
        let (cols, rows) = self.core.size();
        let first = (0..row).rev().take_while(|&r| self.core.wraps_into_next(r)).last().unwrap_or(row);
        let last = (row..rows).find(|&r| !self.core.wraps_into_next(r)).unwrap_or(rows.saturating_sub(1));
        let line = (first..=last)
            .flat_map(|r| {
                let shift = (r - first).saturating_mul(cols);
                self.core.row_cells(r).into_iter().map(move |c| RowChar { col: c.col.saturating_add(shift), ..c })
            })
            .collect();
        (first, last, line)
    }

    /// The path word under a cell, on the whole wrapped line: VTE matched its regex on the line, not on one row, so a
    /// long path that wraps opens whole. A program that wraps its text itself leaves the rest of a path on the next
    /// line, after an indent, and nothing on the screen says the two belong together: a word that ends its line gets
    /// the piece the next line begins with as a glued reading, a word that begins its line's text the piece the line
    /// above ends with, and on over the lines a piece fills.
    ///
    /// The word's runs with the words beside it go with it (`spaced_runs`): a name with blanks. A web address is
    /// opened as written and no file says how far it goes: the pieces around it are its own only where Claude Code
    /// broke it at the right edge (`fills_the_row`), and that reading comes first.
    fn word_at(&self, row: u16, col: u16) -> Option<PathText> {
        let (cols, rows) = self.core.size();
        let (first, last, line) = self.line_of(row);
        let at = usize::from(col.saturating_add((row - first).saturating_mul(cols)));
        let words = words_of(&line);
        let k = word_under(&line, &words, at)?;
        let (from, to) = words[k];
        let text: String = line[from..to].iter().map(|c| c.c).collect();
        // (piece, whether the row before it in reading order reaches the right edge)
        // A piece glues to a web address across a row the program filled to the edge only when it may go on the
        // address (`continues_address`): the text that goes on, at the start of its row, and the column where the
        // address began on the row above.
        let column = |cells: &[RowChar], i: usize| cells.get(i).map_or(0, |c| c.col % cols.max(1));
        let mut before = Vec::new();
        let mut above = first;
        let mut reaches = from == text_start(&line);
        let (mut going_on, mut going_on_at) = (text.clone(), column(&line, from));
        while reaches && above > 0 && before.len() < GLUE_ROWS {
            let (start, end, cells) = self.line_of(above - 1);
            let (piece, whole) = tail_piece(&cells);
            if piece.is_empty() {
                break;
            }
            let began = column(&cells, cells.len() - piece.chars().count());
            let full = fills_the_row(&cells, end - start + 1, cols) && continues_address(&going_on, going_on_at, began);
            (going_on, going_on_at) = (piece.clone(), began);
            before.push((piece, full));
            (above, reaches) = (start, whole);
        }
        let mut after = Vec::new();
        let mut below = last;
        let mut full = fills_the_row(&line, last - first + 1, cols);
        let mut began = column(&line, from);
        let mut reaches = to == line.len();
        while reaches && below + 1 < rows && after.len() < GLUE_ROWS {
            let (start, end, cells) = self.line_of(below + 1);
            let (piece, whole) = head_piece(&cells);
            if piece.is_empty() {
                break;
            }
            let at = column(&cells, text_start(&cells));
            after.push((piece.clone(), full && continues_address(&piece, at, began)));
            full = fills_the_row(&cells, end - start + 1, cols);
            began = at;
            (below, reaches) = (end, whole);
        }
        let pieces = |list: &[(String, bool)]| list.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>();
        let mut glued = glued_readings(&text, &pieces(&before), &pieces(&after));
        let edge = |list: &[(String, bool)]| list.iter().take_while(|(_, full)| *full).map(|(p, _)| p.clone()).collect::<Vec<_>>();
        let (to_edge_before, to_edge_after) = (edge(&before), edge(&after));
        let address: String = to_edge_before.iter().rev().map(String::as_str).chain([text.as_str()]).chain(to_edge_after.iter().map(String::as_str)).collect();
        if address != text && WEB_WORDS.iter().any(|w| address.contains(w)) {
            glued.insert(0, address);
        }
        let web = WEB_WORDS.iter().any(|w| text.contains(w));
        let spaced = if web { Vec::new() } else { spaced_runs(&line, &words, k) };
        Some(PathText { text, glued, spaced })
    }

    /// Ctrl+left: the address of the OSC 8 link the program put on the cell, as it is and before any reading of the
    /// text; else what the text under the pointer names. (original :110-117)
    fn open_under_pointer(&mut self, row: u16, col: u16) {
        if let Some(link) = self.core.explicit_link(row, col) {
            self.start_job(Job::OpenTarget(link_target(link.url)));
        } else if let Some(word) = self.word_at(row, col) {
            self.start_job(Job::Open(word));
        }
    }

    // ---- Ctrl over the cells: what a click opens ----

    /// The cells of the path word under a cell — `word_at`'s word, without its readings — as `(visible row, from,
    /// to)` for each row of the wrapped line it lies on, with its text.
    fn word_span(&self, row: u16, col: u16) -> Option<(Spans, String)> {
        let cols = self.core.size().0.max(1);
        let (first, _, line) = self.line_of(row);
        let at = usize::from(col.saturating_add((row - first).saturating_mul(cols)));
        let words = words_of(&line);
        let (from, to) = words[word_under(&line, &words, at)?];
        let text = line[from..to].iter().map(|c| c.c).collect();
        let (start, end) = (line[from].col, line[to - 1].col.saturating_add(line[to - 1].width.max(1)));
        let spans = (start / cols..=(end - 1) / cols)
            .map(|r| {
                let base = r.saturating_mul(cols);
                (first.saturating_add(r), start.max(base) - base, end.min(base.saturating_add(cols)) - base)
            })
            .collect();
        Some((spans, text))
    }

    /// What a Ctrl+click at the pointer would act on, while Ctrl is held over the cells and no button is: an OSC 8
    /// link's cells with its address (`true`: a link, no need to ask), else the path word's cells with its text.
    fn hover_under_pointer(&self) -> Option<(Spans, String, bool)> {
        let held = self.local.left != Left::None || self.held.is_some() || self.bar_pressed.is_some();
        let (x, y) = (self.pointer.0 - f64::from(self.rect.x0), self.pointer.1 - f64::from(self.rect.y0));
        let inside = x >= 0.0 && y >= 0.0 && x < self.image.width() as f64 && y < self.image.height() as f64;
        if !self.mods.ctrl || !self.pointer_in || held || !inside || self.over_bar() {
            return None;
        }
        let ((col, row), _) = self.cell_and_half(self.pointer);
        let (row, col) = (row as u16, col as u16);
        if let Some(link) = self.core.explicit_link(row, col) {
            return Some((link.spans, link.url, true));
        }
        let (spans, text) = self.word_span(row, col)?;
        Some((spans, text, false))
    }

    /// The one owner of the hover mark. The mark stays while Ctrl is held and the pointer rests over the same cells
    /// holding the same text; anything else drops it — Ctrl let go, the pointer gone or on another word, a button held,
    /// output or a scroll that put another text under it (`settle` checks after every call into the node, `ask` false).
    /// On an event of the pointer or of the modifiers (`ask`), new cells are asked about: an OSC 8 link is a link at
    /// once, a word goes to the worker (`Job::Hover`) and is underlined when its answer says it names something. A
    /// move within the same word asks nothing.
    pub(super) fn hover_sync(&mut self, ask: bool) {
        if !ask && self.local.hover.is_none() {
            return;
        }
        let now = self.hover_under_pointer();
        let same = match (&self.local.hover, &now) {
            (Some(mark), Some((spans, text, _))) => mark.spans == *spans && mark.text == *text,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.drop_hover();
        let Some((spans, text, link)) = now.filter(|_| ask) else { return };
        if link {
            self.local.hover = Some(HoverMark { spans, text, serial: 0, found: true });
            self.mark_hover_rows();
            return;
        }
        let ((col, row), _) = self.cell_and_half(self.pointer);
        let Some(word) = self.word_at(row as u16, col as u16) else { return };
        self.local.hover_serial += 1;
        let serial = self.local.hover_serial;
        self.local.hover = Some(HoverMark { spans, text, serial, found: false });
        self.start_job(Job::Hover { serial, texts: vec![word] });
    }

    /// The node's input events that move the hover: the pointer left or a button went down drop it; Ctrl and the
    /// pointer's moves ask about the cells under it (`hover_sync`).
    pub(super) fn hover_event(&mut self, ev: &InputEvent) {
        match ev {
            InputEvent::PointerLeave | InputEvent::PointerButton { pressed: true, .. } => self.drop_hover(),
            InputEvent::Modifiers(_) | InputEvent::PointerEnter { .. } | InputEvent::PointerMove { .. } => self.hover_sync(true),
            _ => {}
        }
    }

    /// The worker's answer for hover `serial`: the cells asked last that name something are underlined; an older
    /// answer is late and dropped.
    fn hover_answer(&mut self, serial: u64, found: bool) {
        if !found || serial != self.local.hover_serial {
            return;
        }
        if let Some(mark) = self.local.hover.as_mut().filter(|m| m.serial == serial) {
            mark.found = true;
            self.mark_hover_rows();
        }
    }

    /// The hover mark goes; its underline, if it was drawn, is drawn away.
    fn drop_hover(&mut self) {
        if self.local.hover.as_ref().is_some_and(|m| m.found) {
            self.mark_hover_rows();
        }
        self.local.hover = None;
    }

    /// The rows of the hover mark are drawn again (as the input box highlight's are).
    fn mark_hover_rows(&mut self) {
        let Some(mark) = &self.local.hover else { return };
        let rows = mark.spans.iter().map(|s| s.0);
        if let (Some(first), Some(last)) = (rows.clone().min(), rows.max()) {
            self.local.mark_box_rows(first, last);
        }
    }
}

/// The word of `words` (index ranges of `line`) whose cells hold the line column `at`.
fn word_under(line: &[RowChar], words: &[(usize, usize)], at: usize) -> Option<usize> {
    words.iter().position(|&(from, to)| (from..to).any(|i| at >= usize::from(line[i].col) && at < usize::from(line[i].col) + usize::from(line[i].width.max(1))))
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn chord_table_follows_the_original() {
        assert_eq!(chord(false, true, false, KEY_RETURN), Some(Chord::ShiftEnter));
        assert_eq!(chord(true, false, false, KEY_KP_ENTER), Some(Chord::CtrlEnter));
        assert_eq!(chord(true, true, false, KEY_V), Some(Chord::Paste));
        assert_eq!(chord(true, true, true, KEY_Z), Some(Chord::Swallow));
        assert_eq!(chord(true, true, false, KEY_UP), Some(Chord::Lines(1)));
        assert_eq!(chord(true, true, true, KEY_O), Some(Chord::OpenSelection { menu: true }));
        assert_eq!(chord(false, false, false, KEY_C), None);
    }

    #[test]
    fn file_links_read_as_gio_reads_them() {
        let path = |uri: &str| file_uri_path(uri);
        assert_eq!(path("file://host/tmp/a%20b.rs").as_deref(), Some("/tmp/a b.rs"));
        assert_eq!(path("file:///tmp/x").as_deref(), Some("/tmp/x"));
        assert_eq!(path("FILE:///tmp/x").as_deref(), Some("/tmp/x"), "the scheme in any case");
        assert_eq!(path("file:/tmp/x").as_deref(), Some("/tmp/x"));
        assert_eq!(path("file:///tmp/notes.md#part").as_deref(), Some("/tmp/notes.md"), "the fragment is dropped");
        assert_eq!(path("file:///tmp/a%2Fb"), None, "an escaped slash is no path");
        assert_eq!(path("file:///tmp/a%00b"), None);
        assert_eq!(path("file:///tmp/100%"), None, "a broken escape is no path");
        assert_eq!(path("file://host"), None);
        assert_eq!(path("https://example.org/x"), None);
    }

    #[test]
    fn vte_shift_keys_scroll_and_insert_pastes() {
        assert_eq!(chord(false, true, false, KEY_HOME), Some(Chord::Top));
        assert_eq!(chord(false, true, false, KEY_KP_END), Some(Chord::Bottom));
        assert_eq!(chord(false, true, false, KEY_INSERT), Some(Chord::PastePrimary));
        assert_eq!(chord(true, true, false, KEY_KP_INSERT), Some(Chord::Paste));
        assert_eq!(chord(true, false, false, KEY_INSERT), Some(Chord::Copy));
        // plain Home / End / Insert are the program's
        assert_eq!(chord(false, false, false, KEY_HOME), None);
        assert_eq!(chord(false, false, false, KEY_INSERT), None);
    }

    #[test]
    fn letters_have_one_name_on_any_layout() {
        assert_eq!(chord_name(u32::from('C'), u32::from('c')), KEY_C);
        // Russian layout: the keysym is Cyrillic, the physical key is Latin `c`
        assert_eq!(chord_name(0x06d3, u32::from('c')), KEY_C);
        assert_eq!(chord_name(KEY_UP, 0), KEY_UP);
    }

    #[test]
    fn glued_readings_run_from_the_longest_to_the_shortest_and_leave_web_addresses_alone() {
        let own = |list: &[&str]| -> Vec<String> { list.iter().map(|s| (*s).to_owned()).collect() };
        assert_eq!(glued_readings("b", &[], &[]), own(&[]), "the word alone is no glued reading");
        assert_eq!(glued_readings("/w/2026-11", &[], &own(&["-16/f.html."])), own(&["/w/2026-11-16/f.html."]));
        assert_eq!(glued_readings("-16/f.html.", &own(&["/w/2026-11"]), &[]), own(&["/w/2026-11-16/f.html."]));
        // `before` and `after` name the nearest piece first
        assert_eq!(
            glued_readings("c", &own(&["b", "a"]), &own(&["d"])),
            own(&["abcd", "abc", "bcd", "bc", "cd"]),
            "every run of neighbours around the word"
        );
        assert_eq!(glued_readings("https://e.org/a", &[], &own(&["next"])), own(&[]), "an address is opened as written");
        assert_eq!(glued_readings("README.md", &own(&["https://e.org/a"]), &own(&["x"])), own(&["README.mdx"]), "nor glued to from the row above");
        assert_eq!(glued_readings("/etc/hosts", &[], &own(&["https://e.org/a"])), own(&[]), "nor an address after the word");
        assert_eq!(glued_readings("README.md", &own(&["https://e.org/a", "Docs"]), &[]), own(&[]), "nor one in the middle of a reading");
    }

    #[test]
    fn a_selection_loses_the_indent_of_its_rows_and_keeps_its_lines() {
        assert_eq!(lines_without_indent("  /w/2026-11\n  -16-hinge  \n"), "/w/2026-11\n-16-hinge");
        assert_eq!(lines_without_indent("  my notes  \n"), "my notes");
        assert_eq!(lines_without_indent(" \n\t\n"), "");
    }

    fn narrow(text: &str) -> Vec<RowChar> {
        text.chars().zip(0..).map(|(c, col)| RowChar { c, col, width: 1, faint: false }).collect()
    }

    fn word_texts(text: &str) -> Vec<String> {
        let line = narrow(text);
        words_of(&line).into_iter().map(|(from, to)| line[from..to].iter().map(|c| c.c).collect()).collect()
    }

    /// RU-132: a word is bounded by blanks, brackets, quotes and frames, not by a list of Latin characters.
    #[test]
    fn a_word_is_taken_whole_in_any_script() {
        assert_eq!(word_texts("see /tmp/a.rs: now"), ["see", "/tmp/a.rs:", "now"]);
        assert_eq!(word_texts("открой ~/Документы/отчёт.md, потом"), ["открой", "~/Документы/отчёт.md,", "потом"]);
        assert_eq!(word_texts("│ (/w/日本/a.txt) «/w/б» `x` \"y\" 'z' │"), ["/w/日本/a.txt", "/w/б", "x", "y", "z"]);
        assert_eq!(word_texts("❯\u{a0}/tmp/x\u{3000}y"), ["❯", "/tmp/x", "y"]);
    }

    #[test]
    fn the_runs_with_blanks_go_from_the_longest_to_the_shortest() {
        let line = narrow("cat /w/my notes.txt (x) a  b");
        let words = words_of(&line);
        let runs = |k| spaced_runs(&line, &words, k);
        // `notes.txt` is the third word: the words before it are joined by blanks only, `(` ends the run after it
        assert_eq!(runs(2), ["cat /w/my notes.txt", "/w/my notes.txt"]);
        assert_eq!(runs(1), ["cat /w/my notes.txt", "cat /w/my", "/w/my notes.txt"]);
        assert_eq!(runs(4), ["a  b"], "the blanks are kept as written");
        assert!(runs(3).is_empty(), "a word between brackets has no runs");
    }

    #[test]
    fn a_row_filled_to_the_edge_is_told() {
        let line = narrow("abcd");
        assert!(fills_the_row(&line, 1, 4));
        assert!(!fills_the_row(&line, 1, 5));
        assert!(!fills_the_row(&line, 2, 4), "a line over two rows ends in the second");
        assert!(!fills_the_row(&[], 1, 4));
    }

    #[test]
    fn words_and_quotes() {
        assert_eq!(shell_quote(Path::new("/a/b c")), "'/a/b c'");
        assert_eq!(shell_quote(Path::new("/a/it's")), "'/a/it'\\''s'");
        assert_eq!(shell_quote(Path::new("/a/b")), "/a/b");
    }
}
