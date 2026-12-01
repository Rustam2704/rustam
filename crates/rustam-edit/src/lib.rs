//! The data of a multi-line input field: text, caret, selection, undo and redo, the composition preview (IME).
//!
//! No drawing, no Wayland, no clipboard: the text to copy is handed out (`selected_text`, `cut`), the text to
//! paste is taken in (`insert`). Positions are in graphemes (visible characters): an «é» made of two code points, an emoji with
//! a modifier and a flag are each one caret step. The rules of word movement, selection and deletion are carried over from
//! the panel's one-line editor; whitespace characters (and the line break) separate words.
//!
//! Undo: a step keeps the changed span (start, removed, inserted) and the caret state before and after.
//! Whether steps merge is decided by the kind of actions, not by time.

use std::collections::VecDeque;

use unicode_segmentation::UnicodeSegmentation;

/// The undo depth: older steps are dropped.
const MAX_STEPS: usize = 1000;

/// A position in the text: the line and the column in graphemes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

impl Pos {
    pub const START: Pos = Pos { line: 0, col: 0 };
}

/// A caret movement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    TextStart,
    TextEnd,
    PageUp(usize),
    PageDown(usize),
}

/// How many changes of the lines the editor remembers for its views (`splices_since`); a view further behind measures anew.
const MAX_SPLICES: usize = 64;

/// One change of the text's lines: from line `at`, the `removed` lines of the text before it became `inserted` lines. A
/// view that keeps something per line (the window's wrapped rows) follows the text by these, not by comparing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Splice {
    pub at: usize,
    pub removed: usize,
    pub inserted: usize,
}

/// A position in lines and line bytes: it does not depend on how graphemes merge after an edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bp {
    line: usize,
    byte: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// insertion of one grapheme without whitespace; merges with neighbouring steps of the same kind
    Typing,
    /// deletion of one grapheme backwards; merges with neighbouring steps of the same kind
    Backspace,
    /// everything else; always a separate step
    Other,
}

#[derive(Clone, Debug)]
struct Step {
    start: Bp,
    removed: String,
    inserted: String,
    /// (caret, anchor) before the step
    before: (Pos, Pos),
    /// (caret, anchor) after the step
    after: (Pos, Pos),
    kind: Kind,
}

#[derive(Clone, Debug)]
pub struct Editor {
    /// always at least one line; lines contain no '\n'
    lines: Vec<String>,
    caret: Pos,
    /// the other end of the selection (equal to the caret when there is no selection)
    anchor: Pos,
    /// the wanted column for Up/Down; reset by any other movement
    want_col: Option<usize>,
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    /// the last undo step may merge with the next action of the same kind
    open: bool,
    /// (text, the cursor position in it in bytes, as the input method gives it)
    preedit: Option<(String, Option<usize>)>,
    revision: u64,
    /// the last changes of the lines, one per revision, the last made at `revision` (`splices_since`)
    splices: VecDeque<Splice>,
    /// the view's scroll of a one-line field (`scroll`)
    scroll: i32,
}

fn glen(s: &str) -> usize {
    s.graphemes(true).count()
}

fn byte_of(s: &str, col: usize) -> usize {
    s.grapheme_indices(true).nth(col).map_or(s.len(), |(i, _)| i)
}

fn col_of(s: &str, byte: usize) -> usize {
    glen(&s[..byte])
}

fn is_ws(g: &str) -> bool {
    g.chars().next().is_some_and(char::is_whitespace)
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Where `text`, inserted at the position `start`, ends.
fn end_of(start: Bp, text: &str) -> Bp {
    let breaks = text.matches('\n').count();
    if breaks == 0 {
        Bp { line: start.line, byte: start.byte + text.len() }
    } else {
        let last = text.rsplit('\n').next().map_or(0, str::len);
        Bp { line: start.line + breaks, byte: last }
    }
}

/// The start of the word left of `f` (Ctrl+Left): skip whitespace, then a run of non-whitespace.
fn word_left(ws: &[bool], f: usize) -> usize {
    let mut i = f.min(ws.len());
    while i > 0 && ws[i - 1] {
        i -= 1;
    }
    while i > 0 && !ws[i - 1] {
        i -= 1;
    }
    i
}

/// The start of the next word (Ctrl+Right): skip non-whitespace, then whitespace.
fn word_right(ws: &[bool], f: usize) -> usize {
    let mut i = f.min(ws.len());
    while i < ws.len() && !ws[i] {
        i += 1;
    }
    while i < ws.len() && ws[i] {
        i += 1;
    }
    i
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}

impl Editor {
    pub fn new() -> Self {
        Editor {
            lines: vec![String::new()],
            caret: Pos::START,
            anchor: Pos::START,
            want_col: None,
            undo: VecDeque::new(),
            redo: Vec::new(),
            open: false,
            preedit: None,
            revision: 0,
            splices: VecDeque::new(),
            scroll: 0,
        }
    }

    /// The changes of the lines from the text at `revision` to the text now, in order; `None` when the editor no longer knows
    /// them (the whole text was set since, or more changes were made than it remembers): the view takes every line anew.
    pub fn splices_since(&self, revision: u64) -> Option<Vec<Splice>> {
        let behind = usize::try_from(self.revision.checked_sub(revision)?).ok()?;
        let from = self.splices.len().checked_sub(behind)?;
        Some(self.splices.iter().skip(from).copied().collect())
    }

    /// How far the view of a one-line field scrolls its text to the left, device pixels (GTK's `GtkText::scroll_offset`): kept
    /// here for the view, which sets it from its layout after drawing. The editor itself does not use it.
    pub fn scroll(&self) -> i32 {
        self.scroll
    }

    pub fn set_scroll(&mut self, px: i32) {
        self.scroll = px;
    }

    // ---- reading ----

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }

    pub fn caret(&self) -> Pos {
        self.caret
    }

    /// The characters just before and just after the caret on its line; none at the line's start or end.
    pub fn beside_caret(&self) -> (Option<char>, Option<char>) {
        let line = &self.lines[self.caret.line];
        let at = byte_of(line, self.caret.col);
        (line[..at].chars().next_back(), line[at..].chars().next())
    }

    /// The ordered ends of the selection; `None` means there is no selection.
    pub fn selection(&self) -> Option<(Pos, Pos)> {
        if self.caret == self.anchor {
            None
        } else {
            Some((self.caret.min(self.anchor), self.caret.max(self.anchor)))
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selection()?;
        Some(self.slice(self.bp(a), self.bp(b)))
    }

    /// Grows on every change of the text (including undo and redo); the caret and the preview do not change it.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    // ---- caret and selection ----

    pub fn move_caret(&mut self, m: Move, extend: bool) {
        self.open = false;
        let sel = self.selection();
        let caret = self.caret;
        let mut want = None;
        let target = match m {
            Move::Left => match sel {
                Some((a, _)) if !extend => a,
                _ => self.prev_pos(caret).unwrap_or(caret),
            },
            Move::Right => match sel {
                Some((_, b)) if !extend => b,
                _ => self.next_pos(caret).unwrap_or(caret),
            },
            Move::Up => self.vertical(true, 1, &mut want),
            Move::Down => self.vertical(false, 1, &mut want),
            Move::PageUp(n) => self.vertical(true, n.max(1), &mut want),
            Move::PageDown(n) => self.vertical(false, n.max(1), &mut want),
            Move::WordLeft => {
                let ws = self.ws_flags();
                self.pos_of_flat(word_left(&ws, self.flat(caret)))
            }
            Move::WordRight => {
                let ws = self.ws_flags();
                self.pos_of_flat(word_right(&ws, self.flat(caret)))
            }
            Move::LineStart => Pos { line: caret.line, col: 0 },
            Move::LineEnd => Pos { line: caret.line, col: glen(&self.lines[caret.line]) },
            Move::TextStart => Pos::START,
            Move::TextEnd => self.end_pos(),
        };
        self.caret = target;
        if !extend {
            self.anchor = target;
        }
        self.want_col = want;
    }

    /// A mouse click and drag; the position is clamped to the text.
    pub fn set_caret(&mut self, pos: Pos, extend: bool) {
        self.open = false;
        let pos = self.clamp(pos);
        self.caret = pos;
        if !extend {
            self.anchor = pos;
        }
        self.want_col = None;
    }

    pub fn select_all(&mut self) {
        self.open = false;
        self.want_col = None;
        self.anchor = Pos::START;
        self.caret = self.end_pos();
    }

    /// A double click: a run of graphemes of the same class (a word or spaces) in the line.
    pub fn select_word_at(&mut self, pos: Pos) {
        self.open = false;
        self.want_col = None;
        let pos = self.clamp(pos);
        let gs: Vec<&str> = self.lines[pos.line].graphemes(true).collect();
        if gs.is_empty() {
            self.caret = pos;
            self.anchor = pos;
            return;
        }
        let at = pos.col.min(gs.len() - 1);
        let class = is_ws(gs[at]);
        let mut from = at;
        while from > 0 && is_ws(gs[from - 1]) == class {
            from -= 1;
        }
        let mut to = at + 1;
        while to < gs.len() && is_ws(gs[to]) == class {
            to += 1;
        }
        self.anchor = Pos { line: pos.line, col: from };
        self.caret = Pos { line: pos.line, col: to };
    }

    // ---- edits ----

    /// Replaces the whole text: the caret goes to the end, the undo history is cleared.
    pub fn set_text(&mut self, text: &str) {
        self.lines = normalize(text).split('\n').map(String::from).collect();
        let end = self.end_pos();
        self.caret = end;
        self.anchor = end;
        self.want_col = None;
        self.undo.clear();
        self.redo.clear();
        self.open = false;
        self.revision += 1;
        // A new text: the changes before it lead to no lines of it.
        self.splices.clear();
    }

    /// An insertion replaces the selection; `\r\n` and `\r` become `\n`.
    pub fn insert(&mut self, text: &str) {
        self.insert_impl(text, true);
    }

    pub fn newline(&mut self) {
        self.insert_impl("\n", false);
    }

    pub fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if let Some(prev) = self.prev_pos(self.caret) {
            self.apply_edit(self.bp(prev), self.bp(self.caret), "", Kind::Backspace);
        }
    }

    pub fn delete(&mut self) {
        if self.delete_selection() {
            return;
        }
        if let Some(next) = self.next_pos(self.caret) {
            self.apply_edit(self.bp(self.caret), self.bp(next), "", Kind::Other);
        }
    }

    pub fn delete_word_left(&mut self) {
        if self.delete_selection() {
            return;
        }
        let ws = self.ws_flags();
        let from = self.pos_of_flat(word_left(&ws, self.flat(self.caret)));
        if from != self.caret {
            self.apply_edit(self.bp(from), self.bp(self.caret), "", Kind::Other);
        }
    }

    pub fn delete_word_right(&mut self) {
        if self.delete_selection() {
            return;
        }
        let ws = self.ws_flags();
        let to = self.pos_of_flat(word_right(&ws, self.flat(self.caret)));
        if to != self.caret {
            self.apply_edit(self.bp(self.caret), self.bp(to), "", Kind::Other);
        }
    }

    /// The selected text and its deletion; without a selection, `None` and nothing changes.
    pub fn cut(&mut self) -> Option<String> {
        let text = self.selected_text()?;
        self.delete_selection();
        Some(text)
    }

    // ---- undo ----

    pub fn undo(&mut self) -> bool {
        self.open = false;
        self.want_col = None;
        let Some(step) = self.undo.pop_back() else {
            return false;
        };
        let end = end_of(step.start, &step.inserted);
        self.splice(step.start, end, &step.removed);
        self.caret = step.before.0;
        self.anchor = step.before.1;
        self.redo.push(step);
        true
    }

    pub fn redo(&mut self) -> bool {
        self.open = false;
        self.want_col = None;
        let Some(step) = self.redo.pop() else {
            return false;
        };
        let end = end_of(step.start, &step.removed);
        self.splice(step.start, end, &step.inserted);
        self.caret = step.after.0;
        self.anchor = step.after.1;
        self.push_step(step);
        true
    }

    // ---- composition preview ----

    /// The preview at the caret; it is not part of the text, the undo history or `revision`. Empty text removes the preview.
    /// `cursor` is the cursor offset inside the preview in bytes (as the input method gives it).
    pub fn set_preedit(&mut self, text: &str, cursor: Option<usize>) {
        self.preedit = if text.is_empty() { None } else { Some((text.to_string(), cursor)) };
    }

    pub fn preedit(&self) -> Option<(&str, Option<usize>)> {
        self.preedit.as_ref().map(|(t, c)| (t.as_str(), *c))
    }

    /// The preview is removed, and `text` is inserted as one undo step.
    pub fn commit_preedit(&mut self, text: &str) {
        self.preedit = None;
        self.insert_impl(text, false);
    }

    pub fn clear_preedit(&mut self) {
        self.preedit = None;
    }

    // ---- internals ----

    fn end_pos(&self) -> Pos {
        let line = self.lines.len() - 1;
        Pos { line, col: glen(&self.lines[line]) }
    }

    fn clamp(&self, pos: Pos) -> Pos {
        let line = pos.line.min(self.lines.len() - 1);
        Pos { line, col: pos.col.min(glen(&self.lines[line])) }
    }

    fn bp(&self, pos: Pos) -> Bp {
        Bp { line: pos.line, byte: byte_of(&self.lines[pos.line], pos.col) }
    }

    fn pos_of_bp(&self, bp: Bp) -> Pos {
        Pos { line: bp.line, col: col_of(&self.lines[bp.line], bp.byte) }
    }

    fn prev_pos(&self, p: Pos) -> Option<Pos> {
        if p.col > 0 {
            Some(Pos { line: p.line, col: p.col - 1 })
        } else if p.line > 0 {
            Some(Pos { line: p.line - 1, col: glen(&self.lines[p.line - 1]) })
        } else {
            None
        }
    }

    fn next_pos(&self, p: Pos) -> Option<Pos> {
        if p.col < glen(&self.lines[p.line]) {
            Some(Pos { line: p.line, col: p.col + 1 })
        } else if p.line + 1 < self.lines.len() {
            Some(Pos { line: p.line + 1, col: 0 })
        } else {
            None
        }
    }

    /// The grapheme index in the whole text, where a line break counts as one grapheme.
    fn flat(&self, pos: Pos) -> usize {
        self.lines[..pos.line].iter().map(|l| glen(l) + 1).sum::<usize>() + pos.col
    }

    fn pos_of_flat(&self, mut f: usize) -> Pos {
        for (line, l) in self.lines.iter().enumerate() {
            let n = glen(l);
            if f <= n {
                return Pos { line, col: f };
            }
            f -= n + 1;
        }
        self.end_pos()
    }

    /// For each grapheme of the text, whether it is whitespace; between lines, a line break (whitespace).
    fn ws_flags(&self) -> Vec<bool> {
        let mut out = Vec::new();
        for (i, l) in self.lines.iter().enumerate() {
            if i > 0 {
                out.push(true);
            }
            out.extend(l.graphemes(true).map(is_ws));
        }
        out
    }

    /// A vertical movement; at the start of the text Up goes to the start, at the end Down goes to the end.
    fn vertical(&self, up: bool, n: usize, want: &mut Option<usize>) -> Pos {
        let caret = self.caret;
        if up && caret.line == 0 {
            return Pos::START;
        }
        if !up && caret.line + 1 == self.lines.len() {
            return self.end_pos();
        }
        let line = if up { caret.line.saturating_sub(n) } else { (caret.line + n).min(self.lines.len() - 1) };
        let col = self.want_col.unwrap_or(caret.col);
        *want = Some(col);
        Pos { line, col: col.min(glen(&self.lines[line])) }
    }

    fn slice(&self, a: Bp, b: Bp) -> String {
        if a.line == b.line {
            return self.lines[a.line][a.byte..b.byte].to_string();
        }
        let mut out = self.lines[a.line][a.byte..].to_string();
        for l in &self.lines[a.line + 1..b.line] {
            out.push('\n');
            out.push_str(l);
        }
        out.push('\n');
        out.push_str(&self.lines[b.line][..b.byte]);
        out
    }

    /// Replaces the span `start..end` with `ins`; returns the removed text.
    fn splice(&mut self, start: Bp, end: Bp, ins: &str) -> String {
        let removed = self.slice(start, end);
        let mut joined = self.lines[start.line][..start.byte].to_string();
        joined.push_str(ins);
        joined.push_str(&self.lines[end.line][end.byte..]);
        let new: Vec<String> = joined.split('\n').map(String::from).collect();
        let change = Splice { at: start.line, removed: end.line - start.line + 1, inserted: new.len() };
        self.lines.splice(start.line..=end.line, new);
        self.revision += 1;
        self.splices.push_back(change);
        if self.splices.len() > MAX_SPLICES {
            self.splices.pop_front();
        }
        removed
    }

    fn delete_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else {
            return false;
        };
        self.apply_edit(self.bp(a), self.bp(b), "", Kind::Other);
        true
    }

    fn insert_impl(&mut self, text: &str, may_merge: bool) {
        let t = normalize(text);
        let sel = self.selection();
        if t.is_empty() && sel.is_none() {
            return;
        }
        let (start, end) = match sel {
            Some((a, b)) => (self.bp(a), self.bp(b)),
            None => (self.bp(self.caret), self.bp(self.caret)),
        };
        let mut gs = t.graphemes(true);
        let single_plain = matches!((gs.next(), gs.next()), (Some(g), None) if !is_ws(g));
        let kind = if may_merge && single_plain { Kind::Typing } else { Kind::Other };
        self.apply_edit(start, end, &t, kind);
    }

    /// The only path that edits the text: changes the text, puts the caret after the inserted part, records an undo step.
    fn apply_edit(&mut self, start: Bp, end: Bp, ins: &str, kind: Kind) {
        let before = (self.caret, self.anchor);
        let removed = self.splice(start, end, ins);
        let pos = self.pos_of_bp(end_of(start, ins));
        self.caret = pos;
        self.anchor = pos;
        self.want_col = None;
        let after = (pos, pos);

        let mergeable = self.open
            && before.0 == before.1
            && match kind {
                Kind::Typing => removed.is_empty(),
                Kind::Backspace => true,
                Kind::Other => false,
            }
            && self.undo.back().is_some_and(|l| l.kind == kind && l.after.0 == before.0);
        if mergeable && let Some(last) = self.undo.back_mut() {
            if kind == Kind::Typing {
                last.inserted.push_str(ins);
            } else {
                last.start = start;
                last.removed.insert_str(0, &removed);
            }
            last.after = after;
            return;
        }
        self.push_step(Step {
            start,
            removed,
            inserted: ins.to_string(),
            before,
            after,
            kind,
        });
        self.redo.clear();
        self.open = kind != Kind::Other;
    }

    fn push_step(&mut self, step: Step) {
        self.undo.push_back(step);
        if self.undo.len() > MAX_STEPS {
            self.undo.pop_front();
        }
    }
}

#[cfg(test)]
mod tests;
