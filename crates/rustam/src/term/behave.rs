//! What the old hub's terminal does on top of drawing it: its key chords, mouse selection, the three kinds of paste,
//! Ctrl+click on a link or path, and the input box of Claude Code. Translated rule by rule from
//! `claude-hub/app/src/ui/terminal.rs`; the line of the original is in each comment.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use calloop::LoopHandle;
use rustam_inputbox::{self as inputbox, LaidRow, SelectBox};
use rustam_keys::MouseMode;
use rustam_term::{Link, RowChar, SelectKind};
use rustam_tree::Cursor;

use super::input::cell_at;
use super::{Pane, PaneState, Pending, glyphs_at};
use crate::app::{Board, Cx, Pasted};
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
/// The opener of paths and URLs; one for the crate (the reader's Ctrl+Shift+O uses it too), worked out once from the
/// environment: `$HOME/.local/bin/open-path` where that file exists and can be run (the owner's own helper), otherwise the
/// desktop's `xdg-open`.
pub(crate) fn open_path() -> &'static str {
    static OPENER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    OPENER.get_or_init(|| opener_for(std::env::var_os("HOME").as_deref().map(Path::new), |file| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(file).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }))
}
/// The opener for a user whose home is `home` (`None`: no `HOME`); `runnable` says whether a file can be run.
fn opener_for(home: Option<&Path>, runnable: impl Fn(&Path) -> bool) -> String {
    home.map(|home| home.join(".local/bin/open-path")).filter(|helper| runnable(helper))
        .map_or_else(|| "xdg-open".to_owned(), |helper| helper.to_string_lossy().into_owned())
}
/// The characters of a path word, `PATH_REGEX` of the original without the brackets. (original :24-25)
const WORD_CHARS: &str = "@-./_~?&=%+#:";
/// How many rows on each side of the clicked line may hold more of a path the program wrapped itself.
const GLUE_ROWS: usize = 4;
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
pub const INPUT_BOX_EMPTY: &str = "The input box is empty";
/// A paste found a picture on the board of a type the window cannot read.
pub const PICTURE_UNREADABLE: &str = "Could not read the image: its type is not supported";

/// The items of the terminal's context menu. (original `show_context_menu`, :451-487)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAct {
    /// `open-path --reveal` with the menu's target.
    ShowLocation,
    /// `open-path` with the menu's target.
    Open,
    Copy,
    Paste,
    /// `open-path --menu` with the selected text (Ctrl+Shift+Alt+O).
    OpenSelection,
    SelectAll,
}

/// What the node asks of the window around it: what only the window can show. The window takes them after every call
/// it makes on the node (`Pane::take_asks`).
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// A message of the window (its toast).
    Toast(&'static str),
    /// The context menu at a point (device pixels of the window): each item's label, act and whether it works.
    Menu { at: (i32, i32), items: Vec<(&'static str, MenuAct, bool)> },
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

fn is_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || WORD_CHARS.contains(c)
}

/// The cells of the path word under a column, as the original's `PATH_REGEX` match. (original :25, :113) The
/// characters' columns are the core's (`TermCore::row_cells`), so a wide character before the word does not shift it.
fn word_span(cells: &[RowChar], col: u16) -> Option<(usize, usize)> {
    let at = cells.iter().position(|c| col >= c.col && col < c.col + c.width.max(1))?;
    if !is_path_char(cells[at].c) {
        return None;
    }
    let from = cells[..at].iter().rposition(|c| !is_path_char(c.c)).map_or(0, |i| i + 1);
    let to = cells[at..].iter().position(|c| !is_path_char(c.c)).map_or(cells.len(), |i| at + i);
    Some((from, to))
}

#[cfg(test)]
fn word_in_row(cells: &[RowChar], col: u16) -> Option<String> {
    word_span(cells, col).map(|(from, to)| cells[from..to].iter().map(|c| c.c).collect())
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

/// A text of the screen that may name a path: the word under the pointer or the selected text, and the word's
/// readings together with the pieces a program that wraps its own text (Claude Code breaks a long path and indents
/// the rest) left on the lines around it, the longest first. Only a file that exists says which reading is the path,
/// and open-path is the one that looks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PathText {
    pub(super) text: String,
    pub(super) glued: Vec<String>,
}

impl PathText {
    fn plain(text: String) -> Self {
        Self { text, glued: Vec::new() }
    }
}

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

/// Start a helper with `ask` and, when it has answered, start it again with what `next` makes of its answer (`None`:
/// it exited without success). Nothing waits: the second start is the event of the first one's exit on `handle`
/// (`proc::spawn_answering`), and the second helper is collected as any helper the node does not wait for.
fn ask_then_act<'l, Data: 'l>(
    handle: &LoopHandle<'l, Data>,
    helper: impl Fn(&[String]) -> Command + 'l,
    ask: &[String],
    next: impl FnOnce(Option<&str>) -> Vec<String> + 'l,
) -> std::io::Result<()> {
    let then = handle.clone();
    let asked = helper(ask);
    rustam_data::sys::proc::spawn_answering(handle, asked, move |answer| {
        if let Err(error) = rustam_data::sys::proc::spawn_detached(&then, helper(&next(answer.as_deref()))) {
            eprintln!("rustam: a helper after its answer: {error}");
        }
    })?;
    Ok(())
}

/// What is done with a path text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathAct {
    Open,
    /// open-path's own menu at the pointer.
    Menu,
    /// Shown in the file manager.
    Reveal,
}

/// open-path's arguments for a text it resolves itself.
fn plain_args(act: PathAct, text: &str) -> Vec<String> {
    match act {
        PathAct::Open => vec![text.to_owned()],
        PathAct::Menu => vec!["--menu".to_owned(), text.to_owned()],
        PathAct::Reveal => vec!["--reveal".to_owned(), text.to_owned()],
    }
}

/// open-path's arguments that ask which of the glued readings exists: the first that does is printed as `path\tline`.
/// open-path also reads a path out of a part of a text (`README.md/etc/hosts` holds `/etc/hosts`); `--near` with the
/// word under the pointer leaves only the readings of a text that have this word in them, as the kitty kitten asks.
fn resolve_args(cwd: Option<&Path>, word: &str, glued: &[String]) -> Vec<String> {
    let mut args = vec!["--resolve".to_owned()];
    if let Some(cwd) = cwd {
        args.extend(["--cwd".to_owned(), cwd.to_string_lossy().into_owned()]);
    }
    args.extend(["--near".to_owned(), word.to_owned(), "--".to_owned()]);
    args.extend(glued.iter().cloned());
    args
}

/// open-path's arguments once it answered about the glued readings: `found` is its `path\tline` line (the line field
/// empty without one), `None` when no reading exists — then the word alone, as without neighbours.
fn args_after_resolve(act: PathAct, found: Option<&str>, word: &str) -> Vec<String> {
    let Some((path, line)) = found.map(|f| f.trim_end_matches('\n')).and_then(|f| f.split_once('\t')).filter(|(path, _)| !path.is_empty()) else {
        return plain_args(act, word);
    };
    match act {
        PathAct::Open if line.is_empty() => vec!["--exact".to_owned(), path.to_owned()],
        PathAct::Open => vec!["--exact".to_owned(), path.to_owned(), "--line".to_owned(), line.to_owned()],
        PathAct::Menu if line.is_empty() => plain_args(act, path),
        PathAct::Menu => plain_args(act, &format!("{path}:{line}")),
        PathAct::Reveal => plain_args(act, path),
    }
}

/// The text a link's spans cover on screen.
fn span_text(rows: &[Vec<RowChar>], link: &Link) -> String {
    let mut out = String::new();
    for &(row, from, to) in &link.spans {
        let Some(cells) = rows.get(usize::from(row)) else { continue };
        out.extend(cells.iter().filter(|c| c.col >= from && c.col < to).map(|c| c.c));
    }
    out
}

/// A row of the core as the input box's rules read it: the core's columns and widths.
fn laid_row(cells: Vec<RowChar>) -> LaidRow {
    cells.into_iter().map(|c| (c.c, usize::from(c.col), usize::from(c.width))).collect()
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
    /// selection of the core: the pane lays `palette::BOX_HIGHLIGHT` over these rows when it paints.
    pub(super) box_sel: Option<BoxSelection>,
    /// Screen rows (inclusive) whose highlight came or went since the pane last marked them for drawing; `settle`
    /// marks them.
    pub(super) box_marks: Option<(u16, u16)>,
    /// Key symbols whose press a chord took: their release is not the program's either.
    swallowed: Vec<u32>,
    pub(super) cwd: Option<PathBuf>,
    /// The number of the last text this node asked its session to paste (`Message::Paste`).
    pub(super) pastes: u64,
    /// The target of the context menu the node asked for last ("Show location", "Open"): set when it is asked for.
    menu_target: Option<PathText>,
    /// What the node asks of the window and the window has not taken yet.
    asks: Vec<Ask>,
    #[cfg(test)]
    pub(super) launched: Vec<(String, Vec<String>)>,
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

    /// Start a helper without waiting for it. (original `spawn_detached`, :368)
    fn launch(&mut self, program: &str, args: &[&str]) {
        if self.record_launch(program, args) {
            return;
        }
        let mut command = Command::new(program);
        command.args(args);
        if let Some(cwd) = &self.local.cwd {
            command.current_dir(cwd);
        }
        let Some(handle) = &self.handle else {
            eprintln!("rustam: {program}: the node has no event loop yet");
            return;
        };
        if let Err(error) = rustam_data::sys::proc::spawn_detached(handle, command) {
            eprintln!("{program}: {error}");
        }
    }

    /// open-path with a text of the screen. A word with glued readings: open-path is first asked which of them
    /// exists (`--resolve`), and when it has answered — the event of its exit, nothing waits — the next open-path
    /// acts on the path it named, or on the word alone when it named none.
    fn open_path(&mut self, act: PathAct, target: &PathText) {
        if target.glued.is_empty() {
            let args = plain_args(act, &target.text);
            self.launch(open_path(), &args.iter().map(String::as_str).collect::<Vec<_>>());
            return;
        }
        let args = resolve_args(self.local.cwd.as_deref(), &target.text, &target.glued);
        if self.record_launch(open_path(), &args.iter().map(String::as_str).collect::<Vec<_>>()) {
            return;
        }
        let Some(handle) = self.handle.clone() else {
            eprintln!("rustam: {}: the node has no event loop yet", open_path());
            return;
        };
        let cwd = self.local.cwd.clone();
        let helper = move |args: &[String]| {
            let mut command = Command::new(open_path());
            command.args(args);
            if let Some(cwd) = &cwd {
                command.current_dir(cwd);
            }
            command
        };
        let word = target.text.clone();
        if let Err(error) = ask_then_act(&handle, helper, &args, move |found| args_after_resolve(act, found, &word)) {
            eprintln!("{}: {error}", open_path());
        }
    }

    #[cfg(test)]
    fn record_launch(&mut self, program: &str, args: &[&str]) -> bool {
        use super::Sink;
        if !matches!(self.sink, Sink::Record(_)) {
            return false;
        }
        self.local.launched.push((program.to_owned(), args.iter().map(|a| (*a).to_owned()).collect()));
        true
    }

    #[cfg(not(test))]
    fn record_launch(&mut self, _program: &str, _args: &[&str]) -> bool {
        false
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
        let removes = plain && matches!(key, KEY_BACKSPACE | KEY_DELETE | KEY_KP_DELETE);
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
            // A bare picture on the board is read too: the window saves it and the program gets its path.
            Chord::Paste => cx.paste_picture(Board::Clipboard),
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
        self.core.scroll(lines);
        self.unconsumed = true;
    }

    /// Ctrl+Shift+O on a piece of text: open-path with the text, its lines trimmed. (original `open_path_text`, :380)
    fn open_path_text(&mut self, text: &str, menu: bool) {
        let text = lines_without_indent(text);
        if text.is_empty() {
            return;
        }
        self.open_path(if menu { PathAct::Menu } else { PathAct::Open }, &PathText::plain(text));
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
        if self.local.box_sel.is_none() { return false; }
        let caret = self.core.cursor_cell().map(|(row, col)| (usize::from(row), usize::from(col)));
        let Some(bytes) = inputbox::delete_draft(&self.screen_rows(), usize::from(self.core.size().0), caret) else { return false };
        self.send_input(bytes, cx);
        self.drop_box_selection();
        true
    }

    /// What comes in takes the place of what is selected in the input box, as in a text field: the highlighted draft
    /// (Ctrl+Shift+A), else a mouse selection in the typed text. Nothing is selected there: nothing is removed.
    pub(super) fn replace_selection(&mut self, cx: &mut Cx) {
        if self.local.box_sel.is_some() { self.delete_draft(cx); } else if self.core.has_selection() { self.delete_selection_in_box(cx); }
    }

    // ---- paste ----

    /// The answer to `Cx::paste_picture`. (original `paste_like_kitty`, :401: files as quoted paths, anything else as a
    /// normal paste; a picture there was Ctrl+V for the program to read the board itself, here the window reads it)
    ///
    /// `replaces`: the content is the clipboard's (Ctrl+V, the menu's Paste) and takes the place of a selection in the
    /// input box (owner 27.11). A middle-click paste and dropped files do not: the selection is what they carry.
    pub(super) fn pasted(&mut self, content: Pasted, replaces: bool, cx: &mut Cx) {
        let comes = match &content { Pasted::Text(text) => !text.is_empty(), Pasted::Files(files) => files_path_text(files).is_some(), Pasted::Picture { .. } => false, Pasted::Image | Pasted::Empty => false };
        // a picture takes the selection's place when its file is saved (`paste_picture_file`): a failed save pastes
        // nothing and so removes nothing
        if replaces && comes { self.replace_selection(cx); }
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
        self.replace_selection(cx);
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
            // middle button: open-path --menu with the word under the pointer (original :118-123)
            (BTN_MIDDLE, true) => {
                let ((col, row), _) = self.cell_and_half(self.pointer);
                if let Some(word) = self.word_at(row as u16, col as u16) {
                    self.open_path(PathAct::Menu, &word);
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

    /// What the menu acts on, from the cell under the pointer: an OSC 8 `file://` link's path, else a path word that is
    /// not a web address. (original `context_menu`, :429-439)
    fn pointer_target(&self, row: u16, col: u16) -> Option<PathText> {
        if let Some(url) = self.explicit_link_at(row, col) {
            return file_uri_path(&url).map(PathText::plain);
        }
        self.word_at(row, col).filter(|w| !w.text.starts_with("http://") && !w.text.starts_with("https://"))
    }

    /// The menu at the pointer: the target under it ("Show location" and "Open"), else the selected text ("Show
    /// location" only), else none; then Copy, Paste, Open selection…, Select all. (original :429-487)
    pub(super) fn context_menu(&mut self) {
        // any press takes the input box highlight away (:161-162); it is not a selection of the original
        self.drop_box_selection();
        let ((col, row), _) = self.cell_and_half(self.pointer);
        let from_pointer = self.pointer_target(row as u16, col as u16);
        let selected = self.core.has_selection();
        let mut items = Vec::new();
        self.local.menu_target = if let Some(target) = from_pointer {
            items.extend([("Show location", MenuAct::ShowLocation, true), ("Open", MenuAct::Open, true)]);
            Some(target)
        } else {
            let text = self.core.selection_text().map(|t| lines_without_indent(&t)).filter(|t| !t.is_empty());
            if text.is_some() {
                items.push(("Show location", MenuAct::ShowLocation, true));
            }
            text.map(PathText::plain)
        };
        items.extend([
            ("Copy", MenuAct::Copy, selected),
            ("Paste", MenuAct::Paste, true),
            ("Open selection…", MenuAct::OpenSelection, selected),
            ("Select all", MenuAct::SelectAll, true),
        ]);
        let at = (self.pointer.0.round() as i32, self.pointer.1.round() as i32);
        self.local.asks.push(Ask::Menu { at, items });
    }

    /// An item of the menu: each runs the action the node already has for it.
    pub fn menu_act(&mut self, act: MenuAct, cx: &mut Cx) {
        match act {
            MenuAct::ShowLocation => {
                if let Some(target) = self.local.menu_target.clone() {
                    self.open_path(PathAct::Reveal, &target);
                }
            }
            MenuAct::Open => {
                if let Some(target) = self.local.menu_target.clone() {
                    self.open_path(PathAct::Open, &target);
                }
            }
            MenuAct::Copy => {
                self.run_chord(Chord::Copy, cx);
            }
            MenuAct::Paste => {
                self.run_chord(Chord::Paste, cx);
            }
            MenuAct::OpenSelection => {
                self.run_chord(Chord::OpenSelection { menu: true }, cx);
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
        if self.core.link_at(row as u16, col as u16).is_some() {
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
    fn word_at(&self, row: u16, col: u16) -> Option<PathText> {
        let (cols, rows) = self.core.size();
        let (first, last, line) = self.line_of(row);
        let (from, to) = word_span(&line, col.saturating_add((row - first).saturating_mul(cols)))?;
        let text: String = line[from..to].iter().map(|c| c.c).collect();
        let mut before = Vec::new();
        let mut above = first;
        let mut reaches = from == text_start(&line);
        while reaches && above > 0 && before.len() < GLUE_ROWS {
            let (start, _, cells) = self.line_of(above - 1);
            let (piece, whole) = tail_piece(&cells);
            if piece.is_empty() {
                break;
            }
            before.push(piece);
            (above, reaches) = (start, whole);
        }
        let mut after = Vec::new();
        let mut below = last;
        let mut reaches = to == line.len();
        while reaches && below + 1 < rows && after.len() < GLUE_ROWS {
            let (_, end, cells) = self.line_of(below + 1);
            let (piece, whole) = head_piece(&cells);
            if piece.is_empty() {
                break;
            }
            after.push(piece);
            (below, reaches) = (end, whole);
        }
        let glued = glued_readings(&text, &before, &after);
        Some(PathText { text, glued })
    }

    /// An explicit link (OSC 8) of the cell: the core also finds addresses written in the text, and those are
    /// path words for the original (its `check_hyperlink_at` knows only OSC 8). A link whose text on screen is
    /// not its address is explicit.
    fn explicit_link_at(&self, row: u16, col: u16) -> Option<String> {
        let link = self.core.link_at(row, col)?;
        let rows: Vec<Vec<RowChar>> = (0..self.core.size().1).map(|r| self.core.row_cells(r)).collect();
        (span_text(&rows, &link) != link.url).then_some(link.url)
    }

    /// Ctrl+left: the link of the cell with `xdg-open`, else the path word with open-path. (original :110-117)
    fn open_under_pointer(&mut self, row: u16, col: u16) {
        if let Some(url) = self.explicit_link_at(row, col) {
            self.launch("xdg-open", &[&url]);
        } else if let Some(word) = self.word_at(row, col) {
            self.open_path(PathAct::Open, &word);
        }
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn the_own_helper_when_it_can_be_run_else_xdg_open() {
        let helper = Path::new("/home/someone/.local/bin/open-path");
        assert_eq!(opener_for(Some(Path::new("/home/someone")), |file| file == helper), "/home/someone/.local/bin/open-path");
        assert_eq!(opener_for(Some(Path::new("/home/someone")), |_| false), "xdg-open", "no such file, or not to be run");
        assert_eq!(opener_for(Some(Path::new("/home/other")), |file| file == helper), "xdg-open", "the helper of another home is not used");
        assert_eq!(opener_for(None, |_| true), "xdg-open", "without HOME there is no helper to look for");
    }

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

    #[test]
    fn the_answer_about_the_glued_readings_names_the_next_command() {
        let own = |list: &[&str]| -> Vec<String> { list.iter().map(|s| (*s).to_owned()).collect() };
        assert_eq!(
            resolve_args(Some(Path::new("/w")), "b", &own(&["ab", "bc"])),
            own(&["--resolve", "--cwd", "/w", "--near", "b", "--", "ab", "bc"])
        );
        assert_eq!(resolve_args(None, "a", &own(&["ab"])), own(&["--resolve", "--near", "a", "--", "ab"]));
        let after = |act, found: Option<&str>| args_after_resolve(act, found, "word");
        assert_eq!(after(PathAct::Open, Some("/w/a.rs\t12\n")), own(&["--exact", "/w/a.rs", "--line", "12"]));
        assert_eq!(after(PathAct::Open, Some("/w/a b.rs\t\n")), own(&["--exact", "/w/a b.rs"]));
        assert_eq!(after(PathAct::Menu, Some("/w/a.rs\t12\n")), own(&["--menu", "/w/a.rs:12"]));
        assert_eq!(after(PathAct::Menu, Some("/w/a.rs\t\n")), own(&["--menu", "/w/a.rs"]));
        assert_eq!(after(PathAct::Reveal, Some("/w/a.rs\t12\n")), own(&["--reveal", "/w/a.rs"]));
        // no reading exists, or an answer that is no answer: the word alone, as a word without neighbours
        assert_eq!(after(PathAct::Open, None), own(&["word"]));
        assert_eq!(after(PathAct::Menu, None), own(&["--menu", "word"]));
        assert_eq!(after(PathAct::Reveal, Some("")), own(&["--reveal", "word"]));
        assert_eq!(after(PathAct::Open, Some("\t\n")), own(&["word"]));
    }

    /// The two starts for real, on a loop of the test: a stand-in for open-path that answers `--resolve` and writes the
    /// arguments of its second start down.
    #[test]
    fn the_helper_is_asked_and_started_again_with_its_answer_when_it_has_exited() {
        use std::os::unix::fs::PermissionsExt;
        let own = |list: &[&str]| -> Vec<String> { list.iter().map(|s| (*s).to_owned()).collect() };
        let dir = rustam_testdir::TestDir::new("term", "ask-then-act");
        std::fs::create_dir_all(dir.path()).unwrap();
        let program = dir.path().join("opener");
        let script = "#!/bin/sh\nif [ \"$1\" = --resolve ]; then\n  [ \"$5\" = known ] || exit 1\n  printf '/w/a.rs\\t12\\n'\n  exit 0\nfi\nprintf '%s\\n' \"$@\" > \"$OUT.part\" && mv \"$OUT.part\" \"$OUT\"\n";
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
        for (reading, wanted) in [("known", "--exact\n/w/a.rs\n--line\n12\n"), ("unknown", "word\n")] {
            let written = dir.path().join(format!("{reading}.args"));
            let (program, out) = (program.clone(), written.clone());
            let helper = move |args: &[String]| {
                let mut command = Command::new(&program);
                command.args(args).env("OUT", &out);
                command
            };
            let next = |found: Option<&str>| args_after_resolve(PathAct::Open, found, "word");
            ask_then_act(&event_loop.handle(), helper, &own(&["--resolve", "--near", "word", "--", reading]), next).unwrap();
            let until = Instant::now() + Duration::from_secs(20);
            while !written.exists() {
                assert!(Instant::now() < until, "the second start for `{reading}` never came");
                event_loop.dispatch(Some(Duration::from_millis(50)), &mut ()).unwrap();
            }
            assert_eq!(std::fs::read_to_string(&written).unwrap(), wanted, "{reading}");
        }
    }

    #[test]
    fn words_and_quotes() {
        let narrow = |text: &str| -> Vec<RowChar> {
            text.chars().zip(0..).map(|(c, col)| RowChar { c, col, width: 1 }).collect()
        };
        assert_eq!(word_in_row(&narrow("see /tmp/a.rs: now"), 6).as_deref(), Some("/tmp/a.rs:"));
        assert_eq!(word_in_row(&narrow("see /tmp/a.rs: now"), 3), None);
        assert_eq!(shell_quote(Path::new("/a/b c")), "'/a/b c'");
        assert_eq!(shell_quote(Path::new("/a/it's")), "'/a/it'\\''s'");
        assert_eq!(shell_quote(Path::new("/a/b")), "/a/b");
    }
}
